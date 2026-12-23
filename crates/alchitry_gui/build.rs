//! Generates `ASSETS`, an `include_bytes!` table of everything under `assets/`.
//!
//! Adding or removing a file in `assets/` triggers a rebuild via
//! `cargo:rerun-if-changed`, so new assets are picked up automatically.

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets");

    // Linker flags required by Hydraulic Conveyor for native apps:
    // - macOS: rpath into Contents/Frameworks + headerpad space for Sparkle update hook injection.
    // - Linux: relocatable rpath into ../lib.
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => {
            println!("cargo:rustc-link-arg-bins=-Wl,-rpath,@executable_path/../Frameworks");
            println!("cargo:rustc-link-arg-bins=-Wl,-headerpad,0xFF");
        }
        Ok("linux") => {
            println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN/../lib");
        }
        _ => {}
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let assets_dir = manifest_dir.join("assets");

    let mut assets = BTreeMap::new();
    collect(&assets_dir, &assets_dir, &mut assets)?;

    let mut code = String::from("pub const ASSETS: &[(&str, &[u8])] = &[\n");
    for (name, path) in &assets {
        code.push_str(&format!(
            "    ({name:?}, include_bytes!({:?})),\n",
            path.display().to_string()
        ));
    }
    code.push_str("];\n");

    File::create(out_dir.join("assets.rs"))?.write_all(code.as_bytes())?;
    Ok(())
}

/// Recursively collects files under `dir`, keyed by their `alchitry/`-namespaced
/// path relative to the assets root, with the absolute path for `include_bytes!`.
fn collect(
    root: &Path,
    dir: &Path,
    assets: &mut BTreeMap<String, PathBuf>,
) -> Result<(), Box<dyn std::error::Error>> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(root, &path, assets)?;
        } else {
            let relative = path
                .strip_prefix(root)?
                .components()
                .map(|component| component.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            assets.insert(format!("alchitry/{relative}"), path);
        }
    }
    Ok(())
}
