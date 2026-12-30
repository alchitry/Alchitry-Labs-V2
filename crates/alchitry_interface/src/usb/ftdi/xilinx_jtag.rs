use std::path::Path;
use std::time::{Duration, Instant};

use alchitry_boards::Board;

use crate::bitstream::prepare_bitstream;
use crate::board::BoardHardwareExt;
use crate::error::{InterfaceError, Result};
use crate::log::{LoadStage, Log};
use crate::usb::board_loader::BoardLoader;
use crate::usb::ftdi::Ftdi;
use crate::usb::ftdi::jtag::Jtag;
use crate::usb::ftdi::jtag_state::JtagState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Instruction {
    Extest = 0x26,
    ExtestPulse = 0x3C,
    ExtestTrain = 0x3D,
    Sample = 0x01,
    User1 = 0x02,
    User2 = 0x03,
    User3 = 0x22,
    User4 = 0x23,
    CfgOut = 0x04,
    CfgIn = 0x05,
    Usercode = 0x08,
    Idcode = 0x09,
    HighzIo = 0x0A,
    Jprogram = 0x0B,
    Jstart = 0x0C,
    Jshutdown = 0x0D,
    XadcDrp = 0x37,
    IscEnable = 0x10,
    IscProgram = 0x11,
    XscProgramKey = 0x12,
    XscDna = 0x17,
    FuseDna = 0x32,
    IscNoop = 0x14,
    IscDisable = 0x16,
    Bypass = 0x3F,
}

impl Instruction {
    pub const fn code(self) -> u8 {
        self as u8
    }
}

pub struct XilinxJtag {
    board: Board,
    jtag: Jtag,
}

impl XilinxJtag {
    pub fn init(ftdi: Box<dyn Ftdi>, board: Board) -> Result<Self> {
        if !board.is_xilinx() {
            return Err(InterfaceError::InvalidArgument(format!(
                "{} is not a Xilinx board",
                board.name()
            )));
        }
        let mut xj = Self {
            board,
            jtag: Jtag::new(ftdi),
        };
        xj.jtag.init()?;
        xj.jtag.reset_state()?;
        Ok(xj)
    }

    pub fn set_ir(&mut self, inst: Instruction) -> Result<()> {
        self.jtag.shift_ir(6, &[inst.code()], None)
    }

    pub fn jtag(&self) -> &Jtag {
        &self.jtag
    }

    pub fn jtag_mut(&mut self) -> &mut Jtag {
        &mut self.jtag
    }

    pub fn check_idcode(&mut self, id_code: &str) -> Result<()> {
        self.jtag.ftdi_mut().usb_purge_buffers()?;
        self.set_ir(Instruction::Idcode)?;
        self.jtag
            .shift_dr_with_check_hex(32, "00000000", Some(id_code), Some("0FFFFFFF"))
    }

    // See page 166 of UG470
    fn load_bin(&mut self, bin_data: &[u8], progress_name: Option<&str>) -> Result<()> {
        let reversed: Vec<u8> = bin_data.iter().map(|&b| b.reverse_bits()).collect();
        self.jtag.ftdi_mut().usb_purge_buffers()?;
        self.jtag.set_freq(10_000_000.0)?;
        self.jtag.reset_state()?;
        self.jtag.navigate_to_state(JtagState::RunTestIdle)?;
        self.set_ir(Instruction::Jprogram)?;
        self.set_ir(Instruction::IscNoop)?;
        self.jtag.ftdi().sleep(Duration::from_millis(100));
        self.jtag.send_clocks(10_000)?;
        self.jtag
            .shift_ir_with_check_hex(6, "14", Some("11"), Some("31"))?;

        // config/slr
        self.set_ir(Instruction::CfgIn)?;
        if let Some(name) = progress_name {
            Log::progress_bar(name, reversed.len().max(1) as u64, |bar| -> Result<()> {
                self.jtag
                    .shift_dr(reversed.len() * 8, &reversed, None, |offset| {
                        bar.step_to(offset as u64);
                    })
            })?;
        } else {
            self.jtag
                .shift_dr(reversed.len() * 8, &reversed, None, |_| {})?;
        }

        // config/start
        self.jtag.navigate_to_state(JtagState::RunTestIdle)?;
        self.jtag.send_clocks(10_000)?;
        self.set_ir(Instruction::Jstart)?;
        self.jtag.navigate_to_state(JtagState::RunTestIdle)?;
        self.jtag.send_clocks(100)?;
        self.jtag
            .shift_ir_with_check_hex(6, "09", Some("31"), Some("31"))?;
        self.jtag.navigate_to_state(JtagState::TestLogicReset)
    }

    fn wait_while_busy(&mut self) -> Result<()> {
        let start = Instant::now();
        let timeout = Duration::from_secs(200);
        loop {
            let mut value = [0u8; 1];
            self.set_ir(Instruction::User1)?;
            self.jtag.shift_dr(1, &[0], Some(&mut value), |_| {})?;
            if (value[0] & 0x01) == 0 {
                break;
            }
            if start.elapsed() > timeout {
                return Err(InterfaceError::Timeout(
                    "Timed out waiting for flash erase".into(),
                ));
            }
            self.jtag.ftdi().sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    fn erase(&mut self) -> Result<()> {
        Log::stage(LoadStage::ErasingFlash {
            sectors: None,
            sector_size_bytes: None,
        });
        Log::println("Erasing entire flash...");
        self.jtag.set_freq(1_500_000.0)?;
        self.set_ir(Instruction::User1)?;
        self.jtag.shift_dr(1, &[0x01], None, |_| {})?;
        self.jtag.ftdi().sleep(Duration::from_millis(100));
        self.wait_while_busy()
    }

    fn load_bridge(&mut self) -> Result<()> {
        let bridge_bytes = self.board.bridge_bytes().ok_or_else(|| {
            InterfaceError::Unsupported(format!(
                "No bridge bitstream available for {}",
                self.board.name()
            ))
        })?;
        Log::stage(LoadStage::LoadingBridge {
            total_bytes: bridge_bytes.len() as u64,
        });
        Log::println("Loading bridge configuration...");
        self.load_bin(bridge_bytes, Some("Loading bridge"))
    }

    fn get_id_code(&mut self) -> Result<u32> {
        Log::stage(LoadStage::ReadingFlashId);
        self.jtag.set_freq(1_500_000.0)?;
        self.set_ir(Instruction::User4)?;
        let mut id_code = [0u8; 4];
        let zeros = [0u8; 4];
        self.jtag.shift_dr(24, &zeros, Some(&mut id_code), |_| {})?;
        let id = u32::from_le_bytes(id_code);
        Log::flash_id(id);
        Log::println(format!("Flash ID: 0x{id:08X}"));
        Ok(id)
    }

    fn erase_4k_sectors(&mut self, sectors: usize) -> Result<()> {
        Log::stage(LoadStage::ErasingFlash {
            sectors: Some(sectors),
            sector_size_bytes: Some(4096),
        });
        Log::println(format!("Erasing {sectors} 4KB sectors..."));
        self.jtag.set_freq(1_500_000.0)?;
        self.set_ir(Instruction::User3)?;
        self.jtag
            .shift_dr(16, &[sectors as u8, (sectors >> 8) as u8], None, |_| {})?;
        self.jtag.ftdi().sleep(Duration::from_millis(100));
        self.wait_while_busy()
    }
    fn write_raw_bin(&mut self, bin_data: &[u8], flash: bool) -> Result<()> {
        Log::stage(LoadStage::CheckingIdcode);
        Log::println("Checking IDCODE...");
        let id_code = self.board.id_code().ok_or_else(|| {
            InterfaceError::Unsupported(format!(
                "Board {} does not have a Xilinx IDCODE",
                self.board.name()
            ))
        })?;
        self.check_idcode(id_code)?;

        if flash {
            self.load_bridge()?;
            if self.board == Board::Au || self.board == Board::AuPlus {
                self.erase()?;
            } else {
                self.get_id_code()?;
                let sectors = bin_data.len().div_ceil(4096);
                self.erase_4k_sectors(sectors)?;
            }
            self.set_ir(Instruction::User2)?;
            let mut buffer_full = vec![0u8; bin_data.len()];
            self.jtag.set_freq(1_500_000.0)?;
            Log::stage(LoadStage::ProgrammingFlash {
                total_bytes: bin_data.len() as u64,
            });
            Log::progress_bar(
                "Flashing",
                bin_data.len().saturating_sub(1) as u64,
                |bar| -> Result<()> {
                    self.jtag.shift_dr(
                        bin_data.len() * 8,
                        bin_data,
                        Some(&mut buffer_full),
                        |offset| {
                            bar.step_to(offset as u64);
                        },
                    )
                },
            )?;
            Log::println("");
            if let Some(overflow_index) = buffer_full.iter().position(|&b| b != 0) {
                Log::warning(format!(
                    "Flash buffer overflowed after {overflow_index} bytes!"
                ));
            }
            Log::stage(LoadStage::ResettingFpga);
            Log::println("Resetting FPGA...");
            self.jtag.ftdi().sleep(Duration::from_millis(1000));
            self.jtag.reset_state()?;
            self.jtag.ftdi().sleep(Duration::from_millis(100));
            self.set_ir(Instruction::Jprogram)?;
        } else {
            Log::stage(LoadStage::LoadingRam {
                total_bytes: bin_data.len() as u64,
            });
            Log::println("Loading bitstream...");
            self.load_bin(bin_data, Some("Loading RAM"))?;
            Log::stage(LoadStage::ResettingFpga);
        }

        self.jtag.reset_state()?;
        Log::println("Done.");
        Ok(())
    }
}

impl BoardLoader for XilinxJtag {
    fn erase_flash(&mut self) -> Result<()> {
        self.load_bridge()?;
        if self.board != Board::Au && self.board != Board::AuPlus {
            self.get_id_code()?;
        }
        self.erase()?;
        Log::stage(LoadStage::ResettingFpga);
        self.set_ir(Instruction::Jprogram)?;
        self.jtag.reset_state()?;
        Log::println("Done.");
        Ok(())
    }

    fn write_bin_file(&mut self, bin_file: &Path, flash: bool) -> Result<()> {
        let data = std::fs::read(bin_file)?;
        let prepared = prepare_bitstream(self.board, &data, Some(bin_file))?;
        if let Some(summary) = prepared.header.as_ref().and_then(|h| h.summary()) {
            Log::println(format!("Parsed .bit header ({summary})"));
        }
        self.write_raw_bin(prepared.payload, flash)
    }

    fn write_bin(&mut self, bin_data: &[u8], flash: bool) -> Result<()> {
        let prepared = prepare_bitstream(self.board, bin_data, None)?;
        if let Some(summary) = prepared.header.as_ref().and_then(|h| h.summary()) {
            Log::println(format!("Parsed .bit header ({summary})"));
        }
        self.write_raw_bin(prepared.payload, flash)
    }
}
