use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::{Arc, Mutex};

use alchitry_interface::usb::ftdi::d2xx;
use alchitry_interface::usb::ftdi::d3xx;
use alchitry_interface::usb::ftdi::enums::FlashCommand;
use alchitry_interface::{
    ALL_BOARDS, AlchitryFt, BitMode, Board, BoardHardwareExt, BoardLoader, D2xx, D3xx, Ftdi, Jtag,
    JtagState, LatticeSpi, LoadStage, LogListener, NoopLogger, PortInterfaceType,
    ProgressBarHandle, Result, UsbBackend, UsbUtil, create_loader, generate_eeprom,
    generate_eeprom_for_board, generate_random_serial, has_d2xx, has_libusb,
    match_d2xx_description, preferred_backend, preferred_backend_for, set_log_listener,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;

static LOG_TEST_LOCK: Mutex<()> = Mutex::new(());

#[derive(Default)]
struct MockFtdiState {
    writes: Vec<Vec<u8>>,
    read_queue: VecDeque<u8>,
    bit_mode: Option<(u8, BitMode)>,
    latency_timer: Option<u8>,
    purged: usize,
    reset_count: usize,
}

type AutoResponder = Box<dyn Fn(&[u8], &mut MockFtdiState) + Send>;

struct MockFtdi {
    state: Arc<Mutex<MockFtdiState>>,
    auto_responder: AutoResponder,
}

impl MockFtdi {
    fn new<F>(responder: F) -> (Self, Arc<Mutex<MockFtdiState>>)
    where
        F: Fn(&[u8], &mut MockFtdiState) + Send + 'static,
    {
        let state = Arc::new(Mutex::new(MockFtdiState::default()));
        (
            Self {
                state: Arc::clone(&state),
                auto_responder: Box::new(responder),
            },
            state,
        )
    }
}

impl Ftdi for MockFtdi {
    fn set_timeouts(&mut self, _read_ms: u32, _write_ms: u32) -> Result<()> {
        Ok(())
    }

    fn usb_reset(&mut self) -> Result<()> {
        self.state.lock().unwrap().reset_count += 1;
        Ok(())
    }

    fn set_chars(
        &mut self,
        _event_char: u8,
        _event_enable: bool,
        _error_char: u8,
        _error_enable: bool,
    ) -> Result<()> {
        Ok(())
    }

    fn set_latency_timer(&mut self, time: u8) -> Result<()> {
        self.state.lock().unwrap().latency_timer = Some(time);
        Ok(())
    }

    fn set_bit_mode(&mut self, pin_direction: u8, bit_mode: BitMode) -> Result<()> {
        self.state.lock().unwrap().bit_mode = Some((pin_direction, bit_mode));
        Ok(())
    }

    fn write_data(&mut self, data: &[u8]) -> Result<usize> {
        let mut guard = self.state.lock().unwrap();
        guard.writes.push(data.to_vec());
        (self.auto_responder)(data, &mut guard);
        Ok(data.len())
    }

    fn read_data(&mut self, data: &mut [u8]) -> Result<usize> {
        let mut guard = self.state.lock().unwrap();
        let n = data.len().min(guard.read_queue.len());
        for slot in data.iter_mut().take(n) {
            *slot = guard.read_queue.pop_front().unwrap();
        }
        Ok(n)
    }

    fn read_data_with_timeout(&mut self, data: &mut [u8]) -> Result<usize> {
        self.read_data(data)
    }

    fn usb_purge_buffers(&mut self) -> Result<()> {
        let mut guard = self.state.lock().unwrap();
        guard.purged += 1;
        guard.read_queue.clear();
        Ok(())
    }

    fn read_eeprom(&mut self) -> Result<String> {
        Ok(String::new())
    }

    fn program_eeprom(&mut self, _data: &str) -> Result<()> {
        Ok(())
    }
}

#[test]
fn ffi_struct_layouts_match_c_headers() {
    assert_eq!(size_of::<d2xx::FtDeviceListInfoNode>(), 104);
    assert_eq!(size_of::<d3xx::FtDeviceListInfoNode>(), 72);
    assert_eq!(size_of::<d3xx::Ft60xConfiguration>(), 152);
    assert_eq!(size_of::<d3xx::FtPipeTransferConf>(), 20);
    assert_eq!(size_of::<d3xx::FtTransferConf>(), 56);
    assert_eq!(size_of::<d3xx::FtSetupPacket>(), 8);
}

#[test]
fn native_backends_load_and_detect_cleanly() {
    let has_linux_usb = !cfg!(target_os = "linux")
        || std::path::Path::new("/dev/bus/usb").exists()
        || std::path::Path::new("/sys/bus/usb").exists();
    if has_linux_usb {
        assert!(has_libusb(), "libusb should initialize cleanly");
    }

    let has_usbfs = !cfg!(target_os = "linux") || std::path::Path::new("/dev/bus/usb").exists();
    if has_usbfs {
        assert!(has_d2xx(), "bundled D2XX library should load cleanly");

        let d2xx_devs = D2xx::find_devices().expect("D2xx::find_devices should succeed");
        let _ = d2xx_devs.len();

        let d3xx_devs = D3xx::find_devices().expect("D3xx::find_devices should succeed");
        let _ = d3xx_devs.len();

        let ft_boards = AlchitryFt::find_boards().expect("AlchitryFt::find_boards should succeed");
        let _ = ft_boards.len();

        let _ = UsbUtil::try_detect_attached_boards_with_backend(UsbBackend::D2xx)
            .expect("D2XX board detection should succeed");
    } else {
        // Headless Linux runners (e.g. cloud VMs without a USB controller) lack `/dev/bus/usb`,
        // so FTDI's embedded libusb fails to initialize usbfs during device enumeration.
        // Still verify that the bundled D2XX and D3XX libraries extract and load cleanly.
        alchitry_interface::usb::ftdi::native_loader::load_d2xx_library()
            .expect("bundled D2XX library should load cleanly");
        alchitry_interface::usb::ftdi::native_loader::load_d3xx_library()
            .expect("bundled D3XX library should load cleanly");
    }

    if has_linux_usb {
        let _ = UsbUtil::try_detect_attached_boards_with_backend(UsbBackend::LibUsb)
            .expect("libusb board detection should succeed");
    }
}

#[test]
fn preferred_backend_matches_kotlin_logic() {
    // Windows prefers D2xx when available, falling back to LibUsb.
    assert_eq!(preferred_backend_for(true, true, true), UsbBackend::D2xx);
    assert_eq!(preferred_backend_for(true, true, false), UsbBackend::D2xx);
    assert_eq!(preferred_backend_for(true, false, true), UsbBackend::LibUsb);
    assert_eq!(
        preferred_backend_for(true, false, false),
        UsbBackend::LibUsb
    );

    // Linux & macOS prefer LibUsb when available, falling back to D2xx.
    assert_eq!(preferred_backend_for(false, true, true), UsbBackend::LibUsb);
    assert_eq!(
        preferred_backend_for(false, false, true),
        UsbBackend::LibUsb
    );
    assert_eq!(preferred_backend_for(false, true, false), UsbBackend::D2xx);
    assert_eq!(preferred_backend_for(false, false, false), UsbBackend::D2xx);

    assert_eq!(
        preferred_backend(),
        preferred_backend_for(cfg!(target_os = "windows"), has_d2xx(), has_libusb())
    );
}

#[test]
fn d2xx_description_matching_matches_all_boards() {
    for board in ALL_BOARDS {
        let product = board.usb_descriptor().product.unwrap();
        let jtag_desc = format!("{product} A");
        let serial_desc = format!("{product} B");

        assert_eq!(match_d2xx_description(&jtag_desc, false), Some(board));
        assert_eq!(match_d2xx_description(&serial_desc, false), None);

        assert_eq!(match_d2xx_description(&serial_desc, true), Some(board));
        assert_eq!(match_d2xx_description(&jtag_desc, true), None);
    }

    assert_eq!(match_d2xx_description("", false), None);
    assert_eq!(match_d2xx_description("A", false), None);
    assert_eq!(match_d2xx_description("Alchitry Au C", false), None);
    assert_eq!(match_d2xx_description("Unknown Board A", false), None);
}

#[test]
fn board_metadata_and_bridge_binaries_are_valid() {
    assert_eq!(ALL_BOARDS.len(), 8);
    for board in ALL_BOARDS {
        assert_eq!(
            board.usb_descriptor().d2xx_interface,
            PortInterfaceType::InterfaceA
        );
        assert_eq!(
            board.serial_usb_descriptor().d2xx_interface,
            PortInterfaceType::InterfaceB
        );
        if board.is_xilinx() {
            assert!(board.supports_ram_loading());
            assert!(board.id_code().is_some_and(|c| c.len() == 8));
            assert!(board.bridge_file().is_some());
            assert!(board.bridge_bytes().is_some_and(|b| !b.is_empty()));
        } else {
            assert!(board.is_lattice());
            assert!(!board.supports_ram_loading());
            assert!(board.id_code().is_none());
            assert!(board.bridge_file().is_none());
            assert!(board.bridge_bytes().is_none());
        }
    }
}

#[test]
fn eeprom_generation_matches_ft2232h_format_and_checksum() {
    let serial = generate_random_serial(6);
    assert_eq!(serial.len(), 6);
    assert!(serial.chars().all(|c| c.is_ascii_alphanumeric()));

    let encoded = generate_eeprom_for_board(Board::AuV2T35, Some("TEST01"), "Alchitry", "Xilinx");
    let decoded = STANDARD.decode(encoded).unwrap();
    assert_eq!(decoded.len(), 2048);

    // 8 identical 256-byte copies
    let (chunks, rem) = decoded.as_chunks::<256>();
    assert!(rem.is_empty());
    for chunk in chunks {
        assert_eq!(chunk, &decoded[..256]);
    }

    let img = &decoded[..256];
    assert_eq!(
        &img[0..8],
        &[0x08, 0x01, 0x04, 0x03, 0x60, 0x10, 0x07, 0x00]
    );

    // Xilinx User Area signature 0x584A0003 byte-swapped into 16-bit words at 0x1A
    assert_eq!(&img[0x1A..0x1E], &[0x00, 0x03, 0x58, 0x4A]);

    // Verify 16-bit rotating checksum
    let mut checksum: u16 = 0xAAAA;
    for i in 0..127 {
        let word = u16::from(img[i * 2]) | (u16::from(img[i * 2 + 1]) << 8);
        checksum ^= word;
        checksum = checksum.rotate_left(1);
    }
    assert_eq!(img[254], (checksum & 0xFF) as u8);
    assert_eq!(img[255], ((checksum >> 8) & 0xFF) as u8);

    let custom = generate_eeprom("Custom", None, Some("ABC123"), "Alchitry", "Xilinx");
    assert_eq!(STANDARD.decode(custom).unwrap().len(), 2048);
}

#[test]
fn jtag_state_transitions_cover_all_state_pairs() {
    let all_states = [
        JtagState::TestLogicReset,
        JtagState::RunTestIdle,
        JtagState::SelectDrScan,
        JtagState::CaptureDr,
        JtagState::ShiftDr,
        JtagState::Exit1Dr,
        JtagState::PauseDr,
        JtagState::Exit2Dr,
        JtagState::UpdateDr,
        JtagState::SelectIrScan,
        JtagState::CaptureIr,
        JtagState::ShiftIr,
        JtagState::Exit1Ir,
        JtagState::PauseIr,
        JtagState::Exit2Ir,
        JtagState::UpdateIr,
    ];

    for &start in &all_states {
        for &end in &all_states {
            let trans = start.get_transitions(end);
            let mut cur = start;
            for step in 0..trans.moves {
                let tms = ((trans.tms >> step) & 1) == 1;
                cur = cur.next(tms);
            }
            assert_eq!(cur, end, "transition from {start:?} to {end:?} failed");
        }
    }
}

#[test]
fn jtag_and_xilinx_ram_load_work_with_mock_ftdi() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_log_listener(Some(Arc::new(NoopLogger)));

    let (mock, state) = MockFtdi::new(|written, st| {
        if written == [0xAA] {
            st.read_queue.extend([0xFA, 0xAA]);
            return;
        }
        // Check IDCODE shift_dr (32 bits -> 3 full bytes + 7 bits + 1 bit)
        // Return 0x0362D093 (LSB first: 0x93, 0xD0, 0x62, 0x03)
        if written.starts_with(&[0x39, 0x02, 0x00]) {
            st.read_queue.extend([0x93, 0xD0, 0x62]);
        } else if written.len() == 3 && written[0] == 0x3B {
            // 7 bits of 0x03 -> shifted left by (8 - 7) = 1? Wait:
            // In Jtag::shift_data: tail[1] >> (8 - (partial_bits + 1)) == tail[1] >> 0 == tail[1]
            // First 7-bit read puts 7 bits in tail[0], final 1-bit read puts bit 7 in tail[1]
            st.read_queue.push_back(0x00);
        } else if written.len() == 3 && written[0] == 0x6E {
            // For 32-bit IDCODE: last byte is 0x03; for 6-bit IR check:
            // First check expects 0x11 masked with 0x31 -> 0x11 << 2 = 0x44
            // Second check expects 0x31 masked with 0x11 -> 0x31 << 2 = 0xC4
            // Because 0x03 has bits (0x03 & 0x0F), let's inspect the prior 0x3B write:
            if st
                .writes
                .iter()
                .rev()
                .nth(1)
                .is_some_and(|prev| prev == &[0x3B, 0x04, 0x14])
            {
                st.read_queue.push_back(0x11 << 2);
            } else if st
                .writes
                .iter()
                .rev()
                .nth(1)
                .is_some_and(|prev| prev == &[0x3B, 0x04, 0x09])
            {
                st.read_queue.push_back(0x31 << 2);
            } else {
                st.read_queue.push_back(0x03);
            }
        }
    });

    let mut loader = create_loader(Board::Au, Box::new(mock)).expect("XilinxJtag init");
    let sample_bin = [0xA5, 0x5A, 0xF0, 0x0F];
    loader
        .write_bin(&sample_bin, false)
        .expect("RAM write_bin should succeed");

    let st = state.lock().unwrap();
    assert_eq!(st.bit_mode, Some((0, BitMode::Mpsse)));
    assert_eq!(st.latency_timer, Some(16));
    // Verify bit-reversed payload [0xA5, 0x5A, 0xF0, 0x0F] -> [0xA5, 0x5A, 0x0F, 0xF0]
    // First 3 bytes are shifted with 0x19 command: [0x19, 0x02, 0x00, 0xA5, 0x5A, 0x0F]
    assert!(
        st.writes
            .iter()
            .any(|w| w == &[0x19, 0x02, 0x00, 0xA5, 0x5A, 0x0F]),
        "expected bit-reversed CFG_IN payload in MPSSE writes"
    );

    let (mock_jtag, _) = MockFtdi::new(|written, st| {
        if written == [0xAA] {
            st.read_queue.extend([0xFA, 0xAA]);
        }
    });
    let mut jtag = Jtag::new(Box::new(mock_jtag));
    jtag.init().unwrap();
    jtag.reset_state().unwrap();
    assert_eq!(jtag.current_state(), JtagState::TestLogicReset);
}

#[test]
fn lattice_spi_erase_and_program_work_with_mock_ftdi() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_log_listener(Some(Arc::new(NoopLogger)));

    let (mock, state) = MockFtdi::new(|written, st| {
        if written == [0xAA] {
            st.read_queue.extend([0xFA, 0xAA]);
            return;
        }
        // xfer_spi_bits (flash_reset) reads 1 byte
        if written.len() == 3 && written[0] == 0x33 {
            st.read_queue.push_back(0xFF);
            return;
        }
        // xfer_spi for JEDEC ID (4 bytes: 0x9F, 0, 0, 0)
        if written == [FlashCommand::Jedecid.command(), 0, 0, 0] {
            st.read_queue.extend([0x00, 0xEF, 0x40, 0x16]); // W25Q32JV
            return;
        }
        // xfer_spi for RSR1 status register (2 bytes: 0x05, 0) -> ready (bit 0 = 0)
        if written == [FlashCommand::Rsr1.command(), 0] {
            st.read_queue.extend([0x00, 0x00]);
        }
    });

    let mut spi = LatticeSpi::init(Box::new(mock)).expect("LatticeSpi init");
    // RAM loading is rejected for Lattice
    assert!(spi.write_bin(&[1, 2, 3], false).is_err());

    spi.write_bin(&[0x11, 0x22, 0x33, 0x44], true)
        .expect("LatticeSpi flash write_bin should succeed");

    let st = state.lock().unwrap();
    assert!(st.writes.iter().any(|w| w == &[0x11, 0x22, 0x33, 0x44]));
}

struct RecordingLogger {
    messages: Arc<Mutex<Vec<String>>>,
}

struct DummyBar;
impl ProgressBarHandle for DummyBar {
    fn step(&mut self) {}
    fn step_by(&mut self, _n: u64) {}
    fn step_to(&mut self, _pos: u64) {}
    fn finish(&mut self) {}
}

impl LogListener for RecordingLogger {
    fn on_message(&self, message: &str) {
        self.messages.lock().unwrap().push(message.to_owned());
    }
    fn on_error(&self, message: &str) {
        self.messages.lock().unwrap().push(format!("ERR:{message}"));
    }
    fn on_success(&self, message: &str) {
        self.messages.lock().unwrap().push(format!("OK:{message}"));
    }
    fn start_progress(&self, _task_name: &str, _total: u64) -> Box<dyn ProgressBarHandle> {
        Box::new(DummyBar)
    }
}

#[test]
fn custom_log_listener_receives_messages() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let messages = Arc::new(Mutex::new(Vec::new()));
    set_log_listener(Some(Arc::new(RecordingLogger {
        messages: Arc::clone(&messages),
    })));
    alchitry_interface::Log::println("hello");
    alchitry_interface::Log::error("oops");
    alchitry_interface::Log::success("great");
    set_log_listener(None);

    let recorded = messages.lock().unwrap().clone();
    assert_eq!(recorded, vec!["hello", "ERR:oops", "OK:great"]);
}

struct StageRecorder {
    stages: Arc<Mutex<Vec<LoadStage>>>,
    flash_ids: Arc<Mutex<Vec<u32>>>,
    progress_calls: Arc<Mutex<usize>>,
}

struct CountingBar {
    calls: Arc<Mutex<usize>>,
}

impl ProgressBarHandle for CountingBar {
    fn step(&mut self) {
        *self.calls.lock().unwrap() += 1;
    }
    fn step_by(&mut self, _n: u64) {
        *self.calls.lock().unwrap() += 1;
    }
    fn step_to(&mut self, _pos: u64) {
        *self.calls.lock().unwrap() += 1;
    }
    fn finish(&mut self) {}
}

impl LogListener for StageRecorder {
    fn on_message(&self, _message: &str) {}
    fn on_error(&self, _message: &str) {}
    fn on_success(&self, _message: &str) {}
    fn on_stage(&self, stage: LoadStage) {
        self.stages.lock().unwrap().push(stage);
    }
    fn on_flash_id(&self, id: u32) {
        self.flash_ids.lock().unwrap().push(id);
    }
    fn start_progress(&self, _task_name: &str, _total: u64) -> Box<dyn ProgressBarHandle> {
        Box::new(CountingBar {
            calls: Arc::clone(&self.progress_calls),
        })
    }
}

#[test]
fn structured_load_stages_are_emitted_for_xilinx_and_lattice() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let stages = Arc::new(Mutex::new(Vec::new()));
    let flash_ids = Arc::new(Mutex::new(Vec::new()));
    let progress_calls = Arc::new(Mutex::new(0usize));
    set_log_listener(Some(Arc::new(StageRecorder {
        stages: Arc::clone(&stages),
        flash_ids: Arc::clone(&flash_ids),
        progress_calls: Arc::clone(&progress_calls),
    })));

    // 1. Xilinx RAM load
    let (mock, _) = MockFtdi::new(|written, st| {
        if written == [0xAA] {
            st.read_queue.extend([0xFA, 0xAA]);
            return;
        }
        if written.starts_with(&[0x39, 0x02, 0x00]) {
            st.read_queue.extend([0x93, 0xD0, 0x62]);
        } else if written.len() == 3 && written[0] == 0x3B {
            st.read_queue.push_back(0x00);
        } else if written.len() == 3 && written[0] == 0x6E {
            if st
                .writes
                .iter()
                .rev()
                .nth(1)
                .is_some_and(|prev| prev == &[0x3B, 0x04, 0x14])
            {
                st.read_queue.push_back(0x11 << 2);
            } else if st
                .writes
                .iter()
                .rev()
                .nth(1)
                .is_some_and(|prev| prev == &[0x3B, 0x04, 0x09])
            {
                st.read_queue.push_back(0x31 << 2);
            } else {
                st.read_queue.push_back(0x03);
            }
        }
    });
    let mut xilinx = create_loader(Board::Au, Box::new(mock)).expect("XilinxJtag init");
    xilinx.write_bin(&[0xA5, 0x5A, 0xF0, 0x0F], false).unwrap();

    assert_eq!(
        *stages.lock().unwrap(),
        vec![
            LoadStage::CheckingIdcode,
            LoadStage::LoadingRam { total_bytes: 4 },
            LoadStage::ResettingFpga,
        ]
    );
    assert!(*progress_calls.lock().unwrap() > 0);

    // 2. Lattice SPI flash load
    stages.lock().unwrap().clear();
    let (mock_spi, _) = MockFtdi::new(|written, st| {
        if written == [0xAA] {
            st.read_queue.extend([0xFA, 0xAA]);
            return;
        }
        if written.len() == 3 && written[0] == 0x33 {
            st.read_queue.push_back(0xFF);
            return;
        }
        if written == [FlashCommand::Jedecid.command(), 0, 0, 0] {
            st.read_queue.extend([0x00, 0xEF, 0x40, 0x16]);
            return;
        }
        if written == [FlashCommand::Rsr1.command(), 0] {
            st.read_queue.extend([0x00, 0x00]);
        }
    });
    let mut spi = LatticeSpi::init(Box::new(mock_spi)).expect("LatticeSpi init");
    spi.write_bin(&[0x11, 0x22, 0x33, 0x44], true).unwrap();

    assert_eq!(*flash_ids.lock().unwrap(), vec![0x00EF_4016]);
    assert_eq!(
        *stages.lock().unwrap(),
        vec![
            LoadStage::ReadingFlashId,
            LoadStage::ErasingFlash {
                sectors: Some(1),
                sector_size_bytes: Some(0x10000),
            },
            LoadStage::ProgrammingFlash { total_bytes: 4 },
            LoadStage::ResettingFpga,
        ]
    );

    set_log_listener(None);
}
