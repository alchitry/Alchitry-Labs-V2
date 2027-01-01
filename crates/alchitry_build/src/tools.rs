use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{BuildError, PreparedBuild};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IceCubePaths {
    pub root: PathBuf,
    pub synpwrap: PathBuf,
    pub synpwrap_dir: PathBuf,
    pub synplify_path: PathBuf,
    pub sbt_dir: PathBuf,
}

pub(crate) fn vivado_command(executable: &Path, prepared: &PreparedBuild) -> Command {
    let mut command = Command::new(executable);
    command
        .args(["-nojournal", "-nolog", "-mode", "batch", "-source"])
        .arg(&prepared.script)
        .current_dir(&prepared.directory);
    command
}

/// Builds a `Command` that opens a saved Vivado `.dcp` design checkpoint in the
/// Vivado GUI for interactive schematic, timing, and floorplan inspection.
pub fn vivado_open_checkpoint_command(
    configured_vivado: Option<&Path>,
    checkpoint: &Path,
) -> Result<Command, BuildError> {
    let executable = resolve_vivado_executable(configured_vivado)?;
    let mut command = Command::new(executable);
    command.args(["-nojournal", "-nolog"]).arg(checkpoint);
    if let Some(parent) = checkpoint.parent() {
        command.current_dir(parent);
    }
    Ok(command)
}

pub(crate) fn icecube_synthesis_command(
    icecube: &IceCubePaths,
    license: Option<&Path>,
    prepared: &PreparedBuild,
) -> Result<Command, BuildError> {
    let mut synthesis = Command::new(&icecube.synpwrap);
    synthesis
        .arg("-prj")
        .arg(&prepared.script)
        .current_dir(&prepared.directory)
        .env("SYNPLIFY_PATH", &icecube.synplify_path)
        .env("SBT_DIR", &icecube.sbt_dir);
    if let Some(license) = license {
        synthesis.env("LM_LICENSE_FILE", license);
    }
    #[cfg(not(windows))]
    {
        let mut library_paths = vec![icecube.synpwrap_dir.clone()];
        if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH") {
            library_paths.extend(std::env::split_paths(&existing));
        }
        synthesis.env(
            "LD_LIBRARY_PATH",
            std::env::join_paths(library_paths)
                .map_err(|error| BuildError::Io(std::io::Error::other(error.to_string())))?,
        );
    }
    Ok(synthesis)
}

fn vivado_executable_name() -> &'static str {
    if cfg!(windows) {
        "vivado.bat"
    } else {
        "vivado"
    }
}

fn vivado_exe_under_dir(path: &Path) -> Option<PathBuf> {
    let exe = vivado_executable_name();
    let direct = path.join("bin").join(exe);
    if direct.is_file() {
        return Some(direct);
    }
    let nested = path.join("Vivado").join("bin").join(exe);
    if nested.is_file() {
        return Some(nested);
    }
    let mut subdirs = fs::read_dir(path)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|entry| entry.is_dir())
        .collect::<Vec<_>>();
    subdirs.sort();
    for subdir in subdirs.into_iter().rev() {
        let candidate = subdir.join("bin").join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
        let nested_candidate = subdir.join("Vivado").join("bin").join(exe);
        if nested_candidate.is_file() {
            return Some(nested_candidate);
        }
    }
    None
}

pub fn detect_vivado_dir() -> Option<PathBuf> {
    let candidates: Vec<PathBuf> = if cfg!(windows) {
        vec![
            PathBuf::from(r"C:\Xilinx\Vivado"),
            PathBuf::from(r"C:\Xilinx"),
        ]
    } else {
        let mut paths = vec![
            PathBuf::from("/opt/Xilinx/Vivado"),
            PathBuf::from("/opt/Xilinx"),
            PathBuf::from("/tools/Xilinx/Vivado"),
            PathBuf::from("/tools/Xilinx"),
        ];
        if let Some(home) = home_dir() {
            paths.push(home.join("Xilinx").join("Vivado"));
            paths.push(home.join("Xilinx"));
        }
        paths
    };
    for candidate in candidates {
        if let Some(exe) = vivado_exe_under_dir(&candidate) {
            return exe.parent().and_then(Path::parent).map(Path::to_path_buf);
        }
    }
    None
}

pub fn resolve_vivado_executable(configured: Option<&Path>) -> Result<PathBuf, BuildError> {
    let exe_name = vivado_executable_name();
    if let Some(path) = configured.filter(|path| !path.as_os_str().is_empty()) {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        if let Some(exe) = vivado_exe_under_dir(path) {
            return Ok(exe);
        }
        return Err(BuildError::MissingTool {
            tool: "Vivado".to_owned(),
            detail: format!(
                "Vivado executable (`{exe_name}`) was not found under `{}`. Configure the Vivado location in Settings.",
                path.display()
            ),
        });
    }
    if let Some(found) = find_in_path(Path::new(exe_name)) {
        return Ok(found);
    }
    if let Some(dir) = detect_vivado_dir()
        && let Some(exe) = vivado_exe_under_dir(&dir)
    {
        return Ok(exe);
    }
    Err(BuildError::MissingTool {
        tool: "Vivado".to_owned(),
        detail: format!(
            "Vivado location is not configured and `{exe_name}` was not found in PATH or standard install directories. Configure the Vivado location in Settings (or pass `--vivado`)."
        ),
    })
}

fn icecube_synpwrap_rel_dir() -> &'static Path {
    if cfg!(windows) {
        Path::new("sbt_backend/bin/win32/opt/synpwrap")
    } else {
        Path::new("sbt_backend/bin/linux/opt/synpwrap")
    }
}

fn icecube_synpwrap_exe_name() -> &'static str {
    if cfg!(windows) {
        "synpwrap.exe"
    } else {
        "synpwrap"
    }
}

fn validate_icecube_root(root: &Path) -> Option<IceCubePaths> {
    let synpwrap_dir = root.join(icecube_synpwrap_rel_dir());
    let synpwrap = synpwrap_dir.join(icecube_synpwrap_exe_name());
    let synplify_path = root.join("synpbase");
    let sbt_dir = root.join("sbt_backend");
    if synpwrap.is_file() && synplify_path.is_dir() && sbt_dir.is_dir() {
        Some(IceCubePaths {
            root: root.to_path_buf(),
            synpwrap,
            synpwrap_dir,
            synplify_path,
            sbt_dir,
        })
    } else {
        None
    }
}

pub fn detect_icecube_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if cfg!(windows) {
        candidates.push(PathBuf::from(r"C:\lscc\iCEcube2.2020.12"));
        if let Ok(entries) = fs::read_dir(r"C:\lscc") {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    candidates.push(entry.path());
                }
            }
        }
    } else {
        candidates.push(PathBuf::from("/opt/lattice/iCEcube2.2020.12"));
        for parent in [
            Some(PathBuf::from("/opt/lattice")),
            Some(PathBuf::from("/opt/lscc")),
            home_dir().map(|home| home.join("lscc")),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(entries) = fs::read_dir(parent) {
                for entry in entries.flatten() {
                    if entry.path().is_dir() {
                        candidates.push(entry.path());
                    }
                }
            }
        }
    }
    candidates
        .into_iter()
        .find_map(|candidate| validate_icecube_root(&candidate).map(|paths| paths.root))
}

pub fn resolve_icecube_paths(configured: Option<&Path>) -> Result<IceCubePaths, BuildError> {
    if let Some(path) = configured.filter(|path| !path.as_os_str().is_empty()) {
        if let Some(paths) = validate_icecube_root(path) {
            return Ok(paths);
        }
        if path.is_file() {
            let mut cursor = path.parent();
            while let Some(dir) = cursor {
                if let Some(paths) = validate_icecube_root(dir) {
                    return Ok(paths);
                }
                cursor = dir.parent();
            }
        }
        return Err(BuildError::MissingTool {
            tool: "iCEcube2".to_owned(),
            detail: format!(
                "iCEcube2 (`{}`) was not found under `{}`. Configure the iCEcube2 location in Settings.",
                icecube_synpwrap_rel_dir()
                    .join(icecube_synpwrap_exe_name())
                    .display(),
                path.display()
            ),
        });
    }
    if let Some(detected) = detect_icecube_dir()
        && let Some(paths) = validate_icecube_root(&detected)
    {
        return Ok(paths);
    }
    Err(BuildError::MissingTool {
        tool: "iCEcube2".to_owned(),
        detail: "iCEcube2 location is not configured and no installation was found in standard directories. Configure the iCEcube2 location in Settings (or pass `--icecube`).".to_owned(),
    })
}

pub fn resolve_icecube_license(configured: Option<&Path>) -> Result<Option<PathBuf>, BuildError> {
    if let Some(path) = configured.filter(|path| !path.as_os_str().is_empty()) {
        if path.is_file() {
            return Ok(Some(path.to_path_buf()));
        }
        return Err(BuildError::MissingTool {
            tool: "iCEcube2 license".to_owned(),
            detail: format!(
                "iCEcube2 license file was not found at `{}`. Check the license file path in Settings.",
                path.display()
            ),
        });
    }
    if std::env::var_os("LM_LICENSE_FILE").is_some_and(|value| !value.is_empty()) {
        return Ok(None);
    }
    Err(BuildError::MissingTool {
        tool: "iCEcube2 license".to_owned(),
        detail: "iCEcube2 license file is not configured. Set the iCEcube2 license file in Settings (or `LM_LICENSE_FILE` / `--icecube-license`).".to_owned(),
    })
}

fn find_in_path(command: &Path) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path_var) {
        let candidate = directory.join(command);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        if command.extension().is_none() {
            let pathext = std::env::var_os("PATHEXT")
                .unwrap_or_else(|| std::ffi::OsString::from(".COM;.EXE;.BAT;.CMD"));
            for extension in pathext.to_string_lossy().split(';') {
                let extension = extension.trim().trim_start_matches('.');
                if extension.is_empty() {
                    continue;
                }
                let candidate = directory.join(command).with_extension(extension);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsStr,
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
        time::SystemTime,
    };

    use alchitry_boards::Board;

    use super::{
        IceCubePaths, icecube_synpwrap_exe_name, icecube_synpwrap_rel_dir,
        icecube_synthesis_command, resolve_icecube_license, resolve_icecube_paths,
        resolve_vivado_executable, vivado_command, vivado_executable_name,
    };
    use crate::{BuildError, PreparedBuild};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-tools-{label}-{}-{id}",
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

    fn seed_icecube_root(root: &Path) -> PathBuf {
        let synpwrap = root
            .join(icecube_synpwrap_rel_dir())
            .join(icecube_synpwrap_exe_name());
        fs::create_dir_all(synpwrap.parent().unwrap()).unwrap();
        fs::write(&synpwrap, "").unwrap();
        fs::create_dir_all(root.join("synpbase")).unwrap();
        synpwrap
    }

    #[test]
    fn resolves_vivado_from_direct_file_parent_dirs_and_newest_version() {
        let temp = TempDir::new("vivado-resolve");
        let root = temp.path();
        let older = root
            .join("2024.1")
            .join("Vivado")
            .join("bin")
            .join(vivado_executable_name());
        let newer = root
            .join("2025.2")
            .join("Vivado")
            .join("bin")
            .join(vivado_executable_name());
        for exe in [&older, &newer] {
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(exe, "").unwrap();
        }

        // Direct executable file.
        assert_eq!(resolve_vivado_executable(Some(&older)).unwrap(), older);
        // Vivado dir, version dir, and parent dir (selects newest version).
        assert_eq!(
            resolve_vivado_executable(Some(&root.join("2025.2").join("Vivado"))).unwrap(),
            newer
        );
        assert_eq!(
            resolve_vivado_executable(Some(&root.join("2025.2"))).unwrap(),
            newer
        );
        assert_eq!(resolve_vivado_executable(Some(root)).unwrap(), newer);

        let missing = root.join("missing");
        let error = resolve_vivado_executable(Some(&missing)).unwrap_err();
        assert!(matches!(error, BuildError::MissingTool { .. }));
        assert!(error.to_string().contains("Vivado"));

        // Empty explicit path behaves like None (does not error with "not found under ``").
        if let Err(err) = resolve_vivado_executable(Some(Path::new(""))) {
            assert!(err.to_string().contains("not configured"), "{err}");
        }
    }

    #[test]
    fn resolve_icecube_paths_validates_layout_and_reports_missing_path() {
        let temp = TempDir::new("icecube-paths");
        let root = temp.path();
        let synpwrap = seed_icecube_root(root);

        let paths = resolve_icecube_paths(Some(root)).unwrap();
        assert_eq!(paths.synpwrap, synpwrap);
        assert_eq!(paths.synplify_path, root.join("synpbase"));
        assert_eq!(paths.sbt_dir, root.join("sbt_backend"));

        // Passing a nested file walks up parents to find the iCEcube2 root.
        let walked = resolve_icecube_paths(Some(&synpwrap)).unwrap();
        assert_eq!(walked, paths);

        // Incomplete tree (missing synpbase) is rejected.
        let incomplete = TempDir::new("icecube-incomplete");
        let bad_synpwrap = incomplete
            .path()
            .join(icecube_synpwrap_rel_dir())
            .join(icecube_synpwrap_exe_name());
        fs::create_dir_all(bad_synpwrap.parent().unwrap()).unwrap();
        fs::write(&bad_synpwrap, "").unwrap();
        assert!(matches!(
            resolve_icecube_paths(Some(incomplete.path())),
            Err(BuildError::MissingTool { .. })
        ));

        let missing_dir = root.join("missing");
        assert!(matches!(
            resolve_icecube_paths(Some(&missing_dir)),
            Err(BuildError::MissingTool { .. })
        ));
    }

    #[test]
    fn resolve_icecube_license_accepts_existing_file_and_reports_missing_file() {
        let temp = TempDir::new("icecube-lic");
        let license = temp.path().join("license.dat");
        fs::write(&license, "FEATURE").unwrap();

        assert_eq!(
            resolve_icecube_license(Some(&license)).unwrap(),
            Some(license)
        );
        assert!(matches!(
            resolve_icecube_license(Some(&temp.path().join("missing.dat"))),
            Err(BuildError::MissingTool { .. })
        ));
    }

    #[test]
    fn vivado_and_icecube_synthesis_commands_configure_args_cwd_and_env() {
        let prepared = PreparedBuild {
            directory: PathBuf::from("/proj/build"),
            source_directory: PathBuf::from("/proj/build/source"),
            constraint_directory: PathBuf::from("/proj/build/constraint"),
            sources: Vec::new(),
            include_dirs: Vec::new(),
            defines: Vec::new(),
            board: Board::Au,
            top: "top".to_owned(),
            sv_top: "top".to_owned(),
            script: PathBuf::from("/proj/build/project.tcl"),
            translation: lucid_sv::Translation {
                files: Vec::new(),
                name_map: lucid_sv::NameMap::default(),
                diagnostics: Vec::new(),
                hls_reports: Vec::new(),
            },
            started_at: SystemTime::UNIX_EPOCH,
            warnings: Vec::new(),
        };

        let vivado = vivado_command(Path::new("/opt/vivado"), &prepared);
        assert_eq!(vivado.get_program(), OsStr::new("/opt/vivado"));
        assert_eq!(vivado.get_current_dir(), Some(Path::new("/proj/build")));
        let v_args: Vec<_> = vivado.get_args().collect();
        assert_eq!(
            v_args,
            vec![
                OsStr::new("-nojournal"),
                OsStr::new("-nolog"),
                OsStr::new("-mode"),
                OsStr::new("batch"),
                OsStr::new("-source"),
                OsStr::new("/proj/build/project.tcl"),
            ]
        );

        let paths = IceCubePaths {
            root: PathBuf::from("/opt/icecube"),
            synpwrap: PathBuf::from("/opt/icecube/sbt_backend/bin/linux/opt/synpwrap/synpwrap"),
            synpwrap_dir: PathBuf::from("/opt/icecube/sbt_backend/bin/linux/opt/synpwrap"),
            synplify_path: PathBuf::from("/opt/icecube/synpbase"),
            sbt_dir: PathBuf::from("/opt/icecube/sbt_backend"),
        };
        let lic = Path::new("/opt/icecube/license.dat");
        let synth = icecube_synthesis_command(&paths, Some(lic), &prepared).unwrap();
        assert_eq!(synth.get_program(), paths.synpwrap.as_os_str());
        assert_eq!(synth.get_current_dir(), Some(Path::new("/proj/build")));
        let s_args: Vec<_> = synth.get_args().collect();
        assert_eq!(
            s_args,
            vec![OsStr::new("-prj"), OsStr::new("/proj/build/project.tcl")]
        );
        let envs: Vec<_> = synth.get_envs().collect();
        assert!(envs.contains(&(
            OsStr::new("SYNPLIFY_PATH"),
            Some(paths.synplify_path.as_os_str())
        )));
        assert!(envs.contains(&(OsStr::new("SBT_DIR"), Some(paths.sbt_dir.as_os_str()))));
        assert!(envs.contains(&(OsStr::new("LM_LICENSE_FILE"), Some(lic.as_os_str()))));
        #[cfg(not(windows))]
        assert!(envs.iter().any(|(k, v)| {
            *k == "LD_LIBRARY_PATH"
                && v.is_some_and(|val| {
                    std::env::split_paths(val).any(|entry| entry == paths.synpwrap_dir)
                })
        }));
    }
}
