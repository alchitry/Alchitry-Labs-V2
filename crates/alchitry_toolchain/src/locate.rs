use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    CxxStatus, InstallKind, Installed, InstalledOpenXc7, Pinned, Release, ReleaseSource,
    SmokeReport, ToolchainError,
    cxx::detect_cxx,
    openxc7::locate_openxc7,
    platform::{
        Platform, PlatformSpec, Profile, PythonSource, default_profiles_for_host, platform_spec,
    },
    store::{Store, read_installed},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Iverilog,
    Vvp,
    Verilator,
    Python,
    Yosys,
    NextpnrIce40,
    NextpnrXilinx,
    Icepack,
    Fasm2Frames,
    Xc7Frames2Bit,
    Icetime,
    Fst2vcd,
}

impl Tool {
    fn key(self) -> &'static str {
        match self {
            Self::Iverilog => "iverilog",
            Self::Vvp => "vvp",
            Self::Verilator => "verilator",
            Self::Python => "python",
            Self::Yosys => "yosys",
            Self::NextpnrIce40 => "nextpnr-ice40",
            Self::NextpnrXilinx => "nextpnr-xilinx",
            Self::Icepack => "icepack",
            Self::Fasm2Frames => "fasm2frames",
            Self::Xc7Frames2Bit => "xc7frames2bit",
            Self::Icetime => "icetime",
            Self::Fst2vcd => "fst2vcd",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Toolchain {
    pub installed: Installed,
    pub openxc7: Option<InstalledOpenXc7>,
    pub cxx: CxxStatus,
    pub platform: PlatformSpec,
}

#[derive(Clone, Debug)]
pub struct Missing {
    pub suggested: Release,
    pub hint: String,
}

impl Toolchain {
    /// `Missing` carries the suggested release so a GUI can offer a first-use download.
    #[allow(clippy::result_large_err)]
    pub fn locate() -> Result<Self, Missing> {
        let suggested = Pinned.latest().unwrap_or_else(|_| Release {
            id: "unsupported".to_owned(),
            date: String::new(),
            platform: String::new(),
            url: String::new(),
            sha256: String::new(),
            size: 0,
        });
        let missing = || {
            Missing {
            suggested: suggested.clone(),
            hint: "No Alchitry toolchain is installed. Run `alchitry toolchain install` to install it.".to_owned(),
        }
        };

        if let Some(path) = std::env::var_os("ALCHITRY_TOOLCHAIN") {
            let path = PathBuf::from(path);
            if let Some(installed) = load_override(&path, &suggested)
                && let Ok(toolchain) = Self::from_installed(installed)
            {
                return Ok(toolchain);
            }
            return Err(Missing {
                suggested,
                hint: format!(
                    "ALCHITRY_TOOLCHAIN points to an invalid toolchain directory: {}",
                    path.display()
                ),
            });
        }

        let user = Store::user();
        if let Some(installed) = user.active()
            && let Ok(toolchain) = Self::from_installed(installed)
        {
            return Ok(toolchain);
        }
        let dev = Store::dev();
        if let Some(installed) = dev.active().or_else(|| dev.list().into_iter().next())
            && let Ok(toolchain) = Self::from_installed(installed)
        {
            return Ok(toolchain);
        }
        Err(missing())
    }

    pub fn openxc7_root(&self) -> Option<&Path> {
        self.openxc7
            .as_ref()
            .map(|installed| installed.root.as_path())
    }

    pub fn chipdb_dir(&self) -> Option<PathBuf> {
        self.openxc7_root()
            .map(|root| root.join("share/nextpnr/himbaechel/xilinx"))
    }

    pub fn has(&self, profile: Profile) -> bool {
        if profile == Profile::Artix7 {
            self.installed.profiles.contains(&Profile::Artix7) && self.openxc7_root().is_some()
        } else {
            self.installed.profiles.contains(&profile)
        }
    }

    pub fn path(&self, tool: Tool) -> PathBuf {
        let root = &self.installed.root;
        if matches!(
            tool,
            Tool::NextpnrXilinx | Tool::Fasm2Frames | Tool::Xc7Frames2Bit
        ) {
            let openxc7_root = self.openxc7_root().unwrap_or_else(|| Path::new("openxc7"));
            let directory =
                if tool == Tool::Fasm2Frames && self.platform.platform == Platform::WindowsX64 {
                    "libexec"
                } else {
                    "bin"
                };
            let suffix =
                if self.platform.platform == Platform::WindowsX64 && tool != Tool::Fasm2Frames {
                    ".exe"
                } else {
                    ""
                };
            return openxc7_root
                .join(directory)
                .join(format!("{}{suffix}", tool.key()));
        }
        if tool == Tool::Python {
            return match self.platform.python {
                PythonSource::Standalone { .. } => root.join("python/python.exe"),
                PythonSource::OssCad => root.join("libexec/python3.11"),
            };
        }
        let directory = self
            .platform
            .tool_dirs
            .get(tool.key())
            .map(String::as_str)
            .unwrap_or("bin");
        let name = if tool == Tool::Verilator {
            "verilator_bin"
        } else {
            tool.key()
        };
        root.join(directory)
            .join(format!("{name}{}", self.platform.exe_suffix))
    }

    pub fn command(&self, tool: Tool) -> Command {
        if matches!(
            tool,
            Tool::NextpnrXilinx | Tool::Fasm2Frames | Tool::Xc7Frames2Bit
        ) {
            let openxc7_root = self.openxc7_root().unwrap_or_else(|| Path::new("openxc7"));
            let mut command =
                if tool == Tool::Fasm2Frames && self.platform.platform == Platform::WindowsX64 {
                    let python = self.path(Tool::Python);
                    let mut command = Command::new(python);
                    command.arg(self.path(tool));
                    command.env("PYTHONHOME", self.installed.root.join("python"));
                    command.env(
                        "PYTHONPATH",
                        openxc7_root.join("lib/python3.12/site-packages"),
                    );
                    command
                } else {
                    Command::new(self.path(tool))
                };
            command.env("PRJXRAY_DB_DIR", self.prjxray_db_dir().into_os_string());
            if self.platform.platform == Platform::WindowsX64 {
                let mut paths = vec![openxc7_root.join("bin"), openxc7_root.join("lib")];
                if let Some(existing) = std::env::var_os("PATH") {
                    paths.extend(std::env::split_paths(&existing));
                }
                if let Ok(path) = std::env::join_paths(paths) {
                    command.env("PATH", path);
                }
            } else {
                command
                    .env_remove("PYTHONHOME")
                    .env_remove("PYTHONPATH")
                    .env_remove("LD_LIBRARY_PATH")
                    .env_remove("DYLD_LIBRARY_PATH")
                    .env_remove("DYLD_FALLBACK_LIBRARY_PATH");
            }
            return command;
        }
        let tool_path = self.path(tool);
        let mut command =
            command_for_executable(&self.installed.root, self.platform.platform, &tool_path);
        for (key, value) in self.env() {
            command.env(key, value);
        }
        if tool == Tool::NextpnrIce40 && self.platform.platform == Platform::WindowsX64 {
            command
                .env("PYTHONHOME", &self.installed.root)
                .env_remove("PYTHONPATH");
        }
        command
    }

    pub fn prjxray_db_dir(&self) -> PathBuf {
        let openxc7_root = self.openxc7_root().unwrap_or_else(|| Path::new("openxc7"));
        openxc7_root.join("share/nextpnr/external/prjxray-db/artix7")
    }

    pub fn env(&self) -> Vec<(OsString, OsString)> {
        let root = &self.installed.root;
        let mut env = Vec::new();
        let mut paths = Vec::new();
        if self.platform.platform == Platform::WindowsX64 {
            paths.extend([root.join("bin"), root.join("lib"), root.join("python")]);
        } else {
            paths.extend([root.join("bin"), root.join("libexec"), root.join("lib")]);
        }
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        if let Ok(path) = std::env::join_paths(paths) {
            env.push((OsString::from("PATH"), path));
        }

        if self.platform.lib_env != "PATH" && ld_linux_path(root, self.platform.platform).is_none()
        {
            let mut libraries: Vec<_> = self
                .platform
                .lib_dirs
                .iter()
                .map(|directory| root.join(directory))
                .collect();
            if let Some(existing) = std::env::var_os(&self.platform.lib_env) {
                libraries.extend(std::env::split_paths(&existing));
            }
            if let Ok(value) = std::env::join_paths(libraries) {
                env.push((OsString::from(&self.platform.lib_env), value));
            }
        }

        env.push((
            OsString::from("VERILATOR_ROOT"),
            root.join("share/verilator").into_os_string(),
        ));
        let python_home = if self.platform.platform == Platform::WindowsX64 {
            root.join("python")
        } else {
            root.clone()
        };
        env.push((OsString::from("PYTHONHOME"), python_home.into_os_string()));
        let python_path = root.join("python");
        if python_path.is_dir() {
            env.push((OsString::from("PYTHONPATH"), python_path.into_os_string()));
        }
        let python_library = match self.platform.platform {
            Platform::WindowsX64 => root.join("python/python311.dll"),
            Platform::DarwinArm64 => root.join("lib/libpython3.11.dylib"),
            _ => root.join("lib/libpython3.11.so"),
        };
        env.push((
            OsString::from("LIBPYTHON_LOC"),
            python_library.into_os_string(),
        ));
        env.push((
            OsString::from("YOSYS_DATDIR"),
            root.join("share/yosys").into_os_string(),
        ));
        if let CxxStatus::Available { cxx, make, .. } = &self.cxx {
            env.push((OsString::from("CXX"), cxx.as_os_str().to_owned()));
            let make_shim = root.join("bin/make");
            if make_shim.is_file() {
                env.push((OsString::from("MAKE"), make_shim.into_os_string()));
                env.push((
                    OsString::from("ALCHITRY_MAKE_REAL"),
                    make.as_os_str().to_owned(),
                ));
            } else {
                env.push((OsString::from("MAKE"), make.as_os_str().to_owned()));
            }
        }
        env
    }

    fn from_installed(mut installed: Installed) -> Result<Self, ToolchainError> {
        installed.root = crate::canonicalize_path(&installed.root)?;
        let platform = Platform::host()?;
        let spec = platform_spec(platform)?;
        if installed.release.platform != platform.key() {
            return Err(ToolchainError::Unsupported(format!(
                "toolchain `{}` is for {}, not {}",
                installed.id,
                installed.release.platform,
                platform.key()
            )));
        }
        let openxc7 = locate_openxc7();
        Ok(Self {
            installed,
            openxc7,
            cxx: detect_cxx(),
            platform: spec,
        })
    }
}

fn load_override(path: &Path, suggested: &Release) -> Option<Installed> {
    if let Some(installed) = read_installed(path, InstallKind::Override) {
        return Some(installed);
    }
    if !path.is_dir() {
        return None;
    }
    let profiles = default_profiles_for_host().ok()?;
    Some(Installed {
        id: "environment-override".to_owned(),
        root: path.to_path_buf(),
        kind: InstallKind::Override,
        release: suggested.clone(),
        profiles,
        size_bytes: 0,
        smoke: SmokeReport::default(),
        installed_at: String::new(),
    })
}

pub(crate) fn ld_linux_path(root: &Path, platform: Platform) -> Option<PathBuf> {
    let name = platform.ld_linux()?;
    let path = root.join("lib").join(name);
    path.is_file().then_some(path)
}

pub(crate) fn command_for_executable(
    root: &Path,
    platform: Platform,
    executable: &Path,
) -> Command {
    if let Some(ld) = ld_linux_path(root, platform)
        && executable.starts_with(root.join("libexec"))
    {
        let mut command = Command::new(ld);
        command
            .args(["--inhibit-cache", "--inhibit-rpath", ""])
            .arg("--library-path")
            .arg(root.join("lib"))
            .arg(executable);
        return command;
    }
    Command::new(executable)
}

pub fn require(toolchain: &Toolchain, profile: Profile) -> Result<(), ToolchainError> {
    if toolchain.has(profile) {
        Ok(())
    } else {
        Err(ToolchainError::MissingProfile(profile))
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::{Tool, Toolchain, load_override};
    use crate::{
        CxxStatus, InstallKind, Installed, InstalledOpenXc7, Pinned, Profile, Release,
        ReleaseSource, SmokeReport,
    };

    #[test]
    fn override_directory_can_be_used_without_store_metadata() {
        let root = std::env::temp_dir().join(format!("alchitry-override-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let release = Pinned.latest().unwrap();
        let installed = load_override(&root, &release).unwrap();
        assert_eq!(installed.kind, InstallKind::Override);
        assert_eq!(installed.root, PathBuf::from(&root));
        assert_eq!(
            installed.smoke.checks.len(),
            SmokeReport::default().checks.len()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn python_path_uses_standalone_overlay_on_windows() {
        let spec = crate::platform::platform_spec(crate::Platform::WindowsX64).unwrap();
        assert!(matches!(
            spec.python,
            crate::platform::PythonSource::Standalone { .. }
        ));
        assert_eq!(Tool::Python.key(), "python");
    }

    #[test]
    fn openxc7_tools_resolve_from_independent_store_and_windows_runs_fasm2frames_with_python() {
        let root = PathBuf::from("toolchain");
        let openxc7_root = PathBuf::from("tools/openxc7/2026-12-15");
        let platform = crate::platform::platform_spec(crate::Platform::WindowsX64).unwrap();
        let toolchain = Toolchain {
            installed: Installed {
                id: "fixture".to_owned(),
                root: root.clone(),
                kind: InstallKind::User,
                release: Release {
                    id: "fixture".to_owned(),
                    date: "2026-12-08".to_owned(),
                    platform: "windows-x64".to_owned(),
                    url: String::new(),
                    sha256: String::new(),
                    size: 0,
                },
                profiles: vec![Profile::Artix7],
                size_bytes: 0,
                smoke: SmokeReport::default(),
                installed_at: String::new(),
            },
            openxc7: Some(InstalledOpenXc7 {
                version: "2026-12-15".to_owned(),
                root: openxc7_root.clone(),
                kind: InstallKind::User,
                platform: "windows-x64".to_owned(),
                size_bytes: 0,
                installed_at: String::new(),
            }),
            cxx: CxxStatus::Missing {
                reason: String::new(),
            },
            platform,
        };

        assert!(toolchain.has(Profile::Artix7));
        assert_eq!(
            toolchain.path(Tool::NextpnrXilinx),
            openxc7_root.join("bin/nextpnr-xilinx.exe")
        );
        assert_eq!(
            toolchain.path(Tool::Fasm2Frames),
            openxc7_root.join("libexec/fasm2frames")
        );
        let fasm_command = toolchain.command(Tool::Fasm2Frames);
        assert_eq!(fasm_command.get_program(), root.join("python/python.exe"));
        assert_eq!(
            fasm_command.get_args().next(),
            Some(openxc7_root.join("libexec").join("fasm2frames").as_os_str())
        );

        let env = toolchain.env();
        let path_entries: Vec<_> = env
            .iter()
            .filter(|(key, _)| key == "PATH")
            .map(|(_, value)| value)
            .collect();
        assert_eq!(path_entries.len(), 1);
        let parts: Vec<_> = std::env::split_paths(path_entries[0]).collect();
        assert!(parts.contains(&root.join("bin")));
        assert!(parts.contains(&root.join("lib")));
        assert!(parts.contains(&root.join("python")));

        let nextpnr_cmd = toolchain.command(Tool::NextpnrIce40);
        assert!(
            nextpnr_cmd
                .get_envs()
                .any(|(k, v)| k == "PYTHONHOME" && v == Some(root.as_os_str()))
        );
        assert!(
            nextpnr_cmd
                .get_envs()
                .any(|(k, v)| k == "PYTHONPATH" && v.is_none())
        );
    }

    #[test]
    fn linux_libexec_tools_use_bundled_dynamic_linker_without_ld_library_path() {
        let root =
            std::env::temp_dir().join(format!("alchitry-ld-linux-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ld = root.join("lib").join("ld-linux-aarch64.so.1");
        let tool = root.join("libexec").join("iverilog");
        fs::create_dir_all(ld.parent().unwrap()).unwrap();
        fs::create_dir_all(tool.parent().unwrap()).unwrap();
        fs::write(&ld, b"elf").unwrap();
        fs::write(&tool, b"elf").unwrap();

        let wrapped = super::command_for_executable(&root, crate::Platform::LinuxArm64, &tool);
        assert_eq!(wrapped.get_program(), ld.as_os_str());
        let args: Vec<_> = wrapped.get_args().collect();
        assert_eq!(
            args,
            vec![
                std::ffi::OsStr::new("--inhibit-cache"),
                std::ffi::OsStr::new("--inhibit-rpath"),
                std::ffi::OsStr::new(""),
                std::ffi::OsStr::new("--library-path"),
                root.join("lib").as_os_str(),
                tool.as_os_str(),
            ]
        );

        let host_bin = root.join("build/Vcounter_tb");
        let direct = super::command_for_executable(&root, crate::Platform::LinuxArm64, &host_bin);
        assert_eq!(direct.get_program(), host_bin.as_os_str());

        let platform = crate::platform::platform_spec(crate::Platform::LinuxArm64).unwrap();
        let toolchain = Toolchain {
            installed: Installed {
                id: "fixture".to_owned(),
                root: root.clone(),
                kind: InstallKind::User,
                release: Release {
                    id: "fixture".to_owned(),
                    date: "2026-12-21".to_owned(),
                    platform: "linux-arm64".to_owned(),
                    url: String::new(),
                    sha256: String::new(),
                    size: 0,
                },
                profiles: vec![Profile::Sim],
                size_bytes: 0,
                smoke: SmokeReport::default(),
                installed_at: String::new(),
            },
            openxc7: None,
            cxx: CxxStatus::Missing {
                reason: String::new(),
            },
            platform,
        };
        assert!(
            !toolchain
                .env()
                .iter()
                .any(|(key, _)| key == "LD_LIBRARY_PATH")
        );

        let _ = fs::remove_dir_all(&root);
    }
}
