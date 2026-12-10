use crate::error::{InterfaceError, Result};
use crate::usb::ftdi::d3xx::{
    D3xx, D3xxConnection, D3xxDeviceInfo, FT_DEVICE_600, FT_DEVICE_601, FT_FLAGS_SUPERSPEED,
    OverlappedContext,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FtType {
    Ft { super_speed: bool },
    FtPlus { super_speed: bool },
}

impl FtType {
    pub const fn super_speed(self) -> bool {
        match self {
            Self::Ft { super_speed } | Self::FtPlus { super_speed } => super_speed,
        }
    }

    pub fn from_device_info(device_info: &D3xxDeviceInfo) -> Option<Self> {
        let super_speed = (device_info.flags & FT_FLAGS_SUPERSPEED) > 0;
        match device_info.dev_type {
            FT_DEVICE_600 => Some(Self::Ft { super_speed }),
            FT_DEVICE_601 => Some(Self::FtPlus { super_speed }),
            _ => None,
        }
    }
}

pub struct AlchitryFt {
    ft_type: FtType,
    loc_id: u32,
    connection: D3xxConnection,
}

impl AlchitryFt {
    pub fn ft_type(&self) -> FtType {
        self.ft_type
    }

    pub fn loc_id(&self) -> u32 {
        self.loc_id
    }

    pub fn connection(&self) -> &D3xxConnection {
        &self.connection
    }

    pub fn find_boards() -> Result<Vec<FtType>> {
        let devices = D3xx::find_devices()?;
        Ok(devices
            .iter()
            .filter_map(FtType::from_device_info)
            .collect())
    }

    pub fn connect(index: usize) -> Result<Self> {
        let devices = D3xx::find_devices()?;
        let device = devices.get(index).ok_or_else(|| {
            InterfaceError::DeviceNotFound(format!("No device found at index {index}"))
        })?;
        let ft_type = FtType::from_device_info(device).ok_or_else(|| {
            InterfaceError::Unsupported(format!(
                "The device at index {index} was not an Ft or Ft+"
            ))
        })?;

        let connection = D3xx::connect_device(index)?;
        let updated_devices = D3xx::find_devices()?;
        let updated_device = updated_devices.get(index).ok_or_else(|| {
            InterfaceError::DeviceNotFound(format!(
                "Device at index {index} disappeared after connecting"
            ))
        })?;

        Ok(Self {
            ft_type,
            loc_id: updated_device.loc_id,
            connection,
        })
    }

    pub fn async_write_data(&self, data: &[u8]) -> Result<OverlappedContext> {
        let (_, ctx) = self.connection.write_pipe_async(0, data)?;
        Ok(ctx)
    }

    pub fn async_read_data(&self, bytes: usize) -> Result<OverlappedContext> {
        let (_, ctx) = self.connection.read_pipe_async(0, bytes)?;
        Ok(ctx)
    }

    pub fn is_connected(&self) -> bool {
        D3xx::find_devices()
            .map(|devs| devs.iter().any(|d| d.loc_id == self.loc_id))
            .unwrap_or(false)
    }

    pub fn close(self) -> Result<()> {
        self.connection.close()
    }
}
