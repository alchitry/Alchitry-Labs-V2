#!/usr/bin/env python3
"""Prints `[workspace.package].version` from the root Cargo.toml for Conveyor."""

from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parent.parent
CARGO_TOML = ROOT / "Cargo.toml"

text = CARGO_TOML.read_text(encoding="utf-8")
section = re.search(r"(?ms)^\[workspace\.package\]\s*(.*?)(?:^\[|\Z)", text)
if not section:
    sys.exit("error: [workspace.package] section not found in Cargo.toml")

version = re.search(r'(?m)^version\s*=\s*"([^"]+)"', section.group(1))
if not version:
    sys.exit("error: version not found in [workspace.package] of Cargo.toml")

print(version.group(1))
