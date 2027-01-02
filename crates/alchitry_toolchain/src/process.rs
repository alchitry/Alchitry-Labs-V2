use std::{
    error::Error,
    fmt,
    fs::File,
    io::{self, BufRead, BufReader},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const ETXTBSY_RETRY_TIMEOUT: Duration = Duration::from_secs(2);
const ETXTBSY_INITIAL_BACKOFF: Duration = Duration::from_millis(5);
const ETXTBSY_MAX_BACKOFF: Duration = Duration::from_millis(50);

/// Retries a process launch when Linux/Unix transiently returns `ETXTBSY`
/// (`ExecutableFileBusy`). In multi-threaded processes (including parallel test
/// suites), another thread's `fork()` can momentarily inherit an open writable
/// descriptor to a freshly written script or binary before `execve()` closes
/// `O_CLOEXEC` descriptors, causing a concurrent `execve()` on that file to
/// fail with `ETXTBSY` until the forked child finishes `execve()`.
pub(crate) fn retry_executable_file_busy<T>(op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retry_executable_file_busy_with(
        ETXTBSY_RETRY_TIMEOUT,
        ETXTBSY_INITIAL_BACKOFF,
        ETXTBSY_MAX_BACKOFF,
        op,
    )
}

fn retry_executable_file_busy_with<T>(
    timeout: Duration,
    initial_backoff: Duration,
    max_backoff: Duration,
    mut op: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let deadline = Instant::now() + timeout;
    let mut backoff = initial_backoff;
    loop {
        match op() {
            Ok(value) => return Ok(value),
            Err(error)
                if error.kind() == io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(error);
                }
                thread::sleep(backoff.min(remaining));
                backoff = (backoff * 2).min(max_backoff);
            }
            Err(error) => return Err(error),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

#[derive(Debug)]
pub enum ProcessError {
    Cancelled,
    Io(std::io::Error),
}

impl fmt::Display for ProcessError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => formatter.write_str("process was cancelled"),
            Self::Io(error) => error.fmt(formatter),
        }
    }
}

impl Error for ProcessError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Cancelled => None,
            Self::Io(error) => Some(error),
        }
    }
}

impl From<std::io::Error> for ProcessError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

pub fn run(
    command: &mut Command,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, ProcessError> {
    run_split(command, cancelled, &mut |stream, line| match stream {
        OutputStream::Stdout => output(line),
        OutputStream::Stderr => output(line),
    })
}

pub fn run_split(
    command: &mut Command,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(OutputStream, &str),
) -> Result<ExitStatus, ProcessError> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = retry_executable_file_busy(|| command.spawn())?;
    #[cfg(windows)]
    let job = WindowsJob::assign(&child).ok();
    let (sender, receiver) = mpsc::channel::<(OutputStream, String)>();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdout_thread = stdout.map(|stdout| {
        let sender = sender.clone();
        thread::spawn(move || forward_lines(stdout, sender, OutputStream::Stdout))
    });
    let stderr_thread = stderr.map(|stderr| {
        let sender = sender.clone();
        thread::spawn(move || forward_lines(stderr, sender, OutputStream::Stderr))
    });
    drop(sender);

    let status = loop {
        while let Ok((stream, line)) = receiver.try_recv() {
            output(stream, &line);
        }
        if cancelled.load(Ordering::Relaxed) {
            terminate(
                &mut child,
                #[cfg(windows)]
                job.as_ref(),
            );
            #[cfg(windows)]
            drop(job);
            join_readers(stdout_thread, stderr_thread);
            while let Ok((stream, line)) = receiver.try_recv() {
                output(stream, &line);
            }
            return Err(ProcessError::Cancelled);
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        match receiver.recv_timeout(Duration::from_millis(10)) {
            Ok((stream, line)) => output(stream, &line),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                thread::sleep(Duration::from_millis(10));
            }
        }
    };
    #[cfg(windows)]
    drop(job);
    join_readers(stdout_thread, stderr_thread);
    while let Ok((stream, line)) = receiver.try_recv() {
        output(stream, &line);
    }
    Ok(status)
}

pub fn run_to_file(
    command: &mut Command,
    stdout_path: &Path,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, ProcessError> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let stdout = File::create(stdout_path)?;
    command.stdout(Stdio::from(stdout)).stderr(Stdio::piped());
    let mut child = retry_executable_file_busy(|| command.spawn())?;
    #[cfg(windows)]
    let job = WindowsJob::assign(&child).ok();
    let (sender, receiver) = mpsc::channel::<(OutputStream, String)>();
    let stderr_thread = child.stderr.take().map(|stderr| {
        let sender = sender.clone();
        thread::spawn(move || forward_lines(stderr, sender, OutputStream::Stderr))
    });
    drop(sender);

    let status = loop {
        while let Ok((_, line)) = receiver.try_recv() {
            output(&line);
        }
        if cancelled.load(Ordering::Relaxed) {
            terminate(
                &mut child,
                #[cfg(windows)]
                job.as_ref(),
            );
            #[cfg(windows)]
            drop(job);
            join_readers(None, stderr_thread);
            while let Ok((_, line)) = receiver.try_recv() {
                output(&line);
            }
            return Err(ProcessError::Cancelled);
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        match receiver.recv_timeout(Duration::from_millis(10)) {
            Ok((_, line)) => output(&line),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                thread::sleep(Duration::from_millis(10));
            }
        }
    };
    #[cfg(windows)]
    drop(job);
    join_readers(None, stderr_thread);
    while let Ok((_, line)) = receiver.try_recv() {
        output(&line);
    }
    Ok(status)
}

fn join_readers(stdout: Option<thread::JoinHandle<()>>, stderr: Option<thread::JoinHandle<()>>) {
    if let Some(handle) = stdout {
        let _ = handle.join();
    }
    if let Some(handle) = stderr {
        let _ = handle.join();
    }
}

fn forward_lines(
    reader: impl std::io::Read,
    sender: mpsc::Sender<(OutputStream, String)>,
    stream: OutputStream,
) {
    let mut reader = BufReader::new(reader);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) => break,
            Ok(_) => {
                if buffer.ends_with(b"\n") {
                    buffer.pop();
                }
                if buffer.ends_with(b"\r") {
                    buffer.pop();
                }
                let line = String::from_utf8_lossy(&buffer).into_owned();
                if sender.send((stream, line)).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

fn terminate(child: &mut Child, #[cfg(windows)] job: Option<&WindowsJob>) {
    #[cfg(unix)]
    {
        use std::time::Instant;

        let process_group = -(child.id() as libc::pid_t);
        unsafe {
            libc::kill(process_group, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        unsafe {
            libc::kill(process_group, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    if let Some(job) = job {
        job.terminate();
    } else {
        let _ = child.kill();
    }
    #[cfg(not(any(unix, windows)))]
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
struct WindowsJob(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl WindowsJob {
    fn assign(child: &Child) -> std::io::Result<Self> {
        use std::{
            mem::{size_of, zeroed},
            os::windows::io::AsRawHandle,
        };
        use windows_sys::Win32::{
            Foundation::HANDLE,
            System::JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
        };

        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
            return Err(std::io::Error::last_os_error());
        }
        let assigned = unsafe { AssignProcessToJobObject(handle, child.as_raw_handle() as HANDLE) };
        if assigned == 0 {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    fn terminate(&self) {
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for WindowsJob {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{io, time::Duration};
    #[cfg(any(unix, windows))]
    use std::{process::Command, sync::atomic::AtomicBool};

    use super::retry_executable_file_busy_with;
    #[cfg(unix)]
    use super::{OutputStream, run_split, run_to_file};
    #[cfg(any(unix, windows))]
    use super::{ProcessError, run};

    #[test]
    fn windows_and_unix_line_reading_normalizes_crlf_and_handles_missing_trailing_newline() {
        use std::sync::mpsc;

        let (sender, receiver) = mpsc::channel();
        super::forward_lines(
            &b"first\r\nsecond\xff\r\nfinal-no-newline"[..],
            sender,
            super::OutputStream::Stdout,
        );
        assert_eq!(
            receiver
                .into_iter()
                .map(|(_, line)| line)
                .collect::<Vec<_>>(),
            ["first", "second\u{FFFD}", "final-no-newline"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn forwards_final_stdout_and_stderr_lines_before_returning() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf 'last stdout\\n'; printf 'last stderr\\n' >&2"]);
        let mut lines = Vec::new();

        let status = run(&mut command, &AtomicBool::new(false), &mut |line| {
            lines.push(line.to_owned());
        })
        .unwrap();

        assert!(status.success());
        assert!(lines.iter().any(|line| line == "last stdout"));
        assert!(lines.iter().any(|line| line == "last stderr"));
    }

    #[cfg(unix)]
    #[test]
    fn run_split_tags_stdout_and_stderr_separately() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf 'out line\\n'; printf 'err line\\n' >&2"]);
        let mut events = Vec::new();

        let status = run_split(
            &mut command,
            &AtomicBool::new(false),
            &mut |stream, line| {
                events.push((stream, line.to_owned()));
            },
        )
        .unwrap();

        assert!(status.success());
        assert!(events.contains(&(OutputStream::Stdout, "out line".to_owned())));
        assert!(events.contains(&(OutputStream::Stderr, "err line".to_owned())));
    }

    #[cfg(unix)]
    #[test]
    fn run_reports_non_zero_exit_missing_binary_and_pre_cancelled_token() {
        let mut failing = Command::new("sh");
        failing.args(["-c", "exit 7"]);
        let status = run(&mut failing, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(status.code(), Some(7));

        let mut missing = Command::new("/definitely/nonexistent/alchitry-binary");
        assert!(matches!(
            run(&mut missing, &AtomicBool::new(false), &mut |_| {}),
            Err(ProcessError::Io(_))
        ));

        let mut cancelled_cmd = Command::new("sh");
        cancelled_cmd.args(["-c", "sleep 5"]);
        assert!(matches!(
            run(&mut cancelled_cmd, &AtomicBool::new(true), &mut |_| {}),
            Err(ProcessError::Cancelled)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn captures_binary_stdout_and_forwards_stderr_in_run_to_file() {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let output_path =
            std::env::temp_dir().join(format!("toolchain-stdout-{}-{id}.bin", std::process::id()));
        let mut command = Command::new("sh");
        command.args(["-c", r#"printf '\000\377A'; printf 'stderr note\n' >&2"#]);
        let mut stderr_lines = Vec::new();

        let status = run_to_file(
            &mut command,
            &output_path,
            &AtomicBool::new(false),
            &mut |line| stderr_lines.push(line.to_owned()),
        )
        .unwrap();

        assert!(status.success());
        assert_eq!(std::fs::read(&output_path).unwrap(), [0, 255, b'A']);
        assert_eq!(stderr_lines, vec!["stderr note"]);
        let _ = std::fs::remove_file(output_path);
    }

    #[cfg(unix)]
    #[test]
    fn run_to_file_returns_cancelled_when_cancelled() {
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let output_path =
            std::env::temp_dir().join(format!("toolchain-cancel-{}-{id}.bin", std::process::id()));
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 10"]);

        let result = run_to_file(
            &mut command,
            &output_path,
            &AtomicBool::new(true),
            &mut |_| {},
        );
        let _ = std::fs::remove_file(output_path);
        assert!(matches!(result, Err(ProcessError::Cancelled)));
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_terminates_a_process_group() {
        use std::{
            sync::{Arc, atomic::Ordering},
            time::{Duration, Instant},
        };

        let cancelled = Arc::new(AtomicBool::new(false));
        let signal = cancelled.clone();
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30 & echo ready; wait"]);
        let started = Instant::now();
        let result = run(&mut command, &cancelled, &mut |line| {
            if line.trim() == "ready" {
                signal.store(true, Ordering::Release);
            }
        });

        assert!(matches!(result, Err(ProcessError::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[cfg(windows)]
    #[test]
    fn cancellation_terminates_a_windows_job_tree() {
        use std::{
            os::windows::process::CommandExt as _,
            process::Stdio,
            sync::{Arc, atomic::Ordering},
            time::{Duration, Instant},
        };

        let cancelled = Arc::new(AtomicBool::new(false));
        let signal = cancelled.clone();
        let mut command = Command::new("cmd");
        command.stdin(Stdio::null()).arg("/C").raw_arg(
            "start /B cmd /C ping -n 20 127.0.0.1 >NUL & echo ready & ping -n 30 127.0.0.1 >NUL",
        );
        let started = Instant::now();
        let result = run(&mut command, &cancelled, &mut |line| {
            if line.trim() == "ready" {
                signal.store(true, Ordering::Release);
            }
        });

        assert!(matches!(result, Err(ProcessError::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn retry_executable_file_busy_retries_until_success() {
        let mut attempts = 0usize;
        let value = retry_executable_file_busy_with(
            Duration::from_secs(1),
            Duration::from_millis(1),
            Duration::from_millis(5),
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(io::Error::from(io::ErrorKind::ExecutableFileBusy))
                } else {
                    Ok(42)
                }
            },
        )
        .unwrap();
        assert_eq!(value, 42);
        assert_eq!(attempts, 3);
    }

    #[test]
    fn retry_executable_file_busy_does_not_retry_other_errors() {
        let mut attempts = 0usize;
        let err = retry_executable_file_busy_with(
            Duration::from_secs(1),
            Duration::from_millis(1),
            Duration::from_millis(5),
            || {
                attempts += 1;
                Err::<(), _>(io::Error::from(io::ErrorKind::NotFound))
            },
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(attempts, 1);
    }

    #[test]
    fn retry_executable_file_busy_stops_after_timeout() {
        let mut attempts = 0usize;
        let err = retry_executable_file_busy_with(
            Duration::from_millis(100),
            Duration::from_millis(2),
            Duration::from_millis(5),
            || {
                attempts += 1;
                Err::<(), _>(io::Error::from(io::ErrorKind::ExecutableFileBusy))
            },
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ExecutableFileBusy);
        assert!(attempts >= 2, "expected at least one retry, got {attempts}");
    }
}
