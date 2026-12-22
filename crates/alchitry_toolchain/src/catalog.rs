use serde::{Deserialize, Serialize};

use crate::{
    ToolchainError,
    platform::{Platform, pinned_date, platform_spec},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub id: String,
    pub date: String,
    pub platform: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

pub trait ReleaseSource {
    fn latest(&self) -> Result<Release, ToolchainError>;
    fn get(&self, date: &str) -> Result<Release, ToolchainError>;
}

pub(crate) fn release_id(date: &str) -> String {
    format!("oss-cad-{date}")
}

/// The release embedded in this binary's `toolchain.toml`: the vetted default.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pinned;

impl Pinned {
    pub fn for_host() -> Result<Release, ToolchainError> {
        Self.latest()
    }

    fn release(date: &str) -> Result<Release, ToolchainError> {
        let platform = Platform::host()?;
        let spec = platform_spec(platform)?;
        if date != pinned_date()? {
            return Err(ToolchainError::InvalidConfig(format!(
                "release `{date}` is not pinned in this build (pinned: {})",
                pinned_date()?
            )));
        }
        Ok(Release {
            id: release_id(date),
            date: date.to_owned(),
            platform: platform.key().to_owned(),
            url: spec.archive.url,
            sha256: spec.archive.sha256,
            size: spec.archive.size.unwrap_or_default(),
        })
    }
}

impl ReleaseSource for Pinned {
    fn latest(&self) -> Result<Release, ToolchainError> {
        Self::release(&pinned_date()?)
    }

    fn get(&self, date: &str) -> Result<Release, ToolchainError> {
        Self::release(date)
    }
}

const OSS_CAD_API: &str = "https://api.github.com/repos/YosysHQ/oss-cad-suite-build/releases";

/// Nightly OSS CAD Suite releases from GitHub, verified with the asset `digest` sha256.
#[derive(Clone, Debug)]
pub struct OssCadLatest {
    pub api_url: String,
}

impl Default for OssCadLatest {
    fn default() -> Self {
        Self {
            api_url: OSS_CAD_API.to_owned(),
        }
    }
}

impl OssCadLatest {
    fn fetch(&self, url: &str) -> Result<Release, ToolchainError> {
        let response = ureq::get(url)
            .header("User-Agent", "alchitry-toolchain")
            .header("Accept", "application/vnd.github+json")
            .config()
            .timeout_global(Some(std::time::Duration::from_secs(30)))
            .build()
            .call()
            .map_err(|error| ToolchainError::Http(error.to_string()))?;
        let text = response
            .into_body()
            .read_to_string()
            .map_err(|error| ToolchainError::Http(error.to_string()))?;
        release_from_github(&text, Platform::host()?)
    }
}

impl ReleaseSource for OssCadLatest {
    fn latest(&self) -> Result<Release, ToolchainError> {
        self.fetch(&format!("{}/latest", self.api_url))
    }

    fn get(&self, date: &str) -> Result<Release, ToolchainError> {
        self.fetch(&format!("{}/tags/{date}", self.api_url))
    }
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    size: u64,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

/// Picks the host platform's archive from a GitHub release; assets without a sha256 digest are refused.
pub(crate) fn release_from_github(
    json: &str,
    platform: Platform,
) -> Result<Release, ToolchainError> {
    let release: GithubRelease = serde_json::from_str(json).map_err(|error| {
        ToolchainError::InvalidConfig(format!("unexpected GitHub response: {error}"))
    })?;
    let date = release.tag_name;
    let prefix = format!("oss-cad-suite-{}-", platform.key());
    let asset = release
        .assets
        .into_iter()
        .find(|asset| asset.name.starts_with(&prefix) && asset.name.ends_with(".tgz"))
        .ok_or_else(|| {
            ToolchainError::Unsupported(format!(
                "OSS CAD release {date} has no archive for {}",
                platform.key()
            ))
        })?;
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|hex| hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| {
            ToolchainError::InvalidArchive(format!(
                "{} has no published sha256 digest, so it can't be verified",
                asset.name
            ))
        })?
        .to_ascii_lowercase();
    Ok(Release {
        id: release_id(&date),
        date,
        platform: platform.key().to_owned(),
        url: asset.browser_download_url,
        sha256,
        size: asset.size,
    })
}

#[cfg(test)]
mod tests {
    use super::{Pinned, ReleaseSource, release_from_github};
    use crate::{Platform, ToolchainError};

    #[test]
    fn pinned_release_has_the_expected_platform_and_digest() {
        let release = Pinned.latest().unwrap();
        assert_eq!(release.date, "2026-12-21");
        assert_eq!(release.id, "oss-cad-2026-12-21");
        assert_eq!(release.sha256.len(), 64);
        assert!(release.url.contains(&release.platform));
    }

    #[test]
    fn pinned_source_rejects_unconfigured_dates() {
        assert!(Pinned.get("2000-01-01").is_err());
    }

    const GITHUB: &str = r#"{
        "tag_name": "2027-01-15",
        "assets": [
            {"name": "oss-cad-suite-linux-x64-20270115.tgz", "size": 10,
             "browser_download_url": "https://example.com/linux-x64.tgz",
             "digest": "sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"},
            {"name": "oss-cad-suite-windows-x64-20270115.tgz", "size": 20,
             "browser_download_url": "https://example.com/windows-x64.tgz"},
            {"name": "oss-cad-suite-linux-arm64-20270115.tgz", "size": 30,
             "browser_download_url": "https://example.com/linux-arm64.tgz", "digest": null}
        ]
    }"#;

    #[test]
    fn github_release_selects_the_host_asset_and_its_digest() {
        let release = release_from_github(GITHUB, Platform::LinuxX64).unwrap();
        assert_eq!(release.date, "2027-01-15");
        assert_eq!(release.url, "https://example.com/linux-x64.tgz");
        assert_eq!(release.sha256, "a".repeat(64));
        assert_eq!(release.size, 10);
    }

    #[test]
    fn github_assets_without_a_digest_are_refused() {
        for platform in [Platform::WindowsX64, Platform::LinuxArm64] {
            assert!(matches!(
                release_from_github(GITHUB, platform),
                Err(ToolchainError::InvalidArchive(_))
            ));
        }
        assert!(matches!(
            release_from_github(GITHUB, Platform::DarwinArm64),
            Err(ToolchainError::Unsupported(_))
        ));
    }

    #[test]
    fn release_from_github_rejects_malformed_json() {
        assert!(matches!(
            release_from_github("{not valid json", Platform::LinuxX64),
            Err(ToolchainError::InvalidConfig(_))
        ));
    }

    #[test]
    fn release_from_github_rejects_bad_digest_formats() {
        for digest in [
            "md5:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "sha256:tooshort",
            &format!("sha256:{}", "z".repeat(64)),
        ] {
            let json = format!(
                r#"{{
                    "tag_name": "2027-01-15",
                    "assets": [{{
                        "name": "oss-cad-suite-linux-x64-20270115.tgz",
                        "size": 10,
                        "browser_download_url": "https://example.com/linux-x64.tgz",
                        "digest": "{digest}"
                    }}]
                }}"#
            );
            assert!(matches!(
                release_from_github(&json, Platform::LinuxX64),
                Err(ToolchainError::InvalidArchive(_))
            ));
        }
    }

    #[test]
    fn release_from_github_ignores_non_tgz_assets() {
        let json = format!(
            r#"{{
                "tag_name": "2027-01-15",
                "assets": [
                    {{
                        "name": "oss-cad-suite-linux-x64-20270115.exe",
                        "size": 10,
                        "browser_download_url": "https://example.com/wrong.exe",
                        "digest": "sha256:{}"
                    }},
                    {{
                        "name": "oss-cad-suite-linux-x64-20270115.tgz",
                        "size": 42,
                        "browser_download_url": "https://example.com/right.tgz",
                        "digest": "sha256:{}"
                    }}
                ]
            }}"#,
            "1".repeat(64),
            "2".repeat(64),
        );
        let release = release_from_github(&json, Platform::LinuxX64).unwrap();
        assert_eq!(release.url, "https://example.com/right.tgz");
        assert_eq!(release.sha256, "2".repeat(64));
        assert_eq!(release.size, 42);
    }
}
