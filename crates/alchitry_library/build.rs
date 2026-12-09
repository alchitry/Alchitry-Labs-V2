use std::{env, fs, io::Write, path::PathBuf};

use flate2::{Compression, write::GzEncoder};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("build output directory"));
    let models = root.join("library/primitives/xilinx_7series/unisims");
    let mut files = fs::read_dir(&models)
        .expect("Xilinx Unisim source directory")
        .map(|entry| entry.expect("Unisim directory entry").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "v"))
        .collect::<Vec<_>>();
    files.push(root.join("library/primitives/xilinx_7series/glbl.v"));
    files.sort();

    let mut generated = String::from("pub(crate) static XILINX_MODELS: &[(&str, &[u8])] = &[\n");
    for path in files {
        println!("cargo:rerun-if-changed={}", path.display());
        let name = path
            .file_stem()
            .and_then(|name| name.to_str())
            .expect("model file name");
        let bytes = fs::read(&path).expect("read Xilinx model");
        let compressed = compress(&bytes);
        let archive = out.join(format!("{name}.v.gz"));
        fs::write(&archive, compressed).expect("write compressed Xilinx model");
        generated.push_str(&format!(
            "    ({name:?}, include_bytes!({:?})),\n",
            archive.display().to_string()
        ));
    }
    generated.push_str("];\n");
    fs::write(out.join("primitive_models.rs"), generated).expect("write model table");
    println!("cargo:rerun-if-changed={}", models.display());
    println!(
        "cargo:rerun-if-changed={}",
        root.join("library/primitives/ice40/cells_sim.v").display()
    );
}

fn compress(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(bytes).expect("compress source model");
    encoder.finish().expect("finish compressed model")
}
