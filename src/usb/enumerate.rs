//! Device enumeration: SetupAPI lists Fastboot interfaces and reads serials (descriptor -> device tree -> protocol fallback).

use crate::winapi::{
    CM_Get_DevNode_PropertyW, CM_Get_Parent, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, FALSE, GUID,
    GetLastError, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW,
};

use crate::usb::transport::{is_fastboot_interface, read_serial_via_fastboot, read_serial_via_hub};
use crate::usb::{DEVINST, DEVPKEY_SERIAL, FASTBOOT_ENUM_GUIDS, FASTBOOT_VIDS};

/// Enumerated Fastboot device information.
#[derive(Debug, Clone)]
pub struct FastbootDeviceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: Option<String>,
    /// Device interface path (for CreateFile / opening pipes)
    pub(crate) device_name: String,
    /// Device node instance (for querying parent hub endpoints)
    pub(crate) devinst: DEVINST,
    /// Fastboot interface number
    pub(crate) interface_number: u8,
}

/// Parse VID/PID from an interface path (e.g. `\\?\usb#vid_18d1&pid_d00d#...`).
pub(crate) fn parse_vid_pid(path: &str) -> Option<(u16, u16)> {
    let lower = path.to_ascii_lowercase();
    let vid = u16::from_str_radix(lower.split("vid_").nth(1)?.get(..4)?, 16).ok()?;
    // Some paths carry only a VID (e.g. Huawei `vid_12d1&subclass_42&prot_01#...`); then
    // PID is 0 and the caller matches on VID.
    let pid = lower
        .split("pid_")
        .nth(1)
        .and_then(|s| s.get(..4))
        .and_then(|s| u16::from_str_radix(s, 16).ok())
        .unwrap_or(0);
    Some((vid, pid))
}

/// Read the interface path (the WCHAR string after `cbSize` in the SetupAPI detail buffer).
pub(crate) unsafe fn read_interface_path(
    detail: *const SP_DEVICE_INTERFACE_DETAIL_DATA_W,
) -> String {
    let p = (detail as *const u8).add(4) as *const u16;
    let mut len = 0usize;
    while std::ptr::read_unaligned(p.add(len)) != 0 {
        len += 1;
    }
    let w: Vec<u16> = std::slice::from_raw_parts(p, len + 1).to_vec();
    String::from_utf16_lossy(&w[..len])
}

/// Walk up from the interface node to read `DEVPKEY_Device_SerialNumber`.
/// Composite USB serials live on the USB device node (not the interface node), so when the interface
/// lacks it we continue to parents, matching native fastboot without connecting.
pub(crate) unsafe fn read_serial_walk(mut devinst: DEVINST) -> Option<String> {
    for _ in 0..8 {
        let mut buf = vec![0u16; 256];
        let mut len: u32 = (buf.len() * 2) as u32;
        let mut prop_type: u32 = 0;
        // CR_SUCCESS == 0
        let ret = CM_Get_DevNode_PropertyW(
            devinst,
            &DEVPKEY_SERIAL,
            &mut prop_type,
            buf.as_mut_ptr() as *mut u8,
            &mut len,
            0,
        );
        if ret == 0 && len >= 2 {
            let wlen = (len as usize / 2) - 1; // strip the trailing NUL
            let s = String::from_utf16_lossy(&buf[..wlen]).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
        let mut parent: DEVINST = 0;
        if CM_Get_Parent(&mut parent, devinst, 0) != 0 {
            break;
        }
        devinst = parent;
    }
    None
}

/// Enumerate interface paths and `DEVINST` under interface class `guid`. Only known Fastboot / Android
/// vendors (see [`FASTBOOT_VIDS`]) are returned, avoiding opens against unrelated devices.
///
/// Note: `DIGCF_ALLCLASSES` with a NULL GUID made the first `SetupDiEnumDeviceInterfaces` call return
/// `ERROR_INVALID_PARAMETER(87)` with zero devices, so a concrete interface-class GUID is used.
pub(crate) unsafe fn collect_interface_paths(guid: &GUID) -> Vec<(String, DEVINST)> {
    let mut out: Vec<(String, DEVINST)> = Vec::new();
    let flags = DIGCF_PRESENT | DIGCF_DEVICEINTERFACE;
    let dev_info = SetupDiGetClassDevsW(
        guid as *const GUID,
        std::ptr::null(),
        std::ptr::null_mut(),
        flags,
    );
    if dev_info == -1 {
        debug!(
            "SetupDiGetClassDevsW failed (error code: {})",
            GetLastError()
        );
        return out;
    }

    let mut index = 0u32;
    loop {
        let mut iface_data: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
        iface_data.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        if SetupDiEnumDeviceInterfaces(
            dev_info,
            std::ptr::null(),
            guid as *const GUID,
            index,
            &mut iface_data,
        ) == FALSE
        {
            break;
        }
        index += 1;

        let mut req: u32 = 0;
        SetupDiGetDeviceInterfaceDetailW(
            dev_info,
            &iface_data,
            std::ptr::null_mut(),
            0,
            &mut req,
            std::ptr::null_mut(),
        );
        if req == 0 {
            continue;
        }

        let mut detail_buf = vec![0u8; req as usize];
        let detail = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
        let mut devinfo_data: SP_DEVINFO_DATA = std::mem::zeroed();
        devinfo_data.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;

        if SetupDiGetDeviceInterfaceDetailW(
            dev_info,
            &iface_data,
            detail,
            req,
            std::ptr::null_mut(),
            &mut devinfo_data,
        ) == FALSE
        {
            continue;
        }

        let path = read_interface_path(detail);
        let (vid, _) = parse_vid_pid(&path).unwrap_or((0, 0));
        if vid == 0 || !FASTBOOT_VIDS.contains(&vid) {
            continue;
        }
        out.push((path, devinfo_data.DevInst));
    }

    let err = GetLastError();
    if err != 259 {
        debug!("SetupDiEnumDeviceInterfaces finished (index={index}, err={err})");
    }

    SetupDiDestroyDeviceInfoList(dev_info);
    out
}

/// Validate that `path` is a Fastboot interface (FF/42/03), read its serial and add it to the list.
/// Serials fall back through "hub descriptor -> device tree walk -> protocol getvar".
pub(crate) unsafe fn try_add_fastboot_device(
    devices: &mut Vec<FastbootDeviceInfo>,
    path: String,
    devinst: DEVINST,
) {
    let (vid, pid) = parse_vid_pid(&path).unwrap_or((0, 0));
    if !is_fastboot_interface(&path) {
        debug!("interface '{}' is not a Fastboot interface; skipping", path);
        return;
    }
    let serial = read_serial_via_hub(vid, pid, devinst)
        .or_else(|| read_serial_walk(devinst))
        .or_else(|| read_serial_via_fastboot(&path));
    debug!(
        "device interface: '{}' VID={:04X} PID={:04X} serial={:?}",
        path, vid, pid, serial
    );
    devices.push(FastbootDeviceInfo {
        vendor_id: vid,
        product_id: pid,
        serial_number: serial,
        device_name: path,
        devinst,
        interface_number: 0,
    });
}

/// Enumerate all Fastboot interfaces via SetupAPI (two paths: `ANDROID_USB_CLASS_ID` + `GUID_USB_DEVICE`).
/// Each candidate passes the FF/42/03 check in `try_add_fastboot_device`; duplicates are removed by (VID, PID, serial).
pub(crate) unsafe fn find_fastboot_devices() -> Vec<FastbootDeviceInfo> {
    let mut devices: Vec<FastbootDeviceInfo> = Vec::new();
    for &guid in FASTBOOT_ENUM_GUIDS {
        for (path, devinst) in collect_interface_paths(guid) {
            try_add_fastboot_device(&mut devices, path, devinst);
        }
    }
    let mut seen = std::collections::HashSet::new();
    devices.retain(|d| seen.insert((d.vendor_id, d.product_id, d.serial_number.clone())));
    devices
}
