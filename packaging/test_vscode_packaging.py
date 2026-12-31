#!/usr/bin/env python3
"""Unit tests for VS Code extension binary extraction and VSIX packaging helpers."""

from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import stat
import struct
import tempfile
import unittest
import zipfile

PACKAGING_DIR = Path(__file__).resolve().parent


def load_module(name: str, filename: str):
    spec = importlib.util.spec_from_file_location(name, PACKAGING_DIR / filename)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


extract_mod = load_module("extract_vscode_binaries", "extract-vscode-binaries.py")
package_mod = load_module("package_vscode", "package-vscode.py")


def build_minimal_pe64(*, cert_size: int = 0) -> bytes:
    """Constructs a minimal synthetic PE32+ buffer for signature inspection tests."""
    buf = bytearray(0x200)
    buf[0:2] = b"MZ"
    pe_off = 0x80
    struct.pack_into("<I", buf, 0x3C, pe_off)
    buf[pe_off : pe_off + 4] = b"PE\x00\x00"
    opt_off = pe_off + 24
    struct.pack_into("<H", buf, opt_off, 0x20B)  # PE32+
    if cert_size > 0:
        cert_entry_off = opt_off + 112 + 4 * 8
        struct.pack_into("<II", buf, cert_entry_off, 0x180, cert_size)
    return bytes(buf)


def build_minimal_macho64(
    *, signed: bool = False, hardened: bool = False, adhoc: bool = False
) -> bytes:
    """Constructs a minimal synthetic 64-bit little-endian Mach-O buffer."""
    header_size = 32
    if not signed:
        header = struct.pack("<IIIIIIII", 0xFEEDFACF, 0x0100000C, 0, 2, 0, 0, 0, 0)
        return header + b"\x00" * 64

    # Build a SuperBlob with a single CodeDirectory blob.
    cd_flags = (0x10000 if hardened else 0x0) | (0x2 if adhoc else 0x0)
    cd_blob = struct.pack(">IIIII", 0xFADE0C02, 24, 0x20400, cd_flags, 0) + b"\x00\x00\x00\x00"
    superblob_len = 12 + 8 + len(cd_blob)
    superblob = (
        struct.pack(">III", 0xFADE0CC0, superblob_len, 1)
        + struct.pack(">II", 0, 20)
        + cd_blob
    )
    lc_size = 16
    sig_off = header_size + lc_size
    header = struct.pack("<IIIIIIII", 0xFEEDFACF, 0x0100000C, 0, 2, 1, lc_size, 0, 0)
    lc_code_sig = struct.pack("<IIII", 0x1D, lc_size, sig_off, len(superblob))
    return header + lc_code_sig + superblob


def build_synthetic_vsix(
    path: Path,
    *,
    version: str,
    target: str | None,
    pre_release: bool,
    bin_entries: dict[str, tuple[bytes, int]] | None = None,
) -> None:
    target_attr = f' TargetPlatform="{target}"' if target else ""
    pre_prop = (
        '<Property Id="Microsoft.VisualStudio.Code.PreRelease" Value="true" />'
        if pre_release
        else ""
    )
    manifest_xml = f"""<?xml version="1.0" encoding="utf-8"?>
<PackageManifest Version="2.0.0" xmlns="http://schemas.microsoft.com/developer/vsx-schema/2011">
  <Metadata>
    <Identity Language="en-US" Id="alchitry-hdl" Version="{version}" Publisher="alchitry"{target_attr} />
    <Properties>{pre_prop}</Properties>
  </Metadata>
</PackageManifest>"""
    pkg_json = json.dumps(
        {"publisher": "alchitry", "name": "alchitry-hdl", "version": version}
    )
    with zipfile.ZipFile(path, "w") as zf:
        zf.writestr("extension.vsixmanifest", manifest_xml)
        zf.writestr("extension/package.json", pkg_json)
        zf.writestr("extension/out/extension.js", "// bundle")
        zf.writestr("extension/icon.png", b"\x89PNG")
        zf.writestr("extension/LICENSE.md", "GPL")
        zf.writestr("extension/readme.md", "# Alchitry")
        for rel_path, (content, mode) in (bin_entries or {}).items():
            info = zipfile.ZipInfo(rel_path)
            info.external_attr = (stat.S_IFREG | mode) << 16
            zf.writestr(info, content)


class VersionResolutionTests(unittest.TestCase):
    def test_stable_and_beta_accept_three_part_semver(self) -> None:
        self.assertEqual(package_mod.resolve_vscode_version("2.1.0", "beta"), "2.1.0")
        self.assertEqual(package_mod.resolve_vscode_version("2.1.4", "stable"), "2.1.4")
        self.assertEqual(package_mod.resolve_vscode_version("2.1.5", "beta"), "2.1.5")

    def test_stable_and_beta_reject_non_three_part_versions(self) -> None:
        for channel in ("stable", "beta"):
            for bad in ("2.1.0.6", "2.1.0-beta.1", "02.1.0", "v2.1.0", "2.1"):
                with self.assertRaises(ValueError, msg=f"{channel} should reject {bad}"):
                    package_mod.resolve_vscode_version(bad, channel)

    def test_nightly_translates_four_part_and_three_part_versions(self) -> None:
        self.assertEqual(
            package_mod.resolve_vscode_version("2.1.0.6", "nightly"),
            "2.1.0-nightly.6",
        )
        self.assertEqual(
            package_mod.resolve_vscode_version("2.1.0", "nightly"),
            "2.1.0-nightly.0",
        )
        with self.assertRaises(ValueError):
            package_mod.resolve_vscode_version("2.1.0-beta.1", "nightly")


class ExtractVscodeBinariesTests(unittest.TestCase):
    def test_extracts_signed_windows_macos_and_staged_linux_binaries(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            site_dir = root / "site"
            stage_dir = root / "stage"
            out_dir = root / "out"
            site_dir.mkdir()

            win_zip = site_dir / "alchitry-labs-2.1.4-windows-amd64.zip"
            with zipfile.ZipFile(win_zip, "w") as zf:
                zf.writestr("alchitry.exe", build_minimal_pe64(cert_size=1234))
                zf.writestr("vcruntime140.dll", b"MZdll1")
                zf.writestr("vcruntime140_1.dll", b"MZdll2")
                zf.writestr("msvcp140.dll", b"MZdll3")
                zf.writestr("alchitry.exe.manifest", b"<assembly/>")

            mac_zip = site_dir / "alchitry-labs-2.1.4-mac-aarch64.zip"
            with zipfile.ZipFile(mac_zip, "w") as zf:
                zf.writestr(
                    "Alchitry Labs.app/Contents/MacOS/alchitry",
                    build_minimal_macho64(signed=True, hardened=True, adhoc=False),
                )

            for target in ("linux-x64", "linux-arm64"):
                tdir = stage_dir / target
                tdir.mkdir(parents=True)
                (tdir / "alchitry").write_bytes(b"\x7fELF" + target.encode())

            extract_mod.extract_all(site_dir, stage_dir, out_dir)

            self.assertEqual(
                extract_mod.inspect_pe_authenticode(out_dir / "win32-x64" / "alchitry.exe"),
                1234,
            )
            self.assertTrue((out_dir / "win32-x64" / "vcruntime140.dll").is_file())
            self.assertTrue((out_dir / "win32-x64" / "vcruntime140_1.dll").is_file())
            self.assertTrue((out_dir / "win32-x64" / "msvcp140.dll").is_file())
            self.assertTrue((out_dir / "win32-x64" / "alchitry.exe.manifest").is_file())

            mac_bin = out_dir / "darwin-arm64" / "alchitry"
            sig_size, hardened, adhoc = extract_mod.inspect_macho_signature(mac_bin)
            self.assertGreater(sig_size, 0)
            self.assertTrue(hardened)
            self.assertFalse(adhoc)
            self.assertNotEqual(mac_bin.stat().st_mode & 0o111, 0)

            for target in ("linux-x64", "linux-arm64"):
                linux_bin = out_dir / target / "alchitry"
                self.assertTrue(linux_bin.is_file())
                self.assertNotEqual(linux_bin.stat().st_mode & 0o111, 0)

    def test_detects_adhoc_macos_signature_and_truncated_headers(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            adhoc_bin = root / "alchitry"
            adhoc_bin.write_bytes(build_minimal_macho64(signed=True, hardened=False, adhoc=True))
            sig_size, hardened, adhoc = extract_mod.inspect_macho_signature(adhoc_bin)
            self.assertGreater(sig_size, 0)
            self.assertFalse(hardened)
            self.assertTrue(adhoc)

            # Truncated PE right after PE\0\0 + COFF header (missing 2-byte optional magic)
            trunc_pe = root / "trunc.exe"
            buf = bytearray(0x80 + 24)
            buf[0:2] = b"MZ"
            struct.pack_into("<I", buf, 0x3C, 0x80)
            buf[0x80:0x84] = b"PE\x00\x00"
            trunc_pe.write_bytes(bytes(buf))
            with self.assertRaises(ValueError):
                extract_mod.inspect_pe_authenticode(trunc_pe)

    def test_ignores_symlink_entries_in_mac_archive(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            site_dir = root / "site"
            out_dir = root / "out"
            site_dir.mkdir()

            mac_zip = site_dir / "alchitry-labs-2.1.4-mac-aarch64.zip"
            with zipfile.ZipFile(mac_zip, "w") as zf:
                info = zipfile.ZipInfo("Alchitry Labs.app/Contents/MacOS/alchitry")
                info.external_attr = (stat.S_IFLNK | 0o777) << 16
                zf.writestr(info, "/etc/passwd")

            with self.assertRaises(FileNotFoundError):
                extract_mod.extract_macos(site_dir, out_dir)

    def test_fails_when_required_windows_runtime_dll_missing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            site_dir = root / "site"
            out_dir = root / "out"
            site_dir.mkdir()

            win_zip = site_dir / "alchitry-labs-2.1.4-windows-amd64.zip"
            with zipfile.ZipFile(win_zip, "w") as zf:
                zf.writestr("alchitry.exe", build_minimal_pe64(cert_size=512))

            with self.assertRaises(FileNotFoundError):
                extract_mod.extract_windows(site_dir, out_dir)


class StageAndVerifyVsixTests(unittest.TestCase):
    def test_stage_target_binaries_requires_windows_dlls(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bins = root / "bins"
            (bins / "win32-x64").mkdir(parents=True)
            (bins / "win32-x64" / "alchitry.exe").write_bytes(b"exe")

            with self.assertRaises(FileNotFoundError):
                package_mod.stage_target_binaries(bins, "win32-x64", root / "stage-bin")

            for dll in ("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll"):
                (bins / "win32-x64" / dll).write_bytes(b"dll")
            staged = package_mod.stage_target_binaries(bins, "win32-x64", root / "stage-bin")
            self.assertEqual(
                sorted(staged),
                [
                    "extension/bin/alchitry.exe",
                    "extension/bin/msvcp140.dll",
                    "extension/bin/vcruntime140.dll",
                    "extension/bin/vcruntime140_1.dll",
                ],
            )

    def test_verify_vsix_checks_bins_permissions_and_flags(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            good = root / "good.vsix"
            build_synthetic_vsix(
                good,
                version="2.1.4",
                target="linux-x64",
                pre_release=False,
                bin_entries={"extension/bin/alchitry": (b"elf", 0o755)},
            )
            package_mod.verify_vsix(
                good, "2.1.4", "linux-x64", False, ["extension/bin/alchitry"]
            )

            # Reject unexpected extra binary entry
            extra = root / "extra.vsix"
            build_synthetic_vsix(
                extra,
                version="2.1.4",
                target="linux-x64",
                pre_release=False,
                bin_entries={
                    "extension/bin/alchitry": (b"elf", 0o755),
                    "extension/bin/stray": (b"x", 0o644),
                },
            )
            with self.assertRaises(ValueError):
                package_mod.verify_vsix(
                    extra, "2.1.4", "linux-x64", False, ["extension/bin/alchitry"]
                )

            # Reject non-executable Unix binary
            non_exec = root / "nonexec.vsix"
            build_synthetic_vsix(
                non_exec,
                version="2.1.4",
                target="darwin-arm64",
                pre_release=True,
                bin_entries={"extension/bin/alchitry": (b"macho", 0o644)},
            )
            with self.assertRaises(ValueError):
                package_mod.verify_vsix(
                    non_exec, "2.1.4", "darwin-arm64", True, ["extension/bin/alchitry"]
                )

            # Reject binaries leaked into universal VSIX
            leaked = root / "leaked.vsix"
            build_synthetic_vsix(
                leaked,
                version="2.1.4",
                target=None,
                pre_release=False,
                bin_entries={"extension/bin/alchitry": (b"elf", 0o755)},
            )
            with self.assertRaises(ValueError):
                package_mod.verify_vsix(leaked, "2.1.4", None, False, [])


if __name__ == "__main__":
    unittest.main()
