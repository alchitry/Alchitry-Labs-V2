//! Non-blocking Aptabase event client.

use std::{
    collections::{BTreeMap, hash_map::RandomState},
    hash::BuildHasher,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const DEFAULT_US_HOST: &str = "https://us.aptabase.com";
const DEFAULT_EU_HOST: &str = "https://eu.aptabase.com";
const DEFAULT_DEV_HOST: &str = "http://localhost:3000";
const MAX_BATCH_SIZE: usize = 25;
const QUEUE_CAPACITY: usize = 128;
const SESSION_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Resolves the Aptabase API host from the prefix of an App Key.
pub fn host_for_app_key(app_key: &str) -> &'static str {
    let mut parts = app_key.split('-');
    let _prefix = parts.next();
    match parts.next() {
        Some("EU") => DEFAULT_EU_HOST,
        Some("US") => DEFAULT_US_HOST,
        Some("DEV") => DEFAULT_DEV_HOST,
        _ => DEFAULT_US_HOST,
    }
}

/// Configuration for an [`AptabaseClient`].
#[derive(Clone, Debug)]
pub struct AptabaseConfig {
    pub app_key: String,
    pub host: Option<String>,
    pub app_version: String,
    pub sdk_version: String,
    pub is_debug: bool,
    pub enabled: bool,
    pub request_timeout: Duration,
}

impl AptabaseConfig {
    pub fn new(app_key: impl Into<String>, app_version: impl Into<String>) -> Self {
        Self {
            app_key: app_key.into(),
            host: None,
            app_version: app_version.into(),
            sdk_version: format!("alchitry-labs-rust@{}", env!("CARGO_PKG_VERSION")),
            is_debug: cfg!(debug_assertions),
            enabled: false,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }

    pub fn with_host(mut self, host: impl Into<String>) -> Self {
        let host = host.into();
        let trimmed = host.trim().trim_end_matches('/').to_owned();
        if !trimmed.is_empty() {
            self.host = Some(trimmed);
        }
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn with_debug(mut self, is_debug: bool) -> Self {
        self.is_debug = is_debug;
        self
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Returns the full `/api/v0/events` endpoint URL.
    pub fn endpoint_url(&self) -> String {
        let base = self
            .host
            .as_deref()
            .unwrap_or_else(|| host_for_app_key(&self.app_key))
            .trim_end_matches('/');
        format!("{base}/api/v0/events")
    }
}

/// Property value attached to an Aptabase event.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum PropValue {
    String(String),
    Int(i64),
    Uint(u64),
    Float(f64),
    Bool(bool),
}

impl From<&str> for PropValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<String> for PropValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<i32> for PropValue {
    fn from(value: i32) -> Self {
        Self::Int(i64::from(value))
    }
}

impl From<i64> for PropValue {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<u32> for PropValue {
    fn from(value: u32) -> Self {
        Self::Uint(u64::from(value))
    }
}

impl From<u64> for PropValue {
    fn from(value: u64) -> Self {
        Self::Uint(value)
    }
}

impl From<usize> for PropValue {
    fn from(value: usize) -> Self {
        Self::Uint(value as u64)
    }
}

impl From<f32> for PropValue {
    fn from(value: f32) -> Self {
        Self::Float(f64::from(value))
    }
}

impl From<f64> for PropValue {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl From<bool> for PropValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

/// Key-value properties attached to an Aptabase event.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Props(BTreeMap<String, PropValue>);

impl Props {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, key: impl Into<String>, value: impl Into<PropValue>) -> Self {
        self.0.insert(key.into(), value.into());
        self
    }

    pub fn with_opt<V: Into<PropValue>>(
        mut self,
        key: impl Into<String>,
        value: Option<V>,
    ) -> Self {
        if let Some(value) = value {
            self.0.insert(key.into(), value.into());
        }
        self
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// System metadata included on every Aptabase event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemProps {
    pub os_name: String,
    pub os_version: String,
    pub locale: String,
    pub app_version: String,
    pub sdk_version: String,
    pub is_debug: bool,
}

impl SystemProps {
    pub fn detect(app_version: String, sdk_version: String, is_debug: bool) -> Self {
        Self {
            os_name: detect_os_name().to_owned(),
            os_version: detect_os_version(),
            locale: sys_locale::get_locale().unwrap_or_else(|| "en-US".to_owned()),
            app_version,
            sdk_version,
            is_debug,
        }
    }
}

/// A single Aptabase analytics event payload.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    pub timestamp: String,
    pub session_id: String,
    pub event_name: String,
    pub system_props: SystemProps,
    pub props: Props,
}

struct SessionState {
    id: String,
    last_touched: Instant,
}

impl SessionState {
    fn new() -> Self {
        Self {
            id: generate_session_id(),
            last_touched: Instant::now(),
        }
    }

    fn current_id(&mut self) -> String {
        let now = Instant::now();
        if now.duration_since(self.last_touched) > SESSION_TIMEOUT {
            self.id = generate_session_id();
        }
        self.last_touched = now;
        self.id.clone()
    }

    fn rotate(&mut self) {
        self.id = generate_session_id();
        self.last_touched = Instant::now();
    }
}

enum WorkerCommand {
    Track(Box<Event>),
    Flush(SyncSender<()>),
    Shutdown(SyncSender<()>),
}

struct ActiveWorker {
    sender: SyncSender<WorkerCommand>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

/// Thread-safe, non-blocking Aptabase analytics client.
pub struct AptabaseClient {
    configured: bool,
    enabled: Arc<AtomicBool>,
    system_props: SystemProps,
    session: Mutex<SessionState>,
    worker: Option<ActiveWorker>,
}

impl AptabaseClient {
    /// Creates an inert client that never spawns a background thread or sends network requests.
    pub fn disabled() -> Self {
        Self {
            configured: false,
            enabled: Arc::new(AtomicBool::new(false)),
            system_props: SystemProps::detect(
                env!("CARGO_PKG_VERSION").to_owned(),
                format!("alchitry-labs-rust@{}", env!("CARGO_PKG_VERSION")),
                cfg!(debug_assertions),
            ),
            session: Mutex::new(SessionState::new()),
            worker: None,
        }
    }

    /// Creates a configured Aptabase client backed by a single background worker thread.
    pub fn new(config: AptabaseConfig) -> Self {
        if config.app_key.trim().is_empty() {
            return Self::disabled();
        }

        let endpoint = config.endpoint_url();
        let app_key = config.app_key.trim().to_owned();
        let request_timeout = config.request_timeout;
        let system_props =
            SystemProps::detect(config.app_version, config.sdk_version, config.is_debug);
        let enabled = Arc::new(AtomicBool::new(config.enabled));
        let (sender, receiver) = mpsc::sync_channel::<WorkerCommand>(QUEUE_CAPACITY);

        let handle = thread::Builder::new()
            .name("alchitry-aptabase".to_owned())
            .spawn(move || worker_loop(endpoint, app_key, request_timeout, receiver))
            .ok();

        let worker = handle.map(|handle| ActiveWorker {
            sender,
            handle: Mutex::new(Some(handle)),
        });

        Self {
            configured: worker.is_some(),
            enabled,
            system_props,
            session: Mutex::new(SessionState::new()),
            worker,
        }
    }

    /// Returns `true` if this client has a configured App Key and active worker.
    pub fn is_configured(&self) -> bool {
        self.configured
    }

    /// Enables or disables sending events.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// Returns `true` when configured and enabled.
    pub fn is_enabled(&self) -> bool {
        self.configured && self.enabled.load(Ordering::Relaxed)
    }

    /// Rotates the Aptabase session identifier immediately.
    pub fn new_session(&self) {
        if let Ok(mut session) = self.session.lock() {
            session.rotate();
        }
    }

    /// Queues an event for asynchronous delivery. Never blocks the caller.
    pub fn track_event(&self, event_name: impl Into<String>, props: Props) {
        if !self.is_enabled() {
            return;
        }
        let Some(worker) = &self.worker else {
            return;
        };

        let session_id = self
            .session
            .lock()
            .map(|mut session| session.current_id())
            .unwrap_or_else(|_| generate_session_id());

        let event = Event {
            timestamp: utc_timestamp_rfc3339(),
            session_id,
            event_name: event_name.into(),
            system_props: self.system_props.clone(),
            props,
        };

        // Drop gracefully if the bounded queue is saturated or the worker exited.
        let _ = worker
            .sender
            .try_send(WorkerCommand::Track(Box::new(event)));
    }

    /// Waits up to `timeout` for all currently queued events to be sent.
    pub fn flush(&self, timeout: Duration) {
        let Some(worker) = &self.worker else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if worker.sender.send(WorkerCommand::Flush(ack_tx)).is_ok() {
            let _ = ack_rx.recv_timeout(timeout);
        }
    }

    /// Flushes queued events and stops the background worker, waiting up to `timeout`.
    pub fn shutdown(self, timeout: Duration) {
        let Some(worker) = self.worker else {
            return;
        };
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if worker.sender.send(WorkerCommand::Shutdown(ack_tx)).is_ok()
            && ack_rx.recv_timeout(timeout).is_ok()
            && let Ok(mut handle) = worker.handle.lock()
            && let Some(handle) = handle.take()
        {
            let _ = handle.join();
        }
    }
}

fn worker_loop(
    endpoint: String,
    app_key: String,
    timeout: Duration,
    receiver: mpsc::Receiver<WorkerCommand>,
) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .build()
        .into();

    while let Ok(command) = receiver.recv() {
        match command {
            WorkerCommand::Track(first) => {
                let mut batch = Vec::with_capacity(MAX_BATCH_SIZE);
                batch.push(*first);
                let mut flush_ack = None;
                let mut shutdown_ack = None;

                while batch.len() < MAX_BATCH_SIZE {
                    match receiver.try_recv() {
                        Ok(WorkerCommand::Track(event)) => batch.push(*event),
                        Ok(WorkerCommand::Flush(ack)) => {
                            flush_ack = Some(ack);
                            break;
                        }
                        Ok(WorkerCommand::Shutdown(ack)) => {
                            shutdown_ack = Some(ack);
                            break;
                        }
                        Err(_) => break,
                    }
                }

                send_batch(&agent, &endpoint, &app_key, &batch);

                if let Some(ack) = flush_ack {
                    let _ = ack.send(());
                }
                if let Some(ack) = shutdown_ack {
                    let _ = ack.send(());
                    break;
                }
            }
            WorkerCommand::Flush(ack) => {
                let _ = ack.send(());
            }
            WorkerCommand::Shutdown(ack) => {
                let _ = ack.send(());
                break;
            }
        }
    }
}

fn send_batch(agent: &ureq::Agent, endpoint: &str, app_key: &str, batch: &[Event]) {
    if batch.is_empty() {
        return;
    }
    let _ = agent
        .post(endpoint)
        .header("App-Key", app_key)
        .send_json(batch);
}

fn generate_session_id() -> String {
    let epoch_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let random = 10_000_000 + (RandomState::new().hash_one(epoch_secs) % 90_000_000);
    format!("{epoch_secs}{random:08}")
}

fn utc_timestamp_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

fn detect_os_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

fn detect_os_version() -> String {
    #[cfg(target_os = "linux")]
    {
        if let Ok(release) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
            let trimmed = release.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            && output.status.success()
        {
            let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !version.is_empty() {
                return version;
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(output) = std::process::Command::new("cmd")
            .args(["/C", "ver"])
            .output()
            && output.status.success()
        {
            let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !version.is_empty() {
                return version;
            }
        }
    }
    "unknown".to_owned()
}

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

    use super::{AptabaseClient, AptabaseConfig, Props, generate_session_id, host_for_app_key};

    #[test]
    fn host_routing_matches_aptabase_key_prefixes() {
        assert_eq!(host_for_app_key("A-US-123456"), "https://us.aptabase.com");
        assert_eq!(host_for_app_key("A-EU-123456"), "https://eu.aptabase.com");
        assert_eq!(host_for_app_key("A-DEV-123456"), "http://localhost:3000");
        assert_eq!(host_for_app_key("A-SH-123456"), "https://us.aptabase.com");
        assert_eq!(host_for_app_key("unknown"), "https://us.aptabase.com");
    }

    #[test]
    fn custom_host_overrides_key_prefix_routing() {
        let config = AptabaseConfig::new("A-SH-123456", "2.1.0")
            .with_host("https://analytics.alchitry.com/");
        assert_eq!(
            config.endpoint_url(),
            "https://analytics.alchitry.com/api/v0/events"
        );
    }

    #[test]
    fn session_id_is_numeric_with_epoch_and_random_suffix() {
        let id = generate_session_id();
        assert!(id.len() >= 18, "unexpected session id: {id}");
        assert!(id.chars().all(|ch| ch.is_ascii_digit()));
    }

    #[test]
    fn client_respects_enabled_flag_and_delivers_expected_payload() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (req_tx, req_rx) = mpsc::channel();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();

            let mut headers = Vec::new();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    break;
                }
                if let Some((name, value)) = trimmed.split_once(':') {
                    let key = name.trim().to_ascii_lowercase();
                    let val = value.trim().to_owned();
                    if key == "content-length" {
                        content_length = val.parse().unwrap_or(0);
                    }
                    headers.push((key, val));
                }
            }

            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");

            req_tx
                .send((request_line, headers, String::from_utf8(body).unwrap()))
                .unwrap();
        });

        let config = AptabaseConfig::new("A-DEV-0000000000", "2.1.0")
            .with_host(format!("http://{addr}"))
            .with_enabled(false)
            .with_debug(true)
            .with_request_timeout(Duration::from_secs(2));
        let client = AptabaseClient::new(config);
        assert!(client.is_configured());
        assert!(!client.is_enabled());

        // Disabled client must not send anything.
        client.track_event("ignored_event", Props::new());
        client.flush(Duration::from_secs(1));

        // Enabling dynamically allows events to be delivered.
        client.set_enabled(true);
        assert!(client.is_enabled());
        client.track_event(
            "build_project",
            Props::new()
                .with("board", "Alchitry Au V2 35T")
                .with("toolchain", "Vivado")
                .with("jobs", 8_usize),
        );
        client.shutdown(Duration::from_secs(2));
        server.join().unwrap();

        let (request_line, headers, body) = req_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(request_line.starts_with("POST /api/v0/events HTTP/"));
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "app-key" && v == "A-DEV-0000000000")
        );
        assert!(
            headers
                .iter()
                .any(|(k, v)| k == "content-type" && v.contains("application/json"))
        );

        let payload: Value = serde_json::from_str(&body).unwrap();
        let events = payload.as_array().expect("batch should be a JSON array");
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event["eventName"], "build_project");
        assert_eq!(event["props"]["board"], "Alchitry Au V2 35T");
        assert_eq!(event["props"]["toolchain"], "Vivado");
        assert_eq!(event["props"]["jobs"], 8);
        assert_eq!(event["systemProps"]["appVersion"], "2.1.0");
        assert_eq!(event["systemProps"]["isDebug"], true);
        assert!(event["sessionId"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(event["timestamp"].as_str().is_some_and(|s| s.contains('T')));
    }

    #[test]
    fn new_session_rotates_session_id_between_events() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (req_tx, req_rx) = mpsc::channel();

        let server = thread::spawn(move || {
            for _ in 0..2 {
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
                req_tx.send(String::from_utf8(body).unwrap()).unwrap();
            }
        });

        let client = AptabaseClient::new(
            AptabaseConfig::new("A-DEV-0000000000", "2.1.0")
                .with_host(format!("http://{addr}"))
                .with_enabled(true)
                .with_request_timeout(Duration::from_secs(2)),
        );
        client.track_event("first", Props::new());
        client.flush(Duration::from_secs(2));
        client.new_session();
        client.track_event("second", Props::new());
        client.shutdown(Duration::from_secs(2));
        server.join().unwrap();

        let first: Value = serde_json::from_str(&req_rx.recv().unwrap()).unwrap();
        let second: Value = serde_json::from_str(&req_rx.recv().unwrap()).unwrap();
        assert_ne!(
            first[0]["sessionId"].as_str(),
            second[0]["sessionId"].as_str()
        );
    }
}
