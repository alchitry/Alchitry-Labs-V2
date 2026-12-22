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
/// Optional environment variable specifying the release channel / Sentry environment.
pub const ENV_RELEASE_CHANNEL: &str = "ALCHITRY_RELEASE_CHANNEL";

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

impl TelemetryConfig {
    /// Builds a configuration by checking runtime environment variables first,
    /// falling back to compile-time environment variables embedded at build time.
    pub fn from_env(app_name: impl Into<String>, app_version: impl Into<String>) -> Self {
        let is_debug = cfg!(debug_assertions);
        let environment =
            runtime_or_compile_env(ENV_RELEASE_CHANNEL, option_env!("ALCHITRY_RELEASE_CHANNEL"))
                .or_else(|| Some(if is_debug { "debug" } else { "release" }.to_owned()));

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

fn runtime_or_compile_env(var: &str, compile_time: Option<&'static str>) -> Option<String> {
    std::env::var(var)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            compile_time
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
}

static GLOBAL_ANALYTICS: OnceLock<Mutex<Option<AptabaseClient>>> = OnceLock::new();

fn global_analytics_slot() -> &'static Mutex<Option<AptabaseClient>> {
    GLOBAL_ANALYTICS.get_or_init(|| Mutex::new(None))
}

/// Guard returned by [`init`]. Dropping it flushes queued analytics events and
/// shuts down the Sentry client cleanly.
pub struct TelemetryGuard {
    _crash_guard: CrashGuard,
    shutdown_timeout: Duration,
}

impl Drop for TelemetryGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = global_analytics_slot().lock()
            && let Some(client) = slot.take()
        {
            client.shutdown(self.shutdown_timeout);
        }
    }
}

/// Initializes process-wide Aptabase analytics and Sentry crash reporting.
///
/// Hold the returned [`TelemetryGuard`] in `main()` until exit.
pub fn init(config: TelemetryConfig) -> TelemetryGuard {
    let release = format!("{}@{}", config.app_name, config.app_version);
    let crash_guard = crash::init_crash_reporting(CrashConfig {
        dsn: config.sentry_dsn,
        release: Some(release),
        environment: config.environment,
        enabled: config.crash_reporting_enabled,
    });

    let client = config
        .aptabase_key
        .map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty())
        .map(|app_key| {
            let mut aptabase = AptabaseConfig::new(app_key, config.app_version)
                .with_enabled(config.analytics_enabled)
                .with_debug(config.is_debug);
            if let Some(host) = config.aptabase_host {
                aptabase = aptabase.with_host(host);
            }
            AptabaseClient::new(aptabase)
        });

    if let Ok(mut slot) = global_analytics_slot().lock()
        && let Some(previous) = slot.replace(client.unwrap_or_else(AptabaseClient::disabled))
    {
        previous.shutdown(Duration::from_millis(250));
    }

    TelemetryGuard {
        _crash_guard: crash_guard,
        shutdown_timeout: Duration::from_secs(2),
    }
}

/// Returns `true` if either an Aptabase key or a Sentry DSN is configured.
pub fn is_configured() -> bool {
    let analytics_configured = global_analytics_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(AptabaseClient::is_configured))
        .unwrap_or(false);
    analytics_configured || crash::is_configured()
}

/// Dynamically enables or disables Aptabase analytics reporting.
pub fn set_analytics_enabled(enabled: bool) {
    if let Ok(slot) = global_analytics_slot().lock()
        && let Some(client) = slot.as_ref()
    {
        client.set_enabled(enabled);
    }
}

/// Returns `true` when Aptabase analytics are both configured and opted in.
pub fn is_analytics_enabled() -> bool {
    global_analytics_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(AptabaseClient::is_enabled))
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
    if let Ok(slot) = global_analytics_slot().lock()
        && let Some(client) = slot.as_ref()
    {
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
    if let Ok(slot) = global_analytics_slot().lock()
        && let Some(client) = slot.as_ref()
    {
        client.track_event(event_name, props);
    }
}

/// Flushes any queued Aptabase events, waiting up to 2 seconds.
pub fn flush() {
    if let Ok(slot) = global_analytics_slot().lock()
        && let Some(client) = slot.as_ref()
    {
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
