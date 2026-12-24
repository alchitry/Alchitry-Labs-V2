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

    pub const fn ld_linux(self) -> Option<&'static str> {
        match self {
            Self::LinuxX64 => Some("ld-linux-x86-64.so.2"),
            Self::LinuxArm64 => Some("ld-linux-aarch64.so.1"),
            Self::WindowsX64 | Self::DarwinArm64 => None,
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
    pub openxc7: Option<Artifact>,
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
    Artix7,
}

impl Profile {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Sim => "sim",
            Self::Ice40 => "ice40",
            Self::Artix7 => "artix7",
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
    openxc7: OpenXc7Config,
    platforms: BTreeMap<String, RawPlatform>,
    python: PythonConfig,
    ty: Option<TyConfig>,
    git: Option<GitConfig>,
    profiles: BTreeMap<String, RawProfile>,
    default_profiles: Vec<Profile>,
}

#[derive(Deserialize)]
struct OssCadConfig {
    date: String,
}

#[derive(Deserialize)]
struct OpenXc7Config {
    date: String,
    keep_globs: Vec<String>,
    platforms: BTreeMap<String, RawArtifact>,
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
struct TyConfig {
    version: String,
    platforms: BTreeMap<String, RawArtifact>,
}

#[derive(Deserialize)]
struct GitConfig {
    version: String,
    platforms: BTreeMap<String, RawArtifact>,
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
    #[serde(default)]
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

pub fn openxc7_release() -> Result<String, ToolchainError> {
    Ok(config()?.openxc7.date)
}

pub fn openxc7_keep_globs() -> Result<Vec<String>, ToolchainError> {
    Ok(config()?.openxc7.keep_globs)
}

pub fn ty_version() -> Result<String, ToolchainError> {
    config()?
        .ty
        .map(|ty| ty.version)
        .ok_or_else(|| ToolchainError::InvalidConfig("missing `[ty]` configuration".to_owned()))
}

pub fn ty_artifact(platform: Platform) -> Result<Artifact, ToolchainError> {
    let ty = config()?
        .ty
        .ok_or_else(|| ToolchainError::InvalidConfig("missing `[ty]` configuration".to_owned()))?;
    let raw = ty.platforms.get(platform.key()).ok_or_else(|| {
        ToolchainError::InvalidConfig(format!("missing ty platform table `{}`", platform.key()))
    })?;
    Ok(Artifact {
        name: if raw.name.is_empty() {
            raw.url.rsplit('/').next().unwrap_or("ty.tar.gz").to_owned()
        } else {
            raw.name.clone()
        },
        url: raw.url.clone(),
        sha256: raw.sha256.clone(),
        size: raw.size,
    })
}

pub fn git_version() -> Result<String, ToolchainError> {
    config()?
        .git
        .map(|git| git.version)
        .ok_or_else(|| ToolchainError::InvalidConfig("missing `[git]` configuration".to_owned()))
}

pub fn git_artifact(platform: Platform) -> Result<Artifact, ToolchainError> {
    let git = config()?
        .git
        .ok_or_else(|| ToolchainError::InvalidConfig("missing `[git]` configuration".to_owned()))?;
    let raw = git.platforms.get(platform.key()).ok_or_else(|| {
        ToolchainError::InvalidConfig(format!("missing git platform table `{}`", platform.key()))
    })?;
    Ok(Artifact {
        name: if raw.name.is_empty() {
            raw.url
                .rsplit('/')
                .next()
                .unwrap_or("git.tar.gz")
                .to_owned()
        } else {
            raw.name.clone()
        },
        url: raw.url.clone(),
        sha256: raw.sha256.clone(),
        size: raw.size,
    })
}

pub fn default_profiles() -> Result<Vec<Profile>, ToolchainError> {
    Ok(config()?.default_profiles)
}

pub fn supported_profiles(platform: Platform) -> Result<Vec<Profile>, ToolchainError> {
    let has_openxc7 = config()?.openxc7.platforms.contains_key(platform.key());
    Ok(profile_specs()?
        .into_iter()
        .map(|spec| spec.profile)
        .filter(|profile| *profile != Profile::Artix7 || has_openxc7)
        .collect())
}

pub fn default_profiles_for_host() -> Result<Vec<Profile>, ToolchainError> {
    let supported = supported_profiles(Platform::host()?)?;
    Ok(default_profiles()?
        .into_iter()
        .filter(|profile| supported.contains(profile))
        .collect())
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
    let openxc7 = config
        .openxc7
        .platforms
        .get(platform.key())
        .map(|artifact| Artifact {
            name: if artifact.name.is_empty() {
                artifact
                    .url
                    .rsplit('/')
                    .next()
                    .unwrap_or("openxc7.tgz")
                    .to_owned()
            } else {
                artifact.name.clone()
            },
            url: artifact.url.clone(),
            sha256: artifact.sha256.clone(),
            size: artifact.size,
        });
    Ok(PlatformSpec {
        platform,
        archive: Artifact {
            name,
            url: raw.url.clone(),
            sha256: raw.sha256.clone(),
            size: Some(raw.size),
        },
        openxc7,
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
                "artix7" => Profile::Artix7,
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
    use super::{
        BinaryFormat, Platform, Profile, default_profiles, default_profiles_for_host,
        openxc7_keep_globs, openxc7_release, platform_spec, profile_specs, supported_profiles,
    };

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
    fn default_profiles_include_artix7_and_host_defaults_are_all_supported() {
        assert_eq!(
            default_profiles().unwrap(),
            vec![Profile::Sim, Profile::Ice40, Profile::Artix7]
        );
        let supported = supported_profiles(Platform::host().unwrap()).unwrap();
        let host_defaults = default_profiles_for_host().unwrap();
        assert!(!host_defaults.is_empty());
        assert!(
            host_defaults
                .iter()
                .all(|profile| supported.contains(profile))
        );
    }

    #[test]
    fn platform_parse_key_round_trips_and_rejects_unknown() {
        for platform in [
            Platform::WindowsX64,
            Platform::LinuxX64,
            Platform::LinuxArm64,
            Platform::DarwinArm64,
        ] {
            assert_eq!(Platform::parse(platform.key()), Some(platform));
        }
        assert_eq!(Platform::parse("freebsd-x64"), None);
        assert_eq!(Platform::parse(""), None);
    }

    #[test]
    fn platform_ld_linux_matches_linux_architectures_only() {
        assert_eq!(Platform::LinuxX64.ld_linux(), Some("ld-linux-x86-64.so.2"));
        assert_eq!(
            Platform::LinuxArm64.ld_linux(),
            Some("ld-linux-aarch64.so.1")
        );
        assert_eq!(Platform::WindowsX64.ld_linux(), None);
        assert_eq!(Platform::DarwinArm64.ld_linux(), None);
    }

    #[test]
    fn profile_specs_contains_all_profiles_with_non_empty_globs_and_budgets() {
        let specs = profile_specs().unwrap();
        for profile in [Profile::Sim, Profile::Ice40, Profile::Artix7] {
            let spec = specs.iter().find(|spec| spec.profile == profile).unwrap();
            assert!(!spec.keep_globs.is_empty());
            assert!(!spec.budget_bytes.is_empty());
            assert!(spec.budget_bytes.values().all(|&bytes| bytes > 0));
        }
    }

    #[test]
    fn openxc7_release_is_pinned_only_on_supported_hosts() {
        assert_eq!(openxc7_release().unwrap(), "2026-12-21");
        for platform in [
            Platform::LinuxX64,
            Platform::DarwinArm64,
            Platform::WindowsX64,
        ] {
            let artifact = platform_spec(platform).unwrap().openxc7.unwrap();
            assert_eq!(artifact.sha256.len(), 64);
            assert!(artifact.url.contains("2026-12-21"));
            assert!(
                supported_profiles(platform)
                    .unwrap()
                    .contains(&Profile::Artix7)
            );
        }
        assert!(
            platform_spec(Platform::LinuxArm64)
                .unwrap()
                .openxc7
                .is_none()
        );
        assert!(
            !supported_profiles(Platform::LinuxArm64)
                .unwrap()
                .contains(&Profile::Artix7)
        );
    }

    #[test]
    fn openxc7_keep_globs_include_au_and_pt_parts_but_not_unneeded_families() {
        let globs = openxc7_keep_globs().unwrap();
        assert!(globs.iter().any(|glob| glob.contains("xc7a35tftg256-1")));
        assert!(globs.iter().any(|glob| glob.contains("xc7a200tfbg484-2")));
        assert!(!globs.iter().any(|glob| glob.contains("xc7k")));
    }

    #[test]
    fn ty_release_manifest_resolves_all_supported_platforms() {
        for platform in [
            Platform::LinuxX64,
            Platform::LinuxArm64,
            Platform::DarwinArm64,
            Platform::WindowsX64,
        ] {
            let artifact = super::ty_artifact(platform).unwrap();
            assert_eq!(artifact.sha256.len(), 64);
            assert!(artifact.url.contains("/1.5.0/"));
            assert!(artifact.size.is_some_and(|size| size > 0));
        }
        assert_eq!(super::ty_version().unwrap(), "1.5.0");
    }

    #[test]
    fn git_release_manifest_resolves_all_supported_platforms() {
        for platform in [
            Platform::LinuxX64,
            Platform::LinuxArm64,
            Platform::DarwinArm64,
            Platform::WindowsX64,
        ] {
            let artifact = super::git_artifact(platform).unwrap();
            assert_eq!(artifact.sha256.len(), 64);
            assert!(artifact.url.contains("v2.56.1-1"));
            assert!(artifact.url.ends_with(".tar.gz"));
            assert!(artifact.size.is_some_and(|size| size > 0));
        }
        assert_eq!(super::git_version().unwrap(), "2.56.1");
    }
}
