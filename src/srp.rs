//! Proton SRP-6a client.
//!
//! Ported from Proton's `python-proton-core` SRP implementation. The
//! protocol uses a custom 256-byte expander (four SHA-512 digests) and
//! bcrypt(password, salt + "proton") as the password hash input.

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bcrypt::{Version, hash_with_salt};
use num_bigint::BigUint;
use num_traits::Zero;
use openssl::sha::Sha512;
use std::path::Path;

/// Proton's SRP modulus and ephemeral values are 2048 bits.
pub const SRP_LEN_BYTES: usize = 256;
const PM_VERSION: i64 = 4;
const BCRYPT_COST: u32 = 10;
const MAX_BCRYPT_PASSWORD_BYTES: usize = 72;

/// Proton's custom hash: four SHA-512 digests over `data || 0..=3`.
pub fn pmhash(data: &[u8]) -> [u8; 256] {
    let mut output = [0u8; 256];
    for index in 0..4u8 {
        let mut hasher = Sha512::new();
        hasher.update(data);
        hasher.update(&[index]);
        let start = index as usize * 64;
        output[start..start + 64].copy_from_slice(&hasher.finish());
    }
    output
}

fn long_to_bytes(value: &BigUint, length: usize) -> Vec<u8> {
    let mut bytes = value.to_bytes_le();
    bytes.resize(length, 0);
    bytes
}

fn bytes_to_long(bytes: &[u8]) -> BigUint {
    BigUint::from_bytes_le(bytes)
}

fn custom_hash(values: &[&[u8]]) -> BigUint {
    let mut input = Vec::new();
    for value in values {
        input.extend_from_slice(value);
    }
    bytes_to_long(&pmhash(&input))
}

fn bcrypt_password_hash(password: &str, salt: &[u8], modulus_le: &[u8]) -> [u8; 256] {
    let mut salted = Vec::with_capacity(salt.len() + 6);
    salted.extend_from_slice(salt);
    salted.extend_from_slice(b"proton");
    let mut salt16 = [0u8; 16];
    salt16.copy_from_slice(&salted[..16]);

    let password_bytes = password.as_bytes();
    let truncated = &password_bytes[..password_bytes.len().min(MAX_BCRYPT_PASSWORD_BYTES)];
    let parts =
        hash_with_salt(truncated, BCRYPT_COST, salt16).expect("bcrypt parameters are valid");
    let bcrypt_hash = parts.format_for_version(Version::TwoY);

    let mut input = Vec::with_capacity(bcrypt_hash.len() + modulus_le.len());
    input.extend_from_slice(bcrypt_hash.as_bytes());
    input.extend_from_slice(modulus_le);
    pmhash(&input)
}

/// A stateful SRP client for one login attempt.
pub struct SrpClient {
    n: BigUint,
    g: BigUint,
    k: BigUint,
    a: BigUint,
    a_public: BigUint,
    password: String,
    server_public: Option<BigUint>,
    session_key: Option<Vec<u8>>,
    expected_server_proof: Option<Vec<u8>>,
}

impl SrpClient {
    /// Build a client from the server's modulus and the user's password.
    pub fn new(password: &str, modulus: &[u8]) -> Result<Self> {
        let mut random = rand::random::<[u8; 32]>();
        // Proton sets the most significant bit of the little-endian value.
        random[31] |= 0x80;
        Self::new_with_ephemeral_secret(password, modulus, random)
    }

    /// Build a client with an explicitly supplied ephemeral secret (`a`).
    /// Useful for deterministic tests against Proton's reference vectors.
    pub fn new_with_ephemeral_secret(
        password: &str,
        modulus: &[u8],
        secret: [u8; 32],
    ) -> Result<Self> {
        if modulus.len() != SRP_LEN_BYTES {
            bail!("unexpected SRP modulus length: {} bytes", modulus.len());
        }

        let n = bytes_to_long(modulus);
        if n.is_zero() {
            bail!("empty SRP modulus");
        }
        let g = BigUint::from(2u8);
        let g_le = long_to_bytes(&g, SRP_LEN_BYTES);
        let n_le = long_to_bytes(&n, SRP_LEN_BYTES);
        let k = custom_hash(&[&g_le, &n_le]);

        let a = bytes_to_long(&secret);
        let a_public = g.modpow(&a, &n);

        Ok(Self {
            n,
            g,
            k,
            a,
            a_public,
            password: password.to_owned(),
            server_public: None,
            session_key: None,
            expected_server_proof: None,
        })
    }

    /// The `ClientEphemeral` value sent to Proton.
    pub fn public_ephemeral(&self) -> Vec<u8> {
        long_to_bytes(&self.a_public, SRP_LEN_BYTES)
    }

    /// Process the server challenge and produce `ClientProof`.
    pub fn process_challenge(&mut self, salt: &[u8], server_ephemeral: &[u8]) -> Result<Vec<u8>> {
        ensure!(
            salt.len() == 10 && server_ephemeral.len() == SRP_LEN_BYTES,
            "Malformed Proton SRP challenge"
        );
        let b = bytes_to_long(server_ephemeral);
        if (&b % &self.n).is_zero() {
            bail!("SRP server ephemeral is not safe");
        }

        let a_le = long_to_bytes(&self.a_public, SRP_LEN_BYTES);
        let b_le = long_to_bytes(&b, SRP_LEN_BYTES);
        let u = custom_hash(&[&a_le, &b_le]);
        if u.is_zero() {
            bail!("SRP scrambling parameter is zero");
        }

        let n_le = long_to_bytes(&self.n, SRP_LEN_BYTES);
        let x_hash = bcrypt_password_hash(&self.password, salt, &n_le);
        let x = bytes_to_long(&x_hash);
        let v = self.g.modpow(&x, &self.n);

        let k_v = (&self.k * &v) % &self.n;
        let base = (&b + &self.n - k_v) % &self.n;
        let exponent = &self.a + &u * &x;
        let s = base.modpow(&exponent, &self.n); // shared secret
        let session_key = long_to_bytes(&s, SRP_LEN_BYTES);

        let mut proof_input = Vec::with_capacity(SRP_LEN_BYTES * 3);
        proof_input.extend_from_slice(&a_le);
        proof_input.extend_from_slice(&b_le);
        proof_input.extend_from_slice(&session_key);
        let client_proof = pmhash(&proof_input);

        let mut server_input = Vec::with_capacity(SRP_LEN_BYTES * 3);
        server_input.extend_from_slice(&a_le);
        server_input.extend_from_slice(&client_proof);
        server_input.extend_from_slice(&session_key);
        let server_proof = pmhash(&server_input);

        self.server_public = Some(b);
        self.session_key = Some(session_key);
        self.expected_server_proof = Some(server_proof.to_vec());
        Ok(client_proof.to_vec())
    }

    /// Validate the `ServerProof` returned by Proton.
    pub fn verify_server_proof(&self, proof: &[u8]) -> bool {
        self.expected_server_proof
            .as_deref()
            .map(|expected| expected == proof)
            .unwrap_or(false)
    }
}

/// Verify the clearsigned message against Proton's SRP key (fingerprint
/// 248097092B458509C508DAC0350585C4E9518F26). Only parse gpgv's verified output.
pub fn extract_modulus(armored: &str) -> Result<Vec<u8>> {
    let cache = crate::storage::cache_dir()?;
    crate::storage::create_private_dir(&cache)?;
    extract_modulus_in(armored, &cache)
}

fn extract_modulus_in(armored: &str, cache: &Path) -> Result<Vec<u8>> {
    ensure!(
        armored.len() < 16384 && armored.starts_with("-----BEGIN PGP SIGNED MESSAGE-----"),
        "Missing signed SRP modulus"
    );
    let dir = tempfile::Builder::new().prefix("srp-").tempdir_in(cache)?;
    let key = dir.path().join("srp.gpg");
    let message = dir.path().join("modulus.asc");
    std::fs::write(
        &key,
        STANDARD.decode(concat!(
            "xjMEXAHLgxYJKwYBBAHaRw8BAQdAFurWXXwjTemqjD7CXjXVyKf0of7n9Ctm",
            "L8v9enkzggHNEnByb3RvbkBzcnAubW9kdWx1c8J3BBAWCgApBQJcAcuDBgsJ",
            "BwgDAgkQNQWFxOlRjyYEFQgKAgMWAgECGQECGwMCHgEAAPGRAP9sauJsW12U",
            "MnTQUZpsbJb53d0Wv55mZIIiJL2XulpWPQD/V6NglBd96lZKBmInSXX/kXat",
            "Sv+y0io+LR8i2+jV+AbOOARcAcuDEgorBgEEAZdVAQUBAQdAeJHUz1c9+KfE",
            "kSIgcBRE3WuXC4oj5a2/U3oASExGDW4DAQgHwmEEGBYIABMFAlwBy4MJEDUF",
            "hcTpUY8mAhsMAAD/XQD8DxNI6E78meodQI+wLsrKLeHn32iLvUqJbVDhfWSU",
            "WO4BAMcm1u02t4VKw++ttECPt+HUgPUq5pqQWe5Q2cW4TMsE"
        ))?,
    )?;
    std::fs::write(&message, armored)?;
    let verified = std::process::Command::new("/usr/bin/gpgv")
        .arg("--homedir")
        .arg(dir.path())
        .arg("--keyring")
        .arg(key)
        .args(["--output", "-"])
        .arg(message)
        .output()
        .context("gpgv is required to verify the SRP modulus")?;
    ensure!(
        verified.status.success(),
        "Invalid signature on the Proton SRP modulus"
    );
    let encoded: String = std::str::from_utf8(&verified.stdout)?
        .split_whitespace()
        .collect();
    let decoded = STANDARD
        .decode(encoded)
        .context("invalid base64 in SRP modulus")?;
    if decoded.len() != SRP_LEN_BYTES {
        bail!("unexpected SRP modulus size: {} bytes", decoded.len());
    }
    Ok(decoded)
}

pub fn auth_version_supported(version: i64) -> bool {
    version == PM_VERSION || version == 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsigned_modulus() {
        let payload = STANDARD.encode([7u8; SRP_LEN_BYTES]);
        let armored = format!(
            "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA256\n\n{}\n-----BEGIN PGP SIGNATURE-----\n\nsignature\n-----END PGP SIGNATURE-----\n",
            payload
        );
        // A private directory keeps the test out of the user's real cache.
        let cache = tempfile::tempdir().unwrap();
        assert!(extract_modulus_in(&armored, cache.path()).is_err());
    }

    // Vector generated with Proton's Python SRP implementation and a live
    // /auth/info challenge. A fixed `a` makes the exchange deterministic.
    #[test]
    fn matches_proton_python_srp_vector() {
        let modulus = hex::decode(concat!(
            "33e46501cf6e7bb14a4666ce660e1a13fee93f549079eed220a1905293aa804b",
            "6386bf860a88a5356541556acc751f25cb9f5ad3d633055f74848e6e5683a6a0",
            "f56b98a555cf070d2378764b3087344a9f5942299f53ed5003b814687ce65498",
            "da23a717d353d0bec2adf2e3be8131abc22c4512c4f516b9e3e690ccc24b1322",
            "bf2605f3c0562c8fe47b984f3fe03366089719d525035923a4b65a992ac481d9",
            "41e8890c5b4b5eb21cd9749fec07955fba9b581c245f3a9a291e04bb1a733baba",
            "20c71421502b7a43a2d91b9d1b814d3fa90d7511f14ea6836a9393f0042cc5fb",
            "a7087db41a29925409d1674d97d77f80231231dc0f3268b6ec2fec57477a399"
        ))
        .unwrap();
        let salt = hex::decode("e4501c04e97cb92e1c52").unwrap();
        let server_ephemeral = hex::decode(concat!(
            "7b4ca3f5a32cc77bb2349a2b570565e3434536ba6607d87cd029afd35e57f03e",
            "e1b34e070695771205fb91802942de4b8dbdffa7039db1a99fea11527df14c7d",
            "d567a4ab043db9cee33c6340fa272c73f2dbad59d49075af49b7336ce880f4fc",
            "0898bda14c51a3528daaddb01ba2c344ba43476163720c83b996987ffd3eb87f",
            "3fb8f8e81c92856d6c09be321f2c5a323f70572fe73057cf6dd0b39e5a694c67",
            "a7d7ff03a9ec9cff85a08e8c80a126bc020129d9ff2a226d0f105aaf4716f694",
            "1285ccc4a968842cb3f06390e908a3961d65150111171d25ba5ab89565db0dc6",
            "64a77b92b92619484981b9650b4e7af8001df6b872e2280d73438a86410b223f"
        ))
        .unwrap();
        let expected_a = hex::decode(concat!(
            "8f4a0c4279dfe0a30f208bc06da5a9eb5b45c784bebde7d506772c24c85742c0",
            "59909562701b416708c70201ff190ca38422eec687d4e1bf2682e7fe9797a4b7",
            "fd17e91dd210b7c4de5671e82bcf6e1208bba4f3babe1a29cc9883350f6e0dda",
            "fef9a44ad3d45b40260b898c9be04e66083eb255bb3a6a3374d0c6bd24399ac4",
            "016f3cd593e577e7fbc786bd0e0d91feacd8daf5e3c64104a0419f187c802634",
            "a72e0949347d851bf6f81425204cde6f80475831e75e29621965775fd3ccaa3e",
            "c2eaadb8b15284c62ba7bb28813bf7d393ffecbda738cbffef9d645bce088c21",
            "977801a833c6aaa0b93b8a7ca8054a5fd016d5bccb262ad8138576fcf553482a"
        ))
        .unwrap();
        let expected_proof = hex::decode(concat!(
            "3a748802f23f6036ee37000c63e4cb7946cc8ada0bde36b92ba99f24b9e2ee60",
            "b044b541d24f4885f0d243b33540746e9c719a5d5cd7c5158fc255ee59cd5804",
            "3448373960d87b3fc8efec67bf061f7ee67f4beda56c973a2bd6a9578507baa4",
            "9f443738101a024bb3e6e43a7c6ce8bf3352ca40145a690f358110bf0649804d",
            "1f20cddb403a20198da983f6f3b6249cd7f430a03b872b87cd00612b51911fee",
            "23706f807dc6cdf15a1a22e261a6abd627db97f29ffe75664b4207479e71fd4c",
            "8b1f11b7d7505c440b7d3e3159dc9d45ea4954a8f10c5ea39d6679673a2b7647",
            "ccd8279e47c12b1622b84d2404e0379deb5a261e4baf74a00366ae2120f5580d"
        ))
        .unwrap();
        let expected_server_proof = hex::decode(concat!(
            "6c4029247cfa663d3f370501aa197a943bb40b36c2678f713aa7dc0e6f6aba91",
            "83c4c6654401a3b485e383b89dc462f01effd7c704b3d34ee2137f3c7e0a2d83",
            "ef902dcede18ff3ee7b6d1ac828a05b7d7a35252d04a64f86b62aef2af5beb22",
            "189177f5b284c7d1b8b0125ea7115d9b0922f4bbc00e007ee13211a320eb6126",
            "8ceb90918a931971af449ad4ae212545b8f11f35ee4edf49a78586e113185377",
            "c33f9ae624d0431383b4b3e1df134f50525469b82a9131d3be669f3a5bb06c6c",
            "2ae8ab1d2c78d9bc497f84d792cbbbbfe54c0e88b03b496c8d6922a9c7c4eaee",
            "9386411cc97334b990eec0411b0795434d83c014ed5462ef104fc814fa5c53aa"
        ))
        .unwrap();

        let mut secret = [0u8; 32];
        secret[31] = 1;
        let mut client =
            SrpClient::new_with_ephemeral_secret("test-password", &modulus, secret).unwrap();
        assert_eq!(client.public_ephemeral(), expected_a);

        let proof = client.process_challenge(&salt, &server_ephemeral).unwrap();
        assert_eq!(proof, expected_proof);
        assert!(client.verify_server_proof(&expected_server_proof));
    }
}
