#!/usr/bin/env python3
"""Rebuild the phone's list of which website a service signs in on (crates/otp_from_phone_proto/src/websites.tsv).

    git clone --depth 1 https://github.com/2factorauth/twofactorauth
    python3 tools/update-websites.py twofactorauth

Read the diff before committing it: the phone trusts this list. A wrong domain here is a site that an
account's codes may be sent to.
"""

import collections
import json
import pathlib
import re
import sys

OUT = pathlib.Path(__file__).parent.parent / "crates/otp_from_phone_proto/src/websites.tsv"

# Names services put in their QR codes that the list spells differently or leaves out.
EXTRA = {
    "google": ["google.com"],
    "microsoft": ["live.com", "microsoftonline.com", "microsoft.com"],
    "npm": ["npmjs.com"],
    "twitter": ["x.com", "twitter.com"],
}


def key(name):
    """Same as `key` in websites.rs, which has a test for every line."""
    return "".join(c for c in re.sub(r"\([^)]*\)", "", name).lower() if c.isalnum())


def main(repo):
    found = collections.defaultdict(list)
    for path in sorted(pathlib.Path(repo, "entries").rglob("*.json")):
        for name, entry in json.loads(path.read_text("utf-8")).items():
            if "totp" in (entry.get("tfa") or []):
                found[key(name)].append([entry["domain"], *entry.get("additional-domains", [])])
    # Two services by one name: no telling which is meant, so suggest neither.
    sites = {k: v[0] for k, v in found.items() if k and len(v) == 1} | EXTRA

    licence = pathlib.Path(repo, "LICENSE.md").read_text("utf-8").strip()
    with OUT.open("w", encoding="utf-8", newline="\n") as out:
        out.write("# Service name (letters and digits only), tab, the domains it uses, the main one first.\n")
        out.write("# Made by tools/update-websites.py from https://github.com/2factorauth/twofactorauth, whose licence is:\n#\n")
        out.writelines(f"# {line}".rstrip() + "\n" for line in licence.splitlines())
        out.writelines(f"{k}\t{' '.join(v)}\n" for k, v in sorted(sites.items()))
    print(f"{len(sites)} services -> {OUT}")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
