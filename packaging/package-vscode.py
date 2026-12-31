#!/usr/bin/env python3
"""Packages platform-specific and universal VSIX archives for the Alchitry HDL VS Code extension."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parent.parent
CARGO_TOML = ROOT / "Cargo.toml"
EXTENSION_DIR = ROOT / "editors" / "vscode"

SUPPORTED_TARGETS = ("linux-x64", "linux-arm64", "darwin-arm64", "win32-x64")
WINDOWS_REQUIRED_FILES = (
    "alchitry.exe",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "msvcp140.dll",
)
WINDOWS_OPTIONAL_FILES = ("alchitry.exe.manifest",)

THREE_PART_SEMVER_RE = re.compile(r"^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$")
FOUR_PART_VERSION_RE = re.compile(
    r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$"
)


def read_cargo_version(cargo_toml: Path = CARGO_TOML) -> str:
    text = cargo_toml.read_text(encoding="utf-8")
    section = re.search(r"(?ms)^\[workspace\.package\]\s*(.*?)(?:^\[|\Z)", text)
    if not section:
        raise ValueError("[workspace.package] section not found in Cargo.toml")
    match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', section.group(1))
    if not match:
        raise ValueError("version not found in [workspace.package] of Cargo.toml")
    return match.group(1).strip()


def resolve_vscode_version(version: str, channel: str) -> str:
    version = version.strip()
    if channel in ("stable", "beta"):
        if not THREE_PART_SEMVER_RE.fullmatch(version):
            raise ValueError(
                f"channel '{channel}' requires strict 3-part SemVer (MAJOR.MINOR.PATCH) for VS Code registries, got '{version}'"
            )
        return version
    if channel == "nightly":
        four_part = FOUR_PART_VERSION_RE.fullmatch(version)
        if four_part:
            major, minor, patch, rev = four_part.groups()
            return f"{major}.{minor}.{patch}-nightly.{rev}"
        if THREE_PART_SEMVER_RE.fullmatch(version):
            return f"{version}-nightly.0"
        raise ValueError(
            f"channel 'nightly' requires 3- or 4-part numeric version (e.g. 2.1.0.6), got '{version}'"
        )
    raise ValueError(f"unsupported channel '{channel}' (expected stable, beta, or nightly)")


def find_vsce_command(extension_dir: Path) -> list[str]:
    local_bin = extension_dir / "node_modules" / ".bin" / (
        "vsce.cmd" if sys.platform == "win32" else "vsce"
    )
    if local_bin.is_file():
        return [str(local_bin)]
    return ["npx", "vsce"]


def stage_target_binaries(binaries_dir: Path, target: str, bin_dir: Path) -> list[str]:
    if bin_dir.exists():
        shutil.rmtree(bin_dir)
    bin_dir.mkdir(parents=True, exist_ok=True)

    src_dir = binaries_dir / target
    if not src_dir.is_dir():
        raise FileNotFoundError(f"missing binaries directory for target '{target}': {src_dir}")

    staged_rel_paths: list[str] = []
    if target == "win32-x64":
        for filename in WINDOWS_REQUIRED_FILES:
            src_file = src_dir / filename
            if not src_file.is_file():
                raise FileNotFoundError(f"missing required Windows runtime file: {src_file}")
            shutil.copy2(src_file, bin_dir / filename)
            staged_rel_paths.append(f"extension/bin/{filename}")
        for filename in WINDOWS_OPTIONAL_FILES:
            src_file = src_dir / filename
            if src_file.is_file():
                shutil.copy2(src_file, bin_dir / filename)
                staged_rel_paths.append(f"extension/bin/{filename}")
    else:
        binary = src_dir / "alchitry"
        if not binary.is_file():
            raise FileNotFoundError(f"missing required binary for target '{target}': {binary}")
        dest = bin_dir / "alchitry"
        shutil.copy2(binary, dest)
        dest.chmod(0o755)
        staged_rel_paths.append("extension/bin/alchitry")

    return staged_rel_paths


def verify_vsix(
    vsix_path: Path,
    expected_version: str,
    expected_target: str | None,
    expected_pre_release: bool,
    expected_bin_files: list[str],
) -> None:
    if not vsix_path.is_file():
        raise FileNotFoundError(f"expected VSIX was not created: {vsix_path}")

    with zipfile.ZipFile(vsix_path) as zf:
        infos = {info.filename: info for info in zf.infolist()}

        required = (
            "extension.vsixmanifest",
            "extension/package.json",
            "extension/out/extension.js",
            "extension/icon.png",
            "extension/LICENSE.md",
            "extension/readme.md",
        )
        for path in required:
            if path not in infos:
                raise ValueError(f"{vsix_path.name} is missing required entry '{path}'")

        manifest = json.loads(zf.read("extension/package.json").decode("utf-8"))
        if manifest.get("version") != expected_version:
            raise ValueError(
                f"{vsix_path.name}: package.json version is '{manifest.get('version')}', expected '{expected_version}'"
            )
        if manifest.get("publisher") != "alchitry" or manifest.get("name") != "alchitry-hdl":
            raise ValueError(
                f"{vsix_path.name}: unexpected extension ID '{manifest.get('publisher')}.{manifest.get('name')}'"
            )

        xml_root = ET.fromstring(zf.read("extension.vsixmanifest"))
        identity = xml_root.find(".//{*}Identity")
        if identity is None:
            raise ValueError(f"{vsix_path.name}: Identity element missing from extension.vsixmanifest")
        if identity.attrib.get("Version") != expected_version:
            raise ValueError(
                f"{vsix_path.name}: vsixmanifest Version is '{identity.attrib.get('Version')}', expected '{expected_version}'"
            )
        actual_target = identity.attrib.get("TargetPlatform")
        if actual_target != expected_target:
            raise ValueError(
                f"{vsix_path.name}: vsixmanifest TargetPlatform is '{actual_target}', expected '{expected_target}'"
            )

        pre_release_prop = None
        for prop in xml_root.findall(".//{*}Property"):
            if prop.attrib.get("Id") == "Microsoft.VisualStudio.Code.PreRelease":
                pre_release_prop = prop.attrib.get("Value")
                break
        is_marked_pre = pre_release_prop == "true"
        if is_marked_pre != expected_pre_release:
            raise ValueError(
                f"{vsix_path.name}: vsixmanifest PreRelease is {is_marked_pre}, expected {expected_pre_release}"
            )

        bin_entries = sorted(name for name in infos if name.startswith("extension/bin/"))
        if expected_target is None:
            if bin_entries:
                raise ValueError(
                    f"{vsix_path.name}: universal VSIX unexpectedly contains binaries: {bin_entries}"
                )
        else:
            expected_sorted = sorted(expected_bin_files)
            if bin_entries != expected_sorted:
                raise ValueError(
                    f"{vsix_path.name}: bundled files {bin_entries} do not match expected {expected_sorted}"
                )
            if expected_target != "win32-x64":
                mode = infos["extension/bin/alchitry"].external_attr >> 16
                if (mode & 0o111) == 0:
                    raise ValueError(
                        f"{vsix_path.name}: extension/bin/alchitry is missing Unix executable bits (mode={oct(mode)})"
                    )


def run_vsce_package(
    extension_dir: Path,
    vsce_cmd: list[str],
    vscode_version: str,
    target: str | None,
    pre_release: bool,
    out_path: Path,
) -> None:
    cmd = [
        *vsce_cmd,
        "package",
        vscode_version,
        "--no-git-tag-version",
        "--no-update-package-json",
        "--no-dependencies",
        "--githubBranch",
        "master",
        "-o",
        str(out_path),
    ]
    if target is not None:
        cmd.extend(["--target", target])
    if pre_release:
        cmd.append("--pre-release")

    subprocess.run(cmd, cwd=extension_dir, check=True)


def parse_targets(value: str) -> list[str]:
    targets = [part.strip() for part in value.split(",") if part.strip()]
    for target in targets:
        if target not in SUPPORTED_TARGETS:
            raise ValueError(
                f"unsupported VS Code target '{target}' (expected one of {', '.join(SUPPORTED_TARGETS)})"
            )
    if not targets:
        raise ValueError("at least one target must be specified")
    return targets


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--channel",
        required=True,
        choices=("stable", "beta", "nightly"),
        help="Release channel (stable -> release, beta -> pre-release, nightly -> sideload pre-release)",
    )
    parser.add_argument(
        "--version",
        default="",
        help="Release version override (defaults to workspace.package.version in Cargo.toml)",
    )
    parser.add_argument(
        "--binaries-dir",
        type=Path,
        default=None,
        help="Directory containing per-target subdirectories (linux-x64, linux-arm64, darwin-arm64, win32-x64)",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=ROOT / "dist" / "vscode",
        help="Output directory for generated .vsix files",
    )
    parser.add_argument(
        "--targets",
        default=",".join(SUPPORTED_TARGETS),
        help="Comma-separated list of platform targets to package",
    )
    parser.add_argument(
        "--no-universal",
        action="store_true",
        help="Skip packaging the universal fallback .vsix",
    )
    parser.add_argument(
        "--universal-only",
        action="store_true",
        help="Package only the universal fallback .vsix (no binaries required)",
    )
    parser.add_argument(
        "--print-version",
        action="store_true",
        help="Print the resolved VS Code extension SemVer version and exit",
    )
    args = parser.parse_args()

    try:
        raw_version = args.version.strip() or read_cargo_version()
        vscode_version = resolve_vscode_version(raw_version, args.channel)
        if args.print_version:
            print(vscode_version)
            return 0

        if args.no_universal and args.universal_only:
            raise ValueError("--no-universal and --universal-only cannot be used together")

        targets = [] if args.universal_only else parse_targets(args.targets)
        if targets and args.binaries_dir is None:
            raise ValueError("--binaries-dir is required unless --universal-only is set")

        out_dir = args.out_dir.resolve()
        out_dir.mkdir(parents=True, exist_ok=True)
        pre_release = args.channel != "stable"
        vsce_cmd = find_vsce_command(EXTENSION_DIR)
        bin_dir = EXTENSION_DIR / "bin"

        packaged: list[Path] = []
        try:
            for target in targets:
                assert args.binaries_dir is not None
                expected_bins = stage_target_binaries(args.binaries_dir, target, bin_dir)
                out_path = out_dir / f"alchitry-hdl-{vscode_version}-{target}.vsix"
                run_vsce_package(
                    EXTENSION_DIR,
                    vsce_cmd,
                    vscode_version,
                    target,
                    pre_release,
                    out_path,
                )
                verify_vsix(out_path, vscode_version, target, pre_release, expected_bins)
                packaged.append(out_path)
                print(f"Verified {out_path.name} ({out_path.stat().st_size:,} bytes)")

            if not args.no_universal:
                if bin_dir.exists():
                    shutil.rmtree(bin_dir)
                out_path = out_dir / f"alchitry-hdl-{vscode_version}.vsix"
                run_vsce_package(
                    EXTENSION_DIR,
                    vsce_cmd,
                    vscode_version,
                    None,
                    pre_release,
                    out_path,
                )
                verify_vsix(out_path, vscode_version, None, pre_release, [])
                packaged.append(out_path)
                print(f"Verified {out_path.name} ({out_path.stat().st_size:,} bytes)")
        finally:
            if bin_dir.exists():
                shutil.rmtree(bin_dir)

        print(f"Packaged {len(packaged)} VSIX file(s) into {out_dir}")
    except (OSError, ValueError, subprocess.CalledProcessError) as err:
        print(f"error: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
