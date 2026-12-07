use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use alchitry_diagnostics::Severity;
use alchitry_project::{FileRole, Workspace};

#[test]
fn component_library_with_vendored_sv_and_vivado_stubs_has_no_errors() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest.parent().unwrap();
    let lucid_components = workspace_root.join("lucid_syntax/test_data/corpus/library/components");
    let sv_components = manifest.join("../sv_adapter/test_data/corpus/library/components");
    let unisim_stubs = manifest.join("../sv_adapter/test_data/externs/unisim_stubs.v");
    let vivado_stubs = manifest.join("test_data/externs/vivado_ip_stubs.sv");
    let mut sv_files = Vec::new();
    collect_files(&sv_components, "v", &mut sv_files).unwrap();
    let sv_module_stems: HashSet<_> = sv_files
        .iter()
        .filter_map(|path| path.file_stem()?.to_str().map(str::to_owned))
        .collect();

    let mut lucids = Vec::new();
    collect_files(&lucid_components, "luc", &mut lucids).unwrap();
    let mut workspace = Workspace::new();
    for path in lucids {
        if path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| sv_module_stems.contains(stem))
        {
            continue;
        }
        add_file(&mut workspace, &path, FileRole::Source);
    }
    for path in sv_files {
        add_file(&mut workspace, &path, FileRole::Source);
    }
    add_file(&mut workspace, &unisim_stubs, FileRole::Source);
    add_file(&mut workspace, &vivado_stubs, FileRole::Source);

    let diagnostics = workspace.diagnostics();
    let errors: Vec<_> = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .map(|diagnostic| {
            format!(
                "{} {} {:?} {:?}",
                diagnostic.code, diagnostic.message, diagnostic.file, diagnostic.range
            )
        })
        .collect();

    assert!(errors.is_empty(), "{errors:#?}");
}

fn add_file(workspace: &mut Workspace, path: &Path, role: FileRole) {
    workspace
        .upsert_file(path, fs::read_to_string(path).unwrap(), role)
        .unwrap();
}

fn collect_files(
    directory: &Path,
    extension: &str,
    files: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    let mut entries = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_files(&path, extension, files)?;
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|actual| actual == extension)
        {
            files.push(path);
        }
    }
    Ok(())
}
