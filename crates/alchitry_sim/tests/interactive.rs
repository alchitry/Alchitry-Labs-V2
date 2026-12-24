use std::{
    fs,
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use alchitry_boards::Board;
use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, Workspace};
use alchitry_sim::{BoardBinding, CaptureLimit, InteractiveSim, SimCommand, Simulator, stage};
use alchitry_toolchain::{CxxStatus, Toolchain};

fn toolchain() -> Option<Toolchain> {
    match Toolchain::locate() {
        Ok(toolchain) => Some(toolchain),
        Err(error) if std::env::var_os("ALCHITRY_REQUIRE_TOOLCHAIN").is_some() => {
            panic!("required toolchain is missing: {}", error.hint)
        }
        Err(_) => None,
    }
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = workspace_root()
        .join("target")
        .join("interactive-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        thread::sleep(Duration::from_millis(20));
    }
    predicate()
}

fn kill_pid(pid: u32) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .status();
    }
}

fn simulators_to_test(tc: &Toolchain) -> Vec<Simulator> {
    let mut sims = vec![Simulator::Icarus];
    if matches!(tc.cxx, CxxStatus::Available { .. }) {
        sims.push(Simulator::Verilator);
    }
    sims
}

fn stage_blinky_au(out: &std::path::Path) -> (BoardBinding, alchitry_sim::StagedDesign) {
    let library = ComponentLibrary::default();
    let alchitry_acf = library.find("Constraints/alchitry.acf").unwrap();

    let mut workspace = Workspace::new();
    workspace.set_board(Some(Board::AuV2T35));
    workspace
        .upsert_file(
            "alchitry_top.luc",
            r#"module alchitry_top (
    input clk,
    input rst_n,
    output led[8],
    input usb_rx,
    output usb_tx
) {
    sig rst = ~rst_n
    dff ctr[5](.clk(clk), .rst(rst))
    always {
        ctr.d = ctr.q + 1
        led = 8x{ctr.q[4]}
        usb_tx = usb_rx
    }
}
"#,
            FileRole::Source,
        )
        .unwrap();
    workspace
        .upsert_file("alchitry.acf", alchitry_acf.text, FileRole::Library)
        .unwrap();
    workspace.set_top(Some("alchitry_top".to_owned()));

    let binding = BoardBinding::from_project(&mut workspace).unwrap();
    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    (binding, staged)
}

#[test]
fn interactive_sim_blinky_reset_hold_and_release() {
    let Some(tc) = toolchain() else {
        return;
    };
    let out = temp_dir("blinky_reset");
    let (binding, staged) = stage_blinky_au(&out);

    for sim in simulators_to_test(&tc) {
        let interactive =
            InteractiveSim::start(&staged, binding.clone(), &tc, sim, 20_000).unwrap();

        // Wait until the blinking LED reports an intermediate duty cycle and positive rate.
        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = interactive.snapshot();
                s.running
                    && s.total_cycles > 200
                    && s.rate_hz > 0.0
                    && s.leds[0] > 0.2
                    && s.leds[0] < 0.8
            }),
            "{sim:?}: expected blinking LED duty cycle, got {:?}",
            interactive.snapshot()
        );

        // Hold reset: counter stays at 0, so LED duty cycle drops to 0.
        interactive.send(SimCommand::Reset(true));
        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = interactive.snapshot();
                s.leds[0] < 0.05
            }),
            "{sim:?}: expected Reset(true) to hold LED off, got {:?}",
            interactive.snapshot()
        );

        // Release reset: blinking resumes.
        interactive.send(SimCommand::Reset(false));
        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = interactive.snapshot();
                s.leds[0] > 0.2
            }),
            "{sim:?}: expected LED to resume blinking after Reset(false), got {:?}",
            interactive.snapshot()
        );
    }

    let _ = fs::remove_dir_all(out);
}

#[test]
fn interactive_sim_pause_resume_and_set_rate() {
    let Some(tc) = toolchain() else {
        return;
    };
    let out = temp_dir("blinky_pause");
    let (binding, staged) = stage_blinky_au(&out);

    for sim in simulators_to_test(&tc) {
        let interactive =
            InteractiveSim::start(&staged, binding.clone(), &tc, sim, 20_000).unwrap();

        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = interactive.snapshot();
                s.running && s.total_cycles > 200
            }),
            "{sim:?}: expected cycles to advance, got {:?}",
            interactive.snapshot()
        );

        // Pause stops cycle advancement; Resume restarts it at the updated rate.
        interactive.send(SimCommand::Pause);
        assert!(wait_until(Duration::from_secs(2), || !interactive
            .snapshot()
            .running));
        let paused_cycles = interactive.snapshot().total_cycles;
        thread::sleep(Duration::from_millis(120));
        assert_eq!(
            interactive.snapshot().total_cycles,
            paused_cycles,
            "{sim:?}: cycles advanced while paused"
        );

        interactive.send(SimCommand::SetRate(40_000));
        interactive.send(SimCommand::Resume);
        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = interactive.snapshot();
                s.running && s.total_cycles > paused_cycles + 100
            }),
            "{sim:?}: expected cycles to advance after Resume, got {:?}",
            interactive.snapshot()
        );
    }

    let _ = fs::remove_dir_all(out);
}

#[test]
fn io_v2_demo_buttons_dips_leds_and_seven_seg() {
    let Some(tc) = toolchain() else {
        return;
    };
    let out = temp_dir("io v2 demo");
    let project_dir =
        workspace_root().join("crates/alchitry_library/library/projects/Lucid/Io V2 Demo");
    let alp_path = project_dir.join("Io V2 Demo.alp");
    let text = fs::read_to_string(&alp_path).unwrap();
    let mut workspace = Workspace::new();
    workspace.load_project(&alp_path, text, &ComponentLibrary::default());

    let binding = BoardBinding::from_project(&mut workspace).unwrap();
    let io = binding
        .io
        .as_ref()
        .expect("Io V2 binding should be detected");
    assert!(io.buttons.iter().all(Option::is_some));
    assert!(io.leds.iter().flatten().all(Option::is_some));
    assert!(io.dips.iter().flatten().all(Option::is_some));
    assert!(io.segments.iter().all(Option::is_some));
    assert!(io.selects.iter().all(Option::is_some));

    let staged = stage(&mut workspace, out.join("staged")).unwrap();

    for sim in simulators_to_test(&tc) {
        let interactive =
            InteractiveSim::start(&staged, binding.clone(), &tc, sim, 20_000).unwrap();

        // Io V2 Demo connects `led = c{3b0, io_button}`, `io_led = io_dip`, and drives 7-seg.
        interactive.send(SimCommand::Button(2, true));
        interactive.send(SimCommand::Dip(1, 3, true));

        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = interactive.snapshot();
                let Some(io_snap) = &s.io else {
                    return false;
                };
                let any_seg = io_snap.segments.iter().flatten().any(|&duty| duty > 0.05);
                s.leds[2] > 0.9 && io_snap.leds[1][3] > 0.9 && any_seg
            }),
            "{sim:?}: expected button->led, dip->io_led, and active 7-seg, got {:?}",
            interactive.snapshot()
        );

        interactive.send(SimCommand::Button(2, false));
        assert!(
            wait_until(Duration::from_secs(5), || interactive.snapshot().leds[2]
                < 0.1),
            "{sim:?}: expected led[2] to turn off, got {:?}",
            interactive.snapshot()
        );
    }

    let _ = fs::remove_dir_all(out);
}

#[test]
fn interactive_sim_survives_harness_crash_and_can_restart() {
    let Some(tc) = toolchain() else {
        return;
    };
    let out = temp_dir("crash_recovery");
    let library = ComponentLibrary::default();
    let alchitry_acf = library.find("Constraints/alchitry.acf").unwrap();

    let mut workspace = Workspace::new();
    workspace.set_board(Some(Board::AuV2T35));
    workspace
        .upsert_file(
            "alchitry_top.luc",
            r#"module alchitry_top (
    input clk,
    input rst_n,
    output led[8],
    input usb_rx,
    output usb_tx
) {
    always {
        led = 8hFF
        usb_tx = usb_rx
    }
}
"#,
            FileRole::Source,
        )
        .unwrap();
    workspace
        .upsert_file("alchitry.acf", alchitry_acf.text, FileRole::Library)
        .unwrap();
    workspace.set_top(Some("alchitry_top".to_owned()));

    let binding = BoardBinding::from_project(&mut workspace).unwrap();
    let staged = stage(&mut workspace, out.join("staged")).unwrap();
    let interactive =
        InteractiveSim::start(&staged, binding, &tc, Simulator::Icarus, 10_000).unwrap();

    assert!(wait_until(Duration::from_secs(5), || {
        interactive.snapshot().total_cycles > 50
    }));
    let pid = interactive
        .harness_pid()
        .expect("harness pid should be set");
    kill_pid(pid);

    assert!(
        wait_until(Duration::from_secs(5), || {
            let s = interactive.snapshot();
            !s.running && s.crashed.is_some()
        }),
        "expected crash to be detected without panicking, got {:?}",
        interactive.snapshot()
    );

    // Restart spawns a fresh harness and resumes cleanly.
    interactive.send(SimCommand::Restart);
    assert!(
        wait_until(Duration::from_secs(5), || {
            let s = interactive.snapshot();
            s.running && s.crashed.is_none() && s.total_cycles > 50 && s.leds[0] > 0.9
        }),
        "expected Restart to revive simulation, got {:?}",
        interactive.snapshot()
    );

    let _ = fs::remove_dir_all(out);
}

#[test]
fn interactive_sim_step_uart_loopback_and_vcd_capture() {
    let Some(tc) = toolchain() else {
        return;
    };
    let out = temp_dir("blinky_enhancements");
    let (binding, staged) = stage_blinky_au(&out);
    assert!(
        binding.uart.is_some(),
        "blinky_au must resolve usb_rx/usb_tx"
    );

    for sim in simulators_to_test(&tc) {
        let interactive =
            InteractiveSim::start(&staged, binding.clone(), &tc, sim, 20_000).unwrap();

        // Pause and verify deterministic +1, +10, +100 stepping.
        interactive.send(SimCommand::Pause);
        assert!(wait_until(Duration::from_secs(2), || !interactive
            .snapshot()
            .running));
        let base = interactive.snapshot().total_cycles;
        interactive.send(SimCommand::Step(1));
        assert!(wait_until(Duration::from_secs(2), || {
            interactive.snapshot().total_cycles == base + 1
        }));
        interactive.send(SimCommand::Step(10));
        assert!(wait_until(Duration::from_secs(2), || {
            interactive.snapshot().total_cycles == base + 11
        }));
        interactive.send(SimCommand::Step(100));
        assert!(wait_until(Duration::from_secs(2), || {
            let s = interactive.snapshot();
            !s.running && s.total_cycles == base + 111
        }));

        // Virtual UART loopback (`usb_tx = usb_rx`) decodes sent bytes cleanly.
        interactive.send(SimCommand::SetUartCyclesPerBit(10));
        interactive.send(SimCommand::SendUart(b"OK!".to_vec()));
        interactive.send(SimCommand::Step(400));
        assert!(
            wait_until(Duration::from_secs(5), || {
                interactive.snapshot().uart_rx_bytes == b"OK!"
            }),
            "{sim:?}: expected UART loopback bytes, got {:?}",
            interactive.snapshot().uart_rx_bytes
        );

        // Capture a 64-cycle VCD waveform via stepping and verify alchitry_waveform loads it cleanly.
        let vcd_path = out.join(format!("capture_{sim:?}.vcd"));
        interactive.send(SimCommand::CaptureWaveform {
            limit: CaptureLimit::Cycles(64),
            output_path: vcd_path.clone(),
        });
        interactive.send(SimCommand::Step(64));
        assert!(
            wait_until(Duration::from_secs(5), || {
                interactive
                    .snapshot()
                    .last_capture
                    .is_some_and(|c| c.error.is_none() && c.output_path == vcd_path)
            }),
            "{sim:?}: expected VCD capture completion, got {:?}",
            interactive.snapshot().last_capture
        );
        let loaded = alchitry_sim::load_waveform(
            &vcd_path,
            &alchitry_sim::WaveformLoadOptions {
                style: alchitry_sim::ScopeStyle::Dut,
                target_module: Some(&binding.top_module),
                ports: &binding.port_shapes(),
                name_map: None,
                sim_time_ps_hint: 640_000,
            },
        )
        .expect("captured VCD should load cleanly");
        assert_eq!(loaded.duration_ps, 640_000);
        assert!(!loaded.groups.is_empty());

        // Capture a live real-time duration (200 ms) while running and verify pacing + valid VCD.
        let timed_vcd = out.join(format!("capture_timed_{sim:?}.vcd"));
        let start = Instant::now();
        interactive.send(SimCommand::CaptureWaveform {
            limit: CaptureLimit::Duration(Duration::from_millis(200)),
            output_path: timed_vcd.clone(),
        });
        interactive.send(SimCommand::Resume);
        assert!(
            wait_until(Duration::from_secs(5), || {
                interactive
                    .snapshot()
                    .last_capture
                    .is_some_and(|c| c.error.is_none() && c.output_path == timed_vcd)
            }),
            "{sim:?}: expected timed VCD capture completion, got {:?}",
            interactive.snapshot().last_capture
        );
        assert!(
            start.elapsed() >= Duration::from_millis(150),
            "{sim:?}: expected 200ms timed capture to pace in real time, got {:?}",
            start.elapsed()
        );
        let timed_cap = interactive.snapshot().last_capture.unwrap();
        let loaded_timed = alchitry_sim::load_waveform(
            &timed_vcd,
            &alchitry_sim::WaveformLoadOptions {
                style: alchitry_sim::ScopeStyle::Dut,
                target_module: Some(&binding.top_module),
                ports: &binding.port_shapes(),
                name_map: None,
                sim_time_ps_hint: timed_cap.cycles.saturating_mul(10_000),
            },
        )
        .expect("timed captured VCD should load cleanly");
        assert_eq!(
            loaded_timed.duration_ps,
            timed_cap.cycles.saturating_mul(10_000)
        );
    }

    let _ = fs::remove_dir_all(out);
}
