use crate::error::{InterfaceError, Result};
use crate::usb::ftdi::Ftdi;
use crate::usb::ftdi::enums::MpsseCommand;
use crate::usb::ftdi::jtag_state::JtagState;
use crate::usb::ftdi::mpsse::Mpsse;

pub struct Jtag {
    mpsse: Mpsse,
    current_state: JtagState,
}

impl Jtag {
    pub fn new(ftdi: Box<dyn Ftdi>) -> Self {
        Self {
            mpsse: Mpsse::new(ftdi),
            current_state: JtagState::RunTestIdle,
        }
    }

    pub fn ftdi(&self) -> &dyn Ftdi {
        self.mpsse.ftdi()
    }

    pub fn ftdi_mut(&mut self) -> &mut dyn Ftdi {
        self.mpsse.ftdi_mut()
    }

    pub fn set_freq(&mut self, freq: f64) -> Result<()> {
        self.mpsse.set_freq(freq)
    }

    pub fn current_state(&self) -> JtagState {
        self.current_state
    }

    pub fn init(&mut self) -> Result<()> {
        self.mpsse.init()?;
        self.config_jtag()
    }

    fn config_jtag(&mut self) -> Result<()> {
        self.mpsse.ftdi.write_data(&[
            MpsseCommand::TckX5.command(),
            MpsseCommand::DisAdptClk.command(),
            MpsseCommand::Dis3phClk.command(),
        ])?;
        self.mpsse
            .ftdi
            .write_data(&[MpsseCommand::SetbLow.command(), 0x08, 0x0B])?;
        self.mpsse
            .ftdi
            .write_data(&[MpsseCommand::SetbHigh.command(), 0x00, 0x00])?;
        self.mpsse.set_freq(1_000_000.0)?;
        self.mpsse
            .ftdi
            .write_data(&[MpsseCommand::LoopbackDis.command()])?;
        Ok(())
    }

    pub fn reset_state(&mut self) -> Result<()> {
        self.current_state = JtagState::CaptureDr;
        self.navigate_to_state(JtagState::TestLogicReset)
    }

    pub fn navigate_to_state(&mut self, state: JtagState) -> Result<()> {
        let transitions = self.current_state.get_transitions(state);
        if transitions.moves > 0 {
            if transitions.moves < 8 {
                self.mpsse.ftdi.write_data(&[
                    0x4B,
                    (transitions.moves - 1) as u8,
                    (0x7F & transitions.tms) as u8,
                ])?;
            } else {
                self.mpsse
                    .ftdi
                    .write_data(&[0x4B, 6, (0x7F & transitions.tms) as u8])?;
                self.mpsse.ftdi.write_data(&[
                    0x4B,
                    (transitions.moves - 8) as u8,
                    (0x7F & (transitions.tms >> 7)) as u8,
                ])?;
            }
        }
        self.current_state = state;
        Ok(())
    }

    pub fn shift_data<F>(
        &mut self,
        bit_count: usize,
        tdi: &[u8],
        mut tdo: Option<&mut [u8]>,
        mut progress_callback: F,
    ) -> Result<()>
    where
        F: FnMut(usize),
    {
        if bit_count == 0 {
            return Ok(());
        }
        match self.current_state {
            JtagState::ShiftDr | JtagState::ShiftIr => {}
            other => {
                return Err(InterfaceError::Mpsse(format!(
                    "jtag fsm is in state {} which is not a shift state",
                    other.name()
                )));
            }
        }

        let req_bytes = bit_count.div_ceil(8);
        if tdi.len() < req_bytes {
            return Err(InterfaceError::Mpsse(format!(
                "tdi length ({}) is smaller than required bytes ({req_bytes})",
                tdi.len()
            )));
        }

        if let Some(ref tdo_buf) = tdo
            && tdo_buf.len() != tdi.len()
        {
            return Err(InterfaceError::Mpsse(
                "tdo length do not match tdi length".into(),
            ));
        }

        let mut tdo_bytes = 0usize;

        if bit_count < 9 {
            if bit_count > 1 {
                self.mpsse.ftdi.write_data(&[
                    if tdo.is_some() { 0x3B } else { 0x1B },
                    (bit_count - 2) as u8,
                    tdi[0],
                ])?;
            }
            let last_bit = (tdi[0] >> ((bit_count - 1) % 8)) & 0x01;
            if tdo.is_some() {
                self.mpsse.ftdi.write_data(&[
                    0x6E,
                    0x00,
                    0x03 | (last_bit << 7),
                    MpsseCommand::Flush.command(),
                ])?;
            } else {
                self.mpsse
                    .ftdi
                    .write_data(&[0x4B, 0x00, 0x03 | (last_bit << 7)])?;
            }
            if let Some(tdo_buf) = tdo.as_deref_mut() {
                let len = if bit_count > 1 { 2 } else { 1 };
                let mut input_buffer = [0u8; 2];
                let read = self
                    .mpsse
                    .ftdi
                    .read_data_with_timeout(&mut input_buffer[..len])?;
                if read != len {
                    return Err(InterfaceError::Timeout(format!(
                        "Read of {len} bytes timed out!"
                    )));
                }
                tdo_buf[0] = input_buffer[len - 1] >> (8 - bit_count);
            }
        } else {
            let full_bytes = (bit_count - 1) / 8;
            let mut rem_bytes = full_bytes;
            let mut offset = 0usize;
            let mut write_buffer = Vec::new();
            let mut read_buffer = Vec::new();
            // When reading TDO, cap chunks to 4080 bytes (8 x 510 USB HS FTDI
            // payloads) so command + payload + Flush (0x87) stays inside the
            // FT2232H's 4 KB hardware buffer with zero latency-timer stalls.
            let max_chunk = if tdo.is_some() { 4080 } else { 4096 };

            while rem_bytes > 0 {
                let bct = rem_bytes.min(max_chunk);
                let with_flush = usize::from(tdo.is_some());
                write_buffer.resize(bct + 3 + with_flush, 0);
                write_buffer[0] = if tdo.is_some() { 0x39 } else { 0x19 };
                write_buffer[1] = ((bct - 1) & 0xFF) as u8;
                write_buffer[2] = (((bct - 1) >> 8) & 0xFF) as u8;
                write_buffer[3..3 + bct].copy_from_slice(&tdi[offset..offset + bct]);
                if tdo.is_some() {
                    write_buffer[3 + bct] = MpsseCommand::Flush.command();
                }

                if self.mpsse.ftdi.write_data(&write_buffer)? != write_buffer.len() {
                    return Err(InterfaceError::Mpsse(
                        "failed to write entire buffer".into(),
                    ));
                }

                rem_bytes -= bct;
                offset += bct;

                if let Some(tdo_buf) = tdo.as_deref_mut() {
                    read_buffer.resize(bct, 0);
                    let got = self.mpsse.ftdi.read_data_with_timeout(&mut read_buffer)?;
                    if got != bct {
                        return Err(InterfaceError::Timeout(format!(
                            "JTAG TDO read timed out (expected {bct} bytes, got {got})"
                        )));
                    }
                    tdo_buf[tdo_bytes..tdo_bytes + bct].copy_from_slice(&read_buffer);
                    tdo_bytes += bct;
                }
                progress_callback(offset);
            }

            let partial_bits = bit_count - 1 - full_bytes * 8;
            if full_bytes * 8 + 1 != bit_count {
                self.mpsse.ftdi.write_data(&[
                    if tdo.is_some() { 0x3B } else { 0x1B },
                    (partial_bits - 1) as u8,
                    tdi[req_bytes - 1],
                ])?;
            }
            let last_bit = (tdi[req_bytes - 1] >> ((bit_count - 1) % 8)) & 0x01;
            if tdo.is_some() {
                self.mpsse.ftdi.write_data(&[
                    0x6E,
                    0x00,
                    0x03 | (last_bit << 7),
                    MpsseCommand::Flush.command(),
                ])?;
            } else {
                self.mpsse
                    .ftdi
                    .write_data(&[0x4B, 0x00, 0x03 | (last_bit << 7)])?;
            }
            if let Some(tdo_buf) = tdo {
                let bytes_to_read = if full_bytes * 8 + 1 != bit_count {
                    2
                } else {
                    1
                };
                let mut tail = [0u8; 2];
                let got = self
                    .mpsse
                    .ftdi
                    .read_data_with_timeout(&mut tail[..bytes_to_read])?;
                if got != bytes_to_read {
                    return Err(InterfaceError::Timeout(format!(
                        "JTAG TDO tail read timed out (expected {bytes_to_read} bytes, got {got})"
                    )));
                }
                tdo_buf[tdo_bytes] = if bytes_to_read == 2 {
                    tail[1] >> (8 - (partial_bits + 1))
                } else {
                    tail[0] >> 7
                };
            }
        }

        match self.current_state {
            JtagState::ShiftDr => self.current_state = JtagState::Exit1Dr,
            JtagState::ShiftIr => self.current_state = JtagState::Exit1Ir,
            _ => {}
        }

        Ok(())
    }

    pub fn shift_data_with_check(
        &mut self,
        bit_count: usize,
        tdi: &[u8],
        tdo: Option<&[u8]>,
        mask: Option<&[u8]>,
    ) -> Result<()> {
        let mut tdo_buffer = tdo.map(|t| vec![0u8; t.len()]);
        if let Some(expected) = tdo {
            let m = mask.ok_or_else(|| {
                InterfaceError::InvalidArgument("mask must be provided when checking TDO".into())
            })?;
            if m.len() != tdi.len() {
                return Err(InterfaceError::Mpsse(
                    "mask length does not match tdi length".into(),
                ));
            }
            if expected.len() != tdi.len() {
                return Err(InterfaceError::Mpsse(
                    "tdo length do not match tdi length".into(),
                ));
            }
        }

        self.shift_data(bit_count, tdi, tdo_buffer.as_deref_mut(), |_| {})?;

        if let (Some(expected), Some(m), Some(actual)) = (tdo, mask, tdo_buffer.as_deref()) {
            for i in 0..expected.len() {
                let actual_byte = actual[actual.len() - 1 - i];
                if (actual_byte & m[i]) != (expected[i] & m[i]) {
                    return Err(InterfaceError::Mpsse(format!(
                        "TDO didn't match. Got {:02X} expected {:02X} with mask {:02X} at byte {}",
                        actual_byte, expected[i], m[i], i
                    )));
                }
            }
        }

        Ok(())
    }

    pub fn send_clocks(&mut self, cycles: u64) -> Result<()> {
        let total_groups = cycles / 8;
        let rem_bits = cycles % 8;
        let full_chunks = total_groups / 65536;
        let tail_groups = total_groups % 65536;
        if tail_groups > 0 {
            self.mpsse.ftdi.write_data(&[
                MpsseCommand::ClkN8.command(),
                ((tail_groups - 1) & 0xFF) as u8,
                (((tail_groups - 1) >> 8) & 0xFF) as u8,
            ])?;
        }
        for _ in 0..full_chunks {
            self.mpsse
                .ftdi
                .write_data(&[MpsseCommand::ClkN8.command(), 0xFF, 0xFF])?;
        }
        if rem_bits > 0 {
            self.mpsse
                .ftdi
                .write_data(&[MpsseCommand::ClkN.command(), (rem_bits - 1) as u8])?;
        }
        Ok(())
    }

    pub fn shift_dr_with_check_hex(
        &mut self,
        bits: usize,
        write: &str,
        read: Option<&str>,
        mask: Option<&str>,
    ) -> Result<()> {
        let b_write = hex_to_bytes(write)?;
        let b_read = read.map(hex_to_bytes).transpose()?;
        let b_mask = mask.map(hex_to_bytes).transpose()?;
        self.shift_dr_with_check(bits, &b_write, b_read.as_deref(), b_mask.as_deref())
    }

    pub fn shift_dr_with_check(
        &mut self,
        bits: usize,
        write: &[u8],
        read: Option<&[u8]>,
        mask: Option<&[u8]>,
    ) -> Result<()> {
        self.navigate_to_state(JtagState::ShiftDr)?;
        self.shift_data_with_check(bits, write, read, mask)?;
        self.navigate_to_state(JtagState::RunTestIdle)
    }

    pub fn shift_ir_with_check_hex(
        &mut self,
        bits: usize,
        write: &str,
        read: Option<&str>,
        mask: Option<&str>,
    ) -> Result<()> {
        let b_write = hex_to_bytes(write)?;
        let b_read = read.map(hex_to_bytes).transpose()?;
        let b_mask = mask.map(hex_to_bytes).transpose()?;
        self.shift_ir_with_check(bits, &b_write, b_read.as_deref(), b_mask.as_deref())
    }

    pub fn shift_ir_with_check(
        &mut self,
        bits: usize,
        write: &[u8],
        read: Option<&[u8]>,
        mask: Option<&[u8]>,
    ) -> Result<()> {
        self.navigate_to_state(JtagState::ShiftIr)?;
        self.shift_data_with_check(bits, write, read, mask)?;
        self.navigate_to_state(JtagState::RunTestIdle)
    }

    pub fn shift_ir(&mut self, bits: usize, write: &[u8], read: Option<&mut [u8]>) -> Result<()> {
        self.navigate_to_state(JtagState::ShiftIr)?;
        self.shift_data(bits, write, read, |_| {})?;
        self.navigate_to_state(JtagState::RunTestIdle)
    }

    pub fn shift_dr<F>(
        &mut self,
        bits: usize,
        write: &[u8],
        read: Option<&mut [u8]>,
        progress_callback: F,
    ) -> Result<()>
    where
        F: FnMut(usize),
    {
        self.navigate_to_state(JtagState::ShiftDr)?;
        self.shift_data(bits, write, read, progress_callback)?;
        self.navigate_to_state(JtagState::RunTestIdle)
    }
}

pub fn hex_to_bytes(s: &str) -> Result<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return Err(InterfaceError::InvalidArgument(format!(
            "hex string '{s}' must have even length"
        )));
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let (pairs, _) = bytes.as_chunks::<2>();
    for pair in pairs {
        let hi = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| InterfaceError::InvalidArgument(format!("invalid hex in '{s}'")))?;
        let lo = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| InterfaceError::InvalidArgument(format!("invalid hex in '{s}'")))?;
        out.push(((hi << 4) + lo) as u8);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use crate::error::{InterfaceError, Result};
    use crate::usb::ftdi::Ftdi;
    use crate::usb::ftdi::enums::{BitMode, MpsseCommand};
    use crate::usb::ftdi::jtag_state::JtagState;

    use super::{Jtag, hex_to_bytes};

    #[derive(Default)]
    struct DummyFtdiState {
        writes: Vec<Vec<u8>>,
        reads: VecDeque<u8>,
    }

    type WriteHook = Box<dyn Fn(&[u8], &mut DummyFtdiState) + Send>;

    struct DummyFtdi {
        state: Arc<Mutex<DummyFtdiState>>,
        on_write: WriteHook,
    }

    impl DummyFtdi {
        fn new<F>(on_write: F) -> (Self, Arc<Mutex<DummyFtdiState>>)
        where
            F: Fn(&[u8], &mut DummyFtdiState) + Send + 'static,
        {
            let state = Arc::new(Mutex::new(DummyFtdiState::default()));
            (
                Self {
                    state: Arc::clone(&state),
                    on_write: Box::new(on_write),
                },
                state,
            )
        }
    }

    impl Ftdi for DummyFtdi {
        fn set_timeouts(&mut self, _: u32, _: u32) -> Result<()> {
            Ok(())
        }
        fn usb_reset(&mut self) -> Result<()> {
            Ok(())
        }
        fn set_chars(&mut self, _: u8, _: bool, _: u8, _: bool) -> Result<()> {
            Ok(())
        }
        fn set_latency_timer(&mut self, _: u8) -> Result<()> {
            Ok(())
        }
        fn set_bit_mode(&mut self, _: u8, _: BitMode) -> Result<()> {
            Ok(())
        }
        fn write_data(&mut self, data: &[u8]) -> Result<usize> {
            let mut st = self.state.lock().unwrap();
            st.writes.push(data.to_vec());
            (self.on_write)(data, &mut st);
            Ok(data.len())
        }
        fn read_data(&mut self, data: &mut [u8]) -> Result<usize> {
            let mut st = self.state.lock().unwrap();
            let n = data.len().min(st.reads.len());
            for slot in data.iter_mut().take(n) {
                *slot = st.reads.pop_front().unwrap();
            }
            Ok(n)
        }
        fn read_data_with_timeout(&mut self, data: &mut [u8]) -> Result<usize> {
            self.read_data(data)
        }
        fn usb_purge_buffers(&mut self) -> Result<()> {
            self.state.lock().unwrap().reads.clear();
            Ok(())
        }
        fn read_eeprom(&mut self) -> Result<String> {
            Ok(String::new())
        }
        fn program_eeprom(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn hex_to_bytes_parses_and_validates_inputs() {
        assert_eq!(hex_to_bytes("").unwrap(), Vec::<u8>::new());
        assert_eq!(
            hex_to_bytes("0362D093").unwrap(),
            vec![0x03, 0x62, 0xD0, 0x93]
        );
        assert_eq!(
            hex_to_bytes("deadbeef").unwrap(),
            vec![0xDE, 0xAD, 0xBE, 0xEF]
        );
        assert!(matches!(
            hex_to_bytes("ABC"),
            Err(InterfaceError::InvalidArgument(_))
        ));
        assert!(matches!(
            hex_to_bytes("0G"),
            Err(InterfaceError::InvalidArgument(_))
        ));
    }

    #[test]
    fn navigate_to_state_emits_single_and_split_tms_writes() {
        let (ftdi, state) = DummyFtdi::new(|_, _| {});
        let mut jtag = Jtag::new(Box::new(ftdi));

        // 0 moves (already in RunTestIdle) -> no write.
        jtag.navigate_to_state(JtagState::RunTestIdle).unwrap();
        assert!(state.lock().unwrap().writes.is_empty());

        // < 8 moves: RunTestIdle -> ShiftDr (3 moves: 1, 0, 0 -> tms = 0b001).
        jtag.navigate_to_state(JtagState::ShiftDr).unwrap();
        assert_eq!(jtag.current_state(), JtagState::ShiftDr);
        assert_eq!(
            state.lock().unwrap().writes.last().unwrap(),
            &[0x4B, 2, 0x01]
        );

        // >= 8 moves: CaptureDr -> Exit2Ir (8 moves) splits into two 0x4B writes.
        jtag.navigate_to_state(JtagState::CaptureDr).unwrap();
        state.lock().unwrap().writes.clear();
        let trans = JtagState::CaptureDr.get_transitions(JtagState::Exit2Ir);
        assert!(trans.moves >= 8);
        jtag.navigate_to_state(JtagState::Exit2Ir).unwrap();
        assert_eq!(jtag.current_state(), JtagState::Exit2Ir);
        let writes = &state.lock().unwrap().writes;
        assert_eq!(writes.len(), 2);
        assert_eq!(writes[0][0], 0x4B);
        assert_eq!(writes[0][1], 6);
        assert_eq!(writes[1][0], 0x4B);
    }

    #[test]
    fn send_clocks_emits_single_and_recursive_split_commands() {
        let (ftdi, state) = DummyFtdi::new(|_, _| {});
        let mut jtag = Jtag::new(Box::new(ftdi));

        jtag.send_clocks(80).unwrap();
        assert_eq!(
            state.lock().unwrap().writes,
            vec![vec![MpsseCommand::ClkN8.command(), 9, 0]]
        );

        state.lock().unwrap().writes.clear();
        // 65536 * 8 + 16 cycles -> recursive call for 16 cycles (2*8 -> len 1), then 65536 (0xFFFF).
        jtag.send_clocks(65536 * 8 + 16).unwrap();
        assert_eq!(
            state.lock().unwrap().writes,
            vec![
                vec![MpsseCommand::ClkN8.command(), 1, 0],
                vec![MpsseCommand::ClkN8.command(), 0xFF, 0xFF],
            ]
        );
    }

    #[test]
    fn shift_data_validates_state_zero_bits_and_buffer_lengths() {
        let (ftdi, state) = DummyFtdi::new(|_, _| {});
        let mut jtag = Jtag::new(Box::new(ftdi));

        // 0 bits is a no-op even outside shift states.
        jtag.shift_data(0, &[], None, |_| {}).unwrap();
        assert!(state.lock().unwrap().writes.is_empty());

        // Non-shift state fails.
        let err = jtag.shift_data(8, &[0xAA], None, |_| {}).unwrap_err();
        assert!(matches!(err, InterfaceError::Mpsse(ref m) if m.contains("not a shift state")));

        // Too-short TDI buffer fails.
        jtag.navigate_to_state(JtagState::ShiftDr).unwrap();
        let err = jtag.shift_data(9, &[0xAA], None, |_| {}).unwrap_err();
        assert!(matches!(err, InterfaceError::Mpsse(ref m) if m.contains("tdi length")));

        // Mismatched TDO buffer length fails.
        let mut tdo = [0u8; 2];
        let err = jtag
            .shift_data(8, &[0xAA], Some(&mut tdo), |_| {})
            .unwrap_err();
        assert!(matches!(err, InterfaceError::Mpsse(ref m) if m.contains("tdo length")));
    }

    #[test]
    fn shift_data_handles_1_8_9_bits_and_multi_chunk_progress() {
        let (ftdi, state) = DummyFtdi::new(|written, st| match written[0] {
            0x6E => st.reads.push_back(0x80),
            0x3B => st.reads.push_back(0x00),
            0x39 => {
                let len = (usize::from(written[1]) | (usize::from(written[2]) << 8)) + 1;
                st.reads.extend(std::iter::repeat_n(0x5A, len));
            }
            _ => {}
        });
        let mut jtag = Jtag::new(Box::new(ftdi));

        // 1-bit shift with TDO.
        jtag.navigate_to_state(JtagState::ShiftDr).unwrap();
        let mut tdo1 = [0u8; 1];
        jtag.shift_data(1, &[0x01], Some(&mut tdo1), |_| {})
            .unwrap();
        assert_eq!(tdo1, [0x01]);
        assert_eq!(jtag.current_state(), JtagState::Exit1Dr);

        // 8-bit shift with TDO.
        jtag.navigate_to_state(JtagState::ShiftIr).unwrap();
        let mut tdo8 = [0u8; 1];
        jtag.shift_data(8, &[0xA5], Some(&mut tdo8), |_| {})
            .unwrap();
        assert_eq!(tdo8, [0x80]);
        assert_eq!(jtag.current_state(), JtagState::Exit1Ir);

        // 9-bit shift (1 full byte + 1 final bit, no partial 0x3B write).
        jtag.navigate_to_state(JtagState::ShiftDr).unwrap();
        state.lock().unwrap().writes.clear();
        let mut tdo9 = [0u8; 2];
        jtag.shift_data(9, &[0x12, 0x01], Some(&mut tdo9), |_| {})
            .unwrap();
        assert_eq!(tdo9, [0x5A, 0x01]);
        assert!(state.lock().unwrap().writes.iter().all(|w| w[0] != 0x3B));

        // Multi-chunk (> 4096 bytes) shift triggers multiple 0x19 writes and progress callbacks.
        jtag.navigate_to_state(JtagState::ShiftDr).unwrap();
        let payload = vec![0x33u8; 5000];
        let mut progress = Vec::new();
        jtag.shift_data(payload.len() * 8, &payload, None, |offset| {
            progress.push(offset);
        })
        .unwrap();
        assert_eq!(progress, vec![4096, 4999]);
    }

    #[test]
    fn shift_data_with_check_validates_mask_matches_and_mismatches() {
        let (ftdi, _) = DummyFtdi::new(|written, st| match written[0] {
            0x3B => st.reads.push_back(0x00),
            0x6E => st.reads.push_back(0x15 << 2), // 6-bit value 0x15
            _ => {}
        });
        let mut jtag = Jtag::new(Box::new(ftdi));

        // Missing mask errors.
        jtag.navigate_to_state(JtagState::ShiftIr).unwrap();
        let err = jtag
            .shift_data_with_check(6, &[0x14], Some(&[0x15]), None)
            .unwrap_err();
        assert!(matches!(err, InterfaceError::InvalidArgument(_)));

        // Masked bits ignored -> succeeds even though bit 2 differs (0x15 vs 0x11 with mask 0x31).
        jtag.shift_data_with_check(6, &[0x14], Some(&[0x11]), Some(&[0x31]))
            .unwrap();

        // Unmasked bit differs -> fails with mismatch error.
        jtag.navigate_to_state(JtagState::ShiftIr).unwrap();
        let err = jtag
            .shift_data_with_check(6, &[0x14], Some(&[0x31]), Some(&[0x31]))
            .unwrap_err();
        assert!(matches!(err, InterfaceError::Mpsse(ref m) if m.contains("TDO didn't match")));
    }

    #[test]
    fn shift_data_with_tdo_appends_mpsse_flush_and_caps_chunks_at_4080() {
        let (ftdi, state) = DummyFtdi::new(|written, st| match written[0] {
            0x6E => st.reads.push_back(0x80),
            0x3B => st.reads.push_back(0x00),
            0x39 => {
                let len = (usize::from(written[1]) | (usize::from(written[2]) << 8)) + 1;
                st.reads.extend(std::iter::repeat_n(0xA5, len));
            }
            _ => {}
        });
        let mut jtag = Jtag::new(Box::new(ftdi));

        // 4,100 bytes with TDO -> 4,080 + 19 full bytes + 7 partial bits + 1 final bit.
        jtag.navigate_to_state(JtagState::ShiftDr).unwrap();
        state.lock().unwrap().writes.clear();
        let tdi = vec![0x00u8; 4100];
        let mut tdo = vec![0x00u8; 4100];
        jtag.shift_data(tdi.len() * 8, &tdi, Some(&mut tdo), |_| {})
            .unwrap();

        let writes = state.lock().unwrap().writes.clone();
        let chunk_writes: Vec<&Vec<u8>> = writes.iter().filter(|w| w[0] == 0x39).collect();
        assert_eq!(chunk_writes.len(), 2);
        // Chunk 1: 3 hdr + 4080 data + 1 Flush (0x87) = 4084 <= 4096 (FT2232H FIFO size).
        assert_eq!(chunk_writes[0].len(), 4084);
        assert_eq!(
            *chunk_writes[0].last().unwrap(),
            MpsseCommand::Flush.command()
        );
        // Chunk 2: 3 hdr + 19 data + 1 Flush (0x87) = 23.
        assert_eq!(chunk_writes[1].len(), 23);
        assert_eq!(
            *chunk_writes[1].last().unwrap(),
            MpsseCommand::Flush.command()
        );
        // Tail 0x6E also appends Flush (0x87).
        let tail_write = writes
            .iter()
            .find(|w| w[0] == 0x6E)
            .expect("0x6E tail write");
        assert_eq!(*tail_write.last().unwrap(), MpsseCommand::Flush.command());
    }
}
