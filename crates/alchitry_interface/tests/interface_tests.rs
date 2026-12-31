use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use alchitry_interface::usb::ftdi::d2xx;
use alchitry_interface::usb::ftdi::d3xx;
use alchitry_interface::usb::ftdi::enums::{FlashCommand, MpsseCommand};
use alchitry_interface::{
    ALL_BOARDS, AlchitryFt, BitMode, Board, BoardHardwareExt, BoardLoader, D2xx, D3xx, Ftdi,
    InterfaceError, Jtag, JtagState, LatticeSpi, LoadStage, LogListener, NoopLogger,
    PortInterfaceType, ProgressBarHandle, Result, UsbBackend, UsbUtil, XilinxJtag, create_loader,
    generate_eeprom, generate_eeprom_for_board, generate_random_serial, has_d2xx, has_libusb,
    match_d2xx_description, preferred_backend_for, set_log_listener,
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

struct XilinxMockConfig {
    idcode: [u8; 4],
    flash_id: [u8; 3],
    busy_polls: usize,
    flash_overflow_at: Option<usize>,
}

impl Default for XilinxMockConfig {
    fn default() -> Self {
        Self {
            idcode: [0x03, 0x62, 0xD0, 0x93],
            flash_id: [0xEF, 0x40, 0x16],
            busy_polls: 0,
            flash_overflow_at: None,
        }
    }
}

fn mock_xilinx_ftdi(config: XilinxMockConfig) -> (MockFtdi, Arc<Mutex<MockFtdiState>>) {
    let current_ir = AtomicUsize::new(0);
    let remaining_busy = AtomicUsize::new(config.busy_polls);
    let flash_bytes_sent = AtomicUsize::new(0);

    MockFtdi::new(move |written, st| {
        if written == [0xAA] {
            st.read_queue.extend([0xFA, 0xAA]);
            return;
        }
        // Track 6-bit IR loads (Instruction::code() is shifted as 5 bits via 0x1B/0x3B + 1 bit via 0x4B/0x6E).
        if written.len() == 3 && (written[0] == 0x1B || written[0] == 0x3B) && written[1] == 0x04 {
            current_ir.store(usize::from(written[2]), Ordering::Relaxed);
        }

        let ir = current_ir.load(Ordering::Relaxed) as u8;
        match written[0] {
            0x39 => {
                let len = (usize::from(written[1]) | (usize::from(written[2]) << 8)) + 1;
                match ir {
                    0x09 => {
                        // IDCODE (32 bits -> 3 full bytes LSB first)
                        st.read_queue.extend([
                            config.idcode[3],
                            config.idcode[2],
                            config.idcode[1],
                        ]);
                    }
                    0x23 => {
                        // User4 flash ID (24 bits -> 2 full bytes)
                        st.read_queue
                            .extend([config.flash_id[0], config.flash_id[1]]);
                    }
                    0x03 => {
                        // User2 flash programming echo (0 = OK, non-zero = overflow)
                        let base = flash_bytes_sent.fetch_add(len, Ordering::Relaxed);
                        for i in 0..len {
                            let b = if config.flash_overflow_at == Some(base + i) {
                                0xFF
                            } else {
                                0x00
                            };
                            st.read_queue.push_back(b);
                        }
                    }
                    _ => st.read_queue.extend(std::iter::repeat_n(0x00, len)),
                }
            }
            0x3B => {
                st.read_queue.push_back(0x00);
            }
            0x6E => {
                let prev = st.writes.iter().rev().nth(1);
                if prev.is_some_and(|p| p == &[0x3B, 0x04, 0x14]) {
                    st.read_queue.push_back(0x11 << 2);
                } else if prev.is_some_and(|p| p == &[0x3B, 0x04, 0x09]) {
                    st.read_queue.push_back(0x31 << 2);
                } else {
                    match ir {
                        0x09 => st.read_queue.push_back(config.idcode[0]),
                        0x23 => st.read_queue.push_back(config.flash_id[2]),
                        0x02 => {
                            let rem = remaining_busy.load(Ordering::Relaxed);
                            if rem > 0 {
                                remaining_busy.store(rem - 1, Ordering::Relaxed);
                                st.read_queue.push_back(0x80);
                            } else {
                                st.read_queue.push_back(0x00);
                            }
                        }
                        0x03 => {
                            let idx = flash_bytes_sent.fetch_add(1, Ordering::Relaxed);
                            let b = if config.flash_overflow_at == Some(idx) {
                                0xFF
                            } else {
                                0x00
                            };
                            st.read_queue.push_back(b);
                        }
                        _ => st.read_queue.push_back(0x00),
                    }
                }
            }
            _ => {}
        }
    })
}

fn mock_lattice_ftdi(
    jedec_id: [u8; 3],
    gpio_low_byte: u8,
) -> (MockFtdi, Arc<Mutex<MockFtdiState>>) {
    MockFtdi::new(move |written, st| {
        if written == [0xAA] {
            st.read_queue.extend([0xFA, 0xAA]);
            return;
        }
        if written == [MpsseCommand::ReadbLow.command()] {
            st.read_queue.push_back(gpio_low_byte);
            return;
        }
        if written.len() == 3 && written[0] == 0x33 {
            st.read_queue.push_back(0xFF);
            return;
        }
        if written == [FlashCommand::Jedecid.command(), 0, 0, 0] {
            st.read_queue
                .extend([0x00, jedec_id[0], jedec_id[1], jedec_id[2]]);
            return;
        }
        if written == [FlashCommand::Rsr1.command(), 0] {
            st.read_queue.extend([0x00, 0x00]);
        }
    })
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

    fn sleep(&self, _duration: std::time::Duration) {}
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
fn bundled_native_libraries_load_cleanly() {
    let _usb_guard = UsbUtil::lock().lock().unwrap_or_else(|e| e.into_inner());
    let d2xx = alchitry_interface::usb::ftdi::native_loader::load_d2xx_library()
        .expect("bundled D2XX library should load cleanly");
    let d2xx_again = alchitry_interface::usb::ftdi::native_loader::load_d2xx_library()
        .expect("cached D2XX library should stay loaded");
    assert!(std::ptr::eq(d2xx, d2xx_again));

    let d3xx = alchitry_interface::usb::ftdi::native_loader::load_d3xx_library()
        .expect("bundled D3XX library should load cleanly");
    let d3xx_again = alchitry_interface::usb::ftdi::native_loader::load_d3xx_library()
        .expect("cached D3XX library should stay loaded");
    assert!(std::ptr::eq(d3xx, d3xx_again));
}

#[test]
fn d2xx_and_d3xx_device_enumeration_succeeds() {
    let has_usbfs = !cfg!(target_os = "linux") || std::path::Path::new("/dev/bus/usb").exists();
    if !has_usbfs {
        return;
    }

    let _usb_guard = UsbUtil::lock().lock().unwrap_or_else(|e| e.into_inner());
    assert!(has_d2xx(), "bundled D2XX library should load cleanly");
    let _ = D2xx::find_devices().expect("D2xx::find_devices should succeed");
    let _ = D3xx::find_devices().expect("D3xx::find_devices should succeed");
    let _ = AlchitryFt::find_boards().expect("AlchitryFt::find_boards should succeed");
    let _ = UsbUtil::try_detect_attached_boards_with_backend(UsbBackend::D2xx)
        .expect("D2XX board detection should succeed");
}

#[test]
fn libusb_board_detection_succeeds() {
    let has_linux_usb = !cfg!(target_os = "linux")
        || std::path::Path::new("/dev/bus/usb").exists()
        || std::path::Path::new("/sys/bus/usb").exists();
    if !has_linux_usb {
        return;
    }

    let _usb_guard = UsbUtil::lock().lock().unwrap_or_else(|e| e.into_inner());
    assert!(has_libusb(), "libusb should initialize cleanly");
    let _ = UsbUtil::try_detect_attached_boards_with_backend(UsbBackend::LibUsb)
        .expect("libusb board detection should succeed");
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
fn xilinx_ram_load_writes_bit_reversed_payload_via_mpsse() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_log_listener(Some(Arc::new(NoopLogger)));

    let (mock, state) = mock_xilinx_ftdi(XilinxMockConfig::default());
    let mut loader = create_loader(Board::Au, Box::new(mock)).expect("XilinxJtag init");
    let sample_bin = [0xA5, 0x5A, 0xF0, 0x0F];
    loader
        .write_bin(&sample_bin, false)
        .expect("RAM write_bin should succeed");

    let st = state.lock().unwrap();
    assert_eq!(st.bit_mode, Some((0, BitMode::Mpsse)));
    assert_eq!(st.latency_timer, Some(16));
    // Verify bit-reversed payload [0xA5, 0x5A, 0xF0, 0x0F] -> [0xA5, 0x5A, 0x0F, 0xF0]
    assert!(
        st.writes
            .iter()
            .any(|w| w == &[0x19, 0x02, 0x00, 0xA5, 0x5A, 0x0F]),
        "expected bit-reversed CFG_IN payload in MPSSE writes"
    );
    set_log_listener(None);
}

#[test]
fn jtag_init_and_reset_reaches_test_logic_reset() {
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
fn xilinx_jtag_rejects_non_xilinx_board_and_idcode_mismatch() {
    let (mock_cu, _) = mock_xilinx_ftdi(XilinxMockConfig::default());
    let err = XilinxJtag::init(Box::new(mock_cu), Board::Cu)
        .err()
        .unwrap();
    assert!(matches!(err, InterfaceError::InvalidArgument(_)));

    let (mock_bad_id, _) = mock_xilinx_ftdi(XilinxMockConfig {
        idcode: [0x01, 0x23, 0x45, 0x67],
        ..Default::default()
    });
    let mut loader = XilinxJtag::init(Box::new(mock_bad_id), Board::Au).unwrap();
    let err = loader.check_idcode("0362D093").unwrap_err();
    assert!(matches!(err, InterfaceError::Mpsse(ref m) if m.contains("TDO didn't match")));
}

#[test]
fn xilinx_au_flash_write_uses_full_erase_and_polls_busy() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let stages = Arc::new(Mutex::new(Vec::new()));
    let warnings = Arc::new(Mutex::new(Vec::new()));
    set_log_listener(Some(Arc::new(StageRecorder {
        stages: Arc::clone(&stages),
        flash_ids: Arc::new(Mutex::new(Vec::new())),
        warnings: Arc::clone(&warnings),
        progress_calls: Arc::new(Mutex::new(0)),
    })));

    let (mock, _) = mock_xilinx_ftdi(XilinxMockConfig {
        busy_polls: 1,
        ..Default::default()
    });
    let mut loader = XilinxJtag::init(Box::new(mock), Board::Au).unwrap();
    loader.write_bin(&[0x11, 0x22, 0x33, 0x44], true).unwrap();
    set_log_listener(None);

    let recorded = stages.lock().unwrap().clone();
    assert!(recorded.contains(&LoadStage::ErasingFlash {
        sectors: None,
        sector_size_bytes: None,
    }));
    assert!(!recorded.contains(&LoadStage::ReadingFlashId));
    assert!(warnings.lock().unwrap().is_empty());
}

#[test]
fn xilinx_au_v2_flash_write_uses_4k_sector_erase_and_warns_on_overflow() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let stages = Arc::new(Mutex::new(Vec::new()));
    let flash_ids = Arc::new(Mutex::new(Vec::new()));
    let warnings = Arc::new(Mutex::new(Vec::new()));
    set_log_listener(Some(Arc::new(StageRecorder {
        stages: Arc::clone(&stages),
        flash_ids: Arc::clone(&flash_ids),
        warnings: Arc::clone(&warnings),
        progress_calls: Arc::new(Mutex::new(0)),
    })));

    let (mock, _) = mock_xilinx_ftdi(XilinxMockConfig {
        flash_id: [0x16, 0x40, 0xEF],
        flash_overflow_at: Some(2),
        ..Default::default()
    });
    let mut loader = XilinxJtag::init(Box::new(mock), Board::AuV2T35).unwrap();
    let payload = vec![0xAAu8; 5000];
    loader.write_bin(&payload, true).unwrap();
    set_log_listener(None);

    assert_eq!(*flash_ids.lock().unwrap(), vec![0x00EF_4016]);
    let recorded = stages.lock().unwrap().clone();
    assert!(recorded.contains(&LoadStage::ReadingFlashId));
    assert!(recorded.contains(&LoadStage::ErasingFlash {
        sectors: Some(2),
        sector_size_bytes: Some(4096),
    }));
    let recorded_warnings = warnings.lock().unwrap().clone();
    assert_eq!(recorded_warnings.len(), 1);
    assert!(recorded_warnings[0].contains("overflowed after 2 bytes"));
}

#[test]
fn xilinx_erase_flash_emits_bridge_id_erase_and_reset_stages() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let stages = Arc::new(Mutex::new(Vec::new()));
    set_log_listener(Some(Arc::new(StageRecorder {
        stages: Arc::clone(&stages),
        flash_ids: Arc::new(Mutex::new(Vec::new())),
        warnings: Arc::new(Mutex::new(Vec::new())),
        progress_calls: Arc::new(Mutex::new(0)),
    })));

    let (mock, _) = mock_xilinx_ftdi(XilinxMockConfig::default());
    let mut loader = XilinxJtag::init(Box::new(mock), Board::AuV2T35).unwrap();
    loader.erase_flash().unwrap();
    set_log_listener(None);

    let recorded = stages.lock().unwrap().clone();
    assert!(matches!(recorded[0], LoadStage::LoadingBridge { .. }));
    assert_eq!(recorded[1], LoadStage::ReadingFlashId);
    assert_eq!(
        recorded[2],
        LoadStage::ErasingFlash {
            sectors: None,
            sector_size_bytes: None,
        }
    );
    assert_eq!(recorded[3], LoadStage::ResettingFpga);
}

#[test]
fn lattice_spi_rejects_ram_loading() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_log_listener(Some(Arc::new(NoopLogger)));

    let (mock, _) = mock_lattice_ftdi([0xEF, 0x40, 0x16], 0x40);
    let mut spi = LatticeSpi::init(Box::new(mock)).expect("LatticeSpi init");
    let err = spi.write_bin(&[1, 2, 3], false).unwrap_err();
    assert!(matches!(err, InterfaceError::Unsupported(_)));
    set_log_listener(None);
}

#[test]
fn lattice_spi_flash_write_programs_w25q32jv() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_log_listener(Some(Arc::new(NoopLogger)));

    let (mock, state) = mock_lattice_ftdi([0xEF, 0x40, 0x16], 0x40);
    let mut spi = LatticeSpi::init(Box::new(mock)).expect("LatticeSpi init");
    spi.write_bin(&[0x11, 0x22, 0x33, 0x44], true)
        .expect("LatticeSpi flash write_bin should succeed");

    let st = state.lock().unwrap();
    assert!(st.writes.iter().any(|w| w == &[0x11, 0x22, 0x33, 0x44]));
    set_log_listener(None);
}

#[test]
fn lattice_spi_handles_sst26vf032b_unknown_jedec_multi_page_erase_and_cdone() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_log_listener(Some(Arc::new(NoopLogger)));

    // 1. Unknown JEDEC ID returns error.
    let (mock_unknown, _) = mock_lattice_ftdi([0x12, 0x34, 0x56], 0x00);
    let mut spi_unknown = LatticeSpi::init(Box::new(mock_unknown)).unwrap();
    assert!(!spi_unknown.cdone().unwrap());
    let err = spi_unknown.write_bin(&[0xAA], true).unwrap_err();
    assert!(matches!(err, InterfaceError::Mpsse(ref m) if m.contains("Unknown flash ID")));

    // 2. SST26VF032B unlocks, bulk erases, and programs >256 bytes across multiple pages.
    let (mock_sst, state_sst) = mock_lattice_ftdi([0xBF, 0x26, 0x42], 0x40);
    let mut spi_sst = LatticeSpi::init(Box::new(mock_sst)).unwrap();
    assert!(spi_sst.cdone().unwrap());
    let payload: Vec<u8> = (0..300).map(|i| (i & 0xFF) as u8).collect();
    spi_sst.write_bin(&payload, true).unwrap();
    {
        let st = state_sst.lock().unwrap();
        assert!(
            st.writes
                .iter()
                .any(|w| w == &[FlashCommand::Gbu.command()]),
            "expected global block unlock for SST26VF032B"
        );
        assert!(
            st.writes.iter().any(|w| w == &[FlashCommand::Ce.command()]),
            "expected chip erase for SST26VF032B"
        );
        // Page 0 at 0x000000 and Page 1 at 0x000100.
        assert!(
            st.writes
                .iter()
                .any(|w| w == &[FlashCommand::Pp.command(), 0x00, 0x00, 0x00])
        );
        assert!(
            st.writes
                .iter()
                .any(|w| w == &[FlashCommand::Pp.command(), 0x00, 0x01, 0x00])
        );
    }

    // 3. erase_flash performs bulk erase and emits expected stages.
    let stages = Arc::new(Mutex::new(Vec::new()));
    set_log_listener(Some(Arc::new(StageRecorder {
        stages: Arc::clone(&stages),
        flash_ids: Arc::new(Mutex::new(Vec::new())),
        warnings: Arc::new(Mutex::new(Vec::new())),
        progress_calls: Arc::new(Mutex::new(0)),
    })));
    spi_sst.erase_flash().unwrap();
    set_log_listener(None);
    assert_eq!(
        *stages.lock().unwrap(),
        vec![
            LoadStage::ReadingFlashId,
            LoadStage::ErasingFlash {
                sectors: None,
                sector_size_bytes: None,
            },
            LoadStage::ResettingFpga,
        ]
    );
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
    warnings: Arc<Mutex<Vec<String>>>,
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
    fn on_warning(&self, message: &str) {
        self.warnings.lock().unwrap().push(message.to_owned());
    }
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
fn xilinx_ram_load_emits_structured_stages() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let stages = Arc::new(Mutex::new(Vec::new()));
    let progress_calls = Arc::new(Mutex::new(0usize));
    set_log_listener(Some(Arc::new(StageRecorder {
        stages: Arc::clone(&stages),
        flash_ids: Arc::new(Mutex::new(Vec::new())),
        warnings: Arc::new(Mutex::new(Vec::new())),
        progress_calls: Arc::clone(&progress_calls),
    })));

    let (mock, _) = mock_xilinx_ftdi(XilinxMockConfig::default());
    let mut xilinx = create_loader(Board::Au, Box::new(mock)).expect("XilinxJtag init");
    xilinx.write_bin(&[0xA5, 0x5A, 0xF0, 0x0F], false).unwrap();
    set_log_listener(None);

    assert_eq!(
        *stages.lock().unwrap(),
        vec![
            LoadStage::CheckingIdcode,
            LoadStage::LoadingRam { total_bytes: 4 },
            LoadStage::ResettingFpga,
        ]
    );
    assert!(*progress_calls.lock().unwrap() > 0);
}

#[test]
fn lattice_flash_load_emits_structured_stages_and_flash_id() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let stages = Arc::new(Mutex::new(Vec::new()));
    let flash_ids = Arc::new(Mutex::new(Vec::new()));
    let progress_calls = Arc::new(Mutex::new(0usize));
    set_log_listener(Some(Arc::new(StageRecorder {
        stages: Arc::clone(&stages),
        flash_ids: Arc::clone(&flash_ids),
        warnings: Arc::new(Mutex::new(Vec::new())),
        progress_calls: Arc::clone(&progress_calls),
    })));

    let (mock_spi, _) = mock_lattice_ftdi([0xEF, 0x40, 0x16], 0x40);
    let mut spi = LatticeSpi::init(Box::new(mock_spi)).expect("LatticeSpi init");
    spi.write_bin(&[0x11, 0x22, 0x33, 0x44], true).unwrap();
    set_log_listener(None);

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
    assert!(*progress_calls.lock().unwrap() > 0);
}

fn make_test_bit_file(part: &str, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![
        0x00, 0x09, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x00, 0x00, 0x01,
    ];
    let design = b"alchitry_top\0";
    out.push(b'a');
    out.extend_from_slice(&(design.len() as u16).to_be_bytes());
    out.extend_from_slice(design);

    let mut part_bytes = part.as_bytes().to_vec();
    part_bytes.push(0);
    out.push(b'b');
    out.extend_from_slice(&(part_bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(&part_bytes);

    out.push(b'e');
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

#[test]
fn xilinx_bit_ram_and_flash_load_strip_header_and_use_payload_lengths() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let stages = Arc::new(Mutex::new(Vec::new()));
    set_log_listener(Some(Arc::new(StageRecorder {
        stages: Arc::clone(&stages),
        flash_ids: Arc::new(Mutex::new(Vec::new())),
        warnings: Arc::new(Mutex::new(Vec::new())),
        progress_calls: Arc::new(Mutex::new(0)),
    })));

    // RAM load via .bit bytes strips header and bit-reverses only the payload.
    let payload = [0xA5, 0x5A, 0xF0, 0x0F];
    let bit_bytes = make_test_bit_file("7a35tftg256", &payload);
    let (mock_ram, state_ram) = mock_xilinx_ftdi(XilinxMockConfig::default());
    let mut loader = create_loader(Board::Au, Box::new(mock_ram)).unwrap();
    loader.write_bin(&bit_bytes, false).unwrap();

    {
        let st = state_ram.lock().unwrap();
        assert!(
            st.writes
                .iter()
                .any(|w| w == &[0x19, 0x02, 0x00, 0xA5, 0x5A, 0x0F]),
            "expected bit-reversed raw payload without .bit header"
        );
    }
    assert!(
        stages
            .lock()
            .unwrap()
            .contains(&LoadStage::LoadingRam { total_bytes: 4 })
    );

    // Flash load via .bit file on Au V2 35T sizes 4KB sectors from payload, not total file length.
    stages.lock().unwrap().clear();
    let flash_payload = vec![0xAAu8; 4096];
    let flash_bit = make_test_bit_file("xc7a35tftg256-2", &flash_payload);
    assert!(flash_bit.len() > 4096);
    let tmp_path = std::env::temp_dir().join(format!(
        "alchitry-interface-bit-test-{}.bit",
        std::process::id()
    ));
    std::fs::write(&tmp_path, &flash_bit).unwrap();

    let (mock_flash, _) = mock_xilinx_ftdi(XilinxMockConfig::default());
    let mut v2_loader = XilinxJtag::init(Box::new(mock_flash), Board::AuV2T35).unwrap();
    v2_loader.write_bin_file(&tmp_path, true).unwrap();
    let _ = std::fs::remove_file(&tmp_path);
    set_log_listener(None);

    let recorded = stages.lock().unwrap().clone();
    assert!(recorded.contains(&LoadStage::ErasingFlash {
        sectors: Some(1),
        sector_size_bytes: Some(4096),
    }));
    assert!(recorded.contains(&LoadStage::ProgrammingFlash { total_bytes: 4096 }));
}

#[test]
fn xilinx_bit_rejects_part_mismatch_and_corrupt_bit_files_and_lattice_rejects_bit() {
    let _log_guard = LOG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_log_listener(Some(Arc::new(NoopLogger)));

    let wrong_part_bit = make_test_bit_file("7a100tfgg484", &[0x11, 0x22, 0x33, 0x44]);
    let (mock_au, _) = mock_xilinx_ftdi(XilinxMockConfig::default());
    let mut au_loader = XilinxJtag::init(Box::new(mock_au), Board::Au).unwrap();
    let err = au_loader.write_bin(&wrong_part_bit, false).unwrap_err();
    assert!(
        matches!(err, InterfaceError::InvalidBitstream(ref m) if m.contains("7a100tfgg484")),
        "unexpected error: {err:?}"
    );

    // Corrupt .bit file fails strictly via write_bin_file and load_file (without needing USB).
    let bad_bit_path = std::env::temp_dir().join(format!(
        "alchitry-interface-bad-bit-{}.bit",
        std::process::id()
    ));
    std::fs::write(&bad_bit_path, [0x11, 0x22, 0x33, 0x44]).unwrap();
    let err = au_loader.write_bin_file(&bad_bit_path, false).unwrap_err();
    assert!(matches!(err, InterfaceError::InvalidBitstream(_)));
    let err = alchitry_interface::load_file(Board::Au, 0, &bad_bit_path, false).unwrap_err();
    assert!(matches!(err, InterfaceError::InvalidBitstream(_)));

    // Mismatched part via load_bytes also fails before touching USB.
    let err = alchitry_interface::load_bytes(Board::Au, 0, &wrong_part_bit, false).unwrap_err();
    assert!(matches!(err, InterfaceError::InvalidBitstream(_)));

    // LatticeSpi rejects both .bit extension and .bit header bytes.
    let (mock_cu, _) = mock_lattice_ftdi([0xEF, 0x40, 0x16], 0x40);
    let mut spi = LatticeSpi::init(Box::new(mock_cu)).unwrap();
    let err = spi.write_bin(&wrong_part_bit, true).unwrap_err();
    assert!(matches!(err, InterfaceError::Unsupported(_)));
    let err = spi.write_bin_file(&bad_bit_path, true).unwrap_err();
    assert!(matches!(err, InterfaceError::Unsupported(_)));
    let err = alchitry_interface::load_file(Board::Cu, 0, &bad_bit_path, true).unwrap_err();
    assert!(matches!(err, InterfaceError::Unsupported(_)));

    let _ = std::fs::remove_file(&bad_bit_path);
    set_log_listener(None);
}
