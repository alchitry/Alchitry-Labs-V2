pub mod d2xx;
pub mod d3xx;
pub mod eeprom;
pub mod enums;
pub mod ftdi_d2xx;
pub mod ftdi_libusb;
pub mod jtag;
pub mod jtag_state;
pub mod lattice_spi;
pub mod mpsse;
pub mod native_loader;
pub mod xilinx_jtag;

use crate::error::Result;
use crate::usb::ftdi::enums::BitMode;

pub trait Ftdi: Send {
    fn set_timeouts(&mut self, read_ms: u32, write_ms: u32) -> Result<()>;
    fn usb_reset(&mut self) -> Result<()>;
    fn set_chars(
        &mut self,
        event_char: u8,
        event_enable: bool,
        error_char: u8,
        error_enable: bool,
    ) -> Result<()>;
    fn set_latency_timer(&mut self, time: u8) -> Result<()>;
    fn set_bit_mode(&mut self, pin_direction: u8, bit_mode: BitMode) -> Result<()>;
    fn write_data(&mut self, data: &[u8]) -> Result<usize>;
    fn read_data(&mut self, data: &mut [u8]) -> Result<usize>;
    fn read_data_with_timeout(&mut self, data: &mut [u8]) -> Result<usize>;
    fn usb_purge_buffers(&mut self) -> Result<()>;
    fn read_eeprom(&mut self) -> Result<String>;
    fn program_eeprom(&mut self, data: &str) -> Result<()>;

    fn sleep(&self, duration: std::time::Duration) {
        std::thread::sleep(duration);
    }
}
