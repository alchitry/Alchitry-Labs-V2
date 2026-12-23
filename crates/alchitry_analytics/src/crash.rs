//! Sentry crash and error reporting wrapper with dynamic opt-in gating.

use std::{
    borrow::Cow,
    error::Error,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

static CRASH_REPORTING_CONFIGURED: AtomicBool = AtomicBool::new(false);
static CRASH_REPORTING_ENABLED: AtomicBool = AtomicBool::new(false);
static CRASH_REPORTING_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Severity level for manually captured Sentry messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Debug,
    Info,
    Warning,
    Error,
    Fatal,
}

impl From<Level> for sentry::Level {
    fn from(level: Level) -> Self {
        match level {
            Level::Debug => Self::Debug,
            Level::Info => Self::Info,
            Level::Warning => Self::Warning,
            Level::Error => Self::Error,
            Level::Fatal => Self::Fatal,
        }
    }
}

/// Configuration for Sentry crash reporting.
#[derive(Clone, Debug, Default)]
pub struct CrashConfig {
    pub dsn: Option<String>,
    pub release: Option<String>,
    pub environment: Option<String>,
    pub enabled: bool,
}

/// Guard keeping the Sentry client active until dropped.
pub struct CrashGuard {
    _guard: Option<sentry::ClientInitGuard>,
    generation: u64,
}

impl Drop for CrashGuard {
    fn drop(&mut self) {
        if self._guard.is_some()
            && CRASH_REPORTING_GENERATION.load(Ordering::Relaxed) == self.generation
        {
            CRASH_REPORTING_CONFIGURED.store(false, Ordering::Relaxed);
        }
    }
}

/// Initializes Sentry crash reporting.
///
/// When `config.dsn` is `None` or blank, no Sentry client is started and the
/// returned guard is a no-op. Otherwise Sentry is initialized with
/// `send_default_pii = false`, `auto_session_tracking = false`, and a
/// `before_send` filter that drops all events whenever crash reporting is
/// disabled via [`set_crash_reporting_enabled`].
pub fn init_crash_reporting(config: CrashConfig) -> CrashGuard {
    let generation = CRASH_REPORTING_GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    CRASH_REPORTING_ENABLED.store(config.enabled, Ordering::Relaxed);

    let dsn = config
        .dsn
        .as_deref()
        .map(str::trim)
        .filter(|dsn| !dsn.is_empty());

    let Some(dsn) = dsn else {
        CRASH_REPORTING_CONFIGURED.store(false, Ordering::Relaxed);
        return CrashGuard {
            _guard: None,
            generation,
        };
    };

    let Ok(Some(parsed_dsn)) = sentry::IntoDsn::into_dsn(dsn) else {
        CRASH_REPORTING_CONFIGURED.store(false, Ordering::Relaxed);
        return CrashGuard {
            _guard: None,
            generation,
        };
    };

    let mut options = sentry::ClientOptions::default();
    options.dsn = Some(parsed_dsn);
    options.release = config.release.map(Cow::Owned);
    options.environment = config.environment.map(Cow::Owned);
    options.send_default_pii = false;
    options.attach_stacktrace = true;
    options.auto_session_tracking = false;
    options.before_send = Some(Arc::new(|event| {
        if is_crash_reporting_enabled() {
            Some(event)
        } else {
            None
        }
    }));

    let guard = sentry::init(options);
    let configured = guard.is_enabled();
    CRASH_REPORTING_CONFIGURED.store(configured, Ordering::Relaxed);

    CrashGuard {
        _guard: configured.then_some(guard),
        generation,
    }
}

/// Returns `true` if a valid Sentry DSN was configured during initialization.
pub fn is_configured() -> bool {
    CRASH_REPORTING_CONFIGURED.load(Ordering::Relaxed)
}

/// Dynamically enables or disables sending crash reports to Sentry.
pub fn set_crash_reporting_enabled(enabled: bool) {
    CRASH_REPORTING_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Returns `true` when the user has opted into crash reporting.
pub fn is_crash_reporting_enabled() -> bool {
    CRASH_REPORTING_ENABLED.load(Ordering::Relaxed)
}

/// Captures a message in Sentry if crash reporting is enabled.
pub fn capture_message(message: &str, level: Level) {
    if !is_crash_reporting_enabled() {
        return;
    }
    sentry::capture_message(message, level.into());
}

/// Captures a Rust error in Sentry if crash reporting is enabled.
pub fn capture_error(error: &(dyn Error + 'static)) {
    if !is_crash_reporting_enabled() {
        return;
    }
    sentry::capture_error(error);
}

/// Adds a navigation/action breadcrumb to Sentry's current scope.
pub fn add_breadcrumb(category: &str, message: impl Into<String>) {
    if !is_crash_reporting_enabled() {
        return;
    }
    sentry::add_breadcrumb(sentry::Breadcrumb {
        category: Some(category.to_owned()),
        message: Some(message.into()),
        level: sentry::Level::Info,
        ..Default::default()
    });
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, BufRead, BufReader, Read, Write},
        net::{SocketAddr, TcpListener},
        sync::mpsc,
        thread,
        time::Duration,
    };

    use super::{
        CrashConfig, Level, add_breadcrumb, capture_error, capture_message, init_crash_reporting,
        is_configured, is_crash_reporting_enabled, set_crash_reporting_enabled,
    };
    use crate::GLOBAL_TEST_LOCK;

    fn spawn_sentry_server() -> (
        SocketAddr,
        mpsc::Receiver<(String, String)>,
        thread::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (req_tx, req_rx) = mpsc::channel();

        let server = thread::spawn(move || {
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
            req_tx
                .send((request_line, String::from_utf8_lossy(&body).into_owned()))
                .unwrap();
        });

        (addr, req_rx, server)
    }

    #[test]
    fn level_converts_all_variants_to_sentry_level() {
        assert_eq!(sentry::Level::from(Level::Debug), sentry::Level::Debug);
        assert_eq!(sentry::Level::from(Level::Info), sentry::Level::Info);
        assert_eq!(sentry::Level::from(Level::Warning), sentry::Level::Warning);
        assert_eq!(sentry::Level::from(Level::Error), sentry::Level::Error);
        assert_eq!(sentry::Level::from(Level::Fatal), sentry::Level::Fatal);
    }

    #[test]
    fn none_blank_and_invalid_dsn_do_not_configure_sentry() {
        let _lock = GLOBAL_TEST_LOCK.lock().unwrap();

        for dsn in [
            None,
            Some("   ".to_owned()),
            Some("not-a-valid-dsn".to_owned()),
        ] {
            let guard = init_crash_reporting(CrashConfig {
                dsn,
                release: Some("alchitry-labs@2.1.0".to_owned()),
                environment: Some("test".to_owned()),
                enabled: false,
            });
            assert!(!is_configured());
            assert!(!is_crash_reporting_enabled());

            set_crash_reporting_enabled(true);
            assert!(is_crash_reporting_enabled());
            add_breadcrumb("test", "noop breadcrumb without client");
            capture_message("noop message without client", Level::Info);
            capture_error(&io::Error::other("noop error without client"));

            set_crash_reporting_enabled(false);
            assert!(!is_crash_reporting_enabled());
            drop(guard);
        }
    }

    #[test]
    fn sentry_gates_delivery_on_dynamic_enabled_toggle_and_resets_configured_on_drop() {
        let _lock = GLOBAL_TEST_LOCK.lock().unwrap();
        let (addr, req_rx, server) = spawn_sentry_server();

        let guard = init_crash_reporting(CrashConfig {
            dsn: Some(format!("http://public@{addr}/1")),
            release: Some("alchitry-labs@2.1.0".to_owned()),
            environment: Some("test".to_owned()),
            enabled: false,
        });
        assert!(is_configured());
        assert!(!is_crash_reporting_enabled());

        // Must be dropped by before_send while disabled.
        sentry::capture_message("should not be sent", sentry::Level::Error);

        // Enabling dynamically allows the next event through.
        set_crash_reporting_enabled(true);
        add_breadcrumb("workflow", "opened project");
        capture_message("delivered test error", Level::Error);

        drop(guard);
        assert!(!is_configured());
        server.join().unwrap();

        let (request_line, body) = req_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(request_line.starts_with("POST /api/1/envelope/ HTTP/"));
        assert!(body.contains("delivered test error"));
        assert!(!body.contains("should not be sent"));
        assert!(body.contains("opened project"));
    }

    #[test]
    fn capture_error_respects_enabled_flag_and_delivers_error_payload() {
        let _lock = GLOBAL_TEST_LOCK.lock().unwrap();
        let (addr, req_rx, server) = spawn_sentry_server();

        let guard = init_crash_reporting(CrashConfig {
            dsn: Some(format!("http://public@{addr}/1")),
            release: Some("alchitry-labs@2.1.0".to_owned()),
            environment: Some("test".to_owned()),
            enabled: false,
        });
        assert!(is_configured());

        // Disabled -> dropped.
        capture_error(&io::Error::other("suppressed error"));

        // Enabled -> delivered.
        set_crash_reporting_enabled(true);
        capture_error(&io::Error::other("delivered io failure"));

        drop(guard);
        assert!(!is_configured());
        server.join().unwrap();

        let (_request_line, body) = req_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(body.contains("delivered io failure"));
        assert!(!body.contains("suppressed error"));
    }
}
