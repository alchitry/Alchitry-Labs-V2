use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{TOOLCHAIN_TOML, ToolchainError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Platform {
    WindowsX64,
    LinuxX64,
    LinuxArm64,
    DarwinArm64,
}

impl Platform {
    pub fn host() -> Result<Self, ToolchainError> {
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        return Ok(Self::WindowsX64);
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        return Ok(Self::LinuxX64);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        return Ok(Self::LinuxArm64);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        return Ok(Self::DarwinArm64);
        #[allow(unreachable_code)]
        Err(ToolchainError::Unsupported(format!(
            "OSS CAD tools are not supported on {}-{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )))
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::WindowsX64 => "windows-x64",
            Self::LinuxX64 => "linux-x64",
            Self::LinuxArm64 => "linux-arm64",
            Self::DarwinArm64 => "darwin-arm64",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        match key {
            "windows-x64" => Some(Self::WindowsX64),
            "linux-x64" => Some(Self::LinuxX64),
            "linux-arm64" => Some(Self::LinuxArm64),
            "darwin-arm64" => Some(Self::DarwinArm64),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BinaryFormat {
    Pe,
    Elf,
    Macho,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Artifact {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub size: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct PlatformSpec {
    pub platform: Platform,
    pub archive: Artifact,
    pub binary_format: BinaryFormat,
    pub exe_suffix: String,
    pub tool_dirs: BTreeMap<String, String>,
    pub lib_dirs: Vec<String>,
    pub lib_exts: Vec<String>,
    pub lib_env: String,
    pub python: PythonSource,
}

#[derive(Clone, Debug)]
pub enum PythonSource {
    OssCad,
    Standalone {
        runtime: Artifact,
        wheels: Vec<Artifact>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Sim,
    Ice40,
}

impl Profile {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Sim => "sim",
            Self::Ice40 => "ice40",
        }
    }
}

impl std::fmt::Display for Profile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.key())
    }
}

#[derive(Clone, Debug)]
pub struct ProfileSpec {
    pub profile: Profile,
    pub budget_bytes: BTreeMap<String, u64>,
    pub keep_globs: Vec<String>,
    pub python_keep: Vec<String>,
}

#[derive(Deserialize)]
struct Config {
    oss_cad: OssCadConfig,
    platforms: BTreeMap<String, RawPlatform>,
    python: PythonConfig,
    profiles: BTreeMap<String, RawProfile>,
    default_profiles: Vec<Profile>,
}

#[derive(Deserialize)]
struct OssCadConfig {
    date: String,
}

#[derive(Deserialize)]
struct RawPlatform {
    url: String,
    sha256: String,
    size: u64,
    binary_format: BinaryFormat,
    exe_suffix: String,
    tool_dirs: BTreeMap<String, String>,
    lib_dirs: Vec<String>,
    lib_exts: Vec<String>,
    lib_env: String,
    python: String,
}

#[derive(Deserialize)]
struct PythonConfig {
    standalone: BTreeMap<String, RawPython>,
}

#[derive(Deserialize)]
struct RawPython {
    url: String,
    sha256: String,
    size: u64,
    #[serde(default)]
    wheels: Vec<RawArtifact>,
}

#[derive(Deserialize)]
struct RawArtifact {
    name: String,
    url: String,
    sha256: String,
    size: Option<u64>,
}

#[derive(Deserialize)]
struct RawProfile {
    budget_mb: BTreeMap<String, u64>,
    keep_globs: Vec<String>,
    #[serde(default)]
    python_keep: Vec<String>,
}

fn config() -> Result<Config, ToolchainError> {
    toml::from_str(TOOLCHAIN_TOML).map_err(|error| ToolchainError::InvalidConfig(error.to_string()))
}

pub fn pinned_date() -> Result<String, ToolchainError> {
    Ok(config()?.oss_cad.date)
}

pub fn default_profiles() -> Result<Vec<Profile>, ToolchainError> {
    Ok(config()?.default_profiles)
}

pub fn platform_spec(platform: Platform) -> Result<PlatformSpec, ToolchainError> {
    let config = config()?;
    let raw = config.platforms.get(platform.key()).ok_or_else(|| {
        ToolchainError::InvalidConfig(format!("missing platform table `{}`", platform.key()))
    })?;
    let name = raw
        .url
        .rsplit('/')
        .next()
        .unwrap_or("oss-cad-suite.tgz")
        .to_owned();
    let python = match raw.python.as_str() {
        "oss-cad" => PythonSource::OssCad,
        "standalone" => {
            let overlay = config
                .python
                .standalone
                .get(platform.key())
                .ok_or_else(|| {
                    ToolchainError::InvalidConfig(format!(
                        "missing standalone Python table for `{}`",
                        platform.key()
                    ))
                })?;
            PythonSource::Standalone {
                runtime: Artifact {
                    name: overlay
                        .url
                        .rsplit('/')
                        .next()
                        .unwrap_or("python.tar.gz")
                        .to_owned(),
                    url: overlay.url.clone(),
                    sha256: overlay.sha256.clone(),
                    size: Some(overlay.size),
                },
                wheels: overlay
                    .wheels
                    .iter()
                    .map(|wheel| Artifact {
                        name: wheel.name.clone(),
                        url: wheel.url.clone(),
                        sha256: wheel.sha256.clone(),
                        size: wheel.size,
                    })
                    .collect(),
            }
        }
        other => {
            return Err(ToolchainError::InvalidConfig(format!(
                "unknown Python source `{other}`"
            )));
        }
    };
    Ok(PlatformSpec {
        platform,
        archive: Artifact {
            name,
            url: raw.url.clone(),
            sha256: raw.sha256.clone(),
            size: Some(raw.size),
        },
        binary_format: raw.binary_format,
        exe_suffix: raw.exe_suffix.clone(),
        tool_dirs: raw.tool_dirs.clone(),
        lib_dirs: raw.lib_dirs.clone(),
        lib_exts: raw.lib_exts.clone(),
        lib_env: raw.lib_env.clone(),
        python,
    })
}

pub fn profile_specs() -> Result<Vec<ProfileSpec>, ToolchainError> {
    let config = config()?;
    config
        .profiles
        .into_iter()
        .map(|(key, raw)| {
            let profile = match key.as_str() {
                "sim" => Profile::Sim,
                "ice40" => Profile::Ice40,
                _ => {
                    return Err(ToolchainError::InvalidConfig(format!(
                        "unknown profile `{key}`"
                    )));
                }
            };
            Ok(ProfileSpec {
                profile,
                budget_bytes: raw
                    .budget_mb
                    .into_iter()
                    .map(|(platform, mb)| (platform, mb.saturating_mul(1024 * 1024)))
                    .collect(),
                keep_globs: raw.keep_globs,
                python_keep: raw.python_keep,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{BinaryFormat, Platform, PlatformSpec, Profile, default_profiles, platform_spec};

    #[test]
    fn manifest_resolves_all_supported_platforms() {
        for platform in [
            Platform::WindowsX64,
            Platform::LinuxX64,
            Platform::LinuxArm64,
            Platform::DarwinArm64,
        ] {
            let spec = platform_spec(platform).unwrap();
            assert_eq!(spec.platform, platform);
            assert_eq!(spec.archive.sha256.len(), 64);
            assert!(spec.archive.url.ends_with(".tgz"));
            assert!(matches!(spec, PlatformSpec { .. }));
        }
        assert_eq!(
            platform_spec(Platform::LinuxX64).unwrap().binary_format,
            BinaryFormat::Elf
        );
        assert_eq!(
            platform_spec(Platform::DarwinArm64).unwrap().binary_format,
            BinaryFormat::Macho
        );
        assert_eq!(
            platform_spec(Platform::WindowsX64).unwrap().binary_format,
            BinaryFormat::Pe
        );
    }

    #[test]
    fn default_profiles_are_sim_and_ice40() {
        assert_eq!(
            default_profiles().unwrap(),
            vec![Profile::Sim, Profile::Ice40]
        );
    }
}
