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

use alchitry_boards::{Board, ConverterVersion, IO_V1_PINOUT, IO_V2_PINOUT};
use alchitry_constraints::{PinConstraint, PortDirection, PortType, Selector, TopPorts};
use alchitry_project::Workspace;
use alchitry_toolchain::Toolchain;

use crate::{
    SimError, Simulator, StagedDesign,
    harness::{BuiltHarness, build_harness},
};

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
            IO_V2_PINOUT.version,
            &by_pin,
            &by_fpga_pin,
            &IO_V2_PINOUT.leds,
            &IO_V2_PINOUT.dips,
            &IO_V2_PINOUT.buttons,
            &IO_V2_PINOUT.selects,
            &IO_V2_PINOUT.segments,
        );
        let v1_io = bind_io_table(
            board,
            IO_V1_PINOUT.version,
            &by_pin,
            &by_fpga_pin,
            &IO_V1_PINOUT.leds,
            &IO_V1_PINOUT.dips,
            &IO_V1_PINOUT.buttons,
            &IO_V1_PINOUT.selects,
            &IO_V1_PINOUT.segments,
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
        let child_slot = Arc::new(Mutex::new(None));
        let (sender, receiver) = mpsc::channel::<WorkerMsg>();

        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let snapshot_ref = snapshot.clone();
        let pid_ref = harness_pid.clone();
        let child_slot_ref = child_slot.clone();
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
                child_slot_ref,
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
                if let Ok(mut guard) = child_slot.lock()
                    && let Some(child) = guard.as_mut()
                {
                    let _ = child.kill();
                }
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
    child: Arc<Mutex<Option<Child>>>,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
}

impl LiveHarness {
    fn spawn(
        built: &BuiltHarness,
        toolchain: &Toolchain,
        pid_slot: &AtomicU32,
        child_slot: Arc<Mutex<Option<Child>>>,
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
        if let Ok(mut guard) = child_slot.lock() {
            *guard = Some(child);
        }
        let mut reader = BufReader::new(stdout);
        let mut ready_line = String::new();
        loop {
            ready_line.clear();
            match reader.read_line(&mut ready_line) {
                Ok(0) => {
                    let status = child_slot
                        .lock()
                        .ok()
                        .and_then(|mut guard| guard.take())
                        .and_then(|mut child| child.wait().ok());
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
                    if let Ok(mut guard) = child_slot.lock()
                        && let Some(mut child) = guard.take()
                    {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    pid_slot.store(0, Ordering::Relaxed);
                    return Err(format!("failed reading READY from harness: {error}"));
                }
            }
        }
        Ok(Self {
            child: child_slot,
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
                    let status = self.child.lock().ok().and_then(|mut guard| {
                        guard
                            .as_mut()
                            .and_then(|child| child.try_wait().ok().flatten())
                    });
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

    fn shutdown(self, pid_slot: &AtomicU32) {
        let mut stdin = self.stdin;
        let _ = stdin.write_all(b"X\n");
        let _ = stdin.flush();
        drop(stdin);
        let mut child = self.child.lock().ok().and_then(|mut guard| guard.take());
        if let Some(child) = child.as_mut() {
            let deadline = Instant::now() + Duration::from_millis(300);
            while Instant::now() < deadline {
                if child.try_wait().ok().flatten().is_some() {
                    pid_slot.store(0, Ordering::Relaxed);
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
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
    child_slot: Arc<Mutex<Option<Child>>>,
    ready_tx: mpsc::Sender<Result<(), String>>,
) {
    let mut live = match LiveHarness::spawn(&built, &toolchain, &pid_slot, Arc::clone(&child_slot))
    {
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
                        match LiveHarness::spawn(
                            &built,
                            &toolchain,
                            &pid_slot,
                            Arc::clone(&child_slot),
                        ) {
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
    if let Some(dead) = live.take()
        && let Ok(mut guard) = dead.child.lock()
        && let Some(mut child) = guard.take()
    {
        let _ = child.kill();
        let _ = child.wait();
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
    use std::collections::HashMap;

    use alchitry_boards::{Board, ConverterVersion};
    use alchitry_constraints::{
        PinConstraint, PortDirection, PortPath, PortType, Selector, TopPort, TopPorts,
    };
    use alchitry_library::ComponentLibrary;
    use alchitry_project::{FileRole, Workspace};

    use super::*;

    #[test]
    fn parse_snapshot_line_supports_optional_x_masks_clamping_and_zero_batch() {
        // Without Io: total=100, batch=10, 8 leds, x_led=0x81 (bits 0 and 7 unknown), count > batch clamps to 1.0
        let line = "S 100 10 0 5 f 0 0 0 0 0 81";
        let parsed = parse_snapshot_line(line, false).expect("valid snapshot");
        assert_eq!(parsed.total_cycles, 100);
        assert_eq!(parsed.batch_cycles, 10);
        assert!(parsed.leds[0].is_nan());
        assert!((parsed.leds[1] - 0.5).abs() < 1e-5);
        assert!((parsed.leds[2] - 1.0).abs() < 1e-5);
        assert!(parsed.leds[7].is_nan());
        assert!(parsed.io.is_none());

        // batch_cycles == 0 must not divide by zero.
        let zero_batch = "S 0 0 0 0 0 0 0 0 0 0";
        let parsed_zero = parse_snapshot_line(zero_batch, false).expect("zero batch snapshot");
        assert_eq!(parsed_zero.batch_cycles, 0);
        assert_eq!(parsed_zero.leds, [0.0; 8]);

        // Legacy format without trailing X mask still parses cleanly.
        let legacy = "S 50 10 a 0 0 0 0 0 0 5";
        let parsed = parse_snapshot_line(legacy, false).expect("valid legacy snapshot");
        assert!((parsed.leds[0] - 1.0).abs() < 1e-5);
        assert!((parsed.leds[7] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn parse_snapshot_line_handles_io_fields_x_masks_and_malformed_lines() {
        // Malformed lines return None.
        assert!(parse_snapshot_line("", false).is_none());
        assert!(parse_snapshot_line("X 10 10 0 0 0 0 0 0 0 0", false).is_none());
        assert!(parse_snapshot_line("S notanumber 10 0 0 0 0 0 0 0 0", false).is_none());
        assert!(parse_snapshot_line("S 10 10 0 0 0", false).is_none());
        assert!(parse_snapshot_line("S 10 10 zz 0 0 0 0 0 0 0", false).is_none());
        assert!(parse_snapshot_line("S 10 10 0 0 0 0 0 0 0 0", true).is_none());

        // Full has_io = true line: 8 base LEDs + 24 io LEDs + 32 segments + 3 X masks.
        let mut tokens = vec!["S", "200", "10"];
        // 8 base LEDs
        tokens.extend(["a", "0", "0", "0", "0", "0", "0", "0"]);
        // 24 io LEDs: bank 0 bit 1 = 5 (0.5), bank 2 bit 7 = a (1.0), rest 0
        let mut io_leds = vec!["0"; 24];
        io_leds[1] = "5";
        io_leds[23] = "a";
        tokens.extend(io_leds);
        // 32 segments: digit 1 seg 2 = 5 (0.5), rest 0
        let mut segs = vec!["0"; 32];
        segs[10] = "5";
        tokens.extend(segs);
        // x_led = 0x02 (led 1), x_io_led = 0x01 (bank 0 bit 0), x_io_seg = 0x100 (digit 1 seg 0)
        tokens.extend(["2", "1", "100"]);

        let line = tokens.join(" ");
        let parsed = parse_snapshot_line(&line, true).expect("valid io snapshot");
        assert!((parsed.leds[0] - 1.0).abs() < 1e-5);
        assert!(parsed.leds[1].is_nan());
        let io = parsed.io.expect("io snapshot present");
        assert!(io.leds[0][0].is_nan());
        assert!((io.leds[0][1] - 0.5).abs() < 1e-5);
        assert!((io.leds[2][7] - 1.0).abs() < 1e-5);
        assert!(io.segments[1][0].is_nan());
        assert!((io.segments[1][2] - 0.5).abs() < 1e-5);
    }

    #[test]
    fn resolve_pin_bit_supports_scalar_bits_arrays_structs_and_rejects_invalid() {
        let mut top = TopPorts::default();
        let make_port = |name: &str, direction: PortDirection, width: PortType| TopPort {
            name: name.to_owned(),
            direction,
            width,
            file: alchitry_diagnostics::FileId(0),
            range: Default::default(),
        };
        top.ports
            .push(make_port("clk", PortDirection::Input, PortType::Bits(1)));
        top.ports
            .push(make_port("led", PortDirection::Output, PortType::Bits(8)));
        top.ports.push(make_port(
            "io_led",
            PortDirection::Output,
            PortType::Array(3, Box::new(PortType::Bits(8))),
        ));
        top.ports.push(make_port(
            "pkt",
            PortDirection::Output,
            PortType::Struct(vec![
                ("hi".to_owned(), PortType::Bits(4)),
                ("lo".to_owned(), PortType::Bits(2)),
            ]),
        ));

        let sv_names = HashMap::from([("led".to_owned(), "sv_led".to_owned())]);
        let pin = |name: &str, selectors: Vec<Selector>| PinConstraint {
            port: PortPath {
                name: name.to_owned(),
                selectors,
            },
            resolved_port: None,
            pin: "P0".to_owned(),
            fpga_pin: None,
            bank: None,
            attributes: Default::default(),
            range: Default::default(),
            file: alchitry_diagnostics::FileId(0),
        };

        // Scalar without selector.
        assert_eq!(
            resolve_pin_bit(&pin("clk", vec![]), &top, &sv_names),
            Some(BitRef {
                port: "clk".to_owned(),
                bit: 0
            })
        );
        // Multi-bit without selector -> None.
        assert_eq!(resolve_pin_bit(&pin("led", vec![]), &top, &sv_names), None);
        // Bits selector with SV rename.
        assert_eq!(
            resolve_pin_bit(&pin("led", vec![Selector::Index(3)]), &top, &sv_names),
            Some(BitRef {
                port: "sv_led".to_owned(),
                bit: 3
            })
        );
        // Out-of-bounds bit selector -> None.
        assert_eq!(
            resolve_pin_bit(&pin("led", vec![Selector::Index(8)]), &top, &sv_names),
            None
        );
        // 2D Array + Bits selector: io_led[2][5] = 2*8 + 5 = 21.
        assert_eq!(
            resolve_pin_bit(
                &pin("io_led", vec![Selector::Index(2), Selector::Index(5)]),
                &top,
                &sv_names
            ),
            Some(BitRef {
                port: "io_led".to_owned(),
                bit: 21
            })
        );
        // Struct member + bit selector: hi is bits [5:2] (lsb=2), hi[1] -> bit 3; lo[0] -> bit 0.
        assert_eq!(
            resolve_pin_bit(
                &pin(
                    "pkt",
                    vec![Selector::Member("hi".to_owned()), Selector::Index(1)]
                ),
                &top,
                &sv_names
            ),
            Some(BitRef {
                port: "pkt".to_owned(),
                bit: 3
            })
        );
        assert_eq!(
            resolve_pin_bit(
                &pin(
                    "pkt",
                    vec![Selector::Member("lo".to_owned()), Selector::Index(0)]
                ),
                &top,
                &sv_names
            ),
            Some(BitRef {
                port: "pkt".to_owned(),
                bit: 0
            })
        );
        // Missing struct member -> None.
        assert_eq!(
            resolve_pin_bit(
                &pin(
                    "pkt",
                    vec![Selector::Member("missing".to_owned()), Selector::Index(0)]
                ),
                &top,
                &sv_names
            ),
            None
        );
    }

    #[test]
    fn board_binding_from_project_handles_errors_clk_fallback_au_leds_and_io_versions() {
        // 1. No top module -> error.
        let mut empty_ws = Workspace::new();
        assert!(BoardBinding::from_project(&mut empty_ws).is_err());

        // 2. Top module with no CLOCK constraint and no `clk` port -> error.
        let mut no_clk_ws = Workspace::new();
        no_clk_ws
            .upsert_file(
                "top.luc",
                "module top (input a, output b) { always { b = a } }\n",
                FileRole::Source,
            )
            .unwrap();
        no_clk_ws.set_top(Some("top".to_owned()));
        assert!(BoardBinding::from_project(&mut no_clk_ws).is_err());

        // 3. Top module with `clk` input port and no ACF falls back to `clk`.
        let mut clk_ws = Workspace::new();
        clk_ws
            .upsert_file(
                "top.luc",
                "module top (input clk) { always {} }\n",
                FileRole::Source,
            )
            .unwrap();
        clk_ws.set_top(Some("top".to_owned()));
        let clk_binding = BoardBinding::from_project(&mut clk_ws).unwrap();
        assert_eq!(clk_binding.clock, "clk");
        assert_eq!(clk_binding.reset, None);
        assert!(clk_binding.io.is_none());

        // 4. Standard Au V2 project with alchitry.acf resolves clock, active-low reset, 8 LEDs, and no Io.
        let library = ComponentLibrary::default();
        let alchitry_acf = library.find("Constraints/alchitry.acf").unwrap();
        let mut au_ws = Workspace::new();
        au_ws.set_board(Some(Board::AuV2T35));
        au_ws
            .upsert_file(
                "alchitry_top.luc",
                "module alchitry_top (input clk, input rst_n, output led[8], input usb_rx, output usb_tx) { always { led = 8b0; usb_tx = usb_rx } }\n",
                FileRole::Source,
            )
            .unwrap();
        au_ws
            .upsert_file("alchitry.acf", alchitry_acf.text.clone(), FileRole::Library)
            .unwrap();
        au_ws.set_top(Some("alchitry_top".to_owned()));
        let au_binding = BoardBinding::from_project(&mut au_ws).unwrap();
        assert_eq!(au_binding.clock, "clk");
        assert_eq!(au_binding.reset, Some(("rst_n".to_owned(), true)));
        assert!(au_binding.leds.iter().all(Option::is_some));
        assert!(au_binding.io.is_none());

        // 5. Io V2 Demo resolves full Io V2 binding; Io V1 on Au resolves Io V1.
        let io_v2_acf = library.find("Constraints/io_v2.acf").unwrap();
        let mut io_v2_ws = Workspace::new();
        io_v2_ws.set_board(Some(Board::AuV2T35));
        io_v2_ws
            .upsert_file(
                "alchitry_top.luc",
                r#"module alchitry_top (
    input clk,
    input rst_n,
    output led[8],
    input usb_rx,
    output usb_tx,
    output io_led[3][8],
    output io_segment[8],
    output io_select[4],
    input io_button[5],
    input io_dip[3][8]
) {
    always {
        led = 8b0
        usb_tx = usb_rx
        io_led = 3x{{8b0}}
        io_segment = 8hFF
        io_select = 4hF
    }
}
"#,
                FileRole::Source,
            )
            .unwrap();
        io_v2_ws
            .upsert_file("alchitry.acf", alchitry_acf.text.clone(), FileRole::Library)
            .unwrap();
        io_v2_ws
            .upsert_file("io_v2.acf", io_v2_acf.text, FileRole::Library)
            .unwrap();
        io_v2_ws.set_top(Some("alchitry_top".to_owned()));
        let v2_binding = BoardBinding::from_project(&mut io_v2_ws).unwrap();
        let io_v2 = v2_binding.io.expect("Io V2 binding should be detected");
        assert_eq!(io_v2.version, ConverterVersion::V2);
        assert!(io_v2.buttons.iter().all(Option::is_some));
        assert!(io_v2.leds.iter().flatten().all(Option::is_some));
        assert!(io_v2.dips.iter().flatten().all(Option::is_some));
        assert!(io_v2.segments.iter().all(Option::is_some));
        assert!(io_v2.selects.iter().all(Option::is_some));

        let io_v1_acf = library.find("Constraints/io_v1.acf").unwrap();
        let mut io_v1_ws = Workspace::new();
        io_v1_ws.set_board(Some(Board::Au));
        io_v1_ws
            .upsert_file(
                "alchitry_top.luc",
                r#"module alchitry_top (
    input clk,
    input rst_n,
    output led[8],
    input usb_rx,
    output usb_tx,
    output io_led[3][8],
    output io_segment[8],
    output io_select[4],
    input io_button[5],
    input io_dip[3][8]
) {
    always {
        led = 8b0
        usb_tx = usb_rx
        io_led = 3x{{8b0}}
        io_segment = 8hFF
        io_select = 4hF
    }
}
"#,
                FileRole::Source,
            )
            .unwrap();
        io_v1_ws
            .upsert_file("alchitry.acf", alchitry_acf.text, FileRole::Library)
            .unwrap();
        io_v1_ws
            .upsert_file("io_v1.acf", io_v1_acf.text, FileRole::Library)
            .unwrap();
        io_v1_ws.set_top(Some("alchitry_top".to_owned()));
        let v1_binding = BoardBinding::from_project(&mut io_v1_ws).unwrap();
        let io_v1 = v1_binding.io.expect("Io V1 binding should be detected");
        assert_eq!(io_v1.version, ConverterVersion::V1);
        assert!(io_v1.buttons.iter().all(Option::is_some));
    }
}
