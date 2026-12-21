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

    if spec.platform != Platform::WindowsX64 {
        let mk = root.join("share/verilator/include/verilated.mk");
        if mk.is_file() {
            let text = fs::read_to_string(&mk)?;
            let patched = text
                .lines()
                .map(|line| {
                    if line.trim_start().starts_with("PYTHON3 =") {
                        // Relative to VERILATOR_ROOT so it survives renaming the install, and
                        // independent of PATH, which the make shim strips of the toolchain.
                        "PYTHON3 = $(VERILATOR_ROOT)/../../bin/python3".to_owned()
                    } else {
                        line.to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            fs::write(mk, patched)?;
        }
    }
    Ok(())
}
