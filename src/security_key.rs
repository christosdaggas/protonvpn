//! Collect a WebAuthn assertion locally. Only the assertion goes to Proton;
//! the authenticator PIN is passed to the USB transport, never to the API.
use anyhow::{Context, Result, bail, ensure};
use authenticator::{
    Pin, StatusPinUv, StatusUpdate,
    authenticatorservice::{AuthenticatorService, SignArgs},
    ctap2::server::{PublicKeyCredentialDescriptor, UserVerificationRequirement},
    statecallback::StateCallback,
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use gtk4::{self as gtk, prelude::*};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

fn bytes(v: &Value) -> Result<Vec<u8>> {
    if let Some(s) = v.as_str() {
        return Ok(URL_SAFE_NO_PAD
            .decode(s.trim_end_matches('='))
            .or_else(|_| STANDARD.decode(s))?);
    }
    Ok(serde_json::from_value(v.clone())?)
}

fn parameters(options: &Value) -> Result<(SignArgs, Vec<u8>)> {
    let key = &options["publicKey"];
    let rp = key["rpId"]
        .as_str()
        .context("Missing security-key relying party")?;
    let known = [
        "proton.me",
        "protonmail.com",
        "protonmail.ch",
        "protonvpn.com",
    ];
    ensure!(
        rp.split('.').all(|label| !label.is_empty()
            && label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-'))
            && known
                .iter()
                .any(|base| rp == *base || rp.ends_with(&format!(".{base}"))),
        "Unexpected security-key relying party"
    );
    let challenge = bytes(&key["challenge"])?;
    ensure!(!challenge.is_empty(), "Missing security-key challenge");
    let origin = format!("https://{rp}");
    let data = serde_json::to_vec(
        &json!({"type":"webauthn.get","challenge":URL_SAFE_NO_PAD.encode(challenge),"origin":origin,"crossOrigin":false}),
    )?;
    let mut allow_list = Vec::new();
    for cred in key["allowCredentials"]
        .as_array()
        .context("Missing registered credentials")?
    {
        ensure!(cred["type"] == "public-key", "Unsupported credential type");
        allow_list.push(PublicKeyCredentialDescriptor {
            id: bytes(&cred["id"])?,
            transports: vec![],
        });
    }
    ensure!(!allow_list.is_empty(), "No registered security keys");
    let verification = match key["userVerification"].as_str().unwrap_or("preferred") {
        "required" => UserVerificationRequirement::Required,
        "preferred" => UserVerificationRequirement::Preferred,
        "discouraged" => UserVerificationRequirement::Discouraged,
        _ => bail!("Unknown verification requirement"),
    };
    Ok((
        SignArgs {
            client_data_hash: openssl::sha::sha256(&data),
            origin,
            relying_party_id: rp.to_owned(),
            allow_list,
            user_verification_req: verification,
            user_presence_req: true,
            extensions: Default::default(),
            pin: None,
            use_ctap1_fallback: true,
        },
        data,
    ))
}

enum Prompt {
    Message(&'static str),
    Pin(mpsc::Sender<Pin>, Option<u8>),
}

fn collect(
    options: Value,
    prompts: async_channel::Sender<Prompt>,
    cancel: Arc<AtomicBool>,
) -> Result<Value> {
    let (args, data) = parameters(&options)?;
    let fallback = (args.allow_list.len() == 1).then(|| args.allow_list[0].id.clone());
    let mut manager = AuthenticatorService::new()?;
    manager.add_u2f_usb_hid_platform_transports();
    let (status, events) = mpsc::channel();
    let (send, result) = mpsc::channel();
    manager.sign(
        60000,
        args,
        status,
        StateCallback::new(Box::new(move |r| {
            let _ = send.send(r);
        })),
    )?;
    let assertion = loop {
        if cancel.load(Ordering::Acquire) {
            let _ = manager.cancel();
            bail!("Security-key sign-in cancelled");
        }
        if let Ok(result) = result.try_recv() {
            break result?.assertion;
        }
        let prompt = match events.recv_timeout(Duration::from_millis(100)) {
            Ok(StatusUpdate::PinUvError(StatusPinUv::PinRequired(tx))) => Prompt::Pin(tx, None),
            Ok(StatusUpdate::PinUvError(StatusPinUv::InvalidPin(tx, n))) => Prompt::Pin(tx, n),
            Ok(StatusUpdate::PinUvError(_)) => {
                Prompt::Message("Verification failed on the security key.")
            }
            Ok(StatusUpdate::SelectDeviceNotice | StatusUpdate::PresenceRequired) => {
                Prompt::Message("Touch the registered key you want to use.")
            }
            Ok(StatusUpdate::SelectResultNotice(tx, _)) => {
                let _ = tx.send(Some(0));
                continue;
            }
            Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break result.recv_timeout(Duration::from_secs(2))??.assertion;
            }
        };
        prompts.send_blocking(prompt)?;
    };
    Ok(
        json!({"FIDO2":{"AuthenticationOptions":options,"ClientData":STANDARD.encode(data),
        "AuthenticatorData":STANDARD.encode(assertion.auth_data.to_vec()),"Signature":STANDARD.encode(assertion.signature),
        "CredentialID":assertion.credentials.map(|c|c.id).or(fallback).context("Security key returned no credential ID")?}}),
    )
}

pub async fn assertion(parent: &gtk::Window, options: Value) -> Result<Value> {
    let window = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .destroy_with_parent(true)
        .default_width(360)
        .title("Verify security key")
        .build();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_start(18);
    content.set_margin_end(18);
    content.set_margin_top(18);
    content.set_margin_bottom(18);
    let status = gtk::Label::builder()
        .label("Insert your registered security key and touch it when prompted.")
        .wrap(true)
        .build();
    let pin = gtk::PasswordEntry::builder()
        .placeholder_text("Security-key PIN")
        .visible(false)
        .build();
    let submit = gtk::Button::builder()
        .label("Verify PIN")
        .visible(false)
        .build();
    let cancel = gtk::Button::with_label("Cancel");
    content.append(&status);
    content.append(&pin);
    content.append(&submit);
    content.append(&cancel);
    window.set_child(Some(&content));
    let stopped = Arc::new(AtomicBool::new(false));
    window.connect_close_request({
        let stopped = stopped.clone();
        move |_| {
            stopped.store(true, Ordering::Release);
            gtk::glib::Propagation::Proceed
        }
    });
    cancel.connect_clicked({
        let window = window.downgrade();
        move |_| {
            if let Some(w) = window.upgrade() {
                w.close();
            }
        }
    });
    let waiting = Rc::new(RefCell::new(None::<mpsc::Sender<Pin>>));
    submit.connect_clicked({
        let pin = pin.clone();
        let waiting = waiting.clone();
        move |b| {
            if let Some(tx) = waiting.borrow_mut().take() {
                let _ = tx.send(Pin::new(pin.text().as_str()));
            }
            pin.set_text("");
            pin.set_visible(false);
            b.set_visible(false);
        }
    });
    pin.connect_activate({
        let submit = submit.clone();
        move |_| submit.emit_clicked()
    });
    let (tx, rx) = async_channel::unbounded();
    let task = crate::runtime().spawn_blocking(move || collect(options, tx, stopped));
    window.present();
    while let Ok(prompt) = rx.recv().await {
        match prompt {
            Prompt::Message(text) => status.set_text(text),
            Prompt::Pin(tx, retries) => {
                status.set_text(&retries.map_or("Enter your security-key PIN.".into(), |n| {
                    format!("Incorrect PIN. {n} attempts remaining.")
                }));
                *waiting.borrow_mut() = Some(tx);
                pin.set_visible(true);
                submit.set_visible(true);
                pin.grab_focus();
            }
        }
    }
    window.close();
    task.await?
}
