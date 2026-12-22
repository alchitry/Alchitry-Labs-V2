use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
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
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for (env_var, _) in TELEMETRY_KEYS {
        println!("cargo:rerun-if-env-changed={env_var}");
    }

    let Some(secrets_path) = workspace_secrets_path() else {
        return;
    };
    if !secrets_path.is_file() {
        return;
    }

    println!("cargo:rerun-if-changed={}", secrets_path.display());

    let Ok(contents) = fs::read_to_string(&secrets_path) else {
        return;
    };
    let props = parse_properties(&contents);

    for (env_var, candidate_keys) in TELEMETRY_KEYS {
        let env_already_set = env::var(env_var)
            .ok()
            .is_some_and(|value| !value.trim().is_empty());
        if env_already_set {
            continue;
        }

        if let Some(value) = candidate_keys
            .iter()
            .find_map(|key| props.get(*key))
            .filter(|value| !value.is_empty())
        {
            println!("cargo:rustc-env={env_var}={value}");
        }
    }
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
