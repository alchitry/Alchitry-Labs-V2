use std::{error::Error, fmt};

use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProjectVersion {
    pub major: u32,
    pub minor: u32,
}

impl ProjectVersion {
    pub const V1_0: Self = Self { major: 1, minor: 0 };
    pub const V1_1: Self = Self { major: 1, minor: 1 };
    pub const V1_2: Self = Self { major: 1, minor: 2 };
    pub const V1_3: Self = Self { major: 1, minor: 3 };
    pub const V1_4: Self = Self { major: 1, minor: 4 };
    pub const LATEST: Self = Self::V1_4;

    pub fn parse(value: &str) -> Option<Self> {
        let rest = value.strip_prefix('V')?;
        let (major, minor) = rest.split_once('.')?;
        if major.is_empty()
            || minor.is_empty()
            || !major.bytes().all(|byte| byte.is_ascii_digit())
            || !minor.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let major = major.parse::<u32>().ok()?;
        let minor = minor.parse::<u32>().ok()?;
        Some(Self { major, minor })
    }

    pub const fn is_supported(self) -> bool {
        self.major == Self::LATEST.major && self.minor <= Self::LATEST.minor
    }

    pub const fn is_latest(self) -> bool {
        self.major == Self::LATEST.major && self.minor == Self::LATEST.minor
    }
}

impl fmt::Display for ProjectVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "V{}.{}", self.major, self.minor)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectVersionError {
    Missing,
    NotAString,
    InvalidFormat(String),
    TooNew(ProjectVersion),
    Unsupported(ProjectVersion),
}

impl fmt::Display for ProjectVersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => write!(f, "Project is missing its version (\"type\") field."),
            Self::NotAString => write!(f, "Project version (\"type\") must be a string."),
            Self::InvalidFormat(raw) => {
                write!(f, "Unsupported Alchitry project version \"{raw}\".")
            }
            Self::TooNew(version) => write!(
                f,
                "Unsupported Alchitry project version \"{version}\". This version of Alchitry Labs supports up to {}. Please update Alchitry Labs to open this project.",
                ProjectVersion::LATEST
            ),
            Self::Unsupported(version) => {
                write!(f, "Unsupported Alchitry project version \"{version}\".")
            }
        }
    }
}

impl Error for ProjectVersionError {}

pub fn check_project_version(
    project: &Map<String, Value>,
) -> Result<ProjectVersion, ProjectVersionError> {
    let Some(raw) = project.get("type") else {
        return Err(ProjectVersionError::Missing);
    };
    let Some(text) = raw.as_str() else {
        return Err(ProjectVersionError::NotAString);
    };
    let Some(version) = ProjectVersion::parse(text) else {
        return Err(ProjectVersionError::InvalidFormat(text.to_owned()));
    };
    if version.is_supported() {
        Ok(version)
    } else if version > ProjectVersion::LATEST {
        Err(ProjectVersionError::TooNew(version))
    } else {
        Err(ProjectVersionError::Unsupported(version))
    }
}

/// Converts a camelCase string to `snake_case`, matching the legacy Alchitry Labs V1.1 -> V1.2
/// migration rule.
pub(crate) fn camel_to_snake_case(input: &str) -> String {
    let chars = input.chars().collect::<Vec<_>>();
    let mut out = String::with_capacity(input.len() + 4);
    for (index, &ch) in chars.iter().enumerate() {
        let next_upper = chars.get(index + 1).map(|c| c.is_uppercase());
        let last_upper = index
            .checked_sub(1)
            .and_then(|prev| chars.get(prev))
            .map(|c| c.is_uppercase());
        let last_digit = index
            .checked_sub(1)
            .and_then(|prev| chars.get(prev))
            .map(|c| c.is_ascii_digit());

        if (ch.is_uppercase() && last_upper == Some(false) && last_digit == Some(false))
            || (ch.is_ascii_digit() && next_upper == Some(true))
        {
            out.push('_');
        }
        for lower in ch.to_lowercase() {
            out.push(lower);
        }
    }
    out
}

/// Replaces standalone camelCase identifiers matching `\b[a-z][A-Za-z0-9]*\b` with `snake_case`,
/// optionally applying the V1.1 -> V1.2 `io_seg`/`io_sel` source port renames.
pub(crate) fn upgrade_camel_case_identifiers(text: &str, remap_io_ports: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        let b = bytes[index];
        if b.is_ascii_alphanumeric() || b == b'_' {
            let start = index;
            let mut has_underscore = b == b'_';
            index += 1;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                if bytes[index] == b'_' {
                    has_underscore = true;
                }
                index += 1;
            }
            let word = &text[start..index];
            if !has_underscore && bytes[start].is_ascii_lowercase() {
                let converted = camel_to_snake_case(word);
                if remap_io_ports {
                    match converted.as_str() {
                        "io_seg" => out.push_str("io_segment"),
                        "io_sel" => out.push_str("io_select"),
                        _ => out.push_str(&converted),
                    }
                } else {
                    out.push_str(&converted);
                }
            } else {
                out.push_str(word);
            }
        } else {
            let ch = text[index..].chars().next().expect("valid utf-8 boundary");
            out.push(ch);
            index += ch.len_utf8();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        ProjectVersion, ProjectVersionError, camel_to_snake_case, check_project_version,
        upgrade_camel_case_identifiers,
    };

    #[test]
    fn parses_and_validates_project_versions() {
        assert_eq!(ProjectVersion::parse("V1.0"), Some(ProjectVersion::V1_0));
        assert_eq!(ProjectVersion::parse("V1.4"), Some(ProjectVersion::V1_4));
        assert_eq!(
            ProjectVersion::parse("V2.0"),
            Some(ProjectVersion { major: 2, minor: 0 })
        );
        assert_eq!(ProjectVersion::parse("1.4"), None);
        assert_eq!(ProjectVersion::parse("v1.4"), None);
        assert_eq!(ProjectVersion::parse("V1.4.0"), None);
        assert_eq!(ProjectVersion::parse("V1."), None);

        assert!(ProjectVersion::V1_0.is_supported());
        assert!(ProjectVersion::V1_3.is_supported());
        assert!(ProjectVersion::V1_4.is_supported());
        assert!(ProjectVersion::V1_4.is_latest());
        assert!(!ProjectVersion::V1_3.is_latest());
        assert!(!ProjectVersion { major: 1, minor: 5 }.is_supported());
        assert!(!ProjectVersion { major: 2, minor: 0 }.is_supported());
        assert!(!ProjectVersion { major: 0, minor: 9 }.is_supported());

        let missing = json!({});
        assert_eq!(
            check_project_version(missing.as_object().unwrap()),
            Err(ProjectVersionError::Missing)
        );
        let non_string = json!({ "type": 14 });
        assert_eq!(
            check_project_version(non_string.as_object().unwrap()),
            Err(ProjectVersionError::NotAString)
        );
        let future = json!({ "type": "V1.5" });
        assert_eq!(
            check_project_version(future.as_object().unwrap()),
            Err(ProjectVersionError::TooNew(ProjectVersion {
                major: 1,
                minor: 5
            }))
        );
        let older_major = json!({ "type": "V0.9" });
        assert_eq!(
            check_project_version(older_major.as_object().unwrap()),
            Err(ProjectVersionError::Unsupported(ProjectVersion {
                major: 0,
                minor: 9
            }))
        );
    }

    #[test]
    fn camel_to_snake_case_matches_legacy_alchitry_labs() {
        assert_eq!(camel_to_snake_case("clog2"), "clog2");
        assert_eq!(camel_to_snake_case("pullDownFake2D"), "pull_down_fake_2d");
        assert_eq!(camel_to_snake_case("somethingNormal"), "something_normal");
        assert_eq!(camel_to_snake_case("cFixedPoint"), "c_fixed_point");
        assert_eq!(camel_to_snake_case("alchitryTop.luc"), "alchitry_top.luc");
        assert_eq!(
            camel_to_snake_case("resetConditioner.luc"),
            "reset_conditioner.luc"
        );
    }

    #[test]
    fn upgrades_camel_case_identifiers_with_io_port_remaps() {
        let source = "module alchitryTop (output ioSeg[8], output ioSel[4], input keep_snake) {}\n";
        assert_eq!(
            upgrade_camel_case_identifiers(source, true),
            "module alchitry_top (output io_segment[8], output io_select[4], input keep_snake) {}\n"
        );
        assert_eq!(
            upgrade_camel_case_identifiers("pin ioSeg A1\n", false),
            "pin io_seg A1\n"
        );
    }
}
