#!/usr/bin/env python3
"""Extracts Conveyor-signed `alchitry` CLI binaries for platform-specific VS Code VSIX packages."""

from __future__ import annotations

import argparse
from pathlib import Path
import shutil
import stat
import struct
import sys
import zipfile

WINDOWS_REQUIRED_FILES = (
    "alchitry.exe",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "msvcp140.dll",
)
WINDOWS_OPTIONAL_FILES = ("alchitry.exe.manifest",)


def find_single_archive(site_dir: Path, pattern: str) -> Path:
    matches = sorted(site_dir.glob(pattern))
    if len(matches) != 1:
        found = ", ".join(m.name for m in matches) or "none"
        raise FileNotFoundError(
            f"expected exactly 1 archive matching '{pattern}' in {site_dir}, found {len(matches)} ({found})"
        )
    return matches[0]


def is_zip_symlink(info: zipfile.ZipInfo) -> bool:
    mode = info.external_attr >> 16
    return stat.S_ISLNK(mode)


def inspect_pe_authenticode(exe_path: Path) -> int:
    """Returns the PE32/PE32+ Certificate Table size in bytes (0 if unsigned)."""
    data = exe_path.read_bytes()
    if len(data) < 0x40 or data[:2] != b"MZ":
        raise ValueError(f"{exe_path} is not a valid PE executable")
    pe_off = struct.unpack_from("<I", data, 0x3C)[0]
    if pe_off + 26 > len(data) or data[pe_off : pe_off + 4] != b"PE\x00\x00":
        raise ValueError(f"{exe_path} is missing a valid PE header")
    opt_off = pe_off + 24
    magic = struct.unpack_from("<H", data, opt_off)[0]
    if magic == 0x20B:  # PE32+
        dd_off = opt_off + 112
    elif magic == 0x10B:  # PE32
        dd_off = opt_off + 96
    else:
        raise ValueError(f"{exe_path} has unexpected PE optional header magic {magic:#x}")
    cert_entry_off = dd_off + 4 * 8
    if cert_entry_off + 8 > len(data):
        return 0
    cert_off, cert_size = struct.unpack_from("<II", data, cert_entry_off)
    return cert_size if cert_off and cert_size else 0


def inspect_macho_signature(bin_path: Path) -> tuple[int, bool, bool]:
    """Returns (LC_CODE_SIGNATURE size in bytes, hardened_runtime, adhoc) for a 64-bit Mach-O."""
    data = bin_path.read_bytes()
    if len(data) < 32:
        raise ValueError(f"{bin_path} is too small to be a Mach-O executable")
    magic = struct.unpack_from("<I", data, 0)[0]
    if magic != 0xFEEDFACF:
        raise ValueError(f"{bin_path} is not a little-endian 64-bit Mach-O (magic={magic:#x})")
    _, _, _, _, ncmds, _, _, _ = struct.unpack_from("<IIIIIIII", data, 0)
    off = 32
    for _ in range(ncmds):
        if off + 8 > len(data):
            break
        cmd, cmdsize = struct.unpack_from("<II", data, off)
        if cmdsize < 8 or off + cmdsize > len(data):
            break
        if cmd == 0x1D:  # LC_CODE_SIGNATURE
            if cmdsize < 16 or off + 16 > len(data):
                break
            dataoff, datasize = struct.unpack_from("<II", data, off + 8)
            hardened = False
            adhoc = False
            if dataoff + 12 <= len(data) and datasize >= 12:
                sig = data[dataoff : dataoff + datasize]
                sb_magic, _, sb_count = struct.unpack_from(">III", sig, 0)
                if sb_magic == 0xFADE0CC0:
                    for i in range(sb_count):
                        entry_off = 12 + i * 8
                        if entry_off + 8 > len(sig):
                            break
                        _, blob_off = struct.unpack_from(">II", sig, entry_off)
                        if blob_off + 16 <= len(sig):
                            blob_magic = struct.unpack_from(">I", sig, blob_off)[0]
                            if blob_magic == 0xFADE0C02:  # CodeDirectory
                                _, cd_flags = struct.unpack_from(">II", sig, blob_off + 8)
                                hardened = bool(cd_flags & 0x10000)
                                adhoc = bool(cd_flags & 0x2)
                                break
            return datasize, hardened, adhoc
        off += cmdsize
    return 0, False, False


def extract_windows(site_dir: Path, out_dir: Path) -> None:
    archive = find_single_archive(site_dir, "*-windows-amd64.zip")
    dest = out_dir / "win32-x64"
    dest.mkdir(parents=True, exist_ok=True)

    with zipfile.ZipFile(archive) as zf:
        by_name: dict[str, zipfile.ZipInfo] = {}
        for info in zf.infolist():
            if info.is_dir() or is_zip_symlink(info):
                continue
            parts = Path(info.filename).parts
            # Conveyor places Windows app files directly at the archive root (or one level deep).
            if len(parts) <= 2:
                key = parts[-1].lower()
                if key in by_name:
                    raise ValueError(f"duplicate Windows archive entry '{parts[-1]}' in {archive}")
                by_name[key] = info

        for filename in WINDOWS_REQUIRED_FILES:
            info = by_name.get(filename.lower())
            if info is None:
                raise FileNotFoundError(f"required file '{filename}' not found in {archive}")
            (dest / filename).write_bytes(zf.read(info))

        for filename in WINDOWS_OPTIONAL_FILES:
            info = by_name.get(filename.lower())
            if info is not None:
                (dest / filename).write_bytes(zf.read(info))

    sig_size = inspect_pe_authenticode(dest / "alchitry.exe")
    if sig_size > 0:
        print(f"win32-x64: extracted signed alchitry.exe from {archive.name} (Authenticode {sig_size} bytes)")
    else:
        print(f"::warning::win32-x64 alchitry.exe extracted from {archive.name} has no Authenticode signature")


def extract_macos(site_dir: Path, out_dir: Path) -> None:
    archive = find_single_archive(site_dir, "*-mac-aarch64.zip")
    dest = out_dir / "darwin-arm64"
    dest.mkdir(parents=True, exist_ok=True)

    with zipfile.ZipFile(archive) as zf:
        matches = [
            info
            for info in zf.infolist()
            if not info.is_dir()
            and not is_zip_symlink(info)
            and info.filename.endswith(".app/Contents/MacOS/alchitry")
        ]
        if len(matches) != 1:
            names = ", ".join(m.filename for m in matches) or "none"
            raise FileNotFoundError(
                f"expected exactly 1 '*.app/Contents/MacOS/alchitry' entry in {archive}, found {len(matches)} ({names})"
            )
        target_bin = dest / "alchitry"
        target_bin.write_bytes(zf.read(matches[0]))
        target_bin.chmod(0o755)

    sig_size, hardened, adhoc = inspect_macho_signature(target_bin)
    if sig_size > 0 and not adhoc:
        print(
            f"darwin-arm64: extracted signed alchitry from {archive.name} "
            f"(LC_CODE_SIGNATURE {sig_size} bytes, hardened_runtime={hardened})"
        )
    elif sig_size > 0 and adhoc:
        print(
            f"::warning::darwin-arm64 alchitry extracted from {archive.name} "
            f"is only ad-hoc signed (LC_CODE_SIGNATURE {sig_size} bytes)"
        )
    else:
        print(f"::warning::darwin-arm64 alchitry extracted from {archive.name} has no LC_CODE_SIGNATURE")


def copy_linux(stage_dir: Path, out_dir: Path) -> None:
    for target in ("linux-x64", "linux-arm64"):
        src = stage_dir / target / "alchitry"
        if not src.is_file():
            raise FileNotFoundError(f"staged Linux binary not found: {src}")
        dest_dir = out_dir / target
        dest_dir.mkdir(parents=True, exist_ok=True)
        dest_bin = dest_dir / "alchitry"
        shutil.copy2(src, dest_bin)
        dest_bin.chmod(0o755)
        print(f"{target}: copied alchitry from {src}")


def extract_all(site_dir: Path, stage_dir: Path, out_dir: Path) -> None:
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    extract_windows(site_dir, out_dir)
    extract_macos(site_dir, out_dir)
    copy_linux(stage_dir, out_dir)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--site-dir",
        type=Path,
        required=True,
        help="Directory containing Conveyor `make site` outputs",
    )
    parser.add_argument(
        "--stage-dir",
        type=Path,
        required=True,
        help="Directory containing staged binaries (dist/stage)",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        required=True,
        help="Output directory for per-target VS Code binaries (dist/vscode-binaries)",
    )
    args = parser.parse_args()

    try:
        extract_all(args.site_dir, args.stage_dir, args.out_dir)
    except (OSError, ValueError) as err:
        print(f"error: {err}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
