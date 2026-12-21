use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use alchitry_build::{
    BuildError,
    process::{OutputStream, run_split},
};
use alchitry_project::Workspace;
use alchitry_toolchain::{Profile, Tool, Toolchain};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{
    ManifestBuilder, PortShape, SimError, SimOptions, Simulator, StagedDesign, TestKind, TestRef,
    TestReport, TestStatus, Trace,
    simulator::{parse_simulator, require, resolve_simulator},
};

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum PyDriverEvent {
    CacheHit(String),
    TestResult(TestReport),
}

#[derive(Debug, Deserialize)]
struct CollectOutput {
    tests: Vec<CollectedTest>,
    errors: Vec<CollectError>,
}

#[derive(Debug, Deserialize)]
struct CollectedTest {
    file: PathBuf,
    py_module: String,
    name: String,
    base_name: String,
    target_module: Option<String>,
    #[serde(default)]
    params: BTreeMap<String, serde_json::Value>,
    simulator: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CollectError {
    file: PathBuf,
    message: String,
    traceback: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
enum RunnerEvent {
    CacheHit { target_id: String },
    TestResult { report: TestReport },
}

const EMBEDDED_PYTHON_FILES: &[(&str, &str)] = &[
    (
        "alchitry/__init__.py",
        include_str!("../python/alchitry/__init__.py"),
    ),
    (
        "alchitry/lucid.py",
        include_str!("../python/alchitry/lucid.py"),
    ),
    (
        "alchitry/runner.py",
        include_str!("../python/alchitry/runner.py"),
    ),
    (
        "alchitry/py.typed",
        include_str!("../python/alchitry/py.typed"),
    ),
];

fn embedded_python_hash() -> String {
    let mut hasher = Sha256::new();
    for (rel_path, content) in EMBEDDED_PYTHON_FILES {
        hasher.update(rel_path.as_bytes());
        hasher.update([0]);
        hasher.update(content.as_bytes());
        hasher.update([0]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn embedded_files_present(dir: &Path) -> bool {
    EMBEDDED_PYTHON_FILES
        .iter()
        .all(|(rel_path, _)| dir.join(rel_path).is_file())
}

fn ensure_embedded_python_dir() -> Result<PathBuf, SimError> {
    static EXTRACT_LOCK: Mutex<()> = Mutex::new(());
    static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

    let _guard = EXTRACT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let base = std::env::temp_dir();
    let hash = embedded_python_hash();
    let target = base.join(format!("alchitry-py-{hash}"));
    if embedded_files_present(&target) {
        return Ok(target);
    }

    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging = base.join(format!(".alchitry-py-{hash}-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    for (rel_path, content) in EMBEDDED_PYTHON_FILES {
        let dest = staging.join(rel_path);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&dest, content)?;
    }

    match fs::rename(&staging, &target) {
        Ok(()) => Ok(target),
        Err(rename_error) => {
            let _ = fs::remove_dir_all(&staging);
            if embedded_files_present(&target) {
                return Ok(target);
            }
            for (rel_path, content) in EMBEDDED_PYTHON_FILES {
                let dest = target.join(rel_path);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)?;
                }
                if !dest.is_file() {
                    let tmp = dest.with_extension(format!("tmp-{}-{seq}", std::process::id()));
                    fs::write(&tmp, content)?;
                    if fs::rename(&tmp, &dest).is_err() {
                        let _ = fs::remove_file(&tmp);
                        if !dest.is_file() {
                            return Err(SimError::Io(rename_error));
                        }
                    }
                }
            }
            Ok(target)
        }
    }
}

pub fn python_package_dir() -> Result<PathBuf, SimError> {
    if let Some(env_dir) = std::env::var_os("ALCHITRY_PYTHON_PATH") {
        let candidate = PathBuf::from(env_dir);
        if candidate.join("alchitry/__init__.py").is_file() {
            return Ok(candidate);
        }
    }
    ensure_embedded_python_dir()
}

pub fn python_command(toolchain: &Toolchain) -> Result<Command, SimError> {
    let package_dir = python_package_dir()?;
    let mut command = toolchain.command(Tool::Python);
    let mut python_paths = vec![package_dir];
    for (key, value) in toolchain.env() {
        if key == "PYTHONPATH" {
            python_paths.extend(std::env::split_paths(&value));
        }
    }
    if let Some(existing) = std::env::var_os("PYTHONPATH") {
        python_paths.extend(std::env::split_paths(&existing));
    }
    if let Ok(joined) = std::env::join_paths(python_paths) {
        command.env("PYTHONPATH", joined);
    }
    Ok(command)
}

pub fn run_python_tests(
    staged: &StagedDesign,
    files: &[PathBuf],
    toolchain: &Toolchain,
    options: &SimOptions,
    workspace: &mut Workspace,
) -> Vec<TestReport> {
    let cancelled = AtomicBool::new(false);
    run_python_tests_with_cancel(
        staged,
        files,
        toolchain,
        options,
        workspace,
        &cancelled,
        &mut |_| {},
    )
}

pub fn run_python_tests_with_cancel(
    staged: &StagedDesign,
    files: &[PathBuf],
    toolchain: &Toolchain,
    options: &SimOptions,
    workspace: &mut Workspace,
    cancelled: &AtomicBool,
    on_event: &mut impl FnMut(&PyDriverEvent),
) -> Vec<TestReport> {
    if files.is_empty() {
        return Vec::new();
    }
    if !toolchain.has(Profile::Sim) {
        let message =
            "the active toolchain is missing the 'sim' profile; run `alchitry toolchain install --profile sim,ice40`"
                .to_owned();
        return files
            .iter()
            .map(|file| errored_report(file, "<toolchain>", message.clone(), None, String::new()))
            .collect();
    }

    let collected = match collect_tests(files, toolchain, cancelled) {
        Ok(collected) => collected,
        Err(error) => {
            return files
                .iter()
                .map(|file| errored_report(file, "<collect>", error.clone(), None, String::new()))
                .collect();
        }
    };

    let mut reports = Vec::new();
    for err in collected.errors {
        let report = errored_report(
            &err.file,
            "<import>",
            err.message,
            err.traceback,
            String::new(),
        );
        on_event(&PyDriverEvent::TestResult(report.clone()));
        reports.push(report);
    }

    let filter = options
        .filter
        .as_deref()
        .map(|pattern| pattern.to_ascii_lowercase());
    let filtered: Vec<CollectedTest> = collected
        .tests
        .into_iter()
        .filter(|test| match &filter {
            None => true,
            Some(pattern) => {
                test.name.to_ascii_lowercase().contains(pattern)
                    || test.base_name.to_ascii_lowercase().contains(pattern)
                    || test.py_module.to_ascii_lowercase().contains(pattern)
                    || test
                        .file
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .contains(pattern)
            }
        })
        .collect();

    if filtered.is_empty() {
        return reports;
    }

    if let Err(error) = fs::create_dir_all(&options.out_dir) {
        let message = format!(
            "failed to create simulation output directory {}: {error}",
            options.out_dir.display()
        );
        for test in filtered {
            let report =
                errored_report(&test.file, &test.name, message.clone(), None, String::new());
            on_event(&PyDriverEvent::TestResult(report.clone()));
            reports.push(report);
        }
        return reports;
    }

    let default_top = workspace.top().map(str::to_owned);
    let mut builder = match ManifestBuilder::new(staged, toolchain, &options.out_dir) {
        Ok(builder) => builder.with_trace(options.trace),
        Err(error) => {
            let message = error.to_string();
            for test in filtered {
                let report =
                    errored_report(&test.file, &test.name, message.clone(), None, String::new());
                on_event(&PyDriverEvent::TestResult(report.clone()));
                reports.push(report);
            }
            return reports;
        }
    };

    // Group tests by (file, target_module, params_json, simulator) preserving order.
    #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
    struct GroupKey {
        file: PathBuf,
        module: String,
        params_json: String,
        simulator: u8,
    }

    struct Group {
        module: String,
        params: BTreeMap<String, serde_json::Value>,
        simulator: Simulator,
        tests: Vec<TestRef>,
    }

    let mut group_order = Vec::<GroupKey>::new();
    let mut groups = BTreeMap::<GroupKey, Group>::new();
    let mut expected_order = Vec::<(PathBuf, String)>::new();

    for test in filtered {
        let per_test_sim = match test.simulator.as_deref() {
            Some(name) => match parse_simulator(name) {
                Ok(sim) => Some(sim),
                Err(error) => {
                    let report = errored_report(&test.file, &test.name, error, None, String::new());
                    on_event(&PyDriverEvent::TestResult(report.clone()));
                    reports.push(report);
                    continue;
                }
            },
            None => None,
        };
        let simulator =
            resolve_simulator(options.simulator, per_test_sim, options.default_simulator);
        if let Err(reason) = require(simulator, toolchain, true) {
            let report = errored_report(&test.file, &test.name, reason, None, String::new());
            on_event(&PyDriverEvent::TestResult(report.clone()));
            reports.push(report);
            continue;
        }
        let Some(module) = test.target_module.or_else(|| default_top.clone()) else {
            let report = errored_report(
                &test.file,
                &test.name,
                "no @alchitry.target(...) specified and the project has no top module".to_owned(),
                None,
                String::new(),
            );
            on_event(&PyDriverEvent::TestResult(report.clone()));
            reports.push(report);
            continue;
        };

        let params_json = serde_json::to_string(&test.params).unwrap_or_default();
        let key = GroupKey {
            file: test.file.clone(),
            module: module.clone(),
            params_json,
            simulator: simulator as u8,
        };
        let entry = groups.entry(key.clone()).or_insert_with(|| {
            group_order.push(key);
            Group {
                module,
                params: test.params.clone(),
                simulator,
                tests: Vec::new(),
            }
        });
        entry.tests.push(TestRef {
            file: test.file,
            module: test.py_module,
            name: test.name,
        });
    }

    for key in group_order {
        let Some(group) = groups.remove(&key) else {
            continue;
        };
        let test_refs = group.tests.clone();
        match builder.target(
            workspace,
            &group.module,
            &group.params,
            group.simulator,
            group.tests,
        ) {
            Ok(_) => {
                for test in test_refs {
                    expected_order.push((test.file, test.name));
                }
            }
            Err(error) => {
                let message = error.to_string();
                for test in test_refs {
                    let report = errored_report(
                        &test.file,
                        &test.name,
                        message.clone(),
                        None,
                        String::new(),
                    );
                    on_event(&PyDriverEvent::TestResult(report.clone()));
                    reports.push(report);
                }
            }
        }
    }

    if builder.manifest().targets.is_empty() {
        return reports;
    }

    let manifest_path = options.out_dir.join("sim_manifest.json");
    if let Err(error) = builder.write(&manifest_path) {
        let message = format!("failed to write sim manifest: {error}");
        for (file, name) in expected_order {
            let report = errored_report(&file, &name, message.clone(), None, String::new());
            on_event(&PyDriverEvent::TestResult(report.clone()));
            reports.push(report);
        }
        return reports;
    }

    let mut command = match python_command(toolchain) {
        Ok(command) => command,
        Err(error) => {
            let message = error.to_string();
            for (file, name) in expected_order {
                let report = errored_report(&file, &name, message.clone(), None, String::new());
                on_event(&PyDriverEvent::TestResult(report.clone()));
                reports.push(report);
            }
            return reports;
        }
    };
    command
        .args(["-m", "alchitry.runner", "run", "--manifest"])
        .arg(&manifest_path)
        .args([
            "--trace",
            trace_str(options.trace),
            "--jobs",
            &options.jobs.max(1).to_string(),
        ]);

    let manifest = builder.manifest();
    let name_map_path = manifest
        .name_map
        .is_file()
        .then(|| manifest.name_map.clone());
    let mut target_meta = HashMap::<(PathBuf, String), (String, Vec<PortShape>)>::new();
    for target in &manifest.targets {
        for test in &target.tests {
            target_meta.insert(
                (test.file.clone(), test.name.clone()),
                (target.module.clone(), target.ports.clone()),
            );
        }
    }

    let mut received = HashMap::<(PathBuf, String), TestReport>::new();
    let mut stderr_lines = Vec::<String>::new();
    let run_result = run_split(&mut command, cancelled, &mut |stream, line| match stream {
        OutputStream::Stdout => {
            if let Ok(event) = serde_json::from_str::<RunnerEvent>(line) {
                match event {
                    RunnerEvent::CacheHit { target_id } => {
                        on_event(&PyDriverEvent::CacheHit(target_id));
                    }
                    RunnerEvent::TestResult { mut report } => {
                        report.kind = TestKind::Python;
                        report.name_map = name_map_path.clone();
                        if let Some((module, ports)) =
                            target_meta.get(&(report.file.clone(), report.name.clone()))
                        {
                            report.target_module = Some(module.clone());
                            report.ports = ports.clone();
                        }
                        on_event(&PyDriverEvent::TestResult(report.clone()));
                        received.insert((report.file.clone(), report.name.clone()), report);
                    }
                }
            } else if !line.trim().is_empty() {
                stderr_lines.push(line.to_owned());
            }
        }
        OutputStream::Stderr => {
            stderr_lines.push(line.to_owned());
        }
    });

    let stderr_text = stderr_lines.join("\n");
    let fallback_message = match run_result {
        Ok(status) if status.success() => {
            "test did not produce a report (runner exited early)".to_owned()
        }
        Ok(status) => format!("Python test runner crashed or exited with status {status}"),
        Err(BuildError::Cancelled) => "simulation cancelled".to_owned(),
        Err(error) => format!("failed to run Python test runner: {error}"),
    };

    for (file, name) in expected_order {
        if let Some(report) = received.remove(&(file.clone(), name.clone())) {
            reports.push(report);
        } else {
            let report = errored_report(
                &file,
                &name,
                fallback_message.clone(),
                None,
                stderr_text.clone(),
            );
            on_event(&PyDriverEvent::TestResult(report.clone()));
            reports.push(report);
        }
    }

    reports
}

fn collect_tests(
    files: &[PathBuf],
    toolchain: &Toolchain,
    cancelled: &AtomicBool,
) -> Result<CollectOutput, String> {
    let mut command = python_command(toolchain).map_err(|error| error.to_string())?;
    command.args(["-m", "alchitry.runner", "collect"]);
    for file in files {
        command.arg(file);
    }
    let mut stdout = String::new();
    let mut stderr = String::new();
    let status = run_split(&mut command, cancelled, &mut |stream, line| match stream {
        OutputStream::Stdout => {
            stdout.push_str(line);
            stdout.push('\n');
        }
        OutputStream::Stderr => {
            stderr.push_str(line);
            stderr.push('\n');
        }
    })
    .map_err(|error| match error {
        BuildError::Cancelled => "simulation cancelled".to_owned(),
        other => format!("failed to invoke Python test collector: {other}"),
    })?;

    if !status.success() {
        return Err(format!(
            "Python test collector exited with {status}: {}",
            stderr.trim()
        ));
    }
    serde_json::from_str::<CollectOutput>(stdout.trim()).map_err(|error| {
        format!(
            "invalid JSON from Python test collector: {error}\nstdout: {}\nstderr: {}",
            stdout.trim(),
            stderr.trim()
        )
    })
}

fn errored_report(
    file: &Path,
    name: &str,
    message: String,
    traceback: Option<String>,
    output: String,
) -> TestReport {
    TestReport {
        file: file.to_path_buf(),
        name: name.to_owned(),
        kind: TestKind::Python,
        status: TestStatus::Errored,
        message: Some(message),
        traceback,
        location: None,
        sim_time_ps: 0,
        wall_ms: 0,
        waveform: None,
        output,
        target_module: None,
        ports: Vec::new(),
        name_map: None,
    }
}

fn trace_str(trace: Trace) -> &'static str {
    match trace {
        Trace::Fst => "fst",
        Trace::Vcd => "vcd",
        Trace::None => "none",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_python_files_materialize_and_match_sources() {
        let dir = ensure_embedded_python_dir().unwrap();
        let src_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("python");
        for (rel_path, embedded) in EMBEDDED_PYTHON_FILES {
            let extracted = fs::read_to_string(dir.join(rel_path)).unwrap();
            let on_disk = fs::read_to_string(src_root.join(rel_path)).unwrap();
            assert_eq!(extracted, *embedded);
            assert_eq!(extracted, on_disk);
        }
        assert_eq!(ensure_embedded_python_dir().unwrap(), dir);
    }
}
