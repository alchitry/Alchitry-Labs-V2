//! Usage analytics (Aptabase) and crash reporting (Sentry) for Alchitry applications.
//!
//! Keep library crates free of this dependency and initialize telemetry once at
//! the binary entry point (`alchitry_gui`, `alchitry_cli`, etc.) via [`init`].
//! Hold the returned [`TelemetryGuard`] for the lifetime of `main` so pending
//! analytics events and crash reports are flushed before exit.

pub mod aptabase;
pub mod crash;

use std::{
    error::Error,
    sync::{Mutex, OnceLock},
    time::Duration,
};

pub use aptabase::{
    AptabaseClient, AptabaseConfig, Event, PropValue, Props, SystemProps, host_for_app_key,
};
pub use crash::{CrashConfig, CrashGuard, Level};

/// Environment variable (compile-time or runtime) providing the Aptabase app key.
pub const ENV_APTABASE_KEY: &str = "ALCHITRY_APTABASE_KEY";
/// Optional environment variable overriding the Aptabase host URL (for self-hosted instances).
pub const ENV_APTABASE_HOST: &str = "ALCHITRY_APTABASE_HOST";
/// Environment variable (compile-time or runtime) providing the Sentry DSN.
pub const ENV_SENTRY_DSN: &str = "ALCHITRY_SENTRY_DSN";
/// Optional environment variable specifying the release channel (controls Sentry's
/// environment and marks Aptabase events as debug traffic for non-release channels like `"dev"`).
pub const ENV_RELEASE_CHANNEL: &str = "ALCHITRY_RELEASE_CHANNEL";
/// Optional environment variable overriding the displayed/reported application version
/// (e.g. `"2.1.0.42"` for nightly builds packaged with Conveyor).
pub const ENV_APP_VERSION: &str = "ALCHITRY_APP_VERSION";
/// Optional environment variable recording the UTC build date (e.g. `"2026-12-28"`).
pub const ENV_BUILD_DATE: &str = "ALCHITRY_BUILD_DATE";

/// Combined configuration for Aptabase analytics and Sentry crash reporting.
#[derive(Clone, Debug)]
pub struct TelemetryConfig {
    /// Application identifier used in Sentry release names (e.g. `"alchitry-labs"`).
    pub app_name: String,
    /// Application version reported to both Aptabase and Sentry (e.g. `"2.1.0"`).
    pub app_version: String,
    /// Sentry environment name (defaults to `"debug"` or `"release"`).
    pub environment: Option<String>,
    /// Aptabase App Key (`A-US-...`, `A-EU-...`, `A-DEV-...`, `A-SH-...`).
    pub aptabase_key: Option<String>,
    /// Optional Aptabase host override (e.g. for self-hosted deployments).
    pub aptabase_host: Option<String>,
    /// Sentry DSN for crash and error reporting.
    pub sentry_dsn: Option<String>,
    /// Whether the user has consented to anonymous usage analytics.
    pub analytics_enabled: bool,
    /// Whether the user has consented to crash reporting.
    pub crash_reporting_enabled: bool,
    /// Marks Aptabase events as debug traffic.
    pub is_debug: bool,
}

/// Returns the configured release channel from runtime or compile-time
/// `ALCHITRY_RELEASE_CHANNEL`, if set and non-empty.
pub fn release_channel() -> Option<String> {
    runtime_or_compile_env(ENV_RELEASE_CHANNEL, option_env!("ALCHITRY_RELEASE_CHANNEL"))
}

/// Returns the effective application version, preferring runtime or compile-time
/// `ALCHITRY_APP_VERSION` when set and non-empty, otherwise falling back to `default`.
pub fn app_version(default: &str) -> String {
    runtime_or_compile_env(ENV_APP_VERSION, option_env!("ALCHITRY_APP_VERSION"))
        .unwrap_or_else(|| default.to_owned())
}

/// Returns the configured build date (e.g. `"2026-12-28"`) from runtime or
/// compile-time `ALCHITRY_BUILD_DATE`, if set and non-empty.
pub fn build_date() -> Option<String> {
    runtime_or_compile_env(ENV_BUILD_DATE, option_env!("ALCHITRY_BUILD_DATE"))
}

impl TelemetryConfig {
    /// Builds a configuration by checking runtime environment variables first,
    /// falling back to compile-time environment variables embedded at build time.
    pub fn from_env(app_name: impl Into<String>, app_version: impl Into<String>) -> Self {
        let channel = release_channel().map(|value| value.to_ascii_lowercase());
        let is_debug = is_debug_channel(channel.as_deref(), cfg!(debug_assertions));
        let environment =
            channel.or_else(|| Some(if is_debug { "debug" } else { "release" }.to_owned()));

        Self {
            app_name: app_name.into(),
            app_version: app_version.into(),
            environment,
            aptabase_key: runtime_or_compile_env(
                ENV_APTABASE_KEY,
                option_env!("ALCHITRY_APTABASE_KEY"),
            ),
            aptabase_host: runtime_or_compile_env(
                ENV_APTABASE_HOST,
                option_env!("ALCHITRY_APTABASE_HOST"),
            ),
            sentry_dsn: runtime_or_compile_env(ENV_SENTRY_DSN, option_env!("ALCHITRY_SENTRY_DSN")),
            analytics_enabled: false,
            crash_reporting_enabled: false,
            is_debug,
        }
    }

    /// Sets whether anonymous usage analytics are enabled.
    pub fn with_analytics_enabled(mut self, enabled: bool) -> Self {
        self.analytics_enabled = enabled;
        self
    }

    /// Sets whether Sentry crash reporting is enabled.
    pub fn with_crash_reporting_enabled(mut self, enabled: bool) -> Self {
        self.crash_reporting_enabled = enabled;
        self
    }
}

fn is_debug_channel(channel: Option<&str>, debug_assertions: bool) -> bool {
    match channel.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => !matches!(
            value.to_ascii_lowercase().as_str(),
            "stable" | "beta" | "nightly" | "release" | "production" | "prod"
        ),
        None => debug_assertions,
    }
}

fn channel_qualified_version(app_version: &str, environment: Option<&str>) -> String {
    let Some(env) = environment.map(str::trim).filter(|value| !value.is_empty()) else {
        return app_version.to_owned();
    };
    let lower_env = env.to_ascii_lowercase();
    if matches!(
        lower_env.as_str(),
        "stable" | "release" | "production" | "prod"
    ) {
        return app_version.to_owned();
    }
    let suffix = format!("-{lower_env}");
    if app_version.to_ascii_lowercase().ends_with(&suffix) {
        app_version.to_owned()
    } else {
        format!("{app_version}{suffix}")
    }
}

fn runtime_or_compile_env(var: &str, compile_time: Option<&'static str>) -> Option<String> {
    std::env::var(var)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            compile_time
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
}

static GLOBAL_ANALYTICS: OnceLock<Mutex<Option<std::sync::Arc<AptabaseClient>>>> = OnceLock::new();

fn global_analytics_slot() -> &'static Mutex<Option<std::sync::Arc<AptabaseClient>>> {
    GLOBAL_ANALYTICS.get_or_init(|| Mutex::new(None))
}

/// Guard returned by [`init`]. Dropping it flushes queued analytics events and
/// shuts down the Sentry client cleanly.
pub struct TelemetryGuard {
    _crash_guard: CrashGuard,
    client: std::sync::Arc<AptabaseClient>,
    shutdown_timeout: Duration,
}

impl Drop for TelemetryGuard {
    fn drop(&mut self) {
        let should_shutdown = if let Ok(mut slot) = global_analytics_slot().lock() {
            if slot
                .as_ref()
                .is_some_and(|current| std::sync::Arc::ptr_eq(current, &self.client))
            {
                slot.take();
                true
            } else {
                false
            }
        } else {
            false
        };
        if should_shutdown {
            self.client.shutdown_ref(self.shutdown_timeout);
        }
    }
}

/// Initializes process-wide Aptabase analytics and Sentry crash reporting.
///
/// Hold the returned [`TelemetryGuard`] in `main()` until exit.
pub fn init(config: TelemetryConfig) -> TelemetryGuard {
    let qualified_version =
        channel_qualified_version(&config.app_version, config.environment.as_deref());
    let release = format!("{}@{}", config.app_name, qualified_version);
    let crash_guard = crash::init_crash_reporting(CrashConfig {
        dsn: config.sentry_dsn,
        release: Some(release),
        environment: config.environment,
        enabled: config.crash_reporting_enabled,
    });

    let client = std::sync::Arc::new(
        config
            .aptabase_key
            .map(|key| key.trim().to_owned())
            .filter(|key| !key.is_empty())
            .map(|app_key| {
                let mut aptabase = AptabaseConfig::new(app_key, qualified_version.clone())
                    .with_enabled(config.analytics_enabled)
                    .with_debug(config.is_debug);
                if let Some(host) = config.aptabase_host {
                    aptabase = aptabase.with_host(host);
                }
                AptabaseClient::new(aptabase)
            })
            .unwrap_or_else(AptabaseClient::disabled),
    );

    let previous = global_analytics_slot()
        .lock()
        .ok()
        .and_then(|mut slot| slot.replace(std::sync::Arc::clone(&client)));
    if let Some(previous) = previous {
        previous.shutdown_ref(Duration::from_millis(250));
    }

    TelemetryGuard {
        _crash_guard: crash_guard,
        client,
        shutdown_timeout: Duration::from_secs(2),
    }
}

/// Returns `true` if either an Aptabase key or a Sentry DSN is configured.
pub fn is_configured() -> bool {
    let analytics_configured = global_analytics_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|client| client.is_configured()))
        .unwrap_or(false);
    analytics_configured || crash::is_configured()
}

/// Dynamically enables or disables Aptabase analytics reporting.
pub fn set_analytics_enabled(enabled: bool) {
    let client = global_analytics_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    if let Some(client) = client {
        client.set_enabled(enabled);
    }
}

/// Returns `true` when Aptabase analytics are both configured and opted in.
pub fn is_analytics_enabled() -> bool {
    global_analytics_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|client| client.is_enabled()))
        .unwrap_or(false)
}

/// Dynamically enables or disables Sentry crash reporting.
pub fn set_crash_reporting_enabled(enabled: bool) {
    crash::set_crash_reporting_enabled(enabled);
}

/// Returns `true` when Sentry crash reporting is opted in.
pub fn is_crash_reporting_enabled() -> bool {
    crash::is_crash_reporting_enabled()
}

/// Starts a new Aptabase session identifier.
pub fn new_session() {
    let client = global_analytics_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    if let Some(client) = client {
        client.new_session();
    }
}

/// Tracks an Aptabase event with no custom properties.
pub fn track(event_name: impl Into<String>) {
    track_event(event_name, Props::new());
}

/// Tracks an Aptabase event with custom properties.
///
/// This is non-blocking and silently no-ops when analytics are disabled or unconfigured.
pub fn track_event(event_name: impl Into<String>, props: Props) {
    let client = global_analytics_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    if let Some(client) = client {
        client.track_event(event_name, props);
    }
}

/// Flushes any queued Aptabase events, waiting up to 2 seconds.
pub fn flush() {
    let client = global_analytics_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.clone());
    if let Some(client) = client {
        client.flush(Duration::from_secs(2));
    }
}

/// Captures a message in Sentry when crash reporting is enabled.
pub fn capture_message(message: &str, level: Level) {
    crash::capture_message(message, level);
}

/// Captures an error in Sentry when crash reporting is enabled.
pub fn capture_error(error: &(dyn Error + 'static)) {
    crash::capture_error(error);
}

/// Records a Sentry breadcrumb to provide context if a crash occurs later.
pub fn add_breadcrumb(category: &str, message: impl Into<String>) {
    crash::add_breadcrumb(category, message);
}

#[cfg(test)]
pub(crate) static GLOBAL_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::mpsc,
        thread,
        time::Duration,
    };

    use serde_json::Value;

    use super::{
        ENV_APP_VERSION, ENV_APTABASE_HOST, ENV_APTABASE_KEY, ENV_BUILD_DATE, ENV_RELEASE_CHANNEL,
        ENV_SENTRY_DSN, GLOBAL_TEST_LOCK, Level, Props, TelemetryConfig, app_version, build_date,
        capture_message, channel_qualified_version, flush, init, is_analytics_enabled,
        is_configured, is_crash_reporting_enabled, is_debug_channel, new_session,
        runtime_or_compile_env, set_analytics_enabled, set_crash_reporting_enabled, track,
    };

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<String>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: Option<&str>) -> Self {
            let previous = std::env::var(key).ok();
            // SAFETY: callers hold GLOBAL_TEST_LOCK so no concurrent env access happens in tests.
            unsafe {
                match value {
                    Some(val) => std::env::set_var(key, val),
                    None => std::env::remove_var(key),
                }
            }
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            // SAFETY: callers hold GLOBAL_TEST_LOCK so no concurrent env access happens in tests.
            unsafe {
                match &self.previous {
                    Some(val) => std::env::set_var(self.key, val),
                    None => std::env::remove_var(self.key),
                }
            }
        }
    }

    fn spawn_aptabase_collector(
        expected: usize,
    ) -> (
        std::net::SocketAddr,
        mpsc::Receiver<Value>,
        thread::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            for _ in 0..expected {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = trimmed.split_once(':')
                        && name.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_length = value.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_length];
                reader.read_exact(&mut body).unwrap();
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let json: Value = serde_json::from_slice(&body).unwrap();
                tx.send(json).unwrap();
            }
        });
        (addr, rx, handle)
    }

    fn spawn_sentry_collector() -> (
        std::net::SocketAddr,
        mpsc::Receiver<String>,
        thread::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((name, value)) = trimmed.split_once(':')
                    && name.trim().eq_ignore_ascii_case("content-length")
                {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
            tx.send(String::from_utf8_lossy(&body).into_owned())
                .unwrap();
        });
        (addr, rx, handle)
    }

    #[test]
    fn release_channel_controls_debug_flag() {
        assert!(!is_debug_channel(Some("stable"), true));
        assert!(!is_debug_channel(Some("beta"), false));
        assert!(!is_debug_channel(Some("nightly"), false));
        assert!(!is_debug_channel(Some("NIGHTLY"), true));
        assert!(!is_debug_channel(Some("RELEASE"), true));
        assert!(!is_debug_channel(Some("production"), false));
        assert!(!is_debug_channel(Some("prod"), true));
        assert!(!is_debug_channel(Some("  PROD  "), true));
        assert!(is_debug_channel(Some("dev"), false));
        assert!(is_debug_channel(Some("debug"), false));
        assert!(is_debug_channel(Some("local"), false));
        assert!(is_debug_channel(None, true));
        assert!(!is_debug_channel(None, false));
        assert!(is_debug_channel(Some("   "), true));
        assert!(!is_debug_channel(Some(""), false));
    }

    #[test]
    fn channel_qualified_version_appends_non_stable_environment_suffix() {
        assert_eq!(
            channel_qualified_version("2.1.0", Some("beta")),
            "2.1.0-beta"
        );
        assert_eq!(
            channel_qualified_version("2.1.0", Some(" BETA ")),
            "2.1.0-beta"
        );
        assert_eq!(
            channel_qualified_version("2.1.0.42", Some("nightly")),
            "2.1.0.42-nightly"
        );
        assert_eq!(
            channel_qualified_version("2.1.0.42-nightly", Some("nightly")),
            "2.1.0.42-nightly"
        );
        assert_eq!(
            channel_qualified_version("2.1.0-beta", Some("beta")),
            "2.1.0-beta"
        );
        assert_eq!(
            channel_qualified_version("2.1.0-BETA", Some("beta")),
            "2.1.0-BETA"
        );
        assert_eq!(channel_qualified_version("2.1.0", Some("dev")), "2.1.0-dev");
        assert_eq!(
            channel_qualified_version("2.1.0", Some("debug")),
            "2.1.0-debug"
        );
        assert_eq!(
            channel_qualified_version("2.1.0-dev", Some("dev")),
            "2.1.0-dev"
        );
        assert_eq!(channel_qualified_version("2.1.0", Some("stable")), "2.1.0");
        assert_eq!(channel_qualified_version("2.1.0", Some("release")), "2.1.0");
        assert_eq!(
            channel_qualified_version("2.1.0", Some("production")),
            "2.1.0"
        );
        assert_eq!(channel_qualified_version("2.1.0", Some("prod")), "2.1.0");
        assert_eq!(
            channel_qualified_version("2.1.0", Some("  PROD  ")),
            "2.1.0"
        );
        assert_eq!(channel_qualified_version("2.1.0", Some("   ")), "2.1.0");
        assert_eq!(channel_qualified_version("2.1.0", None), "2.1.0");
    }

    #[test]
    fn app_version_and_build_date_use_env_override_when_non_blank() {
        let _lock = GLOBAL_TEST_LOCK.lock().unwrap();
        let _unset_ver = EnvVarGuard::set(ENV_APP_VERSION, None);
        let _unset_date = EnvVarGuard::set(ENV_BUILD_DATE, None);
        assert_eq!(app_version("2.1.0"), "2.1.0");
        assert_eq!(build_date(), None);

        let _blank_ver = EnvVarGuard::set(ENV_APP_VERSION, Some("   "));
        let _blank_date = EnvVarGuard::set(ENV_BUILD_DATE, Some("   "));
        assert_eq!(app_version("2.1.0"), "2.1.0");
        assert_eq!(build_date(), None);

        let _override_ver = EnvVarGuard::set(ENV_APP_VERSION, Some(" 2.1.0.42 "));
        let _override_date = EnvVarGuard::set(ENV_BUILD_DATE, Some(" 2026-12-28 "));
        assert_eq!(app_version("2.1.0"), "2.1.0.42");
        assert_eq!(build_date().as_deref(), Some("2026-12-28"));
    }

    #[test]
    fn runtime_or_compile_env_prefers_non_blank_runtime_then_compile_time() {
        let _lock = GLOBAL_TEST_LOCK.lock().unwrap();
        const TEST_VAR: &str = "ALCHITRY_ANALYTICS_TEST_RUNTIME_ENV";

        let _unset = EnvVarGuard::set(TEST_VAR, None);
        assert_eq!(
            runtime_or_compile_env(TEST_VAR, Some("  compiled  ")),
            Some("compiled".to_owned())
        );
        assert_eq!(runtime_or_compile_env(TEST_VAR, Some("   ")), None);
        assert_eq!(runtime_or_compile_env(TEST_VAR, None), None);

        let _blank = EnvVarGuard::set(TEST_VAR, Some("   "));
        assert_eq!(
            runtime_or_compile_env(TEST_VAR, Some("compiled")),
            Some("compiled".to_owned())
        );

        let _runtime = EnvVarGuard::set(TEST_VAR, Some("runtime-val"));
        assert_eq!(
            runtime_or_compile_env(TEST_VAR, Some("compiled")),
            Some("runtime-val".to_owned())
        );
    }

    #[test]
    fn telemetry_config_builder_and_from_env_populate_fields() {
        let _lock = GLOBAL_TEST_LOCK.lock().unwrap();
        let _k = EnvVarGuard::set(ENV_APTABASE_KEY, Some("A-DEV-111111"));
        let _h = EnvVarGuard::set(ENV_APTABASE_HOST, Some("http://localhost:9999"));
        let _d = EnvVarGuard::set(ENV_SENTRY_DSN, Some("http://pub@localhost:9999/1"));
        let _c = EnvVarGuard::set(ENV_RELEASE_CHANNEL, Some("beta"));

        let cfg = TelemetryConfig::from_env("alchitry-cli", "2.1.0")
            .with_analytics_enabled(true)
            .with_crash_reporting_enabled(true);

        assert_eq!(cfg.app_name, "alchitry-cli");
        assert_eq!(cfg.app_version, "2.1.0");
        assert_eq!(cfg.environment.as_deref(), Some("beta"));
        assert_eq!(cfg.aptabase_key.as_deref(), Some("A-DEV-111111"));
        assert_eq!(cfg.aptabase_host.as_deref(), Some("http://localhost:9999"));
        assert_eq!(
            cfg.sentry_dsn.as_deref(),
            Some("http://pub@localhost:9999/1")
        );
        assert!(cfg.analytics_enabled);
        assert!(cfg.crash_reporting_enabled);
        assert!(!cfg.is_debug);
    }

    #[test]
    fn nightly_channel_tags_both_aptabase_and_sentry_with_nightly_version() {
        let _lock = GLOBAL_TEST_LOCK.lock().unwrap();
        let (aptabase_addr, aptabase_rx, aptabase_server) = spawn_aptabase_collector(1);
        let (sentry_addr, sentry_rx, sentry_server) = spawn_sentry_collector();

        let _k = EnvVarGuard::set(ENV_APTABASE_KEY, Some("A-DEV-111111"));
        let _h = EnvVarGuard::set(ENV_APTABASE_HOST, Some(&format!("http://{aptabase_addr}")));
        let _d = EnvVarGuard::set(ENV_SENTRY_DSN, Some(&format!("http://pub@{sentry_addr}/1")));
        let _c = EnvVarGuard::set(ENV_RELEASE_CHANNEL, Some("NIGHTLY"));
        let _v = EnvVarGuard::set(ENV_APP_VERSION, Some("2.1.0.42"));

        let cfg = TelemetryConfig::from_env("alchitry-labs", app_version("2.1.0"))
            .with_analytics_enabled(true)
            .with_crash_reporting_enabled(true);

        assert_eq!(cfg.environment.as_deref(), Some("nightly"));
        assert!(!cfg.is_debug);

        let guard = init(cfg);
        track("nightly_boot");
        capture_message("nightly crash check", Level::Error);
        flush();
        drop(guard);

        aptabase_server.join().unwrap();
        sentry_server.join().unwrap();

        let batch = aptabase_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(batch[0]["systemProps"]["appVersion"], "2.1.0.42-nightly");
        assert_eq!(batch[0]["systemProps"]["isDebug"], false);

        let sentry_body = sentry_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            sentry_body.contains("\"release\":\"alchitry-labs@2.1.0.42-nightly\""),
            "unexpected Sentry envelope: {sentry_body}"
        );
        assert!(
            sentry_body.contains("\"environment\":\"nightly\""),
            "unexpected Sentry envelope: {sentry_body}"
        );
    }

    #[test]
    fn init_lifecycle_tracks_flushes_rotates_session_and_resets_on_drop() {
        let _lock = GLOBAL_TEST_LOCK.lock().unwrap();
        let (addr, rx, server) = spawn_aptabase_collector(2);

        let guard = init(TelemetryConfig {
            app_name: "alchitry-test".to_owned(),
            app_version: "2.1.0".to_owned(),
            environment: Some("dev".to_owned()),
            aptabase_key: Some("A-DEV-123456".to_owned()),
            aptabase_host: Some(format!("http://{addr}")),
            sentry_dsn: None,
            analytics_enabled: false,
            crash_reporting_enabled: false,
            is_debug: true,
        });

        assert!(is_configured());
        assert!(!is_analytics_enabled());
        assert!(!is_crash_reporting_enabled());

        // Disabled -> dropped.
        track("ignored");
        flush();

        set_analytics_enabled(true);
        set_crash_reporting_enabled(true);
        assert!(is_analytics_enabled());
        assert!(is_crash_reporting_enabled());

        track("first_global");
        flush();

        new_session();
        track("second_global");
        drop(guard);
        server.join().unwrap();

        assert!(!is_configured());
        assert!(!is_analytics_enabled());

        let first = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let second = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(first[0]["eventName"], "first_global");
        assert_eq!(first[0]["systemProps"]["appVersion"], "2.1.0-dev");
        assert_eq!(second[0]["eventName"], "second_global");
        assert_ne!(
            first[0]["sessionId"].as_str(),
            second[0]["sessionId"].as_str()
        );
    }

    #[test]
    fn init_with_blank_aptabase_key_stays_unconfigured_and_reinit_replaces_previous() {
        let _lock = GLOBAL_TEST_LOCK.lock().unwrap();
        let blank_guard = init(TelemetryConfig {
            app_name: "alchitry-test".to_owned(),
            app_version: "2.1.0".to_owned(),
            environment: Some("stable".to_owned()),
            aptabase_key: Some("   ".to_owned()),
            aptabase_host: None,
            sentry_dsn: None,
            analytics_enabled: true,
            crash_reporting_enabled: false,
            is_debug: false,
        });
        assert!(!is_configured());
        assert!(!is_analytics_enabled());
        track("noop");
        flush();

        // Re-initializing while a previous guard is still alive replaces the global client cleanly.
        let (addr, rx, server) = spawn_aptabase_collector(1);
        let active_guard = init(TelemetryConfig {
            app_name: "alchitry-test".to_owned(),
            app_version: "2.1.0".to_owned(),
            environment: Some("stable".to_owned()),
            aptabase_key: Some("A-DEV-999999".to_owned()),
            aptabase_host: Some(format!("http://{addr}")),
            sentry_dsn: None,
            analytics_enabled: true,
            crash_reporting_enabled: false,
            is_debug: false,
        });
        assert!(is_configured());
        assert!(is_analytics_enabled());
        super::track_event("reinit_event", Props::new().with("ok", true));
        flush();

        drop(active_guard);
        drop(blank_guard);
        server.join().unwrap();

        let batch = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(batch[0]["eventName"], "reinit_event");
        assert_eq!(batch[0]["props"]["ok"], true);
        assert!(!is_configured());
    }
}
