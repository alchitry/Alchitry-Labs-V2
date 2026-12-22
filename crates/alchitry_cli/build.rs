//! Emits linker flags so the CLI binary stays relocatable inside Hydraulic Conveyor packages.

use std::env;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => {
            println!("cargo:rustc-link-arg-bins=-Wl,-rpath,@executable_path/../Frameworks");
        }
        Ok("linux") => {
            println!("cargo:rustc-link-arg-bins=-Wl,-rpath,$ORIGIN/../lib");
        }
        _ => {}
    }
}
