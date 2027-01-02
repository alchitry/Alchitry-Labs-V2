use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
};

use alchitry_project::Workspace;
use alchitry_toolchain::Toolchain;

use crate::{
    PortShape, PyDriverEvent, RunSummary, SimError, SimOptions, TestReport,
    manifest::port_shapes_for_module,
    run_python_tests_with_cancel,
    stage::stage_with_benches,
    sv_bench::{
        collect_staged_headers, detect_sv_bench_top_with_headers, infer_sv_bench_dut_instance,
        run_sv_bench_with_ports_and_cancel,
    },
};

#[derive(Clone, Debug)]
pub enum SimulationEvent {
    Python(PyDriverEvent),
    SystemVerilog(TestReport),
    Summary(RunSummary),
}

pub struct SimulationRequest<'a> {
    pub workspace: &'a mut Workspace,
    pub output_directory: &'a Path,
    pub python_tests: &'a [PathBuf],
    pub system_verilog_benches: &'a [PathBuf],
    pub toolchain: &'a Toolchain,
    pub options: &'a SimOptions,
    pub cancelled: &'a AtomicBool,
}

pub fn run_project_tests_with_cancel(
    request: SimulationRequest<'_>,
    on_event: &mut impl FnMut(&SimulationEvent),
) -> Result<RunSummary, SimError> {
    let staged = stage_with_benches(
        request.workspace,
        request.output_directory.join("staged"),
        request.system_verilog_benches,
    )?;
    let mut reports = run_python_tests_with_cancel(
        &staged,
        request.python_tests,
        request.toolchain,
        request.options,
        request.workspace,
        request.cancelled,
        &mut |event| on_event(&SimulationEvent::Python(event.clone())),
    );

    let lower_filter = request
        .options
        .filter
        .as_deref()
        .map(str::to_ascii_lowercase);
    let filtered_benches: Vec<&PathBuf> = request
        .system_verilog_benches
        .iter()
        .filter(|bench| {
            lower_filter.as_ref().is_none_or(|pattern| {
                bench
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .contains(pattern)
            })
        })
        .collect();

    if !filtered_benches.is_empty() && !request.cancelled.load(Ordering::Relaxed) {
        // Precompute DUT PortShapes (including instantiation parameter overrides) for each SV
        // testbench using `workspace` before spawning workers.
        let known_modules: HashSet<String> = staged
            .translation
            .name_map
            .all_modules()
            .flat_map(|m| [m.lucid_module.clone(), m.sv_module.clone()])
            .collect();
        let staged_headers = collect_staged_headers(&staged.includes);
        let sv_defines = request.workspace.sv_defines().to_vec();
        let bench_jobs: Vec<(&PathBuf, Vec<PortShape>)> = filtered_benches
            .into_iter()
            .map(|bench| {
                let ports = fs::read_to_string(bench)
                    .ok()
                    .and_then(|text| {
                        let top =
                            detect_sv_bench_top_with_headers(bench, &text, &staged_headers).ok()?;
                        let (dut_module, dut_instance) =
                            infer_sv_bench_dut_instance(bench, &text, &top, &known_modules)?;
                        let param_overrides = sv_adapter::extract_sv_instance_param_overrides(
                            bench,
                            &text,
                            &staged_headers,
                            &sv_defines,
                            &staged.includes,
                            &top,
                            &dut_instance,
                        );
                        Some(port_shapes_for_module(
                            request.workspace,
                            &staged,
                            &dut_module,
                            &param_overrides,
                        ))
                    })
                    .unwrap_or_default();
                (bench, ports)
            })
            .collect();

        let worker_count = request.options.jobs.max(1).min(bench_jobs.len());
        if worker_count <= 1 {
            for (bench, dut_ports) in bench_jobs {
                if request.cancelled.load(Ordering::Relaxed) {
                    break;
                }
                let report = run_sv_bench_with_ports_and_cancel(
                    &staged,
                    bench,
                    request.toolchain,
                    request.options,
                    dut_ports,
                    request.cancelled,
                );
                on_event(&SimulationEvent::SystemVerilog(report.clone()));
                reports.push(report);
            }
        } else {
            let mut per_bench_options = request.options.clone();
            per_bench_options.jobs = (request.options.jobs / worker_count).max(1);
            let next_idx = AtomicUsize::new(0);
            let total = bench_jobs.len();
            let mut ordered: Vec<Option<TestReport>> = vec![None; total];

            std::thread::scope(|scope| {
                let (tx, rx) = mpsc::channel::<(usize, TestReport)>();
                for _ in 0..worker_count {
                    let tx = tx.clone();
                    let next_idx = &next_idx;
                    let bench_jobs = &bench_jobs;
                    let staged = &staged;
                    let toolchain = request.toolchain;
                    let opts = &per_bench_options;
                    let cancelled = request.cancelled;
                    scope.spawn(move || {
                        loop {
                            if cancelled.load(Ordering::Relaxed) {
                                break;
                            }
                            let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                            if idx >= bench_jobs.len() {
                                break;
                            }
                            let (bench, ref dut_ports) = bench_jobs[idx];
                            let report = run_sv_bench_with_ports_and_cancel(
                                staged,
                                bench,
                                toolchain,
                                opts,
                                dut_ports.clone(),
                                cancelled,
                            );
                            if tx.send((idx, report)).is_err() {
                                break;
                            }
                        }
                    });
                }
                drop(tx);
                for (idx, report) in rx {
                    on_event(&SimulationEvent::SystemVerilog(report.clone()));
                    ordered[idx] = Some(report);
                }
            });

            reports.extend(ordered.into_iter().flatten());
        }
    }

    let summary = RunSummary::from_reports(reports);
    on_event(&SimulationEvent::Summary(summary.clone()));
    Ok(summary)
}

pub fn run_project_tests(
    workspace: &mut Workspace,
    output_directory: impl AsRef<Path>,
    python_tests: &[PathBuf],
    system_verilog_benches: &[PathBuf],
    toolchain: &Toolchain,
    options: &SimOptions,
    on_event: &mut impl FnMut(&SimulationEvent),
) -> Result<RunSummary, SimError> {
    let cancelled = AtomicBool::new(false);
    run_project_tests_with_cancel(
        SimulationRequest {
            workspace,
            output_directory: output_directory.as_ref(),
            python_tests,
            system_verilog_benches,
            toolchain,
            options,
            cancelled: &cancelled,
        },
        on_event,
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_project::{FileRole, Workspace};
    use alchitry_toolchain::Profile;

    use crate::{SimOptions, SimulationEvent, run_project_tests, test_toolchain};

    #[test]
    fn run_project_tests_handles_empty_suites_and_filters_out_unmatched_sv_benches() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "top.luc",
                "module top (input a, output b) {\n    always {\n        b = a\n    }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));

        let out =
            std::env::temp_dir().join(format!("alchitry-sim-run-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);

        let mut tc = test_toolchain();
        tc.installed.profiles = vec![Profile::Sim];
        let options = SimOptions {
            out_dir: out.join("sim"),
            filter: Some("only_matching_pattern".to_owned()),
            ..SimOptions::default()
        };

        let mut saw_summary = false;
        let summary = run_project_tests(
            &mut workspace,
            &out,
            &[],
            &[PathBuf::from("tests/unrelated_tb.sv")],
            &tc,
            &options,
            &mut |event| {
                if matches!(event, SimulationEvent::Summary(_)) {
                    saw_summary = true;
                }
            },
        )
        .unwrap();

        assert!(saw_summary);
        assert!(summary.reports.is_empty());
        assert!(summary.success());
        let _ = std::fs::remove_dir_all(&out);
    }
}
