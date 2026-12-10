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
                self.mpsse.ftdi.write_data(&[
                    0x4B,
                    6,
                    (0x7F & transitions.tms) as u8,
                ])?;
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

        if let Some(ref tdo_buf) = tdo {
            let mut buff = [0u8; 4096];
            while self.mpsse.ftdi.read_data(&mut buff)? == buff.len() {}
            if tdo_buf.len() != tdi.len() {
                return Err(InterfaceError::Mpsse(
                    "tdo length do not match tdi length".into(),
                ));
            }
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
            self.mpsse.ftdi.write_data(&[
                if tdo.is_some() { 0x6E } else { 0x4B },
                0x00,
                0x03 | (last_bit << 7),
            ])?;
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

            while rem_bytes > 0 {
                let bct = rem_bytes.min(4096);
                write_buffer.resize(bct + 3, 0);
                write_buffer[0] = if tdo.is_some() { 0x39 } else { 0x19 };
                write_buffer[1] = ((bct - 1) & 0xFF) as u8;
                write_buffer[2] = (((bct - 1) >> 8) & 0xFF) as u8;
                write_buffer[3..].copy_from_slice(&tdi[offset..offset + bct]);

                if self.mpsse.ftdi.write_data(&write_buffer)? != write_buffer.len() {
                    return Err(InterfaceError::Mpsse(
                        "failed to write entire buffer".into(),
                    ));
                }

                rem_bytes -= bct;
                offset += bct;

                if let Some(tdo_buf) = tdo.as_deref_mut() {
                    read_buffer.resize(bct, 0);
                    self.mpsse.ftdi.read_data_with_timeout(&mut read_buffer)?;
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
            self.mpsse.ftdi.write_data(&[
                if tdo.is_some() { 0x6E } else { 0x4B },
                0x00,
                0x03 | (last_bit << 7),
            ])?;
            if let Some(tdo_buf) = tdo {
                let bytes_to_read = if full_bytes * 8 + 1 != bit_count {
                    2
                } else {
                    1
                };
                let mut tail = [0u8; 2];
                self.mpsse
                    .ftdi
                    .read_data_with_timeout(&mut tail[..bytes_to_read])?;
                tdo_buf[tdo_bytes] = if bytes_to_read == 2 {
                    tail[1] >> (8 - (partial_bits + 1))
                } else {
                    tail[0] >> (8 - partial_bits)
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
        let actual_cycles = if cycles / 8 > 65536 {
            self.send_clocks(cycles - 65536 * 8)?;
            65536u64
        } else {
            cycles / 8
        };

        self.mpsse.ftdi.write_data(&[
            MpsseCommand::ClkN8.command(),
            ((actual_cycles - 1) & 0xFF) as u8,
            (((actual_cycles - 1) >> 8) & 0xFF) as u8,
        ])?;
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

    pub fn shift_ir(
        &mut self,
        bits: usize,
        write: &[u8],
        read: Option<&mut [u8]>,
    ) -> Result<()> {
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
