//! Windows COM ports with their USB identity, read from the configuration manager
//! (cfgmgr32), which the program loads anyway: listing ports needs no SetupAPI.
//!
//! A port is a present device of the Ports class. Its name is the `PortName` value in its
//! hardware key; its USB vendor, product and serial number come from its device instance ID,
//! or for an interface of a composite device from its parent's; the manufacturer is a device
//! property. The product is the name the device reports on the bus (its USB product string,
//! such as "SMLIGHT SLZB-07p10"), as Linux reads it from sysfs; where it reports none, the
//! port's friendly name, which the driver gives (such as "Silicon Labs CP210x USB to UART
//! Bridge (COM7)").

/// The USB identity in a device instance ID: `USB\VID_10C4&PID_EA60\0001`, an interface of a
/// composite device `USB\VID_303A&PID_1001&MI_00\6&2B5A&0&0000` (whose serial number is its
/// parent's), or an FTDI port `FTDIBUS\VID_0403+PID_6001+A50285BIA\0000`. Windows makes up the
/// last part, with `&` in it, for a device without a serial number: that is no serial number.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct UsbId {
    pub vid: u16,
    pub pid: u16,
    /// An interface of a composite device: the serial number is the parent device's.
    pub interface: bool,
    pub serial_number: Option<String>,
}

/// Reads a USB identity from a device instance ID; `None` for other buses (ACPI, Bluetooth).
pub(crate) fn usb_id(instance: &str) -> Option<UsbId> {
    let mut parts = instance.split('\\');
    let (bus, device, unique) = (parts.next()?, parts.next()?, parts.next());
    let separator = if bus.eq_ignore_ascii_case("USB") {
        '&'
    } else if bus.eq_ignore_ascii_case("FTDIBUS") {
        '+'
    } else {
        return None;
    };
    let mut fields = device.split(separator);
    let hex = |field: Option<&str>, prefix: &str| {
        let value = field?
            .get(..prefix.len())
            .filter(|p| p.eq_ignore_ascii_case(prefix))?;
        u16::from_str_radix(&field?[value.len()..], 16).ok()
    };
    let vid = hex(fields.next(), "VID_")?;
    let pid = hex(fields.next(), "PID_")?;
    let rest = fields.next();
    if separator == '+' {
        // FTDI names the adapter's serial number, with its port letter, in the device part.
        return Some(UsbId {
            vid,
            pid,
            interface: false,
            serial_number: rest.filter(|s| !s.is_empty()).map(str::to_owned),
        });
    }
    let interface = rest.is_some_and(|r| r.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("MI_")));
    Some(UsbId {
        vid,
        pid,
        interface,
        serial_number: (!interface)
            .then_some(unique)
            .flatten()
            .filter(|s| !s.is_empty() && !s.contains('&'))
            .map(str::to_owned),
    })
}

/// A present COM port of a USB device.
#[cfg(windows)]
pub(crate) struct ComPort {
    pub name: String,
    pub vid: u16,
    pub pid: u16,
    pub serial_number: Option<String>,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
}

/// The present COM ports of USB devices, at most `limit`.
#[cfg(windows)]
pub(crate) fn com_ports(limit: usize) -> std::io::Result<Vec<ComPort>> {
    use windows_sys::Win32::Devices::{
        DeviceAndDriverInstallation::{
            CM_GETIDLIST_FILTER_CLASS, CM_GETIDLIST_FILTER_PRESENT, CM_Get_Device_ID_List_SizeW,
            CM_Get_Device_ID_ListW, CM_Get_Parent, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW,
            CR_BUFFER_SMALL, CR_NO_SUCH_DEVNODE,
        },
        Properties::{
            DEVPKEY_Device_BusReportedDeviceDesc, DEVPKEY_Device_FriendlyName,
            DEVPKEY_Device_Manufacturer,
        },
    };
    // The Ports (COM & LPT) device setup class.
    let class = wide("{4d36e978-e325-11ce-bfc1-08002be10318}");
    let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
    // The list can grow between the size and the read: try again a few times.
    let mut list = None;
    for _ in 0..4 {
        let mut length = 0u32;
        // SAFETY: the filter is a NUL-terminated string; `length` is a valid output.
        check("CM_Get_Device_ID_List_SizeW", unsafe {
            CM_Get_Device_ID_List_SizeW(&mut length, class.as_ptr(), flags)
        })?;
        let mut buffer = vec![0u16; length as usize];
        // SAFETY: `buffer` is writable for the length passed.
        let status =
            unsafe { CM_Get_Device_ID_ListW(class.as_ptr(), buffer.as_mut_ptr(), length, flags) };
        if status == CR_BUFFER_SMALL {
            continue;
        }
        check("CM_Get_Device_ID_ListW", status)?;
        list = Some(buffer);
        break;
    }
    let list = list.ok_or_else(|| std::io::Error::other("the COM port list kept changing"))?;
    let mut ports = Vec::new();
    for id in list.split(|c| *c == 0).filter(|id| !id.is_empty()) {
        if ports.len() >= limit {
            break;
        }
        let instance = String::from_utf16_lossy(id);
        let Some(usb) = usb_id(&instance) else {
            continue;
        };
        let mut device = 0u32;
        let terminated = wide(&instance);
        // SAFETY: the ID is NUL-terminated; `device` is a valid output.
        let status = unsafe {
            CM_Locate_DevNodeW(&mut device, terminated.as_ptr(), CM_LOCATE_DEVNODE_NORMAL)
        };
        // Unplugged since the list was read.
        if status == CR_NO_SUCH_DEVNODE {
            continue;
        }
        check("CM_Locate_DevNodeW", status)?;
        // A port without a name cannot be opened.
        let Some(name) = port_name(device)? else {
            continue;
        };
        let serial_number = if usb.interface {
            let mut parent = 0u32;
            // SAFETY: `parent` is a valid output for a located device.
            check("CM_Get_Parent", unsafe {
                CM_Get_Parent(&mut parent, device, 0)
            })?;
            usb_id(&device_id(parent)?).and_then(|p| p.serial_number)
        } else {
            usb.serial_number
        };
        ports.push(ComPort {
            name,
            vid: usb.vid,
            pid: usb.pid,
            serial_number,
            manufacturer: string_property(device, &DEVPKEY_Device_Manufacturer)?,
            product: match string_property(device, &DEVPKEY_Device_BusReportedDeviceDesc)? {
                Some(reported) => Some(reported),
                None => string_property(device, &DEVPKEY_Device_FriendlyName)?,
            },
        });
    }
    Ok(ports)
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[cfg(windows)]
fn check(call: &str, status: u32) -> std::io::Result<()> {
    if status == windows_sys::Win32::Devices::DeviceAndDriverInstallation::CR_SUCCESS {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "{call} failed with CONFIGRET {status}"
        )))
    }
}

/// A located device's instance ID.
#[cfg(windows)]
fn device_id(device: u32) -> std::io::Result<String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::CM_Get_Device_IDW;
    // Device instance IDs are at most 200 characters (MAX_DEVICE_ID_LEN).
    let mut buffer = [0u16; 201];
    // SAFETY: `buffer` is writable for the length passed, which leaves room for the NUL.
    check("CM_Get_Device_IDW", unsafe {
        CM_Get_Device_IDW(device, buffer.as_mut_ptr(), 200, 0)
    })?;
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    Ok(String::from_utf16_lossy(&buffer[..end]))
}

/// A string property of a located device; `None` when the device has none.
#[cfg(windows)]
fn string_property(
    device: u32,
    key: &windows_sys::Win32::Foundation::DEVPROPKEY,
) -> std::io::Result<Option<String>> {
    use windows_sys::Win32::Devices::{
        DeviceAndDriverInstallation::{
            CM_Get_DevNode_PropertyW, CR_BUFFER_SMALL, CR_NO_SUCH_VALUE,
        },
        Properties::DEVPROP_TYPE_STRING,
    };
    let (mut kind, mut size) = (0u32, 0u32);
    // SAFETY: a null buffer of size zero asks for the size the property needs.
    let status = unsafe {
        CM_Get_DevNode_PropertyW(device, key, &mut kind, std::ptr::null_mut(), &mut size, 0)
    };
    if status == CR_NO_SUCH_VALUE {
        return Ok(None);
    }
    if status != CR_BUFFER_SMALL {
        check("CM_Get_DevNode_PropertyW", status)?;
    }
    if kind != DEVPROP_TYPE_STRING {
        return Ok(None);
    }
    let mut buffer = vec![0u8; size as usize];
    // SAFETY: `buffer` is writable for `size` bytes.
    check("CM_Get_DevNode_PropertyW", unsafe {
        CM_Get_DevNode_PropertyW(device, key, &mut kind, buffer.as_mut_ptr(), &mut size, 0)
    })?;
    let units: Vec<u16> = buffer[..size as usize]
        .as_chunks()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|c| *c != 0)
        .collect();
    Ok(Some(String::from_utf16_lossy(&units)))
}

/// The `PortName` value of a located device's hardware key; `None` when it has none.
#[cfg(windows)]
fn port_name(device: u32) -> std::io::Result<Option<String>> {
    use windows_sys::Win32::{
        Devices::DeviceAndDriverInstallation::{
            CM_Open_DevNode_Key, CM_REGISTRY_HARDWARE, CR_NO_SUCH_REGISTRY_KEY,
            RegDisposition_OpenExisting,
        },
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{HKEY, KEY_READ, REG_SZ, RegCloseKey, RegQueryValueExW},
    };
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: `key` is a valid output; the key is closed below.
    let status = unsafe {
        CM_Open_DevNode_Key(
            device,
            KEY_READ,
            0,
            RegDisposition_OpenExisting,
            &mut key,
            CM_REGISTRY_HARDWARE,
        )
    };
    if status == CR_NO_SUCH_REGISTRY_KEY {
        return Ok(None);
    }
    check("CM_Open_DevNode_Key", status)?;
    // Port names are short (COM255); 64 characters bound them.
    let mut buffer = [0u16; 64];
    let (mut kind, mut size) = (0u32, std::mem::size_of_val(&buffer) as u32);
    let value = wide("PortName");
    // SAFETY: `key` is open; `buffer` is writable for `size` bytes.
    let result = unsafe {
        RegQueryValueExW(
            key,
            value.as_ptr(),
            std::ptr::null(),
            &mut kind,
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    // SAFETY: closes the key opened above.
    unsafe { RegCloseKey(key) };
    if result == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if result != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(result as i32));
    }
    if kind != REG_SZ {
        return Ok(None);
    }
    let units = &buffer[..(size as usize / 2).min(buffer.len())];
    let end = units.iter().position(|c| *c == 0).unwrap_or(units.len());
    Ok(Some(String::from_utf16_lossy(&units[..end])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_identities_come_from_usb_and_ftdi_instance_ids_only() {
        assert_eq!(
            usb_id(r"FTDIBUS\VID_0403+PID_6001+EXAMPLE_0001A\0000"),
            Some(UsbId {
                vid: 0x0403,
                pid: 0x6001,
                interface: false,
                serial_number: Some("EXAMPLE_0001A".into())
            })
        );
        assert_eq!(
            usb_id(r"USB\VID_10C4&PID_EA60\0001"),
            Some(UsbId {
                vid: 0x10c4,
                pid: 0xea60,
                interface: false,
                serial_number: Some("0001".into())
            })
        );
        // An interface of a composite device takes its serial number from the parent.
        assert_eq!(
            usb_id(r"USB\VID_303A&PID_1001&MI_00\6&2B5A3E&0&0000"),
            Some(UsbId {
                vid: 0x303a,
                pid: 0x1001,
                interface: true,
                serial_number: None
            })
        );
        // Windows made up the instance part: the device reports no serial number.
        assert_eq!(
            usb_id(r"usb\vid_1a86&pid_55d4\5&12345678&0&4"),
            Some(UsbId {
                vid: 0x1a86,
                pid: 0x55d4,
                interface: false,
                serial_number: None
            })
        );
        assert_eq!(
            usb_id(r"USB\VID_303A&PID_1001\F4:12:FA:12:34:56")
                .and_then(|u| u.serial_number)
                .as_deref(),
            Some("F4:12:FA:12:34:56")
        );
        for other in [
            r"ACPI\PNP0501\0",
            r"BTHENUM\{00001101-0000-1000-8000-00805F9B34FB}_LOCALMFG&0002\7&1",
            r"USB\VID_ZZZZ&PID_6001\1",
            r"USB\PID_6001&VID_0403\1",
            r"FTDIBUS",
        ] {
            assert_eq!(usb_id(other), None, "{other}");
        }
    }
}
