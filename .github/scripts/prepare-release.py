#!/usr/bin/env python3
"""Sets the version in the manifests, dates the changelog and prints the release notes.

usage: prepare-release.py <version> <date>
"""

import re
import sys
from pathlib import Path

REPO = "https://github.com/PfauLabs/kiln"


def replace_once(path, pattern, new):
    text, count = re.subn(pattern, lambda _: new, Path(path).read_text(), count=1, flags=re.M)
    if count != 1:
        sys.exit(f"{path}: nothing matches {pattern}")
    Path(path).write_text(text)


def main():
    version, date = sys.argv[1:]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        sys.exit(f"{version} is not MAJOR.MINOR.PATCH")

    changelog = Path("CHANGELOG.md")
    text = changelog.read_text()
    if f"## [{version}]" in text:
        sys.exit(f"CHANGELOG.md already has {version}")
    head, found, rest = text.partition("## [Unreleased]\n")
    if not found:
        sys.exit("CHANGELOG.md has no [Unreleased] section")
    notes = re.split(r"^## \[", rest, maxsplit=1, flags=re.M)[0].strip()
    if not notes:
        sys.exit("the [Unreleased] section is empty")

    changelog.write_text(f"{head}{found}\n## [{version}] - {date}\n{rest}")
    for manifest in ("Cargo.toml", "crates/kiln-rx/Cargo.toml"):
        replace_once(manifest, r'^version = ".*"$', f'version = "{version}"')
    print(f"{notes}\n\nInstall: `brew install PfauLabs/tap/kiln`, or see the [README]({REPO}#install).")


main()
