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
use alchitry_sim::{BoardBinding, InteractiveSim, SimCommand, Simulator, stage};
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
