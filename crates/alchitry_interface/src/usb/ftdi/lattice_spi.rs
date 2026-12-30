use std::path::Path;
use std::time::Duration;

use crate::bitstream::{is_bit_path, is_xilinx_bit};
use crate::error::{InterfaceError, Result};
use crate::log::{LoadStage, Log};
use crate::usb::board_loader::BoardLoader;
use crate::usb::ftdi::Ftdi;
use crate::usb::ftdi::enums::{FlashCommand, MpsseCommand};
use crate::usb::ftdi::mpsse::Mpsse;

const DATA_IN: u8 = 0x20;
const DATA_OUT: u8 = 0x10;
const DATA_BITS: u8 = 0x02;
const DATA_OCN: u8 = 0x01;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlashChip {
    W25q32jv,
    Sst26vf032b,
}

impl FlashChip {
    const ALL: [Self; 2] = [Self::W25q32jv, Self::Sst26vf032b];

    const fn id(self) -> [u8; 3] {
        match self {
            Self::W25q32jv => [0xEF, 0x40, 0x16],
            Self::Sst26vf032b => [0xBF, 0x26, 0x42],
        }
    }

    const fn jedec_id_u32(self) -> u32 {
        let [a, b, c] = self.id();
        ((a as u32) << 16) | ((b as u32) << 8) | (c as u32)
    }

    const fn page_program_time(self) -> Duration {
        match self {
            Self::W25q32jv => Duration::from_millis(3),
            Self::Sst26vf032b => Duration::from_micros(1500),
        }
    }
}

pub struct LatticeSpi {
    mpsse: Mpsse,
}

impl LatticeSpi {
    pub fn init(ftdi: Box<dyn Ftdi>) -> Result<Self> {
        let mut spi = Self {
            mpsse: Mpsse::new(ftdi),
        };
        spi.mpsse.init()?;
        spi.mpsse.ftdi_mut().write_data(&[
            MpsseCommand::TckX5.command(),
            MpsseCommand::DisAdptClk.command(),
            MpsseCommand::Dis3phClk.command(),
        ])?;
        spi.mpsse
            .ftdi_mut()
            .write_data(&[MpsseCommand::SetbLow.command(), 0x00, 0xBB])?;
        spi.mpsse
            .ftdi_mut()
            .write_data(&[MpsseCommand::SetbHigh.command(), 0x00, 0x00])?;
        spi.mpsse.set_freq(30_000_000.0)?;
        spi.mpsse
            .ftdi_mut()
            .write_data(&[MpsseCommand::LoopbackDis.command()])?;
        Ok(spi)
    }

    fn rx_byte(&mut self) -> Result<u8> {
        let mut buf = [0u8; 1];
        if self.mpsse.ftdi_mut().read_data_with_timeout(&mut buf)? != buf.len() {
            return Err(InterfaceError::Timeout("Read of 1 bytes timed out!".into()));
        }
        Ok(buf[0])
    }

    fn tx_byte(&mut self, b: u8) -> Result<()> {
        if self.mpsse.ftdi_mut().write_data(&[b])? != 1 {
            return Err(InterfaceError::Mpsse("Failed to write single byte".into()));
        }
        Ok(())
    }

    fn send_spi(&mut self, data: &[u8]) -> Result<()> {
        let header = [
            DATA_OUT | DATA_OCN,
            ((data.len() - 1) & 0xFF) as u8,
            (((data.len() - 1) >> 8) & 0xFF) as u8,
        ];
        self.mpsse.ftdi_mut().write_data(&header)?;
        if self.mpsse.ftdi_mut().write_data(data)? != data.len() {
            return Err(InterfaceError::Mpsse("Failed to write full chunk!".into()));
        }
        Ok(())
    }

    fn xfer_spi(&mut self, data: &mut [u8]) -> Result<()> {
        let header = [
            DATA_IN | DATA_OUT | DATA_OCN,
            ((data.len() - 1) & 0xFF) as u8,
            (((data.len() - 1) >> 8) & 0xFF) as u8,
        ];
        self.mpsse.ftdi_mut().write_data(&header)?;
        if self.mpsse.ftdi_mut().write_data(data)? != data.len() {
            return Err(InterfaceError::Mpsse("Failed to write full chunk!".into()));
        }
        if self.mpsse.ftdi_mut().read_data_with_timeout(data)? != data.len() {
            return Err(InterfaceError::Timeout(format!(
                "Read of {} bytes timed out!",
                data.len()
            )));
        }
        Ok(())
    }

    fn xfer_spi_bits(&mut self, data: u8, n: usize) -> Result<u8> {
        if n < 1 {
            return Ok(0);
        }
        let buf = [
            DATA_IN | DATA_OUT | DATA_OCN | DATA_BITS,
            (n - 1) as u8,
            data,
        ];
        self.mpsse.ftdi_mut().write_data(&buf)?;
        self.rx_byte()
    }

    fn set_gpio(&mut self, slave_sel: bool, creset: bool) -> Result<()> {
        let mut gpio = 0u8;
        if slave_sel {
            gpio |= 0x10;
        }
        if creset {
            gpio |= 0x80;
        }
        self.mpsse
            .ftdi_mut()
            .write_data(&[MpsseCommand::SetbLow.command(), gpio, 0x93])?;
        Ok(())
    }

    pub fn cdone(&mut self) -> Result<bool> {
        self.tx_byte(MpsseCommand::ReadbLow.command())?;
        let data = self.rx_byte()?;
        Ok((data & 0x40) != 0)
    }

    fn flash_release_reset(&mut self) -> Result<()> {
        self.set_gpio(true, true)
    }

    fn flash_chip_select(&mut self) -> Result<()> {
        self.set_gpio(false, false)
    }

    fn flash_chip_deselect(&mut self) -> Result<()> {
        self.set_gpio(true, false)
    }

    fn flash_read_id(&mut self) -> Result<FlashChip> {
        let mut buf = [FlashCommand::Jedecid.command(), 0, 0, 0];
        self.flash_chip_select()?;
        self.xfer_spi(&mut buf)?;
        self.flash_chip_deselect()?;

        let id = [buf[1], buf[2], buf[3]];
        FlashChip::ALL
            .into_iter()
            .find(|chip| chip.id() == id)
            .ok_or_else(|| {
                InterfaceError::Mpsse(format!(
                    "Unknown flash ID of 0x{:02x}{:02x}{:02x}",
                    buf[1], buf[2], buf[3]
                ))
            })
    }

    fn flash_reset(&mut self) -> Result<()> {
        self.flash_chip_select()?;
        self.xfer_spi_bits(0xFF, 8)?;
        self.flash_chip_deselect()?;
        self.flash_chip_select()?;
        self.xfer_spi_bits(0xFF, 2)?;
        self.flash_chip_deselect()
    }

    fn flash_power_up(&mut self) -> Result<()> {
        self.flash_chip_select()?;
        self.send_spi(&[FlashCommand::Rpd.command()])?;
        self.flash_chip_deselect()
    }

    fn flash_power_down(&mut self) -> Result<()> {
        self.flash_chip_select()?;
        self.send_spi(&[FlashCommand::Pd.command()])?;
        self.flash_chip_deselect()
    }

    fn flash_write_enable(&mut self) -> Result<()> {
        self.flash_chip_select()?;
        self.send_spi(&[FlashCommand::We.command()])?;
        self.flash_chip_deselect()
    }

    fn flash_bulk_erase(&mut self) -> Result<()> {
        self.flash_chip_select()?;
        self.send_spi(&[FlashCommand::Ce.command()])?;
        self.flash_chip_deselect()
    }

    fn flash_4kb_sector_erase(&mut self, addr: u32) -> Result<()> {
        let data = [
            FlashCommand::Se.command(),
            (addr >> 16) as u8,
            (addr >> 8) as u8,
            addr as u8,
        ];
        self.flash_chip_select()?;
        self.send_spi(&data)?;
        self.flash_chip_deselect()
    }

    fn flash_64kb_sector_erase(&mut self, addr: u32) -> Result<()> {
        let data = [
            FlashCommand::Be64.command(),
            (addr >> 16) as u8,
            (addr >> 8) as u8,
            addr as u8,
        ];
        self.flash_chip_select()?;
        self.send_spi(&data)?;
        self.flash_chip_deselect()
    }

    fn flash_prog(&mut self, addr: u32, data: &[u8]) -> Result<()> {
        let cmd = [
            FlashCommand::Pp.command(),
            (addr >> 16) as u8,
            (addr >> 8) as u8,
            addr as u8,
        ];
        self.flash_chip_select()?;
        self.send_spi(&cmd)?;
        self.send_spi(data)?;
        self.flash_chip_deselect()
    }

    fn flash_unlock(&mut self) -> Result<()> {
        self.flash_chip_select()?;
        self.send_spi(&[FlashCommand::Gbu.command()])?;
        self.flash_chip_deselect()
    }

    fn flash_wait(&mut self) -> Result<()> {
        let start = std::time::Instant::now();
        let timeout = Duration::from_secs(60);
        let mut count = 0u8;
        loop {
            let mut data = [FlashCommand::Rsr1.command(), 0];
            self.flash_chip_select()?;
            self.xfer_spi(&mut data)?;
            self.flash_chip_deselect()?;
            if (data[1] & 0x01) == 0 {
                if count < 2 {
                    count += 1;
                } else {
                    break;
                }
            } else {
                count = 0;
            }
            if start.elapsed() >= timeout {
                return Err(InterfaceError::Timeout(
                    "Timed out waiting for Lattice SPI flash ready".into(),
                ));
            }
            self.mpsse.ftdi().sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    pub fn erase_4k_sectors(&mut self, sectors: usize) -> Result<()> {
        Log::println("Resetting...");
        self.flash_chip_deselect()?;
        self.mpsse.ftdi().sleep(Duration::from_millis(250));
        self.flash_reset()?;
        self.flash_power_up()?;
        let chip = self.flash_read_id()?;
        if chip == FlashChip::Sst26vf032b {
            self.flash_write_enable()?;
            self.flash_unlock()?;
        }
        let end_addr = (sectors as u64) * 0x1000;
        Log::progress_bar("Erase  ", end_addr, |bar| -> Result<()> {
            for addr in (0..sectors * 0x1000).step_by(0x1000) {
                self.flash_write_enable()?;
                self.flash_4kb_sector_erase(addr as u32)?;
                self.flash_wait()?;
                bar.step_by(0x1000);
            }
            Ok(())
        })?;
        Log::println("Resetting...");
        self.flash_power_down()?;
        self.flash_release_reset()?;
        self.mpsse.ftdi().sleep(Duration::from_millis(250));
        Log::success("Done.");
        Ok(())
    }
}

impl BoardLoader for LatticeSpi {
    fn erase_flash(&mut self) -> Result<()> {
        Log::stage(LoadStage::ReadingFlashId);
        Log::println("Resetting...");
        self.flash_chip_deselect()?;
        self.mpsse.ftdi().sleep(Duration::from_millis(250));
        self.flash_reset()?;
        self.flash_power_up()?;
        let chip = self.flash_read_id()?;
        Log::flash_id(chip.jedec_id_u32());
        if chip == FlashChip::Sst26vf032b {
            self.flash_write_enable()?;
            self.flash_unlock()?;
        }
        Log::stage(LoadStage::ErasingFlash {
            sectors: None,
            sector_size_bytes: None,
        });
        Log::println("Erasing flash...");
        self.flash_write_enable()?;
        self.flash_bulk_erase()?;
        self.flash_wait()?;
        Log::stage(LoadStage::ResettingFpga);
        self.flash_power_down()?;
        self.flash_release_reset()?;
        self.mpsse.ftdi().sleep(Duration::from_millis(250));
        Log::success("Done.");
        Ok(())
    }

    fn write_bin_file(&mut self, bin_file: &Path, flash: bool) -> Result<()> {
        if is_bit_path(bin_file) {
            return Err(InterfaceError::Unsupported(
                "Xilinx .bit files are not supported on Lattice iCE40 boards; provide a raw .bin file"
                    .into(),
            ));
        }
        let data = std::fs::read(bin_file)?;
        self.write_bin(&data, flash)
    }

    fn write_bin(&mut self, bin_data: &[u8], flash: bool) -> Result<()> {
        if !flash {
            return Err(InterfaceError::Unsupported(
                "Lattice chips only support programming the Flash".into(),
            ));
        }
        if is_xilinx_bit(bin_data) {
            return Err(InterfaceError::Unsupported(
                "Xilinx .bit files are not supported on Lattice iCE40 boards; provide a raw .bin file"
                    .into(),
            ));
        }
        Log::stage(LoadStage::ReadingFlashId);
        Log::println("Resetting...");
        self.flash_chip_deselect()?;
        self.mpsse.ftdi().sleep(Duration::from_millis(250));
        self.flash_reset()?;
        self.flash_power_up()?;
        let chip = self.flash_read_id()?;
        Log::flash_id(chip.jedec_id_u32());
        match chip {
            FlashChip::Sst26vf032b => {
                Log::stage(LoadStage::ErasingFlash {
                    sectors: None,
                    sector_size_bytes: None,
                });
                Log::println("Erasing...");
                self.flash_write_enable()?;
                self.flash_unlock()?;
                self.flash_write_enable()?;
                self.flash_bulk_erase()?;
                self.flash_wait()?;
            }
            FlashChip::W25q32jv => {
                let end_addr = (bin_data.len() + 0xFFFF) & !0xFFFF;
                let sectors = end_addr / 0x10000;
                Log::stage(LoadStage::ErasingFlash {
                    sectors: Some(sectors),
                    sector_size_bytes: Some(0x10000),
                });
                Log::progress_bar("Erase  ", end_addr as u64, |bar| -> Result<()> {
                    for addr in (0..end_addr).step_by(0x10000) {
                        self.flash_write_enable()?;
                        self.flash_64kb_sector_erase(addr as u32)?;
                        self.flash_wait()?;
                        bar.step_by(0x10000);
                    }
                    Ok(())
                })?;
            }
        }

        Log::stage(LoadStage::ProgrammingFlash {
            total_bytes: bin_data.len() as u64,
        });
        Log::progress_bar("Program", bin_data.len() as u64, |bar| -> Result<()> {
            for (idx, chunk) in bin_data.chunks(256).enumerate() {
                let offset = idx * 256;
                self.flash_write_enable()?;
                self.flash_prog(offset as u32, chunk)?;
                self.mpsse.ftdi().sleep(chip.page_program_time());
                bar.step_by(chunk.len() as u64);
            }
            Ok(())
        })?;

        Log::stage(LoadStage::ResettingFpga);
        Log::println("Resetting...");
        self.flash_power_down()?;
        self.flash_release_reset()?;
        self.mpsse.ftdi().sleep(Duration::from_millis(250));
        Log::success("Done.");
        Ok(())
    }
}
