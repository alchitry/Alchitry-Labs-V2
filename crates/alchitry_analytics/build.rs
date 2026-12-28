use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const TELEMETRY_KEYS: &[(&str, &[&str])] = &[
    (
        "ALCHITRY_APTABASE_KEY",
        &["ALCHITRY_APTABASE_KEY", "aptabaseKey"],
    ),
    (
        "ALCHITRY_APTABASE_HOST",
        &["ALCHITRY_APTABASE_HOST", "aptabaseHost"],
    ),
    ("ALCHITRY_SENTRY_DSN", &["ALCHITRY_SENTRY_DSN", "sentryDsn"]),
    (
        "ALCHITRY_RELEASE_CHANNEL",
        &["ALCHITRY_RELEASE_CHANNEL", "releaseChannel"],
    ),
    (
        "ALCHITRY_APP_VERSION",
        &["ALCHITRY_APP_VERSION", "appVersion"],
    ),
    ("ALCHITRY_BUILD_DATE", &["ALCHITRY_BUILD_DATE", "buildDate"]),
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for (env_var, _) in TELEMETRY_KEYS {
        println!("cargo:rerun-if-env-changed={env_var}");
    }

    let props = workspace_secrets_path()
        .filter(|path| path.is_file())
        .and_then(|path| {
            println!("cargo:rerun-if-changed={}", path.display());
            fs::read_to_string(&path).ok()
        })
        .map(|contents| parse_properties(&contents))
        .unwrap_or_default();

    let mut resolved_channel = env_value("ALCHITRY_RELEASE_CHANNEL");
    let mut has_build_date = env_value("ALCHITRY_BUILD_DATE").is_some();

    for (env_var, candidate_keys) in TELEMETRY_KEYS {
        if env_value(env_var).is_some() {
            continue;
        }

        if let Some(value) = candidate_keys
            .iter()
            .find_map(|key| props.get(*key))
            .filter(|value| !value.is_empty())
        {
            println!("cargo:rustc-env={env_var}={value}");
            if *env_var == "ALCHITRY_RELEASE_CHANNEL" {
                resolved_channel = Some(value.clone());
            } else if *env_var == "ALCHITRY_BUILD_DATE" {
                has_build_date = true;
            }
        }
    }

    if !has_build_date
        && resolved_channel
            .as_deref()
            .is_some_and(|channel| channel.eq_ignore_ascii_case("nightly"))
        && let Some(utc_date) = current_utc_date()
    {
        println!("cargo:rustc-env=ALCHITRY_BUILD_DATE={utc_date}");
    }
}

fn env_value(var: &str) -> Option<String> {
    env::var(var)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn current_utc_date() -> Option<String> {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    let days = (secs / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

/// Converts days since 1970-01-01 (UTC) into proleptic Gregorian `(year, month, day)`.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

fn workspace_secrets_path() -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR")?);
    let workspace_root = manifest_dir.parent().and_then(Path::parent)?;
    Some(workspace_root.join("secrets.properties"))
}

fn parse_properties(contents: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim();
            let value = value.trim();
            if !key.is_empty() && !value.is_empty() {
                map.insert(key.to_owned(), value.to_owned());
            }
        }
    }
    map
}
