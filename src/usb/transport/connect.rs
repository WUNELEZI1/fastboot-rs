//! Opening a Fastboot device: serial strings over USB descriptors and the
//! three-path WinUSB / composite / androidusb.sys connection cascade.

use super::winusb::*;
use super::*;

/// Read raw USB string descriptor bytes (unparsed).
pub(super) unsafe fn read_usb_string_raw(
    hub: HANDLE,
    conn: u32,
    index: u8,
    lang: u16,
) -> Option<Vec<u8>> {
    let req = USB_DESCRIPTOR_REQUEST {
        ConnectionIndex: conn,
        SetupPacket: USB_DESCRIPTOR_REQUEST_0 {
            bmRequest: 0x80,
            bRequest: 0x06,
            wValue: ((USB_STRING_DESCRIPTOR_TYPE as u16) << 8) | index as u16,
            wIndex: lang,
            wLength: 0x0200,
        },
        Data: [0],
    };
    let mut data_buf = vec![0u8; 512];
    let mut ret = 0u32;
    if DeviceIoControl(
        hub,
        IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION,
        &req as *const _ as *const _,
        std::mem::size_of::<USB_DESCRIPTOR_REQUEST>() as u32,
        data_buf.as_mut_ptr() as *mut _,
        data_buf.len() as u32,
        &mut ret,
        std::ptr::null_mut(),
    ) == FALSE
    {
        debug!(
            "read_usb_string_raw index={index} lang={lang} DeviceIoControl FALSE err={}",
            GetLastError()
        );
        return None;
    }
    let desc_start = std::mem::size_of::<USB_DESCRIPTOR_REQUEST>() - 1;
    let need = (desc_start as u32) + 2;
    if ret < need {
        debug!("read_usb_string_raw index={index} lang={lang} ret={ret} (<{need})");
        return None;
    }
    data_buf.truncate(ret as usize);
    let start = desc_start.min(data_buf.len());
    let b_len = data_buf[start] as usize;
    let end = (start + b_len).min(data_buf.len());
    if b_len < 2 || end <= start + 1 {
        debug!("read_usb_string_raw index={index} lang={lang} b_len={b_len} descriptor too short");
        return None;
    }
    Some(data_buf[start..end].to_vec())
}

/// Read a USB string descriptor (serial, etc.) of the given index from the parent hub.
pub(super) unsafe fn read_usb_string(
    hub: HANDLE,
    conn: u32,
    index: u8,
    lang: u16,
) -> Option<String> {
    let data_buf = read_usb_string_raw(hub, conn, index, lang)?;
    let sd = &*(data_buf.as_ptr() as *const USB_STRING_DESCRIPTOR);
    let wlen = (sd.bLength as usize).saturating_sub(2) / 2;
    if wlen == 0 {
        return None;
    }
    let mut s = String::with_capacity(wlen);
    let mut off = 2usize;
    for _ in 0..wlen {
        if off + 2 > data_buf.len() {
            break;
        }
        let w = u16::from_le_bytes([data_buf[off], data_buf[off + 1]]);
        off += 2;
        if w == 0 {
            break;
        }
        s.push(char::from_u32(w as u32).unwrap_or('\u{FFFD}'));
    }
    let s = s.trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Read the iSerialNumber string via the parent hub (the authoritative source used by system fastboot).
pub(crate) unsafe fn read_serial_via_hub(vid: u16, pid: u16, devinst: DEVINST) -> Option<String> {
    let (hub, conn) = find_hub_and_connection(vid, pid, devinst)?;
    let mut desc_buf =
        vec![0u8; std::mem::size_of::<USB_NODE_CONNECTION_INFORMATION_EX>() + 64 * 32];
    let dreq = &mut *(desc_buf.as_mut_ptr() as *mut USB_NODE_CONNECTION_INFORMATION_EX);
    *dreq = std::mem::zeroed();
    dreq.ConnectionIndex = conn;
    let mut ret = 0u32;
    if DeviceIoControl(
        hub,
        IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX,
        desc_buf.as_ptr() as *const _,
        std::mem::size_of::<USB_NODE_CONNECTION_INFORMATION_EX>() as u32,
        desc_buf.as_mut_ptr() as *mut _,
        desc_buf.len() as u32,
        &mut ret,
        std::ptr::null_mut(),
    ) == FALSE
    {
        CloseHandle(hub);
        return None;
    }
    let info = &*(desc_buf.as_ptr() as *const USB_NODE_CONNECTION_INFORMATION_EX);
    let serial_index = info.DeviceDescriptor.iSerialNumber;
    if serial_index == 0 {
        CloseHandle(hub);
        return None;
    }
    let mut langs: Vec<u16> = Vec::new();
    if let Some(raw) = read_usb_string_raw(hub, conn, 0, 0) {
        let n = (raw.len() / 2).saturating_sub(1);
        for i in 0..n {
            let off = 2 + i * 2;
            if off + 2 <= raw.len() {
                let w = u16::from_le_bytes([raw[off], raw[off + 1]]);
                if w != 0 {
                    langs.push(w);
                }
            }
        }
    }
    if langs.is_empty() {
        langs.push(0x0409);
    }
    for extra in [0x0409u16, 0x0804, 0x0411, 0x0000] {
        if !langs.contains(&extra) {
            langs.push(extra);
        }
    }
    for lang in langs {
        if let Some(s) = read_usb_string(hub, conn, serial_index, lang) {
            CloseHandle(hub);
            return Some(s);
        }
    }
    CloseHandle(hub);
    None
}

/// When the descriptor serial is empty (e.g. fastbootd gadget descriptors omit it), fall back to `getvar serialno`.
pub(crate) unsafe fn read_serial_via_fastboot(path: &str) -> Option<String> {
    let (vid, pid) = parse_vid_pid(path).unwrap_or((0, 0));
    let (mut client, _) = open_winusb_path(path, vid, pid)?;
    let result = client
        .get_var("serialno")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    client.close();
    result
}

/// Connect by enumerating all interfaces: on composite devices (MediaTek, etc.) the parent interface is
/// usbccgp, not WinUSB; the real interface is an `MI_xx` child. Only standard fastboot interfaces (FF/42/03) are returned.
pub(super) unsafe fn try_connect_winusb_all(
    vid: u16,
    pid: u16,
    skip: Option<&str>,
) -> Option<FastbootClient> {
    let mut canonical: Option<FastbootClient> = None;
    for &guid in FASTBOOT_ENUM_GUIDS {
        let dev_info = SetupDiGetClassDevsW(
            guid as *const GUID,
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        );
        if dev_info == -1 {
            continue;
        }

        let mut index = 0u32;
        while canonical.is_none() {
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
            if SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                detail,
                req,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) == FALSE
            {
                continue;
            }
            let path = read_interface_path(detail);
            if let Some(skip_path) = skip {
                if path.eq_ignore_ascii_case(skip_path) {
                    continue;
                }
            }
            let (dvid, dpid) = parse_vid_pid(&path).unwrap_or((0, 0));
            if dvid != vid || (pid != 0 && dpid != 0 && dpid != pid) {
                continue;
            }
            debug!("[enum] interface path matching VID/PID: {}", path);
            if let Some((client, true)) = open_winusb_path(&path, dvid, dpid) {
                canonical = Some(client);
            }
        }
        SetupDiDestroyDeviceInfoList(dev_info);
    }
    canonical
}

/// Connection fallback chain for a device interface:
///   1. bare `ANDROID_USB_CLASS_ID` interface (WinUSB) -> 2. enumerate interfaces for a WinUSB child (composite) ->
///   3. androidusb.sys composite pipe path `\\PIPE_<NN>` (last resort).
pub(crate) unsafe fn connect_device(info: &FastbootDeviceInfo) -> Result<FastbootClient> {
    debug!(
        "trying the bare ANDROID_USB_CLASS_ID interface: {}",
        info.device_name
    );
    if let Some((client, true)) =
        open_winusb_path(&info.device_name, info.vendor_id, info.product_id)
    {
        return Ok(client);
    }

    debug!(
        "bare ANDROID interface unavailable (not WinUSB); enumerating interfaces for a WinUSB child (VID={:04X} PID={:04X})",
        info.vendor_id, info.product_id
    );
    if let Some(client) =
        try_connect_winusb_all(info.vendor_id, info.product_id, Some(&info.device_name))
    {
        return Ok(client);
    }

    debug!("trying the androidusb.sys composite pipe path");
    if let Ok((out_index, in_index)) =
        discover_endpoints(info.vendor_id, info.product_id, info.devinst)
    {
        if let Ok(read_pipe) = open_pipe(&info.device_name, in_index) {
            if let Ok(write_pipe) = open_pipe(&info.device_name, out_index) {
                return Ok(FastbootClient {
                    transport: Transport::Composite {
                        interface: INVALID_HANDLE_VALUE,
                        read_pipe,
                        write_pipe,
                    },
                    max_out: 1024 * 1024,
                    max_in: 1024 * 1024,
                    max_download: None,
                    vid: info.vendor_id,
                    pid: info.product_id,
                });
            }
            CloseHandle(read_pipe);
        }
    }

    bail!(
        "cannot open the Fastboot device interface: the device was found but all three open paths (bare ANDROID / WinUSB child / androidusb.sys pipe) failed.\n\
     Common causes:\n\
       1) the device is not in Fastboot mode;\n\
       2) the WinUSB driver is not ready yet (wait a few seconds after replug/reboot);\n\
       3) the interface is held by another program (native fastboot, ADB, a flashing tool)."
    )
}
