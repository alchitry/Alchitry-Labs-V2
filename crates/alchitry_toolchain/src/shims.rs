use std::{fs, path::Path};

use crate::{
    ToolchainError,
    platform::{Platform, PlatformSpec},
};

/// Runs the system `make` without the toolchain's library path, so host tools never load the
/// bundled glibc. Its own directory is removed from `PATH` so it can never re-invoke itself.
const MAKE_SHIM: &str = r#"#!/bin/sh
SELF_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
unset LD_LIBRARY_PATH
unset DYLD_FALLBACK_LIBRARY_PATH
NEW_PATH=
OLD_IFS=$IFS
IFS=:
for entry in $PATH; do
    if [ "$entry" != "$SELF_DIR" ]; then
        NEW_PATH="${NEW_PATH:+$NEW_PATH:}$entry"
    fi
done
IFS=$OLD_IFS
PATH=$NEW_PATH
export PATH
REAL=${ALCHITRY_MAKE_REAL:-make}
case "$REAL" in
    "$SELF_DIR"/*) REAL=make ;;
esac
exec "$REAL" "$@"
"#;

/// Self-contained header-only LZ4 block encoder for Verilator 5.055+ `fstcpp_writer.cpp`, so
/// `--trace-fst` works with only a standard C++20 compiler and zlib (no host `liblz4-dev` needed).
const LZ4_SHIM_H: &str = r#"#ifndef ALCHITRY_VERILATOR_LZ4_H
#define ALCHITRY_VERILATOR_LZ4_H

#include <stddef.h>
#include <stdint.h>
#include <string.h>

#ifdef __cplusplus
extern "C" {
#endif

static inline int LZ4_compressBound(int inputSize) {
    if (inputSize < 0 || inputSize > 0x7E000000) {
        return 0;
    }
    return inputSize + (inputSize / 255) + 16;
}

static inline int LZ4_compress_default(
    const char* src,
    char* dst,
    int srcSize,
    int dstCapacity
) {
    if (srcSize < 0 || dstCapacity <= 0) {
        return 0;
    }
    const uint8_t* in = (const uint8_t*)src;
    uint8_t* out = (uint8_t*)dst;
    uint8_t* op = out;
    uint8_t* const oend = out + dstCapacity;

    if (srcSize == 0) {
        *op++ = 0;
        return 1;
    }

    const int min_match = 4;
    const int last_literals = 5;
    const int mf_limit = 12;
    const int hash_bits = 12;
    uint32_t table[1 << 12];
    memset(table, 0, sizeof(table));

    int anchor = 0;
    int pos = 0;
    const int mflimit_pos = srcSize - mf_limit;
    const int match_limit = srcSize - last_literals;

    if (srcSize >= mf_limit) {
        while (pos <= mflimit_pos) {
            uint32_t seq;
            memcpy(&seq, in + pos, 4);
            uint32_t hash = (seq * 2654435761u) >> (32 - hash_bits);
            uint32_t ref = table[hash];
            table[hash] = (uint32_t)pos;

            uint32_t ref_seq = 0;
            int offset = pos - (int)ref;
            if (offset > 0 && offset <= 65535 && ref < (uint32_t)pos) {
                memcpy(&ref_seq, in + ref, 4);
            }
            if (offset > 0 && offset <= 65535 && ref < (uint32_t)pos && ref_seq == seq) {
                int match_len = min_match;
                while (pos + match_len < match_limit
                    && in[ref + (uint32_t)match_len] == in[pos + match_len])
                {
                    match_len++;
                }

                int lit_len = pos - anchor;
                int ml_extra = match_len - min_match;
                int needed = 1 + (lit_len >= 15 ? (lit_len - 15) / 255 + 1 : 0) + lit_len
                    + 2 + (ml_extra >= 15 ? (ml_extra - 15) / 255 + 1 : 0);
                if (op + needed > oend) {
                    return 0;
                }

                uint8_t* token = op++;
                if (lit_len >= 15) {
                    *token = (uint8_t)(15 << 4);
                    int rem = lit_len - 15;
                    while (rem >= 255) {
                        *op++ = 255;
                        rem -= 255;
                    }
                    *op++ = (uint8_t)rem;
                } else {
                    *token = (uint8_t)(lit_len << 4);
                }

                if (lit_len > 0) {
                    memcpy(op, in + anchor, (size_t)lit_len);
                    op += lit_len;
                }

                *op++ = (uint8_t)(offset & 0xFF);
                *op++ = (uint8_t)((offset >> 8) & 0xFF);

                if (ml_extra >= 15) {
                    *token |= 15;
                    int rem = ml_extra - 15;
                    while (rem >= 255) {
                        *op++ = 255;
                        rem -= 255;
                    }
                    *op++ = (uint8_t)rem;
                } else {
                    *token |= (uint8_t)ml_extra;
                }

                pos += match_len;
                anchor = pos;
                continue;
            }
            pos++;
        }
    }

    int last_lit = srcSize - anchor;
    int needed = 1 + (last_lit >= 15 ? (last_lit - 15) / 255 + 1 : 0) + last_lit;
    if (op + needed > oend) {
        return 0;
    }
    if (last_lit >= 15) {
        *op++ = (uint8_t)(15 << 4);
        int rem = last_lit - 15;
        while (rem >= 255) {
            *op++ = 255;
            rem -= 255;
        }
        *op++ = (uint8_t)rem;
    } else {
        *op++ = (uint8_t)(last_lit << 4);
    }
    if (last_lit > 0) {
        memcpy(op, in + anchor, (size_t)last_lit);
        op += last_lit;
    }
    return (int)(op - out);
}

#ifdef __cplusplus
}
#endif

#endif
"#;

pub(crate) fn install(root: &Path, spec: &PlatformSpec) -> Result<(), ToolchainError> {
    let bin = root.join("bin");
    fs::create_dir_all(&bin)?;
    if spec.platform == Platform::WindowsX64 {
        fs::write(
            bin.join("verilator.cmd"),
            "@echo off\r\nset \"VERILATOR_ROOT=%~dp0..\\share\\verilator\"\r\n\"%~dp0verilator_bin.exe\" %*\r\n",
        )?;
    } else {
        let shim = bin.join("verilator");
        let verilator_script = if let Some(ld_linux) = spec.platform.ld_linux() {
            format!(
                "#!/bin/sh\nROOT=$(CDPATH= cd -- \"$(dirname -- \"$0\")/..\" && pwd)\nexport VERILATOR_ROOT=\"$ROOT/share/verilator\"\nexec \"$ROOT/lib/{ld_linux}\" --inhibit-cache --inhibit-rpath \"\" --library-path \"$ROOT/lib\" \"$ROOT/libexec/verilator_bin\" \"$@\"\n"
            )
        } else {
            "#!/bin/sh\nROOT=$(CDPATH= cd -- \"$(dirname -- \"$0\")/..\" && pwd)\nexport VERILATOR_ROOT=\"$ROOT/share/verilator\"\nexec \"$ROOT/libexec/verilator_bin\" \"$@\"\n".to_owned()
        };
        fs::write(&shim, verilator_script)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(shim, fs::Permissions::from_mode(0o755))?;
        }
        let make_shim = bin.join("make");
        fs::write(&make_shim, MAKE_SHIM)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(make_shim, fs::Permissions::from_mode(0o755))?;
        }
        let python_shim = bin.join("python3");
        let python_script = if let Some(ld_linux) = spec.platform.ld_linux() {
            format!(
                "#!/bin/sh\nROOT=$(CDPATH= cd -- \"$(dirname -- \"$0\")/..\" && pwd)\nexport PYTHONHOME=\"$ROOT\"\nexport PYTHONNOUSERSITE=1\nexec \"$ROOT/lib/{ld_linux}\" --inhibit-cache --inhibit-rpath \"\" --library-path \"$ROOT/lib\" \"$ROOT/libexec/python3.11\" \"$@\"\n"
            )
        } else {
            "#!/bin/sh\nROOT=$(CDPATH= cd -- \"$(dirname -- \"$0\")/..\" && pwd)\nexport DYLD_FALLBACK_LIBRARY_PATH=\"$ROOT/lib${DYLD_FALLBACK_LIBRARY_PATH:+:$DYLD_FALLBACK_LIBRARY_PATH}\"\nexport PYTHONHOME=\"$ROOT\"\nexport PYTHONNOUSERSITE=1\nexec \"$ROOT/libexec/python3.11\" \"$@\"\n".to_owned()
        };
        fs::write(&python_shim, python_script)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(python_shim, fs::Permissions::from_mode(0o755))?;
        }
    }

    let mk = root.join("share/verilator/include/verilated.mk");
    if mk.is_file() {
        let needs_lz4_shim = root
            .join("share/verilator/include/fstcpp/fstcpp_writer.cpp")
            .is_file();
        if needs_lz4_shim {
            fs::write(root.join("share/verilator/include/lz4.h"), LZ4_SHIM_H)?;
        }
        let text = fs::read_to_string(&mk)?;
        let patched = text
            .lines()
            .map(|line| {
                if spec.platform != Platform::WindowsX64
                    && line.trim_start().starts_with("PYTHON3 =")
                {
                    // Relative to VERILATOR_ROOT so it survives renaming the install, and
                    // independent of PATH, which the make shim strips of the toolchain.
                    "PYTHON3 = $(VERILATOR_ROOT)/../../bin/python3".to_owned()
                } else if needs_lz4_shim && line.contains("-llz4") {
                    line.replace("-llz4 ", "").replace("-llz4", "")
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(mk, patched)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use crate::{Platform, platform::platform_spec};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-shims-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn install_provides_lz4_header_and_strips_llz4_for_fstcpp() {
        let temp = TempDir::new("lz4");
        let root = temp.path();
        let inc = root.join("share/verilator/include");
        fs::create_dir_all(inc.join("fstcpp")).unwrap();
        fs::write(inc.join("fstcpp/fstcpp_writer.cpp"), "// fstcpp\n").unwrap();
        fs::write(
            inc.join("verilated.mk"),
            "PYTHON3 = python3\n    LDLIBS += -llz4 -lz\n",
        )
        .unwrap();

        let spec = platform_spec(Platform::WindowsX64).unwrap();
        super::install(root, &spec).unwrap();

        assert!(inc.join("lz4.h").is_file());
        let mk = fs::read_to_string(inc.join("verilated.mk")).unwrap();
        assert!(!mk.contains("-llz4"), "{mk}");
        assert!(mk.contains("-lz"), "{mk}");
        assert!(mk.contains("PYTHON3 = python3"), "{mk}");
        let cmd = fs::read_to_string(root.join("bin/verilator.cmd")).unwrap();
        assert!(cmd.contains("VERILATOR_ROOT="));
        assert!(cmd.contains("verilator_bin.exe"));
    }

    #[test]
    fn install_unix_shims_for_linux_wraps_with_ld_linux_and_patches_python3() {
        let temp = TempDir::new("linux");
        let root = temp.path();
        let inc = root.join("share/verilator/include");
        fs::create_dir_all(&inc).unwrap();
        fs::write(
            inc.join("verilated.mk"),
            "PYTHON3 = /usr/bin/python3\nLDLIBS += -llz4 -lz\n",
        )
        .unwrap();

        let spec = platform_spec(Platform::LinuxX64).unwrap();
        super::install(root, &spec).unwrap();

        let verilator = fs::read_to_string(root.join("bin/verilator")).unwrap();
        assert!(verilator.contains("ld-linux-x86-64.so.2"));
        assert!(verilator.contains("libexec/verilator_bin"));
        let python3 = fs::read_to_string(root.join("bin/python3")).unwrap();
        assert!(python3.contains("ld-linux-x86-64.so.2"));
        assert!(python3.contains("libexec/python3.11"));
        assert!(root.join("bin/make").is_file());

        // Without fstcpp_writer.cpp, lz4.h is not created and -llz4 is preserved.
        assert!(!inc.join("lz4.h").exists());
        let mk = fs::read_to_string(inc.join("verilated.mk")).unwrap();
        assert!(mk.contains("PYTHON3 = $(VERILATOR_ROOT)/../../bin/python3"));
        assert!(mk.contains("-llz4"));
    }

    #[test]
    fn install_unix_shims_for_darwin_uses_dyld_and_no_ld_linux() {
        let temp = TempDir::new("darwin");
        let root = temp.path();

        let spec = platform_spec(Platform::DarwinArm64).unwrap();
        super::install(root, &spec).unwrap();

        let verilator = fs::read_to_string(root.join("bin/verilator")).unwrap();
        assert!(!verilator.contains("ld-linux"));
        assert!(verilator.contains("libexec/verilator_bin"));
        let python3 = fs::read_to_string(root.join("bin/python3")).unwrap();
        assert!(python3.contains("DYLD_FALLBACK_LIBRARY_PATH"));
        assert!(python3.contains("libexec/python3.11"));
        assert!(root.join("bin/make").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn make_shim_strips_self_dir_and_library_paths_and_invokes_real_make() {
        use std::{os::unix::fs::PermissionsExt, process::Command};

        let temp = TempDir::new("make-exec");
        let root = temp.path();
        let spec = platform_spec(Platform::LinuxX64).unwrap();
        super::install(root, &spec).unwrap();

        let fake_real = root.join("real-make");
        fs::write(
            &fake_real,
            "#!/bin/sh\nprintf 'LD=%s|PATH=%s|ARGS=%s\\n' \"$LD_LIBRARY_PATH\" \"$PATH\" \"$*\"\n",
        )
        .unwrap();
        fs::set_permissions(&fake_real, fs::Permissions::from_mode(0o755)).unwrap();

        let bin_dir = root.join("bin");
        let path_with_self = format!("{}:/usr/bin:/bin", bin_dir.display());
        let output = crate::process::retry_executable_file_busy(|| {
            let output = Command::new(bin_dir.join("make"))
                .args(["-j4", "all"])
                .env("LC_ALL", "C")
                .env("PATH", &path_with_self)
                .env("LD_LIBRARY_PATH", "/bundled/lib")
                .env("ALCHITRY_MAKE_REAL", &fake_real)
                .output()?;
            // A sibling test thread's `fork()` can also briefly hold the write fd
            // for `fake_real`, causing `/bin/sh`'s `exec "$REAL"` inside the shim
            // to fail transiently with ETXTBSY ("Text file busy").
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !output.status.success() && stderr.to_ascii_lowercase().contains("text file busy") {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ExecutableFileBusy,
                    format!("shim exec failed ({}): {stderr}", output.status),
                ));
            }
            Ok(output)
        })
        .unwrap();

        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("LD=|"),
            "expected LD_LIBRARY_PATH unset: {stdout}"
        );
        assert!(
            !stdout.contains(&bin_dir.display().to_string()),
            "expected shim dir removed from PATH: {stdout}"
        );
        assert!(stdout.contains("ARGS=-j4 all"), "{stdout}");
    }
}
