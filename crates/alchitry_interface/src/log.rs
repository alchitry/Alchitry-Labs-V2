use std::io::Write;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadStage {
    DetectingBoard,
    CheckingIdcode,
    LoadingBridge {
        total_bytes: u64,
    },
    ReadingFlashId,
    ErasingFlash {
        sectors: Option<usize>,
        sector_size_bytes: Option<u64>,
    },
    ProgrammingFlash {
        total_bytes: u64,
    },
    LoadingRam {
        total_bytes: u64,
    },
    ResettingFpga,
}

pub trait ProgressBarHandle: Send {
    fn step(&mut self);
    fn step_by(&mut self, n: u64);
    fn step_to(&mut self, pos: u64);
    fn finish(&mut self);
}

pub trait LogListener: Send + Sync {
    fn on_message(&self, message: &str);
    fn on_error(&self, message: &str);
    fn on_success(&self, message: &str);
    fn start_progress(&self, task_name: &str, total: u64) -> Box<dyn ProgressBarHandle>;
    fn on_stage(&self, _stage: LoadStage) {}
    fn on_flash_id(&self, _id: u32) {}
    fn on_warning(&self, message: &str) {
        self.on_error(message);
    }
}

#[derive(Debug, Default)]
pub struct NoopLogger;

struct NoopProgressBar;

impl ProgressBarHandle for NoopProgressBar {
    fn step(&mut self) {}
    fn step_by(&mut self, _n: u64) {}
    fn step_to(&mut self, _pos: u64) {}
    fn finish(&mut self) {}
}

impl LogListener for NoopLogger {
    fn on_message(&self, _message: &str) {}
    fn on_error(&self, _message: &str) {}
    fn on_success(&self, _message: &str) {}
    fn start_progress(&self, _task_name: &str, _total: u64) -> Box<dyn ProgressBarHandle> {
        Box::new(NoopProgressBar)
    }
}

#[derive(Debug, Default)]
pub struct StdoutLogger;

struct ConsoleProgressBar {
    task_name: String,
    total: u64,
    current: u64,
    last_draw: Instant,
    finished: bool,
}

impl ConsoleProgressBar {
    fn new(task_name: &str, total: u64) -> Self {
        let mut bar = Self {
            task_name: task_name.to_owned(),
            total: total.max(1),
            current: 0,
            last_draw: Instant::now() - Duration::from_secs(1),
            finished: false,
        };
        bar.render(true);
        bar
    }

    fn render(&mut self, force: bool) {
        if !force && self.last_draw.elapsed() < Duration::from_millis(250) {
            return;
        }
        self.last_draw = Instant::now();
        let width = 30usize;
        let clamped = self.current.min(self.total);
        let filled = ((clamped as u128 * width as u128) / self.total as u128) as usize;
        let pct = (clamped as u128 * 100) / self.total as u128;

        #[cfg(target_os = "windows")]
        {
            let bar: String = (0..width)
                .map(|i| if i < filled { '=' } else { ' ' })
                .collect();
            print!("\r{} [{}] {:3}%", self.task_name, bar, pct);
        }

        #[cfg(not(target_os = "windows"))]
        {
            let bar: String = (0..width)
                .map(|i| if i < filled { '█' } else { ' ' })
                .collect();
            print!(
                "\r{} \x1b[38;2;225;154;26m│\x1b[0m{}\x1b[38;2;225;154;26m│\x1b[0m {:3}%",
                self.task_name, bar, pct
            );
        }

        let _ = std::io::stdout().flush();
    }
}

impl ProgressBarHandle for ConsoleProgressBar {
    fn step(&mut self) {
        self.step_by(1);
    }

    fn step_by(&mut self, n: u64) {
        self.current = self.current.saturating_add(n);
        self.render(false);
    }

    fn step_to(&mut self, pos: u64) {
        self.current = pos;
        self.render(false);
    }

    fn finish(&mut self) {
        if !self.finished {
            self.finished = true;
            self.current = self.total;
            self.render(true);
            println!();
        }
    }
}

impl Drop for ConsoleProgressBar {
    fn drop(&mut self) {
        self.finish();
    }
}

impl LogListener for StdoutLogger {
    fn on_message(&self, message: &str) {
        println!("{message}");
    }

    fn on_error(&self, message: &str) {
        eprintln!("ERROR: {message}");
    }

    fn on_success(&self, message: &str) {
        println!("{message}");
    }

    fn start_progress(&self, task_name: &str, total: u64) -> Box<dyn ProgressBarHandle> {
        Box::new(ConsoleProgressBar::new(task_name, total))
    }
}

fn global_listener() -> &'static RwLock<Option<Arc<dyn LogListener>>> {
    static LISTENER: OnceLock<RwLock<Option<Arc<dyn LogListener>>>> = OnceLock::new();
    LISTENER.get_or_init(|| RwLock::new(None))
}

pub fn set_log_listener(listener: Option<Arc<dyn LogListener>>) {
    if let Ok(mut guard) = global_listener().write() {
        *guard = listener;
    }
}

pub fn log_listener() -> Arc<dyn LogListener> {
    if let Ok(guard) = global_listener().read()
        && let Some(listener) = guard.as_ref()
    {
        return Arc::clone(listener);
    }
    static DEFAULT: OnceLock<Arc<dyn LogListener>> = OnceLock::new();
    Arc::clone(DEFAULT.get_or_init(|| Arc::new(StdoutLogger)))
}

pub struct Log;

impl Log {
    pub fn println(message: impl AsRef<str>) {
        log_listener().on_message(message.as_ref());
    }

    pub fn error(message: impl AsRef<str>) {
        log_listener().on_error(message.as_ref());
    }

    pub fn success(message: impl AsRef<str>) {
        log_listener().on_success(message.as_ref());
    }

    pub fn warning(message: impl AsRef<str>) {
        log_listener().on_warning(message.as_ref());
    }

    pub fn stage(stage: LoadStage) {
        log_listener().on_stage(stage);
    }

    pub fn flash_id(id: u32) {
        log_listener().on_flash_id(id);
    }

    pub fn progress_bar<F, R>(name: &str, max: u64, f: F) -> R
    where
        F: FnOnce(&mut dyn ProgressBarHandle) -> R,
    {
        let mut bar = log_listener().start_progress(name, max);
        let result = f(bar.as_mut());
        bar.finish();
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::{Log, LogListener, ProgressBarHandle, set_log_listener};

    static LOG_UNIT_LOCK: Mutex<()> = Mutex::new(());

    #[derive(Default)]
    struct RecordedEvents {
        errors: Vec<String>,
        warnings: Vec<String>,
        progress_ops: Vec<String>,
    }

    struct RecordingBar {
        events: Arc<Mutex<RecordedEvents>>,
    }

    impl ProgressBarHandle for RecordingBar {
        fn step(&mut self) {
            self.events
                .lock()
                .unwrap()
                .progress_ops
                .push("step".to_owned());
        }
        fn step_by(&mut self, n: u64) {
            self.events
                .lock()
                .unwrap()
                .progress_ops
                .push(format!("step_by:{n}"));
        }
        fn step_to(&mut self, pos: u64) {
            self.events
                .lock()
                .unwrap()
                .progress_ops
                .push(format!("step_to:{pos}"));
        }
        fn finish(&mut self) {
            self.events
                .lock()
                .unwrap()
                .progress_ops
                .push("finish".to_owned());
        }
    }

    struct DefaultWarningListener(Arc<Mutex<RecordedEvents>>);

    impl LogListener for DefaultWarningListener {
        fn on_message(&self, _: &str) {}
        fn on_error(&self, message: &str) {
            self.0.lock().unwrap().errors.push(message.to_owned());
        }
        fn on_success(&self, _: &str) {}
        fn start_progress(&self, name: &str, total: u64) -> Box<dyn ProgressBarHandle> {
            self.0
                .lock()
                .unwrap()
                .progress_ops
                .push(format!("start:{name}:{total}"));
            Box::new(RecordingBar {
                events: Arc::clone(&self.0),
            })
        }
    }

    struct CustomWarningListener(Arc<Mutex<RecordedEvents>>);

    impl LogListener for CustomWarningListener {
        fn on_message(&self, _: &str) {}
        fn on_error(&self, message: &str) {
            self.0.lock().unwrap().errors.push(message.to_owned());
        }
        fn on_success(&self, _: &str) {}
        fn on_warning(&self, message: &str) {
            self.0.lock().unwrap().warnings.push(message.to_owned());
        }
        fn start_progress(&self, name: &str, total: u64) -> Box<dyn ProgressBarHandle> {
            self.0
                .lock()
                .unwrap()
                .progress_ops
                .push(format!("start:{name}:{total}"));
            Box::new(RecordingBar {
                events: Arc::clone(&self.0),
            })
        }
    }

    #[test]
    fn warning_defaults_to_on_error_and_respects_custom_override() {
        let _lock = LOG_UNIT_LOCK.lock().unwrap();

        let default_events = Arc::new(Mutex::new(RecordedEvents::default()));
        set_log_listener(Some(Arc::new(DefaultWarningListener(Arc::clone(
            &default_events,
        )))));
        Log::warning("fallback warn");
        assert_eq!(default_events.lock().unwrap().errors, vec!["fallback warn"]);

        let custom_events = Arc::new(Mutex::new(RecordedEvents::default()));
        set_log_listener(Some(Arc::new(CustomWarningListener(Arc::clone(
            &custom_events,
        )))));
        Log::warning("dedicated warn");
        assert!(custom_events.lock().unwrap().errors.is_empty());
        assert_eq!(
            custom_events.lock().unwrap().warnings,
            vec!["dedicated warn"]
        );

        set_log_listener(None);
    }

    #[test]
    fn progress_bar_starts_forwards_steps_and_always_finishes() {
        let _lock = LOG_UNIT_LOCK.lock().unwrap();
        let events = Arc::new(Mutex::new(RecordedEvents::default()));
        set_log_listener(Some(Arc::new(DefaultWarningListener(Arc::clone(&events)))));

        let result = Log::progress_bar("Upload", 10, |bar| {
            bar.step();
            bar.step_by(3);
            bar.step_to(10);
            42
        });
        set_log_listener(None);

        assert_eq!(result, 42);
        assert_eq!(
            events.lock().unwrap().progress_ops,
            vec![
                "start:Upload:10",
                "step",
                "step_by:3",
                "step_to:10",
                "finish"
            ]
        );
    }
}
