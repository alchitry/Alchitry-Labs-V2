mod catalog;
mod cxx;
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
pub use install::{CancelToken, InstallStage, Installer, NoopProgress, Progress};
pub use locate::{Missing, Tool, Toolchain, require};
pub use openxc7::{
    InstalledOpenXc7, OpenXc7Store, install_openxc7, install_openxc7_to, locate_openxc7,
    locate_openxc7_in,
};
pub use platform::{
    Artifact, BinaryFormat, Platform, PlatformSpec, Profile, default_profiles,
    default_profiles_for_host, openxc7_release, profile_specs, supported_profiles, ty_artifact,
    ty_version,
};
pub use process::ProcessError;
pub use smoke::{SmokeReport, SmokeResult};
pub use store::{InstallKind, InstallLock, Installed, Store};
pub use ty::{
    InstalledTy, TyBinary, TySource, TyStore, install_ty, install_ty_to, locate_ty, locate_ty_in,
    ty_version_of,
};
pub use update::check_updates;

use std::{error::Error, fmt};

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
