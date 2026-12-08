"""Registers an account on a Vaultwarden server, doing the key derivation and encryption a
Bitwarden client does: `bw` has no register command."""

import base64
import hashlib
import hmac
import json
import os
import sys
import urllib.request

from cryptography.hazmat.primitives import hashes, padding, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.hazmat.primitives.kdf.hkdf import HKDFExpand

ITERATIONS = 600_000


def b64(data: bytes) -> str:
    return base64.b64encode(data).decode()


def hkdf_expand(key: bytes, info: bytes) -> bytes:
    return HKDFExpand(algorithm=hashes.SHA256(), length=32, info=info).derive(key)


def enc_string(plain: bytes, enc_key: bytes, mac_key: bytes) -> str:
    """Type 2: AES-256-CBC with an HMAC-SHA256 over the IV and the ciphertext."""
    iv = os.urandom(16)
    padder = padding.PKCS7(128).padder()
    padded = padder.update(plain) + padder.finalize()
    encryptor = Cipher(algorithms.AES(enc_key), modes.CBC(iv)).encryptor()
    ct = encryptor.update(padded) + encryptor.finalize()
    mac = hmac.new(mac_key, iv + ct, hashlib.sha256).digest()
    return f"2.{b64(iv)}|{b64(ct)}|{b64(mac)}"


def main() -> None:
    server, email, password = sys.argv[1], sys.argv[2].lower(), sys.argv[3]
    master_key = hashlib.pbkdf2_hmac("sha256", password.encode(), email.encode(), ITERATIONS, 32)
    master_hash = hashlib.pbkdf2_hmac("sha256", master_key, password.encode(), 1, 32)
    stretched_enc = hkdf_expand(master_key, b"enc")
    stretched_mac = hkdf_expand(master_key, b"mac")
    user_key = os.urandom(64)
    private = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    public_der = private.public_key().public_bytes(
        serialization.Encoding.DER, serialization.PublicFormat.SubjectPublicKeyInfo
    )
    private_der = private.private_bytes(
        serialization.Encoding.DER,
        serialization.PrivateFormat.PKCS8,
        serialization.NoEncryption(),
    )
    # Without mail, the server answers the first step with the token the mail would carry.
    token = post(
        f"{server}/identity/accounts/register/send-verification-email",
        {"email": email, "name": "pandra-test", "receiveMarketingEmails": False},
    )
    post(
        f"{server}/identity/accounts/register/finish",
        {
            "email": email,
            "emailVerificationToken": token,
            "masterPasswordHash": b64(master_hash),
            "masterPasswordHint": None,
            "userSymmetricKey": enc_string(user_key, stretched_enc, stretched_mac),
            "userAsymmetricKeys": {
                "publicKey": b64(public_der),
                "encryptedPrivateKey": enc_string(private_der, user_key[:32], user_key[32:]),
            },
            "kdf": 0,
            "kdfIterations": ITERATIONS,
        },
    )


def post(url: str, body: dict) -> object:
    request = urllib.request.Request(
        url,
        data=json.dumps(body).encode(),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(request) as response:
        text = response.read().decode()
    # The first step answers with the bare token, the second with nothing.
    try:
        return json.loads(text)
    except json.JSONDecodeError:
        return text


if __name__ == "__main__":
    main()
