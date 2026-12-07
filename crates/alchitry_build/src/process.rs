use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use crate::BuildError;

pub(super) fn run(
    command: &mut Command,
    cancelled: &AtomicBool,
    output: &mut impl FnMut(&str),
) -> Result<ExitStatus, BuildError> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (sender, receiver) = mpsc::channel::<String>();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdout_thread = stdout.map(|stdout| {
        let sender = sender.clone();
        thread::spawn(move || forward_lines(stdout, sender, ""))
    });
    let stderr_thread = stderr.map(|stderr| {
        let sender = sender.clone();
        thread::spawn(move || forward_lines(stderr, sender, "stderr: "))
    });
    drop(sender);

    let status = loop {
        while let Ok(line) = receiver.try_recv() {
            output(&line);
        }
        if cancelled.load(Ordering::Relaxed) {
            terminate(&mut child);
            join_readers(stdout_thread, stderr_thread);
            while let Ok(line) = receiver.try_recv() {
                output(&line);
            }
            return Err(BuildError::Cancelled);
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        thread::sleep(Duration::from_millis(40));
    };
    join_readers(stdout_thread, stderr_thread);
    while let Ok(line) = receiver.try_recv() {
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

fn forward_lines(reader: impl std::io::Read, sender: mpsc::Sender<String>, prefix: &'static str) {
    for line in BufReader::new(reader).lines().map_while(Result::ok) {
        let _ = sender.send(format!("{prefix}{line}"));
    }
}

fn terminate(child: &mut Child) {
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
    #[cfg(not(unix))]
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(all(test, unix))]
mod tests {
    use std::{process::Command, sync::atomic::AtomicBool};

    use super::run;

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
        assert!(lines.iter().any(|line| line == "stderr: last stderr"));
    }

    #[test]
    fn cancellation_terminates_a_process_group() {
        use std::{
            sync::{Arc, atomic::Ordering},
            thread,
            time::{Duration, Instant},
        };

        use crate::BuildError;

        let cancelled = Arc::new(AtomicBool::new(false));
        let signal = cancelled.clone();
        let cancel_thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(80));
            signal.store(true, Ordering::Release);
        });
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 30 & wait"]);
        let started = Instant::now();
        let result = run(&mut command, &cancelled, &mut |_| {});
        let _ = cancel_thread.join();

        assert!(matches!(result, Err(BuildError::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
