use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    CxxStatus, InstallKind, Installed, Pinned, Release, ReleaseSource, SmokeReport, ToolchainError,
    cxx::detect_cxx,
    platform::{Platform, PlatformSpec, Profile, PythonSource, default_profiles, platform_spec},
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
    Icepack,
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
            Self::Icepack => "icepack",
            Self::Icetime => "icetime",
            Self::Fst2vcd => "fst2vcd",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Toolchain {
    pub installed: Installed,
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
        if let Some(bundled) = Store::bundled()
            && let Some(installed) = bundled.list().into_iter().next()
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

    pub fn has(&self, profile: Profile) -> bool {
        self.installed.profiles.contains(&profile)
    }

    pub fn path(&self, tool: Tool) -> PathBuf {
        let root = &self.installed.root;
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
        let mut command = Command::new(self.path(tool));
        for (key, value) in self.env() {
            command.env(key, value);
        }
        command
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

    fn from_installed(installed: Installed) -> Result<Self, ToolchainError> {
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
        Ok(Self {
            installed,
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
    Some(Installed {
        id: "environment-override".to_owned(),
        root: path.to_path_buf(),
        kind: InstallKind::Override,
        release: suggested.clone(),
        profiles: default_profiles().ok()?,
        size_bytes: 0,
        smoke: SmokeReport::default(),
        installed_at: String::new(),
    })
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

    use super::{Tool, load_override};
    use crate::{InstallKind, Pinned, ReleaseSource, SmokeReport};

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
}
