mod catalog;
mod cxx;
mod git;
mod install;
mod locate;
mod openxc7;
mod overlay;
mod platform;
pub mod process;
mod shims;
mod smoke;
mod store;
mod store_util;
mod trim;
mod ty;
mod update;

pub use catalog::{OssCadLatest, Pinned, Release, ReleaseSource};
pub use cxx::{CxxStatus, detect_cxx};
pub use git::{
    GitBinary, GitSource, GitStore, InstalledGit, git_version_of, install_git, install_git_to,
    locate_git, locate_git_from, locate_git_in,
};
pub use install::{CancelToken, InstallStage, Installer, NoopProgress, Progress};
pub use locate::{Missing, Tool, Toolchain, require};
pub use openxc7::{
    InstalledOpenXc7, OpenXc7Store, install_openxc7, install_openxc7_to, locate_openxc7,
    locate_openxc7_in,
};
pub use platform::{
    Artifact, BinaryFormat, Platform, PlatformSpec, Profile, default_profiles,
    default_profiles_for_host, git_artifact, git_version, openxc7_release, profile_specs,
    supported_profiles, ty_artifact, ty_version,
};
pub use process::ProcessError;
pub use smoke::{SmokeReport, SmokeResult};
pub use store::{InstallKind, InstallLock, Installed, Store};
pub use ty::{
    InstalledTy, TyBinary, TySource, TyStore, install_ty, install_ty_to, locate_ty, locate_ty_in,
    ty_version_of,
};
pub use update::check_updates;

use std::{
    error::Error,
    fmt,
    path::{Path, PathBuf},
};

/// Strips the Windows verbatim (`\\?\`) prefix produced by [`std::fs::canonicalize`]
/// so paths remain compatible with external MinGW/MSYS2/Python tools (`vvp`,
/// `iverilog`, `cocotb`, `yosys`, `verilator`, `ty`, etc.).
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

pub fn canonicalize_path(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize()
        .map(|canonical| strip_verbatim_prefix(&canonical))
}

pub(crate) fn digest_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut hex, "{byte:02x}").unwrap();
    }
    hex
}

#[derive(Debug)]
pub enum ToolchainError {
    Io(std::io::Error),
    Http(String),
    InvalidConfig(String),
    InvalidArchive(String),
    Checksum { expected: String, actual: String },
    Cancelled,
    Unsupported(String),
    Smoke(String),
    MissingProfile(Profile),
    Busy,
}

impl fmt::Display for ToolchainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Http(error) => write!(f, "download failed: {error}"),
            Self::InvalidConfig(error) => write!(f, "invalid toolchain configuration: {error}"),
            Self::InvalidArchive(error) => write!(f, "invalid toolchain archive: {error}"),
            Self::Checksum { expected, actual } => {
                write!(f, "SHA-256 mismatch (expected {expected}, got {actual})")
            }
            Self::Cancelled => f.write_str("toolchain installation was cancelled"),
            Self::Unsupported(error) => f.write_str(error),
            Self::Smoke(error) => write!(f, "toolchain smoke test failed: {error}"),
            Self::MissingProfile(profile) => {
                write!(f, "the active toolchain is missing the `{profile}` profile")
            }
            Self::Busy => f.write_str("another toolchain installation is in progress"),
        }
    }
}

impl Error for ToolchainError {}

impl From<std::io::Error> for ToolchainError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

pub(crate) const TOOLCHAIN_TOML: &str = include_str!("../toolchain.toml");

#[cfg(test)]
mod path_tests {
    use std::path::{Path, PathBuf};

    use super::strip_verbatim_prefix;

    #[test]
    fn strip_verbatim_prefix_handles_drive_unc_and_regular_paths() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\D:\a\Alchitry-Labs-V2")),
            PathBuf::from(r"D:\a\Alchitry-Labs-V2")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share\project")),
            PathBuf::from(r"\\server\share\project")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\Volume{1234}\foo")),
            PathBuf::from(r"\\?\Volume{1234}\foo")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new("/home/user/project")),
            PathBuf::from("/home/user/project")
        );
    }
}
