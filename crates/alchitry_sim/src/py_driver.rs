use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

use alchitry_project::Workspace;
use alchitry_python::python_package_dir;
use alchitry_toolchain::{
    Profile, Tool, Toolchain,
    process::{OutputStream, ProcessError, run_split},
};
use lucid_sv::ExternalLucidInstance;
use serde::Deserialize;

use crate::{
    ManifestBuilder, PortShape, SimError, SimOptions, Simulator, StagedDesign, TestKind, TestRef,
    TestReport, TestStatus, Trace,
    manifest::parse_target_param_overrides,
    simulator::{parse_simulator, require, resolve_simulator},
    stage::stage_with_benches_and_instances,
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
        let reports: Vec<_> = files
            .iter()
            .map(|file| errored_report(file, "<toolchain>", message.clone(), None, String::new()))
            .collect();
        for report in &reports {
            on_event(&PyDriverEvent::TestResult(report.clone()));
        }
        return reports;
    }

    let collected = match collect_tests(files, toolchain, cancelled) {
        Ok(collected) => collected,
        Err(error) => {
            let reports: Vec<_> = files
                .iter()
                .map(|file| errored_report(file, "<collect>", error.clone(), None, String::new()))
                .collect();
            for report in &reports {
                on_event(&PyDriverEvent::TestResult(report.clone()));
            }
            return reports;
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
        .filter(|test| matches_filter(test, filter.as_deref()))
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
        let (module, simulator) =
            match resolve_collected_test(&test, default_top.as_deref(), options, toolchain) {
                Ok(resolved) => resolved,
                Err(error) => {
                    let report = errored_report(&test.file, &test.name, error, None, String::new());
                    on_event(&PyDriverEvent::TestResult(report.clone()));
                    reports.push(report);
                    continue;
                }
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

    if group_order.is_empty() {
        return reports;
    }

    // Ensure every targeted Lucid module (including monomorphized modules like
    // `counter` or `edge_detector`, monomorphized `top` modules tested with
    // parameter overrides, and modules pruned as unreachable from `top`) has
    // its requested concrete specialization and dispatch wrapper present in
    // the staged SV sources.
    let mut needs_restage = false;
    let mut target_instances = BTreeMap::<(String, String), ExternalLucidInstance>::new();
    for key in &group_order {
        let Some(group) = groups.get(key) else {
            continue;
        };
        if !workspace.is_lucid_module(&group.module) {
            continue;
        }
        let Ok(overrides) = parse_target_param_overrides(&group.params) else {
            continue;
        };
        let Ok(sim_interface) = workspace.sim_target(&group.module, &overrides) else {
            continue;
        };
        let expected_file = format!("{}.sv", sim_interface.sv_module);
        let has_exact_file = staged
            .translation
            .files
            .iter()
            .any(|f| f.name == expected_file);
        let is_monomorphized = staged
            .translation
            .name_map
            .modules
            .iter()
            .any(|m| m.lucid_module == group.module && m.sv_module != sim_interface.sv_module);
        if !has_exact_file || is_monomorphized || !overrides.is_empty() {
            needs_restage = true;
        }
        target_instances
            .entry((group.module.clone(), key.params_json.clone()))
            .or_insert_with(|| ExternalLucidInstance {
                module: group.module.clone(),
                params: overrides,
            });
    }
    let target_instances: Vec<ExternalLucidInstance> = target_instances.into_values().collect();

    let mut report_all_errored =
        |message: String, group_order: Vec<GroupKey>, mut groups: BTreeMap<GroupKey, Group>| {
            for key in group_order {
                if let Some(group) = groups.remove(&key) {
                    for test in group.tests {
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
        };

    let restaged = if needs_restage && !target_instances.is_empty() {
        match stage_with_benches_and_instances(
            workspace,
            options.out_dir.join("staged_python"),
            &[],
            &target_instances,
        ) {
            Ok(design) => Some(design),
            Err(error) => {
                report_all_errored(error.to_string(), group_order, groups);
                return reports;
            }
        }
    } else {
        None
    };
    let effective_staged = restaged.as_ref().unwrap_or(staged);

    let mut builder = match ManifestBuilder::new(effective_staged, toolchain, &options.out_dir) {
        Ok(builder) => builder.with_trace(options.trace),
        Err(error) => {
            report_all_errored(error.to_string(), group_order, groups);
            return reports;
        }
    };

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
        Err(ProcessError::Cancelled) => "simulation cancelled".to_owned(),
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
        ProcessError::Cancelled => "simulation cancelled".to_owned(),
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

fn matches_filter(test: &CollectedTest, lower_pattern: Option<&str>) -> bool {
    let Some(pattern) = lower_pattern else {
        return true;
    };
    test.name.to_ascii_lowercase().contains(pattern)
        || test.base_name.to_ascii_lowercase().contains(pattern)
        || test.py_module.to_ascii_lowercase().contains(pattern)
        || test
            .file
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains(pattern)
}

fn resolve_collected_test(
    test: &CollectedTest,
    default_top: Option<&str>,
    options: &SimOptions,
    toolchain: &Toolchain,
) -> Result<(String, Simulator), String> {
    let per_test_sim = test.simulator.as_deref().map(parse_simulator).transpose()?;
    let simulator = resolve_simulator(options.simulator, per_test_sim, options.default_simulator);
    require(simulator, toolchain, true)?;
    let module = test
        .target_module
        .clone()
        .or_else(|| default_top.map(str::to_owned))
        .ok_or_else(|| {
            "no @alchitry.target(...) specified and the project has no top module".to_owned()
        })?;
    Ok((module, simulator))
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
    use std::{collections::BTreeMap, path::PathBuf};

    use alchitry_project::Workspace;
    use alchitry_toolchain::Profile;
    use lucid_sv::{NameMap, Translation};

    use crate::{SimOptions, Simulator, StagedDesign, TestStatus, test_toolchain};

    use super::{CollectedTest, matches_filter, resolve_collected_test, run_python_tests};

    fn dummy_staged() -> StagedDesign {
        StagedDesign {
            source_directory: PathBuf::from("staged"),
            sources: Vec::new(),
            includes: Vec::new(),
            defines: Vec::new(),
            extra_toplevels: Vec::new(),
            translation: Translation {
                files: Vec::new(),
                diagnostics: Vec::new(),
                name_map: NameMap::default(),
                hls_reports: Vec::new(),
            },
        }
    }

    fn collected_test(
        name: &str,
        target_module: Option<&str>,
        simulator: Option<&str>,
    ) -> CollectedTest {
        CollectedTest {
            file: PathBuf::from("tests/test_counter.py"),
            py_module: "test_counter".to_owned(),
            name: name.to_owned(),
            base_name: name.split('/').next().unwrap_or(name).to_owned(),
            target_module: target_module.map(str::to_owned),
            params: BTreeMap::new(),
            simulator: simulator.map(str::to_owned),
        }
    }

    #[test]
    fn run_python_tests_returns_empty_for_no_files_and_errors_without_sim_profile() {
        let staged = dummy_staged();
        let mut ws = Workspace::new();
        let mut tc = test_toolchain();
        tc.installed.profiles = vec![Profile::Ice40];
        let opts = SimOptions::default();

        assert!(run_python_tests(&staged, &[], &tc, &opts, &mut ws).is_empty());

        let reports =
            run_python_tests(&staged, &[PathBuf::from("tests/a.py")], &tc, &opts, &mut ws);
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].status, TestStatus::Errored);
        assert_eq!(reports[0].name, "<toolchain>");
    }

    #[test]
    fn matches_filter_checks_name_base_module_and_file_case_insensitively() {
        let test = collected_test("button_lights_led/button=2", Some("top"), None);
        assert!(matches_filter(&test, None));
        assert!(matches_filter(&test, Some("button=2")));
        assert!(matches_filter(&test, Some("button_lights")));
        assert!(matches_filter(&test, Some("test_counter")));
        assert!(matches_filter(&test, Some("tests/test_counter.py")));
        assert!(!matches_filter(&test, Some("nonexistent")));
    }

    #[test]
    fn resolve_collected_test_rejects_invalid_simulator_and_missing_target_without_top() {
        let mut tc = test_toolchain();
        tc.installed.profiles = vec![Profile::Sim];
        let opts = SimOptions::default();

        let bad_sim = collected_test("t1", Some("counter"), Some("modelsim"));
        let err = resolve_collected_test(&bad_sim, Some("top"), &opts, &tc).unwrap_err();
        assert!(err.contains("unknown simulator"), "{err}");

        let no_target = collected_test("t2", None, None);
        let err = resolve_collected_test(&no_target, None, &opts, &tc).unwrap_err();
        assert!(err.contains("@alchitry.target"), "{err}");

        // Falls back to workspace top when target_module is None.
        let (module, sim) = resolve_collected_test(&no_target, Some("alchitry_top"), &opts, &tc)
            .expect("should fall back to workspace top");
        assert_eq!(module, "alchitry_top");
        assert_eq!(sim, Simulator::Icarus);
    }
}
