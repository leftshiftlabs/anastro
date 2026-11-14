#!/usr/bin/env python3
"""Validate and copy the public Secure Boot material selected by Nix."""

import base64
import binascii
import datetime
import os
import re
import struct
import subprocess
import sys
import tempfile
from pathlib import Path


REQUIRED_FILES = (
    "PK.auth",
    "KEK.auth",
    "db.auth",
    "db.crt",
    "tpm2-pcr-public-key.pem",
)
MAX_SIZES = {
    "PK.auth": 64 * 1024,
    "KEK.auth": 64 * 1024,
    "db.auth": 64 * 1024,
    "db.crt": 16 * 1024,
    "tpm2-pcr-public-key.pem": 16 * 1024,
}

EFI_CERT_TYPE_PKCS7_GUID = bytes.fromhex("9dd2af4adf68ee498aa9347d375665a7")
EFI_CERT_X509_GUID = bytes.fromhex("a159c0a5e494a74a87b5ab155c2bf072")
EFI_GLOBAL_VARIABLE_GUID = bytes.fromhex("61dfe48bca93d211aa0d00e098032b8c")
EFI_IMAGE_SECURITY_DATABASE_GUID = bytes.fromhex("cbb219d73a3d9645a3bcdad00e67656f")
EFI_VARIABLE_ATTRIBUTES = 0x27


class InvalidMaterial(Exception):
    pass


def reject(name, reason):
    raise InvalidMaterial(f"{name}: {reason}")


def run_openssl(openssl, name, arguments, data=None):
    result = subprocess.run(
        [openssl, *arguments],
        input=data,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )
    if result.returncode != 0:
        reject(name, "OpenSSL rejected the public material")
    return result.stdout


def require_single_der_sequence(name, data):
    if len(data) < 2 or data[0] != 0x30:
        reject(name, "expected a DER sequence")
    first = data[1]
    if first < 0x80:
        content_length = first
        header_length = 2
    else:
        length_bytes = first & 0x7F
        if length_bytes == 0 or length_bytes > 4 or len(data) < 2 + length_bytes:
            reject(name, "invalid DER length")
        encoded_length = data[2 : 2 + length_bytes]
        if encoded_length[0] == 0:
            reject(name, "non-canonical DER length")
        content_length = int.from_bytes(encoded_length, "big")
        if content_length < 0x80:
            reject(name, "non-canonical DER length")
        header_length = 2 + length_bytes
    if header_length + content_length != len(data):
        reject(name, "trailing or truncated DER data")


def decode_single_pem(name, data, label):
    try:
        lines = data.decode("ascii").splitlines()
    except UnicodeDecodeError:
        reject(name, f"expected one PEM {label}")
    begin = f"-----BEGIN {label}-----"
    end = f"-----END {label}-----"
    if len(lines) < 3 or lines[0] != begin or lines[-1] != end:
        reject(name, f"expected one PEM {label}")
    if any(not line or re.fullmatch(r"[A-Za-z0-9+/=]+", line) is None for line in lines[1:-1]):
        reject(name, "invalid PEM body")
    try:
        der = base64.b64decode("".join(lines[1:-1]), validate=True)
    except (binascii.Error, ValueError):
        reject(name, "invalid PEM encoding")
    require_single_der_sequence(name, der)
    return der


def validate_certificate(openssl, name, der):
    require_single_der_sequence(name, der)
    run_openssl(openssl, name, ["x509", "-inform", "DER", "-noout"], der)


def der_length(length):
    if length < 0x80:
        return bytes([length])
    encoded = length.to_bytes((length.bit_length() + 7) // 8, "big")
    return bytes([0x80 | len(encoded)]) + encoded


def der_tlv(tag, value):
    return bytes([tag]) + der_length(len(value)) + value


def wrap_pkcs7_signed_data(signed_data):
    signed_data_oid = bytes.fromhex("06092a864886f70d010702")
    return der_tlv(0x30, signed_data_oid + der_tlv(0xA0, signed_data))


def validate_timestamp(name, timestamp):
    if len(timestamp) != 16:
        reject(name, "invalid EFI timestamp")
    year, month, day, hour, minute, second, pad1, nanosecond, timezone, daylight, pad2 = struct.unpack(
        "<HBBBBBBIhBB", timestamp
    )
    try:
        datetime.datetime(year, month, day, hour, minute, second)
    except ValueError:
        reject(name, "invalid EFI timestamp")
    if pad1 != 0 or pad2 != 0 or nanosecond >= 1_000_000_000:
        reject(name, "invalid EFI timestamp")
    if timezone != 0x07FF and not -1440 <= timezone <= 1440:
        reject(name, "invalid EFI timestamp")
    if daylight & ~0x03:
        reject(name, "invalid EFI timestamp")


def validate_esl(openssl, name, payload):
    if len(payload) < 28:
        reject(name, "missing EFI signature list")
    signature_type = payload[:16]
    list_size, header_size, signature_size = struct.unpack_from("<III", payload, 16)
    if signature_type != EFI_CERT_X509_GUID:
        reject(name, "EFI signature list must contain an X.509 certificate")
    if list_size != len(payload) or header_size != 0 or signature_size <= 16:
        reject(name, "malformed EFI signature list")
    signatures_size = list_size - 28
    if signatures_size != signature_size:
        reject(name, "EFI signature list must contain exactly one certificate")
    certificate = payload[44:]
    validate_certificate(openssl, name, certificate)
    return certificate


def extract_signer_certificate(openssl, name, wrapped_pkcs7):
    output = run_openssl(
        openssl,
        name,
        ["pkcs7", "-inform", "DER", "-print_certs"],
        wrapped_pkcs7,
    )
    blocks = re.findall(
        rb"-----BEGIN CERTIFICATE-----\r?\n.*?-----END CERTIFICATE-----\r?\n?",
        output,
        flags=re.DOTALL,
    )
    if len(blocks) != 1:
        reject(name, "PKCS#7 must contain exactly one signer certificate")
    certificate = decode_single_pem(name, blocks[0], "CERTIFICATE")
    validate_certificate(openssl, name, certificate)
    return certificate


def validate_auth(openssl, name, data, variable_name):
    if len(data) < 41:
        reject(name, "truncated authenticated variable")
    timestamp = data[:16]
    validate_timestamp(name, timestamp)
    certificate_length, revision, certificate_type = struct.unpack_from("<IHH", data, 16)
    if certificate_length < 25 or 16 + certificate_length >= len(data):
        reject(name, "invalid authentication header length")
    if revision != 0x0200 or certificate_type != 0x0EF1:
        reject(name, "invalid authentication certificate header")
    if data[24:40] != EFI_CERT_TYPE_PKCS7_GUID:
        reject(name, "authentication certificate is not PKCS#7")

    signature_end = 16 + certificate_length
    signed_data = data[40:signature_end]
    require_single_der_sequence(name, signed_data)
    payload = data[signature_end:]
    payload_certificate = validate_esl(openssl, name, payload)

    wrapped_pkcs7 = wrap_pkcs7_signed_data(signed_data)
    signer_certificate = extract_signer_certificate(openssl, name, wrapped_pkcs7)
    vendor_guid = (
        EFI_GLOBAL_VARIABLE_GUID
        if variable_name in ("PK", "KEK")
        else EFI_IMAGE_SECURITY_DATABASE_GUID
    )
    signed_payload = (
        variable_name.encode("utf-16le")
        + vendor_guid
        + struct.pack("<I", EFI_VARIABLE_ATTRIBUTES)
        + timestamp
        + payload
    )
    with tempfile.TemporaryDirectory(prefix="anastro-secureboot-") as temporary:
        pkcs7_path = Path(temporary) / "signature.p7"
        payload_path = Path(temporary) / "payload"
        pkcs7_path.write_bytes(wrapped_pkcs7)
        payload_path.write_bytes(signed_payload)
        run_openssl(
            openssl,
            name,
            [
                "smime",
                "-verify",
                "-inform",
                "DER",
                "-in",
                str(pkcs7_path),
                "-content",
                str(payload_path),
                "-noverify",
                "-out",
                os.devnull,
            ],
        )
    return payload_certificate, signer_certificate


def validate_pcr_public_key(openssl, name, data):
    der = decode_single_pem(name, data, "PUBLIC KEY")
    details = run_openssl(
        openssl,
        name,
        ["pkey", "-pubin", "-inform", "DER", "-text", "-noout"],
        der,
    )
    match = re.search(rb"(?:RSA )?Public-Key: \((\d+) bit\)", details)
    if match is None or int(match.group(1)) < 2048:
        reject(name, "PCR public key must be an RSA key of at least 2048 bits")


def validate(openssl, files):
    auth = {}
    for filename, variable_name in (
        ("PK.auth", "PK"),
        ("KEK.auth", "KEK"),
        ("db.auth", "db"),
    ):
        auth[variable_name] = validate_auth(openssl, filename, files[filename], variable_name)

    db_certificate = decode_single_pem("db.crt", files["db.crt"], "CERTIFICATE")
    validate_certificate(openssl, "db.crt", db_certificate)
    validate_pcr_public_key(
        openssl,
        "tpm2-pcr-public-key.pem",
        files["tpm2-pcr-public-key.pem"],
    )

    if auth["PK"][1] != auth["PK"][0]:
        reject("PK.auth", "the PK update is not self-signed by its enrolled certificate")
    if auth["KEK"][1] != auth["PK"][0]:
        reject("KEK.auth", "the KEK update is not signed by the enrolled PK certificate")
    if auth["db"][1] != auth["KEK"][0]:
        reject("db.auth", "the db update is not signed by the enrolled KEK certificate")
    if auth["db"][0] != db_certificate:
        reject("db.crt", "certificate does not match the db enrollment update")


def main():
    if len(sys.argv) != 3 + len(REQUIRED_FILES):
        raise SystemExit(
            "usage: validate-secureboot-public.py <openssl> <output-directory> <required-files...>"
        )
    openssl, output = sys.argv[1:3]
    files = {}
    try:
        for name, source in zip(REQUIRED_FILES, sys.argv[3:]):
            path = Path(source)
            if not path.is_file() or path.is_symlink():
                reject(name, "expected a regular non-symlink file")
            data = path.read_bytes()
            if not data or len(data) > MAX_SIZES[name]:
                reject(name, "file size is outside the allowed range")
            files[name] = data
        validate(openssl, files)
    except (InvalidMaterial, OSError) as error:
        raise SystemExit(f"invalid Secure Boot public material: {error}") from None

    output_path = Path(output)
    output_path.mkdir(mode=0o755)
    for name in REQUIRED_FILES:
        destination = output_path / name
        destination.write_bytes(files[name])
        destination.chmod(0o444)


if __name__ == "__main__":
    main()
