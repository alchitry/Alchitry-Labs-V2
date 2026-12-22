use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

use flate2::{Compression, write::GzEncoder};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("build output directory"));
    let projects = root.join("library/projects");
    let embedded_projects = out.join("projects");
    if embedded_projects.exists() {
        fs::remove_dir_all(&embedded_projects).expect("clear embedded project templates");
    }
    copy_project_assets(&projects, &embedded_projects).expect("embed project templates");
    println!("cargo:rerun-if-changed={}", projects.display());

    let embed_sim_models = env::var_os("CARGO_FEATURE_SIM_MODELS").is_some();
    if embed_sim_models {
        let models = root.join("library/primitives/xilinx_7series/unisims");
        let mut files = fs::read_dir(&models)
            .expect("Xilinx Unisim source directory")
            .map(|entry| entry.expect("Unisim directory entry").path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "v"))
            .collect::<Vec<_>>();
        files.push(root.join("library/primitives/xilinx_7series/glbl.v"));
        files.sort();

        let mut generated =
            String::from("pub(crate) static XILINX_MODELS: &[(&str, &[u8])] = &[\n");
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
    } else {
        fs::write(
            out.join("primitive_models.rs"),
            "#[allow(dead_code)]\npub(crate) static XILINX_MODELS: &[(&str, &[u8])] = &[];\n",
        )
        .expect("write empty model table");
    }
}

fn copy_project_assets(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if matches!(
            name.as_ref(),
            ".git"
                | "target"
                | "build"
                | "out"
                | ".cache"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".ruff_cache"
                | "__pycache__"
                | ".Xil"
                | ".runs"
        ) {
            continue;
        }
        let output = destination.join(&*name);
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "Project template contains unsupported symbolic link {}.",
                    path.display()
                ),
            ));
        }
        if metadata.is_dir() {
            copy_project_assets(&path, &output)?;
        } else if metadata.is_file()
            && !path.extension().is_some_and(|extension| {
                matches!(extension.to_string_lossy().as_ref(), "pyc" | "pyo")
            })
        {
            fs::copy(path, output)?;
        }
    }
    Ok(())
}

fn compress(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(bytes).expect("compress source model");
    encoder.finish().expect("finish compressed model")
}
