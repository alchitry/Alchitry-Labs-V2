use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    process::Child,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use alchitry_boards::{Board, ConverterVersion};
use alchitry_constraints::{PinConstraint, PortDirection, PortType, Selector, TopPorts};
use alchitry_project::Workspace;
use alchitry_toolchain::Toolchain;

use crate::{
    SimError, Simulator, StagedDesign,
    harness::{BuiltHarness, build_harness},
};

const IO_V2_LEDS: [[&str; 8]; 3] = [
    ["A70", "A72", "A76", "A78", "A77", "A75", "A71", "A69"],
    ["A65", "A63", "A59", "A57", "A53", "A51", "A47", "A45"],
    ["A41", "A39", "A35", "A33", "A29", "A27", "A30", "A34"],
];
const IO_V2_DIPS: [[&str; 8]; 3] = [
    ["A66", "A64", "A60", "A58", "A54", "A52", "A48", "A46"],
    ["A42", "A40", "A36", "B18", "B16", "B12", "B10", "B6"],
    ["B4", "B3", "B5", "B9", "B11", "B15", "B17", "B21"],
];
const IO_V2_BUTTONS: [&str; 5] = ["A24", "A22", "A18", "A16", "A28"];
const IO_V2_SELECTS: [&str; 4] = ["A4", "A6", "A12", "A10"];
const IO_V2_SEGMENTS: [&str; 8] = ["A9", "A3", "A21", "A15", "A11", "A5", "A23", "A17"];

const IO_V1_LEDS: [[&str; 8]; 3] = [
    ["B21", "B20", "B18", "B17", "B15", "B14", "B12", "B11"],
    ["B9", "B8", "B6", "B5", "B3", "B2", "A24", "A23"],
    ["A21", "A20", "A18", "A17", "A15", "A14", "A12", "A11"],
];
const IO_V1_DIPS: [[&str; 8]; 3] = [
    ["B30", "B31", "B33", "B34", "B36", "B37", "B39", "B40"],
    ["B42", "B43", "B45", "B46", "B48", "B49", "A27", "A28"],
    ["A30", "A31", "A33", "A34", "A36", "A37", "A39", "A40"],
];
const IO_V1_BUTTONS: [&str; 5] = ["B28", "B27", "B23", "B24", "C49"];
const IO_V1_SELECTS: [&str; 4] = ["A9", "A8", "A42", "A43"];
const IO_V1_SEGMENTS: [&str; 8] = ["A5", "A6", "A48", "A46", "A45", "A3", "A2", "A49"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitRef {
    pub port: String,
    pub bit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortDecl {
    pub lucid_name: String,
    pub sv_name: String,
    pub direction: PortDirection,
    pub bits: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IoBinding {
    pub version: ConverterVersion,
    pub leds: [[Option<BitRef>; 8]; 3],
    pub dips: [[Option<BitRef>; 8]; 3],
    pub buttons: [Option<BitRef>; 5],
    pub segments: [Option<BitRef>; 8],
    pub selects: [Option<BitRef>; 4],
}

impl Default for IoBinding {
    fn default() -> Self {
        Self {
            version: ConverterVersion::V2,
            leds: Default::default(),
            dips: Default::default(),
            buttons: Default::default(),
            segments: Default::default(),
            selects: Default::default(),
        }
    }
}

impl IoBinding {
    fn is_empty(&self) -> bool {
        self.leds.iter().flatten().all(Option::is_none)
            && self.dips.iter().flatten().all(Option::is_none)
            && self.buttons.iter().all(Option::is_none)
            && self.segments.iter().all(Option::is_none)
            && self.selects.iter().all(Option::is_none)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardBinding {
    pub board: Option<Board>,
    pub top_module: String,
    pub sv_top_module: String,
    pub ports: Vec<PortDecl>,
    pub clock: String,
    pub reset: Option<(String, bool)>,
    pub leds: [Option<BitRef>; 8],
    pub io: Option<IoBinding>,
}

impl BoardBinding {
    pub fn from_project(workspace: &mut Workspace) -> Result<Self, SimError> {
        let top_module = workspace
            .top()
            .ok_or_else(|| SimError::InvalidTarget(vec!["project has no top module".to_owned()]))?
            .to_owned();
        let top_ports = workspace.top_ports().ok_or_else(|| {
            SimError::InvalidTarget(vec![format!(
                "could not resolve ports of top module '{top_module}'"
            )])
        })?;
        let constraints = workspace.constraint_set();
        let board = workspace.board();

        // Map Lucid top port names to SV names via simulation translation name_map when available.
        let translation =
            workspace.translate_with(&lucid_sv::TranslateOptions { simulation: true });
        let mut sv_names = HashMap::<String, String>::new();
        let mut sv_top_module = top_module.clone();
        if let Some(module_map) = translation
            .name_map
            .modules
            .iter()
            .find(|module| module.lucid_module == top_module)
        {
            sv_top_module = module_map.sv_module.clone();
            for signal in &module_map.signals {
                sv_names.insert(signal.lucid_name.clone(), signal.sv_name.clone());
            }
        }

        let mut ports = Vec::with_capacity(top_ports.ports.len());
        for port in &top_ports.ports {
            let bits = port.width.bit_count().ok_or_else(|| {
                SimError::InvalidTarget(vec![format!(
                    "top port '{}' does not have a known constant width",
                    port.name
                )])
            })?;
            let sv_name = sv_names
                .get(&port.name)
                .cloned()
                .unwrap_or_else(|| port.name.clone());
            ports.push(PortDecl {
                lucid_name: port.name.clone(),
                sv_name,
                direction: port.direction,
                bits: bits as u32,
            });
        }

        // Index constraints by ACF pin name and by resolved FPGA pin.
        let mut by_pin = HashMap::<String, BitRef>::new();
        let mut by_fpga_pin = HashMap::<String, BitRef>::new();
        for pin in &constraints.pins {
            if let Some(bit_ref) = resolve_pin_bit(pin, &top_ports, &sv_names) {
                by_pin.insert(pin.pin.to_ascii_uppercase(), bit_ref.clone());
                if let Some(fpga_pin) = &pin.fpga_pin {
                    by_fpga_pin.insert(fpga_pin.to_ascii_uppercase(), bit_ref);
                }
            }
        }

        let clock = by_pin
            .get("CLOCK")
            .map(|bit_ref| bit_ref.port.clone())
            .or_else(|| {
                ports
                    .iter()
                    .find(|port| port.lucid_name == "clk" && port.direction == PortDirection::Input)
                    .map(|port| port.sv_name.clone())
            })
            .ok_or_else(|| {
                SimError::InvalidTarget(vec![
                    "no CLOCK constraint (or `clk` port) found for interactive simulation"
                        .to_owned(),
                ])
            })?;

        let reset = by_pin
            .get("RESET")
            .map(|bit_ref| (bit_ref.port.clone(), true));

        let leds = std::array::from_fn(|index| by_pin.get(&format!("LED{index}")).cloned());

        let v2_io = bind_io_table(
            board,
            ConverterVersion::V2,
            &by_pin,
            &by_fpga_pin,
            &IO_V2_LEDS,
            &IO_V2_DIPS,
            &IO_V2_BUTTONS,
            &IO_V2_SELECTS,
            &IO_V2_SEGMENTS,
        );
        let v1_io = bind_io_table(
            board,
            ConverterVersion::V1,
            &by_pin,
            &by_fpga_pin,
            &IO_V1_LEDS,
            &IO_V1_DIPS,
            &IO_V1_BUTTONS,
            &IO_V1_SELECTS,
            &IO_V1_SEGMENTS,
        );
        let v2_count = io_match_count(&v2_io);
        let v1_count = io_match_count(&v1_io);
        let prefer_v2 = board.is_some_and(|board| {
            matches!(
                board,
                Board::AuV2T35 | Board::AuV2T50 | Board::CuV2 | Board::PtV2T100 | Board::PtV2T200
            )
        });
        let io = if v2_count == 0 && v1_count == 0 {
            None
        } else if v2_count > v1_count || (v2_count == v1_count && prefer_v2) {
            Some(v2_io)
        } else {
            Some(v1_io)
        };

        Ok(Self {
            board,
            top_module,
            sv_top_module,
            ports,
            clock,
            reset,
            leds,
            io: io.filter(|binding| !binding.is_empty()),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn bind_io_table(
    board: Option<Board>,
    version: ConverterVersion,
    by_pin: &HashMap<String, BitRef>,
    by_fpga_pin: &HashMap<String, BitRef>,
    led_pins: &[[&str; 8]; 3],
    dip_pins: &[[&str; 8]; 3],
    button_pins: &[&str; 5],
    select_pins: &[&str; 4],
    segment_pins: &[&str; 8],
) -> IoBinding {
    let has_version_converter = board.is_some_and(|board| {
        board
            .converters()
            .iter()
            .any(|converter| converter.version == version)
    });
    let lookup = |pin_name: &str| -> Option<BitRef> {
        // Resolve through the board's pin converter first when a board is set, so V1/V2
        // pinouts on V2 boards resolve via FPGA pins without colliding on shared names like A9.
        if let Some(board) = board
            && has_version_converter
            && !by_fpga_pin.is_empty()
        {
            for converter in board.converters() {
                if converter.version == version
                    && let Some(pin) = converter.pin(pin_name)
                    && let Some(found) = by_fpga_pin.get(&pin.fpga_pin.to_ascii_uppercase())
                {
                    return Some(found.clone());
                }
            }
            return None;
        }
        by_pin.get(&pin_name.to_ascii_uppercase()).cloned()
    };

    IoBinding {
        version,
        leds: std::array::from_fn(|bank| std::array::from_fn(|bit| lookup(led_pins[bank][bit]))),
        dips: std::array::from_fn(|bank| std::array::from_fn(|bit| lookup(dip_pins[bank][bit]))),
        buttons: std::array::from_fn(|index| lookup(button_pins[index])),
        segments: std::array::from_fn(|index| lookup(segment_pins[index])),
        selects: std::array::from_fn(|index| lookup(select_pins[index])),
    }
}

fn io_match_count(io: &IoBinding) -> usize {
    io.leds.iter().flatten().filter(|x| x.is_some()).count()
        + io.dips.iter().flatten().filter(|x| x.is_some()).count()
        + io.buttons.iter().filter(|x| x.is_some()).count()
        + io.segments.iter().filter(|x| x.is_some()).count()
        + io.selects.iter().filter(|x| x.is_some()).count()
}

fn resolve_pin_bit(
    pin: &PinConstraint,
    top: &TopPorts,
    sv_names: &HashMap<String, String>,
) -> Option<BitRef> {
    let port = top.get(&pin.port.name)?;
    let sv_port = sv_names
        .get(&port.name)
        .cloned()
        .unwrap_or_else(|| port.name.clone());
    if pin.port.selectors.is_empty() {
        return (port.width.bit_count()? == 1).then_some(BitRef {
            port: sv_port,
            bit: 0,
        });
    }
    let single_bit = PortType::Bits(1);
    let mut offset = 0u64;
    let mut current = &port.width;
    for selector in &pin.port.selectors {
        match (selector, current) {
            (Selector::Index(index), PortType::Array(size, element)) if *index < *size => {
                offset =
                    offset.checked_add(u64::from(*index).checked_mul(element.bit_count()?)?)?;
                current = element;
            }
            (Selector::Index(index), PortType::Bits(width)) if *index < *width => {
                offset = offset.checked_add(u64::from(*index))?;
                current = &single_bit;
            }
            (Selector::Member(member), PortType::Struct(members)) => {
                let total = current.bit_count()?;
                let mut consumed = 0u64;
                let mut found = None;
                for (member_name, member_type) in members {
                    let bits = member_type.bit_count()?;
                    let lsb = total.checked_sub(consumed + bits)?;
                    if member_name == member {
                        offset = offset.checked_add(lsb)?;
                        found = Some(member_type);
                        break;
                    }
                    consumed += bits;
                }
                current = found?;
            }
            _ => return None,
        }
    }
    (current.bit_count()? == 1).then_some(BitRef {
        port: sv_port,
        bit: offset as u32,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SimCommand {
    Pause,
    Resume,
    Restart,
    SetRate(u64),
    Reset(bool),
    Button(usize, bool),
    Dip(usize, usize, bool),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IoSnapshot {
    pub leds: [[f32; 8]; 3],
    pub segments: [[f32; 8]; 4],
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardSnapshot {
    pub running: bool,
    pub rate_hz: f64,
    pub total_cycles: u64,
    pub leds: [f32; 8],
    pub io: Option<IoSnapshot>,
    pub crashed: Option<String>,
}

enum WorkerMsg {
    Command(SimCommand),
    Stop,
}

pub struct InteractiveSim {
    sender: mpsc::Sender<WorkerMsg>,
    snapshot: Arc<Mutex<BoardSnapshot>>,
    harness_pid: Arc<AtomicU32>,
    worker: Option<thread::JoinHandle<()>>,
}

impl InteractiveSim {
    pub fn start(
        staged: &StagedDesign,
        binding: BoardBinding,
        toolchain: &Toolchain,
        simulator: Simulator,
        rate_hz: u64,
    ) -> Result<Self, SimError> {
        let built = build_harness(staged, &binding, toolchain, simulator)?;
        let initial_snapshot = BoardSnapshot {
            running: true,
            rate_hz: 0.0,
            total_cycles: 0,
            leds: [0.0; 8],
            io: binding.io.as_ref().map(|_| IoSnapshot::default()),
            crashed: None,
        };
        let snapshot = Arc::new(Mutex::new(initial_snapshot));
        let harness_pid = Arc::new(AtomicU32::new(0));
        let (sender, receiver) = mpsc::channel::<WorkerMsg>();

        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let snapshot_ref = snapshot.clone();
        let pid_ref = harness_pid.clone();
        let toolchain_owned = toolchain.clone();

        let worker = thread::spawn(move || {
            worker_loop(
                built,
                binding,
                toolchain_owned,
                rate_hz.max(1),
                receiver,
                snapshot_ref,
                pid_ref,
                ready_tx,
            );
        });

        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => Ok(Self {
                sender,
                snapshot,
                harness_pid,
                worker: Some(worker),
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(SimError::Build(error))
            }
            Err(_) => {
                let _ = sender.send(WorkerMsg::Stop);
                let _ = worker.join();
                Err(SimError::Build(
                    "interactive harness timed out waiting for READY".to_owned(),
                ))
            }
        }
    }

    pub fn send(&self, command: SimCommand) {
        let _ = self.sender.send(WorkerMsg::Command(command));
    }

    pub fn snapshot(&self) -> BoardSnapshot {
        self.snapshot
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub fn harness_pid(&self) -> Option<u32> {
        let pid = self.harness_pid.load(Ordering::Relaxed);
        (pid != 0).then_some(pid)
    }
}

impl Drop for InteractiveSim {
    fn drop(&mut self) {
        let _ = self.sender.send(WorkerMsg::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct LiveHarness {
    child: Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
}

impl LiveHarness {
    fn spawn(
        built: &BuiltHarness,
        toolchain: &Toolchain,
        pid_slot: &AtomicU32,
    ) -> Result<Self, String> {
        let mut child = built
            .spawn(toolchain)
            .map_err(|error| format!("failed to start interactive harness: {error}"))?;
        pid_slot.store(child.id(), Ordering::Relaxed);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "interactive harness has no stdin pipe".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "interactive harness has no stdout pipe".to_owned())?;
        let mut reader = BufReader::new(stdout);
        let mut ready_line = String::new();
        loop {
            ready_line.clear();
            match reader.read_line(&mut ready_line) {
                Ok(0) => {
                    let status = child.wait().ok();
                    pid_slot.store(0, Ordering::Relaxed);
                    return Err(format!(
                        "interactive harness exited before READY (status: {status:?})"
                    ));
                }
                Ok(_) => {
                    if ready_line.trim() == "READY" {
                        break;
                    }
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    pid_slot.store(0, Ordering::Relaxed);
                    return Err(format!("failed reading READY from harness: {error}"));
                }
            }
        }
        Ok(Self {
            child,
            stdin,
            stdout: reader,
        })
    }

    fn write_cmd(&mut self, cmd: &str) -> Result<(), String> {
        self.stdin
            .write_all(cmd.as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|error| format!("failed writing to interactive harness: {error}"))
    }

    fn read_snapshot_line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        loop {
            line.clear();
            match self.stdout.read_line(&mut line) {
                Ok(0) => {
                    let status = self.child.try_wait().ok().flatten();
                    return Err(format!(
                        "interactive harness terminated unexpectedly (status: {status:?})"
                    ));
                }
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.starts_with("S ") {
                        return Ok(trimmed.to_owned());
                    }
                }
                Err(error) => {
                    return Err(format!("failed reading snapshot from harness: {error}"));
                }
            }
        }
    }

    fn shutdown(mut self, pid_slot: &AtomicU32) {
        let _ = self.stdin.write_all(b"X\n");
        let _ = self.stdin.flush();
        drop(self.stdin);
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                pid_slot.store(0, Ordering::Relaxed);
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        pid_slot.store(0, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct InputState {
    reset_pressed: bool,
    buttons: [bool; 5],
    dips: [[bool; 8]; 3],
}

#[allow(clippy::too_many_arguments)]
fn worker_loop(
    built: BuiltHarness,
    binding: BoardBinding,
    toolchain: Toolchain,
    mut target_rate_hz: u64,
    receiver: mpsc::Receiver<WorkerMsg>,
    snapshot: Arc<Mutex<BoardSnapshot>>,
    pid_slot: Arc<AtomicU32>,
    ready_tx: mpsc::Sender<Result<(), String>>,
) {
    let mut live = match LiveHarness::spawn(&built, &toolchain, &pid_slot) {
        Ok(live) => {
            let _ = ready_tx.send(Ok(()));
            Some(live)
        }
        Err(error) => {
            let _ = ready_tx.send(Err(error));
            return;
        }
    };

    let mut running = true;
    let mut inputs = InputState::default();
    let frame_period = Duration::from_millis(16); // ~60 Hz snapshots
    let mut deferred = Vec::<WorkerMsg>::new();
    let mut rate_window_start = Instant::now();
    let mut rate_window_cycles = 0u64;
    let mut smoothed_rate_hz = 0.0f64;

    loop {
        // Drain all queued commands without blocking when running, or block briefly when paused/crashed.
        let mut should_stop = false;
        let mut pending = std::mem::take(&mut deferred);
        if pending.is_empty() {
            let poll_timeout = if running && live.is_some() {
                Duration::from_millis(1)
            } else {
                Duration::from_millis(20)
            };
            if let Ok(msg) = receiver.recv_timeout(poll_timeout) {
                pending.push(msg);
            }
        }
        while let Ok(msg) = receiver.try_recv() {
            pending.push(msg);
        }

        for msg in pending {
            match msg {
                WorkerMsg::Stop => {
                    should_stop = true;
                    break;
                }
                WorkerMsg::Command(command) => match command {
                    SimCommand::Pause => {
                        running = false;
                        rate_window_start = Instant::now();
                        rate_window_cycles = 0;
                        smoothed_rate_hz = 0.0;
                        if let Ok(mut guard) = snapshot.lock() {
                            guard.running = false;
                            guard.rate_hz = 0.0;
                        }
                    }
                    SimCommand::Resume => {
                        if live.is_some() {
                            running = true;
                            rate_window_start = Instant::now();
                            rate_window_cycles = 0;
                            if let Ok(mut guard) = snapshot.lock() {
                                guard.running = true;
                            }
                        }
                    }
                    SimCommand::SetRate(hz) => {
                        target_rate_hz = hz.max(1);
                        rate_window_start = Instant::now();
                        rate_window_cycles = 0;
                    }
                    SimCommand::Restart => {
                        if let Some(old) = live.take() {
                            old.shutdown(&pid_slot);
                        }
                        match LiveHarness::spawn(&built, &toolchain, &pid_slot) {
                            Ok(mut restarted) => {
                                let _ = apply_all_inputs(&mut restarted, &built, &binding, &inputs);
                                live = Some(restarted);
                                running = true;
                                rate_window_start = Instant::now();
                                rate_window_cycles = 0;
                                smoothed_rate_hz = 0.0;
                                if let Ok(mut guard) = snapshot.lock() {
                                    guard.running = true;
                                    guard.total_cycles = 0;
                                    guard.rate_hz = 0.0;
                                    guard.leds = [0.0; 8];
                                    if let Some(io) = guard.io.as_mut() {
                                        *io = IoSnapshot::default();
                                    }
                                    guard.crashed = None;
                                }
                            }
                            Err(error) => {
                                running = false;
                                if let Ok(mut guard) = snapshot.lock() {
                                    guard.running = false;
                                    guard.rate_hz = 0.0;
                                    guard.crashed = Some(error);
                                }
                            }
                        }
                    }
                    SimCommand::Reset(pressed) => {
                        inputs.reset_pressed = pressed;
                        if let Some(h) = live.as_mut()
                            && let Err(error) = send_reset(h, &built, &binding, pressed)
                        {
                            handle_crash(&mut live, &mut running, &snapshot, &pid_slot, error);
                        }
                    }
                    SimCommand::Button(index, pressed) => {
                        if index < 5 {
                            inputs.buttons[index] = pressed;
                            if let Some(h) = live.as_mut()
                                && let Some(io) = &binding.io
                                && let Some(bit_ref) = &io.buttons[index]
                                && let Err(error) = send_bit(h, &built, bit_ref, pressed)
                            {
                                handle_crash(&mut live, &mut running, &snapshot, &pid_slot, error);
                            }
                        }
                    }
                    SimCommand::Dip(bank, bit, on) => {
                        if bank < 3 && bit < 8 {
                            inputs.dips[bank][bit] = on;
                            if let Some(h) = live.as_mut()
                                && let Some(io) = &binding.io
                                && let Some(bit_ref) = &io.dips[bank][bit]
                                && let Err(error) = send_bit(h, &built, bit_ref, on)
                            {
                                handle_crash(&mut live, &mut running, &snapshot, &pid_slot, error);
                            }
                        }
                    }
                },
            }
        }

        if should_stop {
            if let Some(h) = live.take() {
                h.shutdown(&pid_slot);
            }
            return;
        }

        if !running {
            continue;
        }
        let Some(h) = live.as_mut() else {
            continue;
        };

        let cycles = ((target_rate_hz as f64) * frame_period.as_secs_f64())
            .round()
            .max(1.0) as u64;
        // Cap per-batch cycles so pause/input commands remain responsive even at high target rates.
        let batch_cycles = cycles.clamp(1, 200_000);
        let batch_start = Instant::now();
        let batch_cmd = format!("R {batch_cycles}\nS\n");
        if let Err(error) = h.write_cmd(&batch_cmd) {
            handle_crash(&mut live, &mut running, &snapshot, &pid_slot, error);
            continue;
        }
        let reply = match h.read_snapshot_line() {
            Ok(line) => line,
            Err(error) => {
                handle_crash(&mut live, &mut running, &snapshot, &pid_slot, error);
                continue;
            }
        };

        if let Some(parsed) = parse_snapshot_line(&reply, built.has_io) {
            rate_window_cycles += parsed.batch_cycles;
            let window_secs = rate_window_start.elapsed().as_secs_f64();
            if window_secs >= 0.5 {
                smoothed_rate_hz = rate_window_cycles as f64 / window_secs;
                rate_window_start = Instant::now();
                rate_window_cycles = 0;
            } else if smoothed_rate_hz == 0.0 && window_secs > 1e-4 {
                smoothed_rate_hz =
                    (rate_window_cycles as f64 / window_secs).min(target_rate_hz as f64);
            }
            if let Ok(mut guard) = snapshot.lock() {
                guard.running = true;
                guard.total_cycles = parsed.total_cycles;
                guard.rate_hz = smoothed_rate_hz;
                guard.leds = parsed.leds;
                guard.io = parsed.io;
                guard.crashed = None;
            }
        }

        // Pace low and high target rates accurately while waking immediately on commands.
        let desired = Duration::from_secs_f64(batch_cycles as f64 / target_rate_hz as f64);
        let deadline = batch_start + desired;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let wait = (deadline - now).min(frame_period);
            match receiver.recv_timeout(wait) {
                Ok(msg) => {
                    deferred.push(msg);
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    deferred.push(WorkerMsg::Stop);
                    break;
                }
            }
        }
    }
}

fn handle_crash(
    live: &mut Option<LiveHarness>,
    running: &mut bool,
    snapshot: &Arc<Mutex<BoardSnapshot>>,
    pid_slot: &AtomicU32,
    error: String,
) {
    if let Some(mut dead) = live.take() {
        let _ = dead.child.kill();
        let _ = dead.child.wait();
    }
    pid_slot.store(0, Ordering::Relaxed);
    *running = false;
    if let Ok(mut guard) = snapshot.lock() {
        guard.running = false;
        guard.rate_hz = 0.0;
        guard.crashed = Some(error);
    }
}

fn apply_all_inputs(
    harness: &mut LiveHarness,
    built: &BuiltHarness,
    binding: &BoardBinding,
    inputs: &InputState,
) -> Result<(), String> {
    send_reset(harness, built, binding, inputs.reset_pressed)?;
    if let Some(io) = &binding.io {
        for (index, pressed) in inputs.buttons.iter().enumerate() {
            if let Some(bit_ref) = &io.buttons[index] {
                send_bit(harness, built, bit_ref, *pressed)?;
            }
        }
        for bank in 0..3 {
            for bit in 0..8 {
                if let Some(bit_ref) = &io.dips[bank][bit] {
                    send_bit(harness, built, bit_ref, inputs.dips[bank][bit])?;
                }
            }
        }
    }
    Ok(())
}

fn send_reset(
    harness: &mut LiveHarness,
    built: &BuiltHarness,
    binding: &BoardBinding,
    pressed: bool,
) -> Result<(), String> {
    let Some((port, active_low)) = &binding.reset else {
        return Ok(());
    };
    let Some(&port_idx) = built.input_ports.get(port) else {
        return Ok(());
    };
    let logic_level = if *active_low { !pressed } else { pressed };
    harness.write_cmd(&format!("B {port_idx} 0 {}\n", u8::from(logic_level)))
}

fn send_bit(
    harness: &mut LiveHarness,
    built: &BuiltHarness,
    bit_ref: &BitRef,
    high: bool,
) -> Result<(), String> {
    let Some(&port_idx) = built.input_ports.get(&bit_ref.port) else {
        return Ok(());
    };
    harness.write_cmd(&format!(
        "B {port_idx} {} {}\n",
        bit_ref.bit,
        u8::from(high)
    ))
}

struct ParsedSnapshot {
    total_cycles: u64,
    batch_cycles: u64,
    leds: [f32; 8],
    io: Option<IoSnapshot>,
}

fn parse_snapshot_line(line: &str, has_io: bool) -> Option<ParsedSnapshot> {
    let mut parts = line.split_whitespace();
    if parts.next()? != "S" {
        return None;
    }
    let total_cycles = parts.next()?.parse::<u64>().ok()?;
    let batch_cycles = parts.next()?.parse::<u64>().ok()?;
    let denom = batch_cycles.max(1) as f32;

    let mut leds = [0.0f32; 8];
    for slot in &mut leds {
        let count = u64::from_str_radix(parts.next()?, 16).ok()?;
        *slot = (count as f32 / denom).clamp(0.0, 1.0);
    }

    let mut io = if has_io {
        let mut io_leds = [[0.0f32; 8]; 3];
        for bank in &mut io_leds {
            for slot in bank {
                let count = u64::from_str_radix(parts.next()?, 16).ok()?;
                *slot = (count as f32 / denom).clamp(0.0, 1.0);
            }
        }
        let mut segments = [[0.0f32; 8]; 4];
        for digit in &mut segments {
            for slot in digit {
                let count = u64::from_str_radix(parts.next()?, 16).ok()?;
                *slot = (count as f32 / denom).clamp(0.0, 1.0);
            }
        }
        Some(IoSnapshot {
            leds: io_leds,
            segments,
        })
    } else {
        None
    };

    // Optional trailing X-state bitmasks (`x_led` [and `x_io_led` `x_io_seg`]) mark unknown LEDs as NaN.
    if let Some(x_led_hex) = parts.next()
        && let Ok(x_led_mask) = u64::from_str_radix(x_led_hex, 16)
    {
        for (i, slot) in leds.iter_mut().enumerate() {
            if (x_led_mask >> i) & 1 != 0 {
                *slot = f32::NAN;
            }
        }
        if let Some(io_snap) = io.as_mut() {
            if let Some(x_io_led_hex) = parts.next()
                && let Ok(x_io_led_mask) = u64::from_str_radix(x_io_led_hex, 16)
            {
                for (bank_idx, bank) in io_snap.leds.iter_mut().enumerate() {
                    for (bit_idx, slot) in bank.iter_mut().enumerate() {
                        if (x_io_led_mask >> (bank_idx * 8 + bit_idx)) & 1 != 0 {
                            *slot = f32::NAN;
                        }
                    }
                }
            }
            if let Some(x_io_seg_hex) = parts.next()
                && let Ok(x_io_seg_mask) = u64::from_str_radix(x_io_seg_hex, 16)
            {
                for (digit_idx, digit) in io_snap.segments.iter_mut().enumerate() {
                    for (seg_idx, slot) in digit.iter_mut().enumerate() {
                        if (x_io_seg_mask >> (digit_idx * 8 + seg_idx)) & 1 != 0 {
                            *slot = f32::NAN;
                        }
                    }
                }
            }
        }
    }

    Some(ParsedSnapshot {
        total_cycles,
        batch_cycles,
        leds,
        io,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_snapshot_line_supports_optional_x_masks() {
        // Without Io: total=100, batch=10, 8 leds, x_led=0x81 (bits 0 and 7 unknown)
        let line = "S 100 10 0 5 a 0 0 0 0 0 81";
        let parsed = parse_snapshot_line(line, false).expect("valid snapshot");
        assert_eq!(parsed.total_cycles, 100);
        assert_eq!(parsed.batch_cycles, 10);
        assert!(parsed.leds[0].is_nan());
        assert!((parsed.leds[1] - 0.5).abs() < 1e-5);
        assert!((parsed.leds[2] - 1.0).abs() < 1e-5);
        assert!(parsed.leds[7].is_nan());
        assert!(parsed.io.is_none());

        // Legacy format without trailing X mask still parses cleanly.
        let legacy = "S 50 10 a 0 0 0 0 0 0 5";
        let parsed = parse_snapshot_line(legacy, false).expect("valid legacy snapshot");
        assert!((parsed.leds[0] - 1.0).abs() < 1e-5);
        assert!((parsed.leds[7] - 0.5).abs() < 1e-5);
    }
}
