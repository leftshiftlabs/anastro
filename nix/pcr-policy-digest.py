"""Generate offline UKI policies with epoch references, without private keys."""

import json
import os
import subprocess
import sys


def main():
    tool, references, *arguments = sys.argv[1:]
    if not arguments or arguments[0] != "policy-digest":
        os.execv(tool, [tool, *arguments])

    policies = {}
    for reference in json.loads(references):
        output = subprocess.check_output(
            [tool, *arguments, f"--policyref={reference}"], text=True
        )
        for bank, entries in json.loads(output).items():
            policies.setdefault(bank, []).extend(entries)
    print(json.dumps(policies))


if __name__ == "__main__":
    main()
