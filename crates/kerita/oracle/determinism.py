"""keripy's P-256 and ML-DSA signatures, made deterministic (RFC 6979, FIPS 204).

keripy signs both with a random nonce, so the same event signed twice gives
two signatures and a corpus holding one would differ from every regeneration.
Only keripy's signing module sees the deterministic nonce; its verification
is untouched, and a deterministic signature is as valid as a random one.
"""
import os
import subprocess
import tempfile
import types

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec, mldsa

from keri.core import signing


def install():
    signing.ec = _shadow(ec, ECDSA=lambda algorithm: ec.ECDSA(algorithm,
                                                              deterministic_signing=True))
    signing.mldsa = _shadow(mldsa, **{name: _from_seed(getattr(mldsa, name)) for name in
                                      ("MLDSA44PrivateKey", "MLDSA65PrivateKey",
                                       "MLDSA87PrivateKey")})


def _shadow(module, **replaced):
    names = {k: getattr(module, k) for k in dir(module) if not k.startswith("__")}
    return types.SimpleNamespace(**{**names, **replaced})


def _from_seed(private_key):
    return types.SimpleNamespace(
        from_seed_bytes=lambda seed: _MlDsa(private_key.from_seed_bytes(seed)))


class _MlDsa:
    """An ML-DSA key that signs through the image's `openssl`: `cryptography` offers no
    deterministic variant."""

    def __init__(self, key):
        self.key = key

    def public_key(self):
        return self.key.public_key()

    def sign(self, message):
        pem = self.key.private_bytes(serialization.Encoding.PEM,
                                     serialization.PrivateFormat.PKCS8,
                                     serialization.NoEncryption())
        with tempfile.TemporaryDirectory() as directory:
            key, text = os.path.join(directory, "key"), os.path.join(directory, "message")
            for path, content in ((key, pem), (text, message)):
                with open(path, "wb") as f:
                    f.write(content)
            return subprocess.run(
                ["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", text,
                 "-pkeyopt", "deterministic:1"], check=True, capture_output=True).stdout
