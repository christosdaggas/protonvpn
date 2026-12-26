"""Loopback fixture for the isolated keyring test. Only accepts fixture tokens."""

import json
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, HTTPServer

from cryptography import x509
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.x509.oid import NameOID


class API(BaseHTTPRequestHandler):
    refreshed = False
    revoked = False
    issued = False

    def authenticated(self):
        return API.refreshed and not API.revoked and self.headers.get("Authorization") == "Bearer renewed"

    def reply(self, status, **body):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        self.reply(200 if self.path == "/authenticated" and self.authenticated() else 401, Code=1000)

    def do_DELETE(self):
        if self.path != "/auth" or not self.authenticated():
            return self.reply(401)
        API.revoked = True
        self.reply(200, Code=1000)

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/auth/refresh" and not API.refreshed and data["RefreshToken"] == "refresh-once":
            API.refreshed = True
            return self.reply(200, Code=1000, AccessToken="renewed", RefreshToken="rotated", Scopes=["vpn"])
        if self.path == "/auth/refresh":
            # What the Proton API answers to a refresh token it no longer accepts.
            return self.reply(422, Code=10013, Error="Invalid refresh token")
        if self.path != "/vpn/v1/certificate" or not self.authenticated() or API.issued:
            return self.reply(403)
        API.issued = True
        now = datetime.now(timezone.utc)
        name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "fixture")])
        cert = (
            x509.CertificateBuilder().subject_name(name).issuer_name(name)
            .public_key(serialization.load_pem_public_key(data["ClientPublicKey"].encode()))
            .serial_number(1).not_valid_before(now - timedelta(minutes=1))
            .not_valid_after(now + timedelta(days=1)).sign(Ed25519PrivateKey.generate(), None)
        )
        self.reply(200, Code=1000, Certificate=cert.public_bytes(serialization.Encoding.PEM).decode(),
                   RefreshTime=int((now + timedelta(hours=12)).timestamp()))


HTTPServer(("127.0.0.1", 18443), API).serve_forever()
