#!/usr/bin/env python3
"""Computes and validates MSIX-compatible version numbers for nightly builds."""

import argparse
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parent.parent
CARGO_TOML = ROOT / "Cargo.toml"
MAX_MSIX_COMPONENT = 65535


def read_base_version(cargo_toml: Path = CARGO_TOML) -> str:
    text = cargo_toml.read_text(encoding="utf-8")
    section = re.search(r"(?ms)^\[workspace\.package\]\s*(.*?)(?:^\[|\Z)", text)
    if not section:
        raise ValueError("[workspace.package] section not found in Cargo.toml")

    version = re.search(r'(?m)^version\s*=\s*"([^"]+)"', section.group(1))
    if not version:
        raise ValueError("version not found in [workspace.package] of Cargo.toml")

    return version.group(1).strip()


def parse_numeric_parts(version: str, *, allow_three_or_four: bool = False) -> list[int]:
    if not re.fullmatch(r"(?:0|[1-9]\d*)(?:\.(?:0|[1-9]\d*))*", version):
        raise ValueError(
            f"version '{version}' must be numeric dot-separated without leading zeros (e.g. 2.1.0.42) for Windows MSIX compatibility"
        )
    parts = [int(part) for part in version.split(".")]
    valid_lengths = (3, 4) if allow_three_or_four else (3,)
    if len(parts) not in valid_lengths:
        expected = "3 or 4" if allow_three_or_four else "3"
        raise ValueError(f"version '{version}' must have {expected} numeric components")
    for part in parts:
        if part < 0 or part > MAX_MSIX_COMPONENT:
            raise ValueError(
                f"version component {part} in '{version}' exceeds MSIX limit ({MAX_MSIX_COMPONENT})"
            )
    return parts


def compute_nightly_version(
    base_version: str,
    run_number: int,
    latest_tag: str = "",
    override: str = "",
) -> str:
    override = override.strip()
    if override:
        parse_numeric_parts(override, allow_three_or_four=True)
        return override

    base_parts = parse_numeric_parts(base_version, allow_three_or_four=False)
    if run_number < 1:
        raise ValueError(f"run_number must be >= 1, got {run_number}")

    rev = run_number
    latest_tag = latest_tag.strip().lstrip("v")
    if latest_tag:
        try:
            prev_parts = parse_numeric_parts(latest_tag, allow_three_or_four=True)
        except ValueError:
            prev_parts = []
        if len(prev_parts) == 4 and prev_parts[:3] == base_parts:
            rev = max(rev, prev_parts[3] + 1)

    if rev > MAX_MSIX_COMPONENT:
        raise ValueError(
            f"computed nightly revision {rev} exceeds MSIX limit ({MAX_MSIX_COMPONENT}); "
            "bump [workspace.package].version or pass an explicit --override"
        )

    return f"{base_parts[0]}.{base_parts[1]}.{base_parts[2]}.{rev}"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--run-number",
        type=int,
        default=1,
        help="GitHub Actions run number (minimum revision number)",
    )
    parser.add_argument(
        "--latest-tag",
        default="",
        help="Latest release tag in the nightly repo, used to ensure monotonicity",
    )
    parser.add_argument(
        "--override",
        default="",
        help="Optional explicit version override to validate and emit",
    )
    parser.add_argument(
        "--base-version",
        default="",
        help="Optional base version override (defaults to Cargo.toml)",
    )
    args = parser.parse_args()

    try:
        base_version = args.base_version.strip() or read_base_version()
        print(
            compute_nightly_version(
                base_version=base_version,
                run_number=args.run_number,
                latest_tag=args.latest_tag,
                override=args.override,
            )
        )
    except ValueError as err:
        print(f"error: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
