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
            InterfaceError::Unsupported(format!("The device at index {index} was not an Ft or Ft+"))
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

#[cfg(test)]
mod tests {
    use crate::usb::ftdi::d3xx::{
        D3xxDeviceInfo, FT_DEVICE_600, FT_DEVICE_601, FT_DEVICE_602, FT_FLAGS_HISPEED,
        FT_FLAGS_SUPERSPEED,
    };

    use super::FtType;

    fn info(dev_type: u32, flags: u32) -> D3xxDeviceInfo {
        D3xxDeviceInfo {
            flags,
            dev_type,
            id: 0,
            loc_id: 0,
            serial_number: String::new(),
            description: String::new(),
        }
    }

    #[test]
    fn ft_type_detects_device_type_and_super_speed_flag() {
        let ft_hs = FtType::from_device_info(&info(FT_DEVICE_600, FT_FLAGS_HISPEED)).unwrap();
        assert_eq!(ft_hs, FtType::Ft { super_speed: false });
        assert!(!ft_hs.super_speed());

        let ft_ss = FtType::from_device_info(&info(FT_DEVICE_600, FT_FLAGS_SUPERSPEED)).unwrap();
        assert_eq!(ft_ss, FtType::Ft { super_speed: true });
        assert!(ft_ss.super_speed());

        let ft_plus_hs = FtType::from_device_info(&info(FT_DEVICE_601, 0)).unwrap();
        assert_eq!(ft_plus_hs, FtType::FtPlus { super_speed: false });
        assert!(!ft_plus_hs.super_speed());

        let ft_plus_ss =
            FtType::from_device_info(&info(FT_DEVICE_601, FT_FLAGS_SUPERSPEED)).unwrap();
        assert_eq!(ft_plus_ss, FtType::FtPlus { super_speed: true });
        assert!(ft_plus_ss.super_speed());

        assert_eq!(FtType::from_device_info(&info(FT_DEVICE_602, 0)), None);
    }
}
