use std::{error::Error, fmt};

#[derive(Debug)]
pub enum SimError {
    Build(String),
    MissingProfile(&'static str),
    InvalidTarget(Vec<String>),
    InvalidManifest(String),
    Io(std::io::Error),
    Json(serde_json::Error),
}

impl fmt::Display for SimError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Build(message) => formatter.write_str(message),
            Self::MissingProfile(profile) => {
                write!(
                    formatter,
                    "the active toolchain is missing the '{profile}' profile"
                )
            }
            Self::InvalidTarget(errors) => formatter.write_str(&errors.join("; ")),
            Self::InvalidManifest(message) => formatter.write_str(message),
            Self::Io(error) => error.fmt(formatter),
            Self::Json(error) => error.fmt(formatter),
        }
    }
}

impl Error for SimError {}

impl From<std::io::Error> for SimError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for SimError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}
