use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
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
use alchitry_constraints::{
    NativePortType, PinConstraint, PortDirection, PortType, Selector, TopPorts,
};
use alchitry_project::Workspace;
use alchitry_toolchain::Toolchain;

use crate::{
    SimError, Simulator, StagedDesign,
    harness::{BuiltHarness, build_harness},
};

/// Default virtual UART clock cycles per bit (1,000,000 baud at 100 MHz).
pub const DEFAULT_UART_CYCLES_PER_BIT: u32 = 100;

/// Maximum buffered host-received UART bytes retained in `BoardSnapshot`.
pub const MAX_UART_LOG_BYTES: usize = 65_536;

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
    pub sv_shape: Option<NativePortType>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UartBinding {
    /// FPGA input pin (`usb_rx`), driven by host -> FPGA.
    pub rx: Option<BitRef>,
    /// FPGA output pin (`usb_tx`), driven by FPGA -> host.
    pub tx: Option<BitRef>,
}

impl UartBinding {
    pub fn is_empty(&self) -> bool {
        self.rx.is_none() && self.tx.is_none()
    }
}

/// Bit-level 8N1 UART serializer (host -> FPGA `usb_rx`), matching the SV harness framing.
#[derive(Clone, Debug)]
pub struct UartRxEncoder {
    cycles_per_bit: u32,
    fifo: VecDeque<u8>,
    active: bool,
    shift: u16,
    bit_index: u32,
    cycle_counter: u32,
}

impl UartRxEncoder {
    pub fn new(cycles_per_bit: u32) -> Self {
        Self {
            cycles_per_bit: cycles_per_bit.max(1),
            fifo: VecDeque::new(),
            active: false,
            shift: 0x3ff,
            bit_index: 0,
            cycle_counter: 0,
        }
    }

    pub fn set_cycles_per_bit(&mut self, cycles_per_bit: u32) {
        self.cycles_per_bit = cycles_per_bit.max(1);
    }

    pub fn enqueue(&mut self, bytes: &[u8]) {
        self.fifo.extend(bytes.iter().copied());
    }

    /// Advances one clock cycle and returns the logic level driven onto `usb_rx` during this cycle.
    pub fn tick(&mut self) -> bool {
        let level = if !self.active {
            if let Some(byte) = self.fifo.pop_front() {
                // 10-bit 8N1 frame (start(0) + 8 data bits LSB-first + stop(1)) plus one
                // idle bit period (11 bit times total) to match the SV harness spacing.
                self.shift = (1u16 << 9) | (u16::from(byte) << 1);
                self.active = true;
                self.bit_index = 0;
                self.cycle_counter = 0;
                (self.shift & 1) != 0
            } else {
                true
            }
        } else {
            (self.shift & 1) != 0
        };

        if self.active {
            self.cycle_counter += 1;
            if self.cycle_counter >= self.cycles_per_bit {
                self.cycle_counter = 0;
                self.bit_index += 1;
                self.shift = (1u16 << 9) | (self.shift >> 1);
                if self.bit_index >= 11 {
                    self.active = false;
                }
            }
        }
        level
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UartRxState {
    Idle,
    Start,
    Data,
    Stop,
}

/// Bit-level 8N1 UART receiver (FPGA `usb_tx` -> host), matching the SV harness decoder.
#[derive(Clone, Debug)]
pub struct UartTxDecoder {
    cycles_per_bit: u32,
    state: UartRxState,
    cycle_counter: u32,
    bit_index: u32,
    current_byte: u8,
}

impl UartTxDecoder {
    pub fn new(cycles_per_bit: u32) -> Self {
        Self {
            cycles_per_bit: cycles_per_bit.max(1),
            state: UartRxState::Idle,
            cycle_counter: 0,
            bit_index: 0,
            current_byte: 0,
        }
    }

    pub fn set_cycles_per_bit(&mut self, cycles_per_bit: u32) {
        self.cycles_per_bit = cycles_per_bit.max(1);
    }

    /// Samples one clock cycle of `usb_tx` and returns a decoded byte on valid stop bit.
    pub fn sample(&mut self, line_high: bool) -> Option<u8> {
        match self.state {
            UartRxState::Idle => {
                if !line_high {
                    if self.cycles_per_bit <= 1 {
                        self.state = UartRxState::Data;
                        self.cycle_counter = 0;
                        self.bit_index = 0;
                        self.current_byte = 0;
                    } else {
                        self.state = UartRxState::Start;
                        self.cycle_counter = 1;
                    }
                }
                None
            }
            UartRxState::Start => {
                if self.cycle_counter >= self.cycles_per_bit / 2 {
                    if !line_high {
                        self.state = UartRxState::Data;
                        self.cycle_counter = 0;
                        self.bit_index = 0;
                        self.current_byte = 0;
                    } else {
                        self.state = UartRxState::Idle;
                    }
                } else {
                    self.cycle_counter += 1;
                }
                None
            }
            UartRxState::Data => {
                self.cycle_counter += 1;
                if self.cycle_counter >= self.cycles_per_bit {
                    self.cycle_counter = 0;
                    if line_high {
                        self.current_byte |= 1u8 << self.bit_index;
                    }
                    self.bit_index += 1;
                    if self.bit_index >= 8 {
                        self.state = UartRxState::Stop;
                    }
                }
                None
            }
            UartRxState::Stop => {
                self.cycle_counter += 1;
                if self.cycle_counter >= self.cycles_per_bit {
                    self.state = UartRxState::Idle;
                    if line_high {
                        return Some(self.current_byte);
                    }
                }
                None
            }
        }
    }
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
    pub uart: Option<UartBinding>,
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
        let translation = workspace.translate_with(&lucid_sv::TranslateOptions {
            simulation: true,
            ..Default::default()
        });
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
                sv_shape: port.sv_shape.clone(),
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

        let native_clocks = workspace.native_clock_constraints();
        let clock = by_pin
            .get("CLOCK")
            .map(|bit_ref| bit_ref.port.clone())
            .or_else(|| {
                native_clocks.iter().find_map(|clock| {
                    ports
                        .iter()
                        .find(|port| {
                            (port.lucid_name == clock.port || port.sv_name == clock.port)
                                && port.direction == PortDirection::Input
                                && port.bits == 1
                        })
                        .map(|port| port.sv_name.clone())
                })
            })
            .or_else(|| {
                ["clk", "clock"].into_iter().find_map(|candidate| {
                    ports
                        .iter()
                        .find(|port| {
                            port.lucid_name == candidate
                                && port.direction == PortDirection::Input
                                && port.bits == 1
                        })
                        .map(|port| port.sv_name.clone())
                })
            })
            .ok_or_else(|| {
                SimError::InvalidTarget(vec![
                    "no CLOCK constraint (or `clk` / `clock` port) found for interactive simulation"
                        .to_owned(),
                ])
            })?;

        let reset = by_pin
            .get("RESET")
            .map(|bit_ref| (bit_ref.port.clone(), true))
            .or_else(|| {
                [
                    ("rst_n", true),
                    ("reset_n", true),
                    ("rst", false),
                    ("reset", false),
                ]
                .into_iter()
                .find_map(|(candidate, active_low)| {
                    ports
                        .iter()
                        .find(|port| {
                            port.lucid_name == candidate
                                && port.direction == PortDirection::Input
                                && port.bits == 1
                        })
                        .map(|port| (port.sv_name.clone(), active_low))
                })
            });

        let leds = std::array::from_fn(|index| by_pin.get(&format!("LED{index}")).cloned());

        let has_direction = |bit_ref: &BitRef, dir: PortDirection| -> bool {
            ports
                .iter()
                .any(|port| port.sv_name == bit_ref.port && port.direction == dir)
        };
        let uart_rx = by_pin
            .get("USB_RX")
            .filter(|bit_ref| has_direction(bit_ref, PortDirection::Input))
            .cloned()
            .or_else(|| {
                ports
                    .iter()
                    .find(|port| {
                        port.lucid_name == "usb_rx"
                            && port.direction == PortDirection::Input
                            && port.bits == 1
                    })
                    .map(|port| BitRef {
                        port: port.sv_name.clone(),
                        bit: 0,
                    })
            });
        let uart_tx = by_pin
            .get("USB_TX")
            .filter(|bit_ref| has_direction(bit_ref, PortDirection::Output))
            .cloned()
            .or_else(|| {
                ports
                    .iter()
                    .find(|port| {
                        port.lucid_name == "usb_tx"
                            && port.direction == PortDirection::Output
                            && port.bits == 1
                    })
                    .map(|port| BitRef {
                        port: port.sv_name.clone(),
                        bit: 0,
                    })
            });
        let uart = Some(UartBinding {
            rx: uart_rx,
            tx: uart_tx,
        })
        .filter(|binding| !binding.is_empty());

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
            uart,
        })
    }

    /// Converts resolved top-level ports into waveform `PortShape` descriptors for `SimulationPanel`.
    pub fn port_shapes(&self) -> Vec<crate::PortShape> {
        self.ports
            .iter()
            .map(|port| crate::PortShape {
                lucid_name: port.lucid_name.clone(),
                sv_name: port.sv_name.clone(),
                direction: match port.direction {
                    PortDirection::Input => "input".to_owned(),
                    PortDirection::Output => "output".to_owned(),
                    PortDirection::InOut => "inout".to_owned(),
                },
                signed: false,
                bits: port.bits,
                layout: crate::Layout::Bits,
            })
            .collect()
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
    if let Some(shape) = &port.sv_shape {
        let bit = resolve_native_sv_bit_offset(shape, &pin.port.selectors)?;
        return Some(BitRef {
            port: sv_port,
            bit: u32::try_from(bit).ok()?,
        });
    }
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

fn resolve_native_sv_bit_offset(shape: &NativePortType, selectors: &[Selector]) -> Option<u64> {
    if selectors.is_empty() {
        return (!matches!(shape, NativePortType::Array { .. }) && shape.bit_count()? == 1)
            .then_some(0);
    }
    let mut offset = 0u64;
    let mut current = shape;
    let mut remaining = selectors;
    while let Some((selector, rest)) = remaining.split_first() {
        match (selector, current) {
            (
                Selector::Index(index),
                NativePortType::Array {
                    left,
                    right,
                    element,
                    ..
                },
            ) if NativePortType::contains_index(*left, *right, *index) => {
                let pos = i64::from(*index).abs_diff(*right);
                offset = offset.checked_add(pos.checked_mul(element.bit_count()?)?)?;
                current = element;
                remaining = rest;
            }
            (
                Selector::Index(index),
                NativePortType::Bits {
                    range: Some((left, right)),
                    ..
                },
            ) if rest.is_empty() && NativePortType::contains_index(*left, *right, *index) => {
                let pos = i64::from(*index).abs_diff(*right);
                return offset.checked_add(pos);
            }
            (
                Selector::Index(0),
                NativePortType::Bits {
                    width: 1,
                    range: None,
                },
            ) if rest.is_empty() => {
                return Some(offset);
            }
            (Selector::Member(member), NativePortType::Struct(members)) => {
                let idx = members.iter().position(|(name, _)| name == member)?;
                for (_, lower_type) in &members[idx + 1..] {
                    offset = offset.checked_add(lower_type.bit_count()?)?;
                }
                current = &members[idx].1;
                remaining = rest;
            }
            _ => return None,
        }
    }
    (!matches!(current, NativePortType::Array { .. }) && current.bit_count()? == 1)
        .then_some(offset)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureLimit {
    /// Capture for a wall-clock running duration (pauses while the simulation is paused).
    Duration(Duration),
    /// Capture for an exact number of simulated clock cycles.
    Cycles(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SimCommand {
    Pause,
    Resume,
    Restart,
    /// Pauses continuous execution (if running) and deterministically advances `N` clock cycles.
    Step(u64),
    SetRate(u64),
    /// Disables (`true`) or re-enables (`false`) the target-rate clock governor so the simulator runs as fast as possible.
    SetUngoverned(bool),
    Reset(bool),
    Button(usize, bool),
    Dip(usize, usize, bool),
    /// Enqueues bytes to be serialized onto the FPGA's `usb_rx` pin (8N1).
    SendUart(Vec<u8>),
    /// Configures the virtual UART bit period in simulated clock cycles (minimum 1).
    SetUartCyclesPerBit(u32),
    /// Starts live VCD waveform capture of top-level signals until `limit` is reached or `StopCapture` is sent.
    CaptureWaveform {
        limit: CaptureLimit,
        output_path: PathBuf,
    },
    /// Finalizes an in-progress waveform capture early and writes the captured VCD.
    StopCapture,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IoSnapshot {
    pub leds: [[f32; 8]; 3],
    pub segments: [[f32; 8]; 4],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureProgress {
    pub id: u64,
    pub captured_cycles: u64,
    pub elapsed: Duration,
    pub target_duration: Option<Duration>,
    pub target_cycles: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaveformCapture {
    pub id: u64,
    pub cycles: u64,
    pub output_path: PathBuf,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardSnapshot {
    pub running: bool,
    pub rate_hz: f64,
    pub total_cycles: u64,
    pub leds: [f32; 8],
    pub io: Option<IoSnapshot>,
    /// Bytes decoded from the FPGA's `usb_tx` output pin (received by the host console).
    pub uart_rx_bytes: Vec<u8>,
    /// Live progress of an in-progress waveform capture, if any.
    pub active_capture: Option<CaptureProgress>,
    /// Most recently completed waveform capture request, if any.
    pub last_capture: Option<WaveformCapture>,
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
            uart_rx_bytes: Vec::new(),
            active_capture: None,
            last_capture: None,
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

    /// Clears the buffered host-received UART bytes in the shared snapshot.
    pub fn clear_uart_rx(&self) {
        if let Ok(mut guard) = self.snapshot.lock() {
            guard.uart_rx_bytes.clear();
        }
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

trait HarnessChannel {
    fn write_cmd(&mut self, cmd: &str) -> Result<(), String>;
    fn read_stdout_line(&mut self) -> Result<String, String>;
    fn work_dir(&self) -> &Path;
    fn shutdown(self, pid_slot: &AtomicU32);
    fn kill_on_crash(self, pid_slot: &AtomicU32);
}

struct LiveHarness {
    child: Arc<Mutex<Option<Child>>>,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    work_dir: PathBuf,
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
            work_dir: built.work_dir.clone(),
        })
    }
}

impl HarnessChannel for LiveHarness {
    fn write_cmd(&mut self, cmd: &str) -> Result<(), String> {
        self.stdin
            .write_all(cmd.as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|error| format!("failed writing to interactive harness: {error}"))
    }

    fn read_stdout_line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        match self.stdout.read_line(&mut line) {
            Ok(0) => {
                let status = self.child.lock().ok().and_then(|mut guard| {
                    guard
                        .as_mut()
                        .and_then(|child| child.try_wait().ok().flatten())
                });
                Err(format!(
                    "interactive harness terminated unexpectedly (status: {status:?})"
                ))
            }
            Ok(_) => Ok(line),
            Err(error) => Err(format!("failed reading from harness: {error}")),
        }
    }

    fn work_dir(&self) -> &Path {
        &self.work_dir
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

    fn kill_on_crash(self, pid_slot: &AtomicU32) {
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        pid_slot.store(0, Ordering::Relaxed);
    }
}

fn parse_uart_line(trimmed: &str) -> Option<u8> {
    let hex = trimmed.strip_prefix("U ")?.trim();
    u8::from_str_radix(hex, 16).ok()
}

fn read_snapshot_and_uart<H: HarnessChannel>(
    harness: &mut H,
    uart_out: &mut Vec<u8>,
) -> Result<String, String> {
    loop {
        let line = harness.read_stdout_line()?;
        let trimmed = line.trim();
        if trimmed.starts_with("S ") {
            return Ok(trimmed.to_owned());
        }
        if let Some(byte) = parse_uart_line(trimmed) {
            uart_out.push(byte);
        }
    }
}

fn read_ack_and_uart<H: HarnessChannel>(
    harness: &mut H,
    ok_token: &str,
    err_token: Option<&str>,
    uart_out: &mut Vec<u8>,
) -> Result<bool, String> {
    loop {
        let line = harness.read_stdout_line()?;
        let trimmed = line.trim();
        if trimmed == ok_token {
            return Ok(true);
        }
        if let Some(err_tok) = err_token
            && trimmed == err_tok
        {
            return Ok(false);
        }
        if let Some(byte) = parse_uart_line(trimmed) {
            uart_out.push(byte);
        }
    }
}

fn append_uart_bytes(buffer: &mut Vec<u8>, incoming: &[u8]) {
    if incoming.is_empty() {
        return;
    }
    buffer.extend_from_slice(incoming);
    if buffer.len() > MAX_UART_LOG_BYTES {
        let excess = buffer.len() - MAX_UART_LOG_BYTES;
        buffer.drain(..excess);
    }
}

fn move_captured_vcd(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed creating waveform output directory: {error}"))?;
    }
    if src == dst {
        return Ok(());
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)
                .map_err(|error| format!("failed copying captured waveform: {error}"))?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}

struct ActiveCapture {
    id: u64,
    limit: CaptureLimit,
    output_path: PathBuf,
    temp_path: PathBuf,
    captured_cycles: u64,
    elapsed_running: Duration,
    run_segment_start: Option<Instant>,
}

impl ActiveCapture {
    fn elapsed(&self, now: Instant) -> Duration {
        match self.run_segment_start {
            Some(start) => self.elapsed_running + now.saturating_duration_since(start),
            None => self.elapsed_running,
        }
    }

    fn pause_timer(&mut self, now: Instant) {
        if let Some(start) = self.run_segment_start.take() {
            self.elapsed_running += now.saturating_duration_since(start);
        }
    }

    fn resume_timer(&mut self, now: Instant) {
        if self.run_segment_start.is_none() {
            self.run_segment_start = Some(now);
        }
    }

    fn remaining_duration(&self, now: Instant) -> Option<Duration> {
        match self.limit {
            CaptureLimit::Duration(target) => Some(target.saturating_sub(self.elapsed(now))),
            CaptureLimit::Cycles(_) => None,
        }
    }

    fn remaining_cycles(&self) -> Option<u64> {
        match self.limit {
            CaptureLimit::Cycles(target) => {
                Some(target.max(1).saturating_sub(self.captured_cycles))
            }
            CaptureLimit::Duration(_) => None,
        }
    }

    fn is_complete(&self, now: Instant) -> bool {
        match self.limit {
            CaptureLimit::Duration(target) => {
                self.captured_cycles > 0 && self.elapsed(now) >= target
            }
            CaptureLimit::Cycles(target) => self.captured_cycles >= target.max(1),
        }
    }

    fn progress(&self, now: Instant) -> CaptureProgress {
        let (target_duration, target_cycles) = match self.limit {
            CaptureLimit::Duration(d) => (Some(d), None),
            CaptureLimit::Cycles(c) => (None, Some(c.max(1))),
        };
        CaptureProgress {
            id: self.id,
            captured_cycles: self.captured_cycles,
            elapsed: self.elapsed(now),
            target_duration,
            target_cycles,
        }
    }
}

struct InputState {
    reset_pressed: bool,
    buttons: [bool; 5],
    dips: [[bool; 8]; 3],
    uart_cycles_per_bit: u32,
}

impl Default for InputState {
    fn default() -> Self {
        Self {
            reset_pressed: false,
            buttons: [false; 5],
            dips: [[false; 8]; 3],
            uart_cycles_per_bit: DEFAULT_UART_CYCLES_PER_BIT,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn worker_loop(
    built: BuiltHarness,
    binding: BoardBinding,
    toolchain: Toolchain,
    target_rate_hz: u64,
    receiver: mpsc::Receiver<WorkerMsg>,
    snapshot: Arc<Mutex<BoardSnapshot>>,
    pid_slot: Arc<AtomicU32>,
    child_slot: Arc<Mutex<Option<Child>>>,
    ready_tx: mpsc::Sender<Result<(), String>>,
) {
    let spawner = |built: &BuiltHarness, pid_slot: &AtomicU32| {
        LiveHarness::spawn(built, &toolchain, pid_slot, Arc::clone(&child_slot))
    };
    worker_loop_with_spawner(
        built,
        binding,
        target_rate_hz,
        receiver,
        snapshot,
        pid_slot,
        ready_tx,
        spawner,
    );
}

#[allow(clippy::too_many_arguments)]
fn worker_loop_with_spawner<H, F>(
    built: BuiltHarness,
    binding: BoardBinding,
    mut target_rate_hz: u64,
    receiver: mpsc::Receiver<WorkerMsg>,
    snapshot: Arc<Mutex<BoardSnapshot>>,
    pid_slot: Arc<AtomicU32>,
    ready_tx: mpsc::Sender<Result<(), String>>,
    mut spawn_harness: F,
) where
    H: HarnessChannel,
    F: FnMut(&BuiltHarness, &AtomicU32) -> Result<H, String>,
{
    let mut live = match spawn_harness(&built, &pid_slot) {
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
    let mut ungoverned = false;
    let mut ungoverned_batch_cycles = 10_000u64;
    let mut inputs = InputState::default();
    let frame_period = Duration::from_millis(16); // ~60 Hz snapshots
    let mut deferred = Vec::<WorkerMsg>::new();
    let mut rate_window_start = Instant::now();
    let mut rate_window_cycles = 0u64;
    let mut smoothed_rate_hz = 0.0f64;
    let mut governor_origin = rate_window_start;
    let mut governor_cycles = 0u64;
    let mut capture_seq = 0u64;
    let mut active_capture: Option<ActiveCapture> = None;

    loop {
        // Drain all queued commands without blocking when running, or block briefly when paused/crashed.
        let mut should_stop = false;
        let mut pending = std::mem::take(&mut deferred);
        if pending.is_empty() && !(running && live.is_some()) {
            match receiver.recv_timeout(Duration::from_millis(20)) {
                Ok(msg) => pending.push(msg),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => should_stop = true,
            }
        }
        if !should_stop {
            loop {
                match receiver.try_recv() {
                    Ok(msg) => pending.push(msg),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        should_stop = true;
                        break;
                    }
                }
            }
        }

        for msg in pending {
            match msg {
                WorkerMsg::Stop => {
                    should_stop = true;
                    break;
                }
                WorkerMsg::Command(command) => match command {
                    SimCommand::Pause => {
                        let now = Instant::now();
                        running = false;
                        rate_window_start = now;
                        rate_window_cycles = 0;
                        smoothed_rate_hz = 0.0;
                        if let Some(active) = active_capture.as_mut() {
                            active.pause_timer(now);
                        }
                        if let Ok(mut guard) = snapshot.lock() {
                            guard.running = false;
                            guard.rate_hz = 0.0;
                            guard.active_capture = active_capture.as_ref().map(|a| a.progress(now));
                        }
                    }
                    SimCommand::Resume => {
                        if live.is_some() {
                            let now = Instant::now();
                            running = true;
                            rate_window_start = now;
                            rate_window_cycles = 0;
                            governor_origin = now;
                            governor_cycles = 0;
                            if let Some(active) = active_capture.as_mut() {
                                active.resume_timer(now);
                            }
                            if let Ok(mut guard) = snapshot.lock() {
                                guard.running = true;
                                guard.active_capture =
                                    active_capture.as_ref().map(|a| a.progress(now));
                            }
                        }
                    }
                    SimCommand::Step(cycles) => {
                        let now = Instant::now();
                        running = false;
                        rate_window_start = now;
                        rate_window_cycles = 0;
                        smoothed_rate_hz = 0.0;
                        if let Some(active) = active_capture.as_mut() {
                            active.pause_timer(now);
                        }
                        if cycles == 0 {
                            if let Ok(mut guard) = snapshot.lock() {
                                guard.running = false;
                                guard.rate_hz = 0.0;
                                guard.active_capture =
                                    active_capture.as_ref().map(|a| a.progress(now));
                            }
                            continue;
                        }
                        let (first_step, remainder_step) = match active_capture
                            .as_ref()
                            .and_then(ActiveCapture::remaining_cycles)
                        {
                            Some(rem) if rem > 0 && cycles > rem => (rem, cycles - rem),
                            _ => (cycles, 0),
                        };
                        if execute_step_batch(
                            &mut live,
                            &mut running,
                            &mut active_capture,
                            &snapshot,
                            &pid_slot,
                            built.has_io,
                            first_step,
                        ) && remainder_step > 0
                        {
                            execute_step_batch(
                                &mut live,
                                &mut running,
                                &mut active_capture,
                                &snapshot,
                                &pid_slot,
                                built.has_io,
                                remainder_step,
                            );
                        }
                    }
                    SimCommand::SetRate(hz) => {
                        let now = Instant::now();
                        target_rate_hz = hz.max(1);
                        rate_window_start = now;
                        rate_window_cycles = 0;
                        governor_origin = now;
                        governor_cycles = 0;
                    }
                    SimCommand::SetUngoverned(next) => {
                        if ungoverned != next {
                            let now = Instant::now();
                            ungoverned = next;
                            ungoverned_batch_cycles = 10_000;
                            rate_window_start = now;
                            rate_window_cycles = 0;
                            smoothed_rate_hz = 0.0;
                            governor_origin = now;
                            governor_cycles = 0;
                        }
                    }
                    SimCommand::Restart => {
                        if let Some(old) = live.take() {
                            old.shutdown(&pid_slot);
                        }
                        if let Some(old_cap) = active_capture.take() {
                            let _ = fs::remove_file(&old_cap.temp_path);
                        }
                        match spawn_harness(&built, &pid_slot) {
                            Ok(mut restarted) => {
                                let _ = apply_all_inputs(&mut restarted, &built, &binding, &inputs);
                                live = Some(restarted);
                                running = true;
                                let now = Instant::now();
                                rate_window_start = now;
                                rate_window_cycles = 0;
                                smoothed_rate_hz = 0.0;
                                governor_origin = now;
                                governor_cycles = 0;
                                if let Ok(mut guard) = snapshot.lock() {
                                    guard.running = true;
                                    guard.total_cycles = 0;
                                    guard.rate_hz = 0.0;
                                    guard.leds = [0.0; 8];
                                    if let Some(io) = guard.io.as_mut() {
                                        *io = IoSnapshot::default();
                                    }
                                    guard.uart_rx_bytes.clear();
                                    guard.active_capture = None;
                                    guard.last_capture = None;
                                    guard.crashed = None;
                                }
                            }
                            Err(error) => {
                                running = false;
                                if let Ok(mut guard) = snapshot.lock() {
                                    guard.running = false;
                                    guard.rate_hz = 0.0;
                                    guard.active_capture = None;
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
                            handle_crash(
                                &mut live,
                                &mut running,
                                &mut active_capture,
                                &snapshot,
                                &pid_slot,
                                error,
                            );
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
                                handle_crash(
                                    &mut live,
                                    &mut running,
                                    &mut active_capture,
                                    &snapshot,
                                    &pid_slot,
                                    error,
                                );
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
                                handle_crash(
                                    &mut live,
                                    &mut running,
                                    &mut active_capture,
                                    &snapshot,
                                    &pid_slot,
                                    error,
                                );
                            }
                        }
                    }
                    SimCommand::SendUart(bytes) => {
                        if built.has_uart_rx
                            && let Some(h) = live.as_mut()
                        {
                            let mut payload = String::with_capacity(bytes.len() * 5);
                            for byte in bytes {
                                use std::fmt::Write as _;
                                let _ = writeln!(payload, "T {byte:02x}");
                            }
                            if !payload.is_empty()
                                && let Err(error) = h.write_cmd(&payload)
                            {
                                handle_crash(
                                    &mut live,
                                    &mut running,
                                    &mut active_capture,
                                    &snapshot,
                                    &pid_slot,
                                    error,
                                );
                            }
                        }
                    }
                    SimCommand::SetUartCyclesPerBit(cpb) => {
                        let cpb = cpb.max(1);
                        inputs.uart_cycles_per_bit = cpb;
                        if (built.has_uart_rx || built.has_uart_tx)
                            && let Some(h) = live.as_mut()
                            && let Err(error) = h.write_cmd(&format!("U {cpb}\n"))
                        {
                            handle_crash(
                                &mut live,
                                &mut running,
                                &mut active_capture,
                                &snapshot,
                                &pid_slot,
                                error,
                            );
                        }
                    }
                    SimCommand::CaptureWaveform { limit, output_path } => {
                        if active_capture.is_some() {
                            continue;
                        }
                        capture_seq += 1;
                        let Some(h) = live.as_mut() else {
                            if let Ok(mut guard) = snapshot.lock() {
                                guard.last_capture = Some(WaveformCapture {
                                    id: capture_seq,
                                    cycles: 0,
                                    output_path,
                                    error: Some("simulation harness is not running".to_owned()),
                                });
                            }
                            continue;
                        };
                        let temp_name =
                            format!("capture_{}_{}.vcd", std::process::id(), capture_seq);
                        let temp_path = h.work_dir().join(&temp_name);
                        let mut uart_bytes = Vec::new();
                        let start_res = h.write_cmd(&format!("W {temp_name}\n")).and_then(|()| {
                            read_ack_and_uart(h, "W OK", Some("W ERR"), &mut uart_bytes)
                        });
                        match start_res {
                            Ok(true) => {
                                let now = Instant::now();
                                let active = ActiveCapture {
                                    id: capture_seq,
                                    limit,
                                    output_path,
                                    temp_path,
                                    captured_cycles: 0,
                                    elapsed_running: Duration::ZERO,
                                    run_segment_start: running.then_some(now),
                                };
                                let progress = active.progress(now);
                                active_capture = Some(active);
                                if let Ok(mut guard) = snapshot.lock() {
                                    append_uart_bytes(&mut guard.uart_rx_bytes, &uart_bytes);
                                    guard.active_capture = Some(progress);
                                }
                            }
                            Ok(false) => {
                                if let Ok(mut guard) = snapshot.lock() {
                                    append_uart_bytes(&mut guard.uart_rx_bytes, &uart_bytes);
                                    guard.last_capture = Some(WaveformCapture {
                                        id: capture_seq,
                                        cycles: 0,
                                        output_path,
                                        error: Some(
                                            "harness failed to open VCD output file".to_owned(),
                                        ),
                                    });
                                }
                            }
                            Err(error) => {
                                handle_crash(
                                    &mut live,
                                    &mut running,
                                    &mut active_capture,
                                    &snapshot,
                                    &pid_slot,
                                    error,
                                );
                            }
                        }
                    }
                    SimCommand::StopCapture => {
                        if let Some(active) = active_capture.take() {
                            finalize_active_capture(
                                active,
                                &mut live,
                                &mut running,
                                &snapshot,
                                &pid_slot,
                            );
                        }
                    }
                },
            }
        }

        if should_stop {
            if let Some(h) = live.take() {
                h.shutdown(&pid_slot);
            }
            if let Some(old_cap) = active_capture.take() {
                let _ = fs::remove_file(&old_cap.temp_path);
            }
            return;
        }

        if !running {
            continue;
        }

        if active_capture
            .as_ref()
            .is_some_and(|active| active.is_complete(Instant::now()))
            && let Some(active) = active_capture.take()
        {
            finalize_active_capture(active, &mut live, &mut running, &snapshot, &pid_slot);
        }

        let Some(h) = live.as_mut() else {
            continue;
        };

        let mut batch_cycles = if ungoverned {
            let max_batch = if active_capture.is_some() {
                50_000
            } else {
                5_000_000
            };
            ungoverned_batch_cycles.clamp(1_000, max_batch)
        } else {
            let cycles = ((target_rate_hz as f64) * frame_period.as_secs_f64())
                .round()
                .max(1.0) as u64;
            // Cap per-batch cycles so pause/input/stop-capture commands remain responsive even at high target rates.
            let max_batch = if active_capture.is_some() {
                20_000
            } else {
                200_000
            };
            cycles.clamp(1, max_batch)
        };
        if let Some(active) = active_capture.as_ref() {
            match active.limit {
                CaptureLimit::Cycles(_) => {
                    if let Some(rem) = active.remaining_cycles() {
                        batch_cycles = batch_cycles.min(rem.max(1));
                    }
                }
                CaptureLimit::Duration(_) => {
                    if let Some(rem) = active.remaining_duration(Instant::now()) {
                        let rate_est = if ungoverned {
                            if smoothed_rate_hz > 0.0 {
                                smoothed_rate_hz
                            } else {
                                ungoverned_batch_cycles as f64 / frame_period.as_secs_f64()
                            }
                        } else {
                            target_rate_hz as f64
                        };
                        let rem_cycles = (rate_est * rem.as_secs_f64()).round().max(1.0) as u64;
                        batch_cycles = batch_cycles.min(rem_cycles);
                    }
                }
            }
        }

        let batch_start = Instant::now();
        let batch_cmd = format!("R {batch_cycles}\nS\n");
        if let Err(error) = h.write_cmd(&batch_cmd) {
            handle_crash(
                &mut live,
                &mut running,
                &mut active_capture,
                &snapshot,
                &pid_slot,
                error,
            );
            continue;
        }
        let mut uart_bytes = Vec::new();
        let reply = match read_snapshot_and_uart(h, &mut uart_bytes) {
            Ok(line) => line,
            Err(error) => {
                handle_crash(
                    &mut live,
                    &mut running,
                    &mut active_capture,
                    &snapshot,
                    &pid_slot,
                    error,
                );
                continue;
            }
        };

        if let Some(parsed) = parse_snapshot_line(&reply, built.has_io) {
            let now = Instant::now();
            if ungoverned {
                let batch_secs = batch_start.elapsed().as_secs_f64().max(1e-5);
                let ideal = (parsed.batch_cycles as f64 * (frame_period.as_secs_f64() / batch_secs))
                    .round() as u64;
                let lo = (ungoverned_batch_cycles / 2).max(1_000);
                let hi = ungoverned_batch_cycles.saturating_mul(2).min(5_000_000);
                ungoverned_batch_cycles = ideal.clamp(lo, hi);
            }
            rate_window_cycles += parsed.batch_cycles;
            let window_secs = rate_window_start.elapsed().as_secs_f64();
            if window_secs >= 0.5 {
                smoothed_rate_hz = rate_window_cycles as f64 / window_secs;
                rate_window_start = now;
                rate_window_cycles = 0;
            } else if smoothed_rate_hz == 0.0 && window_secs > 1e-4 {
                let raw_rate = rate_window_cycles as f64 / window_secs;
                smoothed_rate_hz = if ungoverned {
                    raw_rate
                } else {
                    raw_rate.min(target_rate_hz as f64)
                };
            }
            if let Some(active) = active_capture.as_mut() {
                active.captured_cycles = active.captured_cycles.saturating_add(parsed.batch_cycles);
            }
            let progress = active_capture.as_ref().map(|a| a.progress(now));
            if let Ok(mut guard) = snapshot.lock() {
                guard.running = true;
                guard.total_cycles = parsed.total_cycles;
                guard.rate_hz = smoothed_rate_hz;
                guard.leds = parsed.leds;
                guard.io = parsed.io;
                append_uart_bytes(&mut guard.uart_rx_bytes, &uart_bytes);
                guard.active_capture = progress;
                guard.crashed = None;
            }
        }

        if active_capture
            .as_ref()
            .is_some_and(|active| active.is_complete(Instant::now()))
            && let Some(active) = active_capture.take()
        {
            finalize_active_capture(active, &mut live, &mut running, &snapshot, &pid_slot);
            if live.is_none() {
                continue;
            }
        }

        if ungoverned {
            continue;
        }

        // Pace against a cumulative phase-locked schedule so per-batch timer slack
        // and loop overhead do not systematically undershoot the target rate.
        governor_cycles = governor_cycles.saturating_add(batch_cycles);
        let desired_total = Duration::from_secs_f64(governor_cycles as f64 / target_rate_hz as f64);
        let scheduled_deadline = governor_origin + desired_total;
        let now = Instant::now();
        if now > scheduled_deadline + frame_period * 4 {
            // Re-anchor if the simulator genuinely cannot keep up, preventing burst catch-up.
            governor_origin = now;
            governor_cycles = 0;
            continue;
        }
        if desired_total >= Duration::from_secs(60) {
            // Periodically advance the anchor to the exact scheduled time to preserve precision.
            governor_origin = scheduled_deadline;
            governor_cycles = 0;
        }
        let mut deadline = scheduled_deadline;
        if let Some(active) = active_capture.as_ref()
            && let Some(rem) = active.remaining_duration(now)
        {
            let capture_deadline = now + rem;
            if capture_deadline < deadline {
                deadline = capture_deadline;
            }
        }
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

        if active_capture
            .as_ref()
            .is_some_and(|active| active.is_complete(Instant::now()))
            && let Some(active) = active_capture.take()
        {
            finalize_active_capture(active, &mut live, &mut running, &snapshot, &pid_slot);
        }
    }
}

fn execute_step_batch<H: HarnessChannel>(
    live: &mut Option<H>,
    running: &mut bool,
    active_capture: &mut Option<ActiveCapture>,
    snapshot: &Arc<Mutex<BoardSnapshot>>,
    pid_slot: &AtomicU32,
    has_io: bool,
    cycles: u64,
) -> bool {
    let Some(h) = live.as_mut() else {
        return false;
    };
    let step_cmd = format!("R {cycles}\nS\n");
    let mut uart_bytes = Vec::new();
    let result = h
        .write_cmd(&step_cmd)
        .and_then(|()| read_snapshot_and_uart(h, &mut uart_bytes));
    match result {
        Ok(reply) => {
            if let Some(parsed) = parse_snapshot_line(&reply, has_io) {
                let now = Instant::now();
                if let Some(active) = active_capture.as_mut() {
                    active.captured_cycles =
                        active.captured_cycles.saturating_add(parsed.batch_cycles);
                }
                let progress = active_capture.as_ref().map(|a| a.progress(now));
                if let Ok(mut guard) = snapshot.lock() {
                    guard.running = false;
                    guard.total_cycles = parsed.total_cycles;
                    guard.rate_hz = 0.0;
                    guard.leds = parsed.leds;
                    guard.io = parsed.io;
                    append_uart_bytes(&mut guard.uart_rx_bytes, &uart_bytes);
                    guard.active_capture = progress;
                    guard.crashed = None;
                }
            }
            if active_capture
                .as_ref()
                .is_some_and(|active| active.is_complete(Instant::now()))
                && let Some(active) = active_capture.take()
            {
                finalize_active_capture(active, live, running, snapshot, pid_slot);
            }
            live.is_some()
        }
        Err(error) => {
            handle_crash(live, running, active_capture, snapshot, pid_slot, error);
            false
        }
    }
}

fn finalize_active_capture<H: HarnessChannel>(
    active: ActiveCapture,
    live: &mut Option<H>,
    running: &mut bool,
    snapshot: &Arc<Mutex<BoardSnapshot>>,
    pid_slot: &AtomicU32,
) {
    let Some(h) = live.as_mut() else {
        let _ = fs::remove_file(&active.temp_path);
        if let Ok(mut guard) = snapshot.lock() {
            guard.active_capture = None;
        }
        return;
    };
    let mut uart_bytes = Vec::new();
    let end_res = h
        .write_cmd("E\n")
        .and_then(|()| read_ack_and_uart(h, "E OK", None, &mut uart_bytes));
    match end_res {
        Ok(_) => {
            let error = if active.captured_cycles == 0 {
                let _ = fs::remove_file(&active.temp_path);
                Some("capture stopped before any clock cycles ran".to_owned())
            } else {
                move_captured_vcd(&active.temp_path, &active.output_path).err()
            };
            if let Ok(mut guard) = snapshot.lock() {
                append_uart_bytes(&mut guard.uart_rx_bytes, &uart_bytes);
                guard.active_capture = None;
                guard.last_capture = Some(WaveformCapture {
                    id: active.id,
                    cycles: active.captured_cycles,
                    output_path: active.output_path,
                    error,
                });
            }
        }
        Err(error) => {
            let _ = fs::remove_file(&active.temp_path);
            let mut empty_cap = None;
            handle_crash(live, running, &mut empty_cap, snapshot, pid_slot, error);
        }
    }
}

fn handle_crash<H: HarnessChannel>(
    live: &mut Option<H>,
    running: &mut bool,
    active_capture: &mut Option<ActiveCapture>,
    snapshot: &Arc<Mutex<BoardSnapshot>>,
    pid_slot: &AtomicU32,
    error: String,
) {
    if let Some(dead) = live.take() {
        dead.kill_on_crash(pid_slot);
    } else {
        pid_slot.store(0, Ordering::Relaxed);
    }
    if let Some(old_cap) = active_capture.take() {
        let _ = fs::remove_file(&old_cap.temp_path);
    }
    *running = false;
    if let Ok(mut guard) = snapshot.lock() {
        guard.running = false;
        guard.rate_hz = 0.0;
        guard.active_capture = None;
        guard.crashed = Some(error);
    }
}

fn apply_all_inputs<H: HarnessChannel>(
    harness: &mut H,
    built: &BuiltHarness,
    binding: &BoardBinding,
    inputs: &InputState,
) -> Result<(), String> {
    send_reset(harness, built, binding, inputs.reset_pressed)?;
    if built.has_uart_rx || built.has_uart_tx {
        harness.write_cmd(&format!("U {}\n", inputs.uart_cycles_per_bit.max(1)))?;
    }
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

fn send_reset<H: HarnessChannel>(
    harness: &mut H,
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

fn send_bit<H: HarnessChannel>(
    harness: &mut H,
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
            sv_shape: None,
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

        // Verify UART binding was resolved on Au V2 project with alchitry.acf.
        let au_uart = au_binding
            .uart
            .expect("USB_RX and USB_TX should resolve in BoardBinding");
        assert_eq!(
            au_uart.rx,
            Some(BitRef {
                port: "usb_rx".to_owned(),
                bit: 0
            })
        );
        assert_eq!(
            au_uart.tx,
            Some(BitRef {
                port: "usb_tx".to_owned(),
                bit: 0
            })
        );
        assert!(clk_binding.uart.is_none());
    }

    #[test]
    fn virtual_uart_encoder_and_decoder_roundtrip_all_dividers_and_reject_glitches() {
        let message = b"Alchitry UART 0x00\x00\xff\x55\xaa!\r\n";

        for cpb in [1u32, 2, 3, 4, 10, 100] {
            let mut enc = UartRxEncoder::new(cpb);
            let mut dec = UartTxDecoder::new(cpb);

            // Idle line stays high and yields no bytes.
            for _ in 0..(cpb * 3) {
                let line = enc.tick();
                assert!(line, "UART idle line must stay high (cpb={cpb})");
                assert_eq!(dec.sample(line), None);
            }

            enc.enqueue(message);
            let mut received = Vec::new();
            let total_ticks = (message.len() as u32) * 11 * cpb + cpb * 4;
            for _ in 0..total_ticks {
                let line = enc.tick();
                if let Some(byte) = dec.sample(line) {
                    received.push(byte);
                }
            }
            assert_eq!(
                received, message,
                "UART 8N1 roundtrip mismatch for cycles_per_bit={cpb}"
            );
        }

        // Glitch on start bit (< half bit period) must be rejected without emitting a byte.
        let mut dec = UartTxDecoder::new(10);
        assert_eq!(dec.sample(false), None); // 1-cycle low glitch
        for _ in 0..100 {
            assert_eq!(dec.sample(true), None);
        }

        // Invalid stop bit (low at stop sample point) must not emit a corrupted byte.
        let mut dec = UartTxDecoder::new(4);
        // 10 bit periods all low (start=0, data=0x00, stop=0 -> framing error)
        for _ in 0..40 {
            assert_eq!(dec.sample(false), None);
        }
        // Return to idle high, then verify a clean byte still decodes afterwards.
        for _ in 0..8 {
            assert_eq!(dec.sample(true), None);
        }
        let mut enc = UartRxEncoder::new(4);
        enc.enqueue(&[0x42]);
        let mut got = Vec::new();
        for _ in 0..44 {
            if let Some(b) = dec.sample(enc.tick()) {
                got.push(b);
            }
        }
        assert_eq!(got, vec![0x42]);
    }

    #[test]
    fn virtual_uart_encoder_paces_back_to_back_bytes_for_unbuffered_alchitry_echo() {
        // Mirrors Alchitry's library `uart_rx.luc` -> unbuffered `Hello RAM` echo -> `uart_tx.luc`,
        // where `uart_tx` stays busy for 10 * CLK_PER_BIT + 1 cycles per transmitted byte.
        let message = b"Justin";
        for cpb in [4u32, 10, 50, 100] {
            let mut enc = UartRxEncoder::new(cpb);
            let mut dec = UartTxDecoder::new(cpb);
            enc.enqueue(message);

            let mut rxd = 0b111u8;
            let mut rx_state = 0u8; // 0=IDLE, 1=WAIT_HALF, 2=WAIT_FULL, 3=WAIT_HIGH
            let mut rx_ctr = 0u32;
            let mut rx_bit = 0u32;
            let mut rx_saved = 0u8;
            let mut rx_new = false;

            let mut tx_state = 0u8; // 0=IDLE, 1=START, 2=DATA, 3=STOP
            let mut tx_ctr = 0u32;
            let mut tx_bit = 0u32;
            let mut tx_saved = 0u8;

            let mut echoed = Vec::new();
            let mut dropped = 0usize;
            let total_cycles = (message.len() as u32) * 12 * cpb + 20 * cpb;

            for _ in 0..total_cycles {
                let usb_rx = enc.tick();
                let new_tx = rx_new;
                let tx_data = rx_saved;
                if new_tx && tx_state != 0 {
                    dropped += 1;
                }

                // uart_rx rising edge.
                let rxd_msb = (rxd >> 2) & 1;
                rxd = ((rxd << 1) | u8::from(usb_rx)) & 0b111;
                rx_new = false;
                match rx_state {
                    0 => {
                        rx_bit = 0;
                        rx_ctr = 0;
                        if rxd_msb == 0 {
                            rx_state = 1;
                        }
                    }
                    1 => {
                        if rx_ctr == (cpb >> 1) {
                            rx_ctr = 0;
                            rx_state = 2;
                        } else {
                            rx_ctr += 1;
                        }
                    }
                    2 => {
                        if rx_ctr == cpb - 1 {
                            rx_saved = (rxd_msb << 7) | (rx_saved >> 1);
                            rx_ctr = 0;
                            if rx_bit == 7 {
                                rx_bit = 0;
                                rx_state = 3;
                                rx_new = true;
                            } else {
                                rx_bit += 1;
                            }
                        } else {
                            rx_ctr += 1;
                        }
                    }
                    _ => {
                        if rxd_msb == 1 {
                            rx_state = 0;
                        }
                    }
                }

                // uart_tx rising edge.
                let tx_reg = match tx_state {
                    0 => {
                        tx_bit = 0;
                        tx_ctr = 0;
                        if new_tx {
                            tx_saved = tx_data;
                            tx_state = 1;
                        }
                        true
                    }
                    1 => {
                        if tx_ctr == cpb - 1 {
                            tx_ctr = 0;
                            tx_state = 2;
                        } else {
                            tx_ctr += 1;
                        }
                        false
                    }
                    2 => {
                        let bit_out = ((tx_saved >> tx_bit) & 1) != 0;
                        if tx_ctr == cpb - 1 {
                            tx_ctr = 0;
                            if tx_bit == 7 {
                                tx_bit = 0;
                                tx_state = 3;
                            } else {
                                tx_bit += 1;
                            }
                        } else {
                            tx_ctr += 1;
                        }
                        bit_out
                    }
                    _ => {
                        if tx_ctr == cpb - 1 {
                            tx_state = 0;
                        } else {
                            tx_ctr += 1;
                        }
                        true
                    }
                };

                if let Some(byte) = dec.sample(tx_reg) {
                    echoed.push(byte);
                }
            }

            assert_eq!(dropped, 0, "echo dropped bytes for cpb={cpb}");
            assert_eq!(echoed, message, "echo mismatch for cpb={cpb}");
        }
    }

    #[test]
    fn worker_loop_executes_step_virtual_uart_loopback_and_vcd_capture() {
        use std::collections::BTreeMap;

        struct FakeHarness {
            work_dir: PathBuf,
            binding: BoardBinding,
            total_cycles: u64,
            batch_cycles: u64,
            led0_on: u64,
            enc: UartRxEncoder,
            dec: UartTxDecoder,
            out_lines: VecDeque<String>,
            vcd_recording: Option<(PathBuf, String, u64)>,
        }

        impl FakeHarness {
            fn advance(&mut self, cycles: u64) {
                for _ in 0..cycles {
                    let line = self.enc.tick();
                    if let Some(byte) = self.dec.sample(line) {
                        self.out_lines.push_back(format!("U {byte:02x}\n"));
                    }
                    self.total_cycles += 1;
                    self.batch_cycles += 1;
                    if self.total_cycles % 2 == 1 {
                        self.led0_on += 1;
                    }
                    if let Some((_, buf, vcd_t)) = self.vcd_recording.as_mut() {
                        *vcd_t += 5;
                        let led_bit = (self.total_cycles & 1) as u8;
                        let line_bit = u8::from(line);
                        buf.push_str(&format!(
                            "#{vcd_t}\n1a\nb0000000{led_bit} b\n{line_bit}c\n{line_bit}d\n"
                        ));
                        *vcd_t += 5;
                        buf.push_str(&format!("#{vcd_t}\n0a\n"));
                    }
                }
            }
        }

        impl HarnessChannel for FakeHarness {
            fn write_cmd(&mut self, cmd: &str) -> Result<(), String> {
                for raw in cmd.lines() {
                    let line = raw.trim();
                    if let Some(rest) = line.strip_prefix("R ") {
                        let n: u64 = rest.parse().unwrap();
                        self.advance(n);
                    } else if let Some(rest) = line.strip_prefix("U ") {
                        let cpb: u32 = rest.parse().unwrap();
                        self.enc.set_cycles_per_bit(cpb);
                        self.dec.set_cycles_per_bit(cpb);
                    } else if let Some(rest) = line.strip_prefix("T ") {
                        let byte = u8::from_str_radix(rest.trim(), 16).unwrap();
                        self.enc.enqueue(&[byte]);
                    } else if let Some(rest) = line.strip_prefix("W ") {
                        let filename = rest.trim();
                        let mut vcd = crate::harness::format_vcd_header(&self.binding);
                        vcd.push_str("#0\n0a\nb00000000 b\n1c\n1d\n");
                        self.vcd_recording = Some((self.work_dir.join(filename), vcd, 0));
                        self.out_lines.push_back("W OK\n".to_owned());
                    } else if line == "E" {
                        if let Some((path, vcd, _)) = self.vcd_recording.take() {
                            fs::write(path, vcd).unwrap();
                        }
                        self.out_lines.push_back("E OK\n".to_owned());
                    } else if line == "S" {
                        self.out_lines.push_back(format!(
                            "S {} {} {:x} 0 0 0 0 0 0 0 0\n",
                            self.total_cycles, self.batch_cycles, self.led0_on
                        ));
                        self.batch_cycles = 0;
                        self.led0_on = 0;
                    }
                }
                Ok(())
            }

            fn read_stdout_line(&mut self) -> Result<String, String> {
                self.out_lines
                    .pop_front()
                    .ok_or_else(|| "fake harness had no output line".to_owned())
            }

            fn work_dir(&self) -> &Path {
                &self.work_dir
            }

            fn shutdown(self, pid_slot: &AtomicU32) {
                pid_slot.store(0, Ordering::Relaxed);
            }

            fn kill_on_crash(self, pid_slot: &AtomicU32) {
                pid_slot.store(0, Ordering::Relaxed);
            }
        }

        let work_dir =
            std::env::temp_dir().join(format!("alchitry-worker-loop-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&work_dir);
        fs::create_dir_all(&work_dir).unwrap();

        let binding = BoardBinding {
            board: None,
            top_module: "top".to_owned(),
            sv_top_module: "top".to_owned(),
            ports: vec![
                PortDecl {
                    lucid_name: "clk".to_owned(),
                    sv_name: "clk".to_owned(),
                    direction: PortDirection::Input,
                    bits: 1,
                    sv_shape: None,
                },
                PortDecl {
                    lucid_name: "led".to_owned(),
                    sv_name: "led".to_owned(),
                    direction: PortDirection::Output,
                    bits: 8,
                    sv_shape: None,
                },
                PortDecl {
                    lucid_name: "usb_rx".to_owned(),
                    sv_name: "usb_rx".to_owned(),
                    direction: PortDirection::Input,
                    bits: 1,
                    sv_shape: None,
                },
                PortDecl {
                    lucid_name: "usb_tx".to_owned(),
                    sv_name: "usb_tx".to_owned(),
                    direction: PortDirection::Output,
                    bits: 1,
                    sv_shape: None,
                },
            ],
            clock: "clk".to_owned(),
            reset: None,
            leds: Default::default(),
            io: None,
            uart: Some(UartBinding {
                rx: Some(BitRef {
                    port: "usb_rx".to_owned(),
                    bit: 0,
                }),
                tx: Some(BitRef {
                    port: "usb_tx".to_owned(),
                    bit: 0,
                }),
            }),
        };
        let built = BuiltHarness {
            simulator: Simulator::Icarus,
            artifact: work_dir.join("fake.vvp"),
            work_dir: work_dir.clone(),
            input_ports: BTreeMap::new(),
            has_io: false,
            has_uart_rx: true,
            has_uart_tx: true,
        };

        let snapshot = Arc::new(Mutex::new(BoardSnapshot {
            running: true,
            ..Default::default()
        }));
        let pid_slot = Arc::new(AtomicU32::new(0));
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();

        // Pause immediately before any free-running batch runs so cycle counts are deterministic.
        tx.send(WorkerMsg::Command(SimCommand::Pause)).unwrap();

        let snap_ref = snapshot.clone();
        let pid_ref = pid_slot.clone();
        let binding_for_worker = binding.clone();
        let work_dir_for_worker = work_dir.clone();
        let handle = thread::spawn(move || {
            let b_spawn = binding_for_worker.clone();
            worker_loop_with_spawner(
                built,
                binding_for_worker,
                1000,
                rx,
                snap_ref,
                pid_ref,
                ready_tx,
                move |_, _| {
                    Ok(FakeHarness {
                        work_dir: work_dir_for_worker.clone(),
                        binding: b_spawn.clone(),
                        total_cycles: 0,
                        batch_cycles: 0,
                        led0_on: 0,
                        enc: UartRxEncoder::new(DEFAULT_UART_CYCLES_PER_BIT),
                        dec: UartTxDecoder::new(DEFAULT_UART_CYCLES_PER_BIT),
                        out_lines: VecDeque::new(),
                        vcd_recording: None,
                    })
                },
            );
        });
        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();

        // 1. Deterministic single-step and N-cycle stepping.
        tx.send(WorkerMsg::Command(SimCommand::Step(1))).unwrap();
        tx.send(WorkerMsg::Command(SimCommand::Step(10))).unwrap();
        tx.send(WorkerMsg::Command(SimCommand::Step(100))).unwrap();

        let wait_until = |pred: &dyn Fn(&BoardSnapshot) -> bool| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(2) {
                let s = snapshot.lock().unwrap().clone();
                if pred(&s) {
                    return s;
                }
                thread::sleep(Duration::from_millis(5));
            }
            panic!(
                "timed out waiting for expected snapshot: {:?}",
                snapshot.lock().unwrap()
            );
        };

        let after_steps = wait_until(&|s| s.total_cycles == 111 && !s.running);
        assert_eq!(after_steps.rate_hz, 0.0);
        assert!((after_steps.leds[0] - 0.5).abs() < 1e-4);

        // 2. Virtual UART configure + loopback TX/RX via stepping.
        tx.send(WorkerMsg::Command(SimCommand::SetUartCyclesPerBit(4)))
            .unwrap();
        tx.send(WorkerMsg::Command(SimCommand::SendUart(b"Hi!".to_vec())))
            .unwrap();
        tx.send(WorkerMsg::Command(SimCommand::Step(150))).unwrap();

        let after_uart = wait_until(&|s| s.uart_rx_bytes == b"Hi!");
        assert_eq!(after_uart.total_cycles, 261);

        // 3. Cycle-limited streaming capture while paused records stepped cycles and completes at exact limit.
        let vcd_out = work_dir.join("out").join("captured.vcd");
        tx.send(WorkerMsg::Command(SimCommand::CaptureWaveform {
            limit: CaptureLimit::Cycles(20),
            output_path: vcd_out.clone(),
        }))
        .unwrap();
        let capturing_paused = wait_until(&|s| s.active_capture.is_some());
        assert_eq!(
            capturing_paused
                .active_capture
                .as_ref()
                .unwrap()
                .target_cycles,
            Some(20)
        );
        assert!(capturing_paused.last_capture.is_none());

        tx.send(WorkerMsg::Command(SimCommand::Step(25))).unwrap();
        let after_capture = wait_until(&|s| s.last_capture.as_ref().is_some_and(|c| c.id == 1));
        let cap = after_capture.last_capture.expect("capture metadata");
        assert!(after_capture.active_capture.is_none());
        assert_eq!(cap.cycles, 20);
        assert_eq!(cap.output_path, vcd_out);
        assert_eq!(cap.error, None);
        assert_eq!(after_capture.total_cycles, 286);
        assert!(vcd_out.is_file(), "captured VCD must exist at destination");

        let loaded = crate::load_waveform(
            &vcd_out,
            &crate::WaveformLoadOptions {
                style: crate::ScopeStyle::Dut,
                target_module: Some("top"),
                ports: &[],
                name_map: None,
                sim_time_ps_hint: 200_000,
            },
        )
        .expect("captured VCD should parse cleanly");
        assert_eq!(loaded.end_time_ps, 200_000);

        // 4. Live duration capture runs paced in real time (not an instant burst) and stays interactive.
        let timed_vcd = work_dir.join("out").join("timed_capture.vcd");
        let timed_start = Instant::now();
        tx.send(WorkerMsg::Command(SimCommand::CaptureWaveform {
            limit: CaptureLimit::Duration(Duration::from_millis(350)),
            output_path: timed_vcd.clone(),
        }))
        .unwrap();
        tx.send(WorkerMsg::Command(SimCommand::Resume)).unwrap();

        let in_progress = wait_until(&|s| {
            s.active_capture
                .as_ref()
                .is_some_and(|p| p.id == 2 && p.captured_cycles > 0)
        });
        assert!(
            in_progress.last_capture.as_ref().is_none_or(|c| c.id < 2),
            "timed capture must not complete instantaneously"
        );
        // Send a UART byte mid-capture to prove interactive commands work while recording.
        tx.send(WorkerMsg::Command(SimCommand::SendUart(b"Z".to_vec())))
            .unwrap();

        let after_timed = wait_until(&|s| s.last_capture.as_ref().is_some_and(|c| c.id == 2));
        let elapsed_wall = timed_start.elapsed();
        assert!(
            elapsed_wall >= Duration::from_millis(120),
            "expected 350ms live capture to pace in real time, finished in {elapsed_wall:?}"
        );
        let timed_cap = after_timed.last_capture.expect("timed capture metadata");
        assert!(after_timed.active_capture.is_none());
        assert_eq!(timed_cap.error, None);
        assert!(timed_cap.cycles > 0);
        assert!(
            after_timed.uart_rx_bytes.ends_with(b"Z"),
            "UART interaction during live capture should be processed, got {:?}",
            after_timed.uart_rx_bytes
        );
        let loaded_timed = crate::load_waveform(
            &timed_vcd,
            &crate::WaveformLoadOptions {
                style: crate::ScopeStyle::Dut,
                target_module: Some("top"),
                ports: &[],
                name_map: None,
                sim_time_ps_hint: timed_cap.cycles.saturating_mul(10_000),
            },
        )
        .expect("timed captured VCD should parse cleanly");
        assert_eq!(
            loaded_timed.end_time_ps,
            timed_cap.cycles.saturating_mul(10_000)
        );

        // 5. Early StopCapture terminates a long (10 s) capture promptly and writes captured cycles.
        let stopped_vcd = work_dir.join("out").join("stopped_capture.vcd");
        let stop_start = Instant::now();
        tx.send(WorkerMsg::Command(SimCommand::CaptureWaveform {
            limit: CaptureLimit::Duration(Duration::from_secs(10)),
            output_path: stopped_vcd.clone(),
        }))
        .unwrap();
        let _ = wait_until(&|s| {
            s.active_capture
                .as_ref()
                .is_some_and(|p| p.id == 3 && p.captured_cycles > 0)
        });
        tx.send(WorkerMsg::Command(SimCommand::StopCapture))
            .unwrap();
        let after_stop = wait_until(&|s| s.last_capture.as_ref().is_some_and(|c| c.id == 3));
        assert!(
            stop_start.elapsed() < Duration::from_secs(2),
            "StopCapture must finish promptly instead of waiting 10 s"
        );
        let stop_cap = after_stop.last_capture.expect("stopped capture metadata");
        assert_eq!(stop_cap.error, None);
        assert!(stop_cap.cycles > 0);
        assert!(stopped_vcd.is_file());

        tx.send(WorkerMsg::Stop).unwrap();
        handle.join().unwrap();
        let _ = fs::remove_dir_all(&work_dir);
    }

    #[test]
    fn worker_loop_ungoverned_has_no_inter_batch_poll_sleep_and_exits_on_disconnect() {
        use std::collections::BTreeMap;

        struct FastFakeHarness {
            work_dir: PathBuf,
            total_cycles: u64,
            batch_cycles: u64,
            out_lines: VecDeque<String>,
            last_snapshot_returned: Option<Instant>,
            gaps: Arc<Mutex<Vec<Duration>>>,
        }

        impl HarnessChannel for FastFakeHarness {
            fn write_cmd(&mut self, cmd: &str) -> Result<(), String> {
                for raw in cmd.lines() {
                    let line = raw.trim();
                    if let Some(rest) = line.strip_prefix("R ") {
                        if let Some(prev) = self.last_snapshot_returned.take()
                            && let Ok(mut guard) = self.gaps.lock()
                        {
                            guard.push(prev.elapsed());
                        }
                        let n: u64 = rest.parse().unwrap();
                        self.total_cycles = self.total_cycles.saturating_add(n);
                        self.batch_cycles = self.batch_cycles.saturating_add(n);
                    } else if line == "S" {
                        self.out_lines.push_back(format!(
                            "S {} {} 0 0 0 0 0 0 0 0 0\n",
                            self.total_cycles, self.batch_cycles
                        ));
                        self.batch_cycles = 0;
                    }
                }
                Ok(())
            }

            fn read_stdout_line(&mut self) -> Result<String, String> {
                let line = self
                    .out_lines
                    .pop_front()
                    .ok_or_else(|| "fast fake harness had no output line".to_owned())?;
                if line.starts_with("S ") {
                    self.last_snapshot_returned = Some(Instant::now());
                }
                Ok(line)
            }

            fn work_dir(&self) -> &Path {
                &self.work_dir
            }

            fn shutdown(self, pid_slot: &AtomicU32) {
                pid_slot.store(0, Ordering::Relaxed);
            }

            fn kill_on_crash(self, pid_slot: &AtomicU32) {
                pid_slot.store(0, Ordering::Relaxed);
            }
        }

        let make_binding_and_built = || {
            let work_dir = std::env::temp_dir().join(format!(
                "alchitry-ungoverned-gap-test-{}",
                std::process::id()
            ));
            let binding = BoardBinding {
                board: None,
                top_module: "top".to_owned(),
                sv_top_module: "top".to_owned(),
                ports: vec![PortDecl {
                    lucid_name: "clk".to_owned(),
                    sv_name: "clk".to_owned(),
                    direction: PortDirection::Input,
                    bits: 1,
                    sv_shape: None,
                }],
                clock: "clk".to_owned(),
                reset: None,
                leds: Default::default(),
                io: None,
                uart: None,
            };
            let built = BuiltHarness {
                simulator: Simulator::Icarus,
                artifact: work_dir.join("fake.vvp"),
                work_dir: work_dir.clone(),
                input_ports: BTreeMap::new(),
                has_io: false,
                has_uart_rx: false,
                has_uart_tx: false,
            };
            (binding, built)
        };

        // 1. Running in ungoverned mode must not insert a 1 ms recv_timeout between batches,
        //    and dropping the sender must exit the worker cleanly.
        let (binding, built) = make_binding_and_built();
        let gaps = Arc::new(Mutex::new(Vec::<Duration>::new()));
        let gaps_ref = gaps.clone();
        let snapshot = Arc::new(Mutex::new(BoardSnapshot {
            running: true,
            ..Default::default()
        }));
        let pid_slot = Arc::new(AtomicU32::new(0));
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();

        tx.send(WorkerMsg::Command(SimCommand::SetUngoverned(true)))
            .unwrap();

        let snap_ref = snapshot.clone();
        let pid_ref = pid_slot.clone();
        let work_dir_for_worker = built.work_dir.clone();
        let handle = thread::spawn(move || {
            worker_loop_with_spawner(
                built,
                binding,
                1_000_000,
                rx,
                snap_ref,
                pid_ref,
                ready_tx,
                move |_, _| {
                    Ok(FastFakeHarness {
                        work_dir: work_dir_for_worker.clone(),
                        total_cycles: 0,
                        batch_cycles: 0,
                        out_lines: VecDeque::new(),
                        last_snapshot_returned: None,
                        gaps: gaps_ref.clone(),
                    })
                },
            );
        });
        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();

        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if gaps.lock().unwrap().len() >= 50 {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        drop(tx);
        handle.join().unwrap();

        let mut recorded = gaps.lock().unwrap().clone();
        assert!(
            recorded.len() >= 50,
            "expected at least 50 inter-batch gaps, got {}",
            recorded.len()
        );
        recorded.sort_unstable();
        let median = recorded[recorded.len() / 2];
        assert!(
            median < Duration::from_micros(500),
            "expected no 1 ms inter-batch poll sleep in ungoverned mode, median gap was {median:?}"
        );

        // 2. Dropping the sender while paused must also exit the worker cleanly.
        let (binding, built) = make_binding_and_built();
        let snapshot = Arc::new(Mutex::new(BoardSnapshot {
            running: true,
            ..Default::default()
        }));
        let pid_slot = Arc::new(AtomicU32::new(0));
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        tx.send(WorkerMsg::Command(SimCommand::Pause)).unwrap();

        let snap_ref = snapshot.clone();
        let pid_ref = pid_slot.clone();
        let work_dir_for_worker = built.work_dir.clone();
        let handle = thread::spawn(move || {
            worker_loop_with_spawner(
                built,
                binding,
                1_000,
                rx,
                snap_ref,
                pid_ref,
                ready_tx,
                move |_, _| {
                    Ok(FastFakeHarness {
                        work_dir: work_dir_for_worker.clone(),
                        total_cycles: 0,
                        batch_cycles: 0,
                        out_lines: VecDeque::new(),
                        last_snapshot_returned: None,
                        gaps: Arc::new(Mutex::new(Vec::new())),
                    })
                },
            );
        });
        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();

        let pause_start = Instant::now();
        while pause_start.elapsed() < Duration::from_secs(2) {
            if !snapshot.lock().unwrap().running {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!snapshot.lock().unwrap().running);
        drop(tx);
        handle.join().unwrap();
    }

    #[test]
    fn board_binding_supports_parameterized_bounded_unpacked_sv_top_and_fallbacks() {
        let library = ComponentLibrary::default();
        let alchitry_acf = library.find("Constraints/alchitry.acf").unwrap();
        let io_v2_acf = library.find("Constraints/io_v2.acf").unwrap();

        // Parameterized SV top with unpacked io_led/io_dip arrays and offset-bounded vector.
        let mut ws = Workspace::new();
        ws.set_board(Some(Board::AuV2T35));
        ws.upsert_file(
            "sv_top.sv",
            r#"module sv_top #(
    parameter int LED_W = 8
) (
    input  logic clk,
    input  logic rst_n,
    output logic [LED_W-1:0] led,
    input  logic usb_rx,
    output logic usb_tx,
    output logic [7:0] io_led [0:2],
    output logic [7:0] io_segment,
    output logic [3:0] io_select,
    input  logic [4:0] io_button,
    input  logic [7:0] io_dip [0:2]
);
    assign led = '0;
    assign usb_tx = usb_rx;
    assign io_segment = 8'hff;
    assign io_select = 4'hf;
    assign io_led = '{default: '0};
endmodule
"#,
            FileRole::Source,
        )
        .unwrap();
        ws.upsert_file("alchitry.acf", alchitry_acf.text.clone(), FileRole::Library)
            .unwrap();
        ws.upsert_file("io_v2.acf", io_v2_acf.text.clone(), FileRole::Library)
            .unwrap();
        ws.set_top(Some("sv_top".to_owned()));

        let binding = BoardBinding::from_project(&mut ws).expect("SV top BoardBinding");
        assert_eq!(binding.clock, "clk");
        assert_eq!(binding.reset, Some(("rst_n".to_owned(), true)));
        assert!(binding.leds.iter().all(Option::is_some));
        let led_port = binding.ports.iter().find(|p| p.sv_name == "led").unwrap();
        assert_eq!(led_port.bits, 8);
        assert!(led_port.sv_shape.is_some());
        let io_led_port = binding
            .ports
            .iter()
            .find(|p| p.sv_name == "io_led")
            .unwrap();
        assert_eq!(io_led_port.bits, 24);
        assert!(io_led_port.sv_shape.as_ref().unwrap().has_unpacked());

        let io = binding.io.as_ref().expect("Io V2 binding");
        assert_eq!(io.version, ConverterVersion::V2);
        // io_led is [0:2] unpacked of [7:0]:
        // bank 0 bit 0 -> |0 - 2| * 8 + 0 = 16; bank 2 bit 7 -> |2 - 2| * 8 + 7 = 7.
        assert_eq!(
            io.leds[0][0],
            Some(BitRef {
                port: "io_led".to_owned(),
                bit: 16
            })
        );
        assert_eq!(
            io.leds[2][7],
            Some(BitRef {
                port: "io_led".to_owned(),
                bit: 7
            })
        );

        // ACF-less SV top with `clock` + `rst` falls back cleanly.
        let mut fallback_ws = Workspace::new();
        fallback_ws
            .upsert_file(
                "simple.sv",
                "module simple (input logic clock, input logic rst, output logic [7:4] bus); assign bus = '0; endmodule\n",
                FileRole::Source,
            )
            .unwrap();
        fallback_ws.set_top(Some("simple".to_owned()));
        let fb = BoardBinding::from_project(&mut fallback_ws).expect("fallback SV BoardBinding");
        assert_eq!(fb.clock, "clock");
        assert_eq!(fb.reset, Some(("rst".to_owned(), false)));
        let bus = fb.ports.iter().find(|p| p.sv_name == "bus").unwrap();
        assert_eq!(bus.bits, 4);
    }

    #[test]
    fn resolve_native_sv_bit_offset_rejects_unindexed_single_array_and_extra_bit_selectors() {
        let single_arr = NativePortType::Array {
            left: 2,
            right: 2,
            packed: false,
            element: Box::new(NativePortType::Bits {
                width: 1,
                range: None,
            }),
        };
        assert_eq!(resolve_native_sv_bit_offset(&single_arr, &[]), None);
        assert_eq!(
            resolve_native_sv_bit_offset(&single_arr, &[Selector::Index(2)]),
            Some(0)
        );

        let pkt = NativePortType::Struct(vec![
            (
                "en".to_owned(),
                NativePortType::Bits {
                    width: 1,
                    range: None,
                },
            ),
            (
                "data".to_owned(),
                NativePortType::Bits {
                    width: 2,
                    range: Some((1, 0)),
                },
            ),
        ]);
        assert_eq!(
            resolve_native_sv_bit_offset(&pkt, &[Selector::Member("en".to_owned())]),
            Some(2)
        );
        assert_eq!(
            resolve_native_sv_bit_offset(
                &pkt,
                &[Selector::Member("en".to_owned()), Selector::Index(0)]
            ),
            Some(2)
        );
        assert_eq!(
            resolve_native_sv_bit_offset(
                &pkt,
                &[
                    Selector::Member("en".to_owned()),
                    Selector::Index(0),
                    Selector::Index(0)
                ]
            ),
            None
        );
        assert_eq!(
            resolve_native_sv_bit_offset(
                &pkt,
                &[
                    Selector::Member("data".to_owned()),
                    Selector::Index(1),
                    Selector::Index(0)
                ]
            ),
            None
        );
    }

    #[test]
    fn board_binding_falls_back_to_native_xdc_clock_port() {
        let mut ws = Workspace::new_empty();
        ws.set_board(Some(Board::Au));
        ws.upsert_file(
            "source/top.sv",
            "module top (input logic sys_clk, output logic [7:0] led); assign led = 8'd0; endmodule\n",
            alchitry_project::FileRole::Source,
        )
        .unwrap();
        ws.upsert_file(
            "constraint/clocks.xdc",
            "create_clock -name board_clk -period 10.0 [get_ports {sys_clk}]\n",
            alchitry_project::FileRole::Source,
        )
        .unwrap();
        ws.set_top(Some("top".to_owned()));

        let binding = BoardBinding::from_project(&mut ws).expect("resolve native clock binding");
        assert_eq!(binding.clock, "sys_clk");
    }
}
