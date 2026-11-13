"""Compare offline epoch policies and signatures with systemd-measure sign.

Run on Linux with the pinned systemd-measure executable as the first argument.
Only the repository's public VM fixture keys are used.
"""

import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import textwrap


root = Path(__file__).resolve().parents[2]
measure = sys.argv[1]
references = ["anastro-epoch-1", "anastro-epoch-2"]
public = root / "nix/dev/secureboot/public/tpm2-pcr-public-key.pem"
private_fixture = root / "nix/dev/secureboot/private/tpm2-pcr-private-key.pem"

with tempfile.TemporaryDirectory() as temporary:
    work = Path(temporary)
    private = work / "pcr-private.pem"
    shutil.copyfile(private_fixture, private)
    private.chmod(0o600)
    kernel = work / "linux"
    kernel.write_bytes(b"Anastro offline PCR policy regression\n")
    arguments = [f"--linux={kernel}", f"--public-key={public}", "--bank=sha256", "--json=short"]
    policies = subprocess.check_output(
        [sys.executable, str(root / "nix/pcr-policy-digest.py"), measure,
         json.dumps(references), "policy-digest", *arguments],
        text=True,
    )
    source = work / "policies.json"
    source.write_text(policies)
    signed = work / "signed.json"

    # Exercise the Python code embedded in the production signing command.
    signer = (root / "nix/secureboot-sign.nix").read_text()
    start = signer.index("<<'PY'\n") + len("<<'PY'\n")
    end = signer.index("\n    PY", start)
    subprocess.run(
        [sys.executable, "-", str(source), str(private), str(signed), "2"],
        input=textwrap.dedent(signer[start:end]), text=True, check=True,
    )
    actual = json.loads(signed.read_text())["sha256"]
    expected = []
    for reference in references:
        native = json.loads(subprocess.check_output(
            [measure, "sign", *arguments, f"--private-key={private}",
             f"--policyref={reference}"], text=True,
        ))
        expected.extend(native["sha256"])

    def signatures(entries):
        return {(entry["pol"], entry["ref"]): entry["sig"] for entry in entries}

    assert {entry["ref"] for entry in actual} == set(references)
    assert signatures(actual) == signatures(expected), "offline signatures differ from native signing"
    assert len(actual) > len(references), "fixture must include multiple boot phases per epoch"

    malformed = json.loads(policies)
    malformed["sha256"].pop()
    source.write_text(json.dumps(malformed))
    refused = subprocess.run(
        [sys.executable, "-", str(source), str(private), str(signed), "2"],
        input=textwrap.dedent(signer[start:end]), text=True, capture_output=True,
    )
    assert refused.returncode != 0
    assert "missing or malformed" in refused.stderr

    assert subprocess.check_output([
        sys.executable, str(root / "nix/pcr-policy-digest.py"), measure,
        json.dumps(references), "--version",
    ]) == subprocess.check_output([measure, "--version"])

print("offline epoch policies and signatures match systemd-measure sign")
