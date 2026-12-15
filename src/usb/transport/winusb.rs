//! Low-level WinUSB / androidusb.sys discovery: pipe queries, interface probing
//! and hub/endpoint lookup.

use super::*;

// ==================== connection implementation ====================

/// Query the bulk read/write pipes of a WinUSB interface (by index).
pub(super) unsafe fn query_pipes(handle: WINUSB_INTERFACE_HANDLE, iface: u8) -> Option<(u8, u8)> {
    let mut if_desc: USB_INTERFACE_DESCRIPTOR = std::mem::zeroed();
    if WinUsb_QueryInterfaceSettings(handle, iface, &mut if_desc) != TRUE {
        return None;
    }
    let mut read_pipe: u8 = 0;
    let mut write_pipe: u8 = 0;
    for i in 0..if_desc.bNumEndpoints {
        let mut pipe: WINUSB_PIPE_INFORMATION = std::mem::zeroed();
        if WinUsb_QueryPipe(handle, iface, i, &mut pipe) == TRUE {
            if pipe.PipeId & 0x80 != 0 {
                read_pipe = pipe.PipeId;
            } else {
                write_pipe = pipe.PipeId;
            }
        }
    }
    if read_pipe != 0 && write_pipe != 0 {
        Some((read_pipe, write_pipe))
    } else {
        None
    }
}

/// Whether a WinUSB interface (by index) is an Android Fastboot vendor interface: class=0xFF,
/// subclass=0x42, protocol=0x03.
pub(super) unsafe fn iface_is_fastboot(handle: WINUSB_INTERFACE_HANDLE, iface: u8) -> bool {
    let mut if_desc: USB_INTERFACE_DESCRIPTOR = std::mem::zeroed();
    if WinUsb_QueryInterfaceSettings(handle, iface, &mut if_desc) != TRUE {
        return false;
    }
    if_desc.bInterfaceClass == 0xFF
        && if_desc.bInterfaceSubClass == 0x42
        && if_desc.bInterfaceProtocol == 0x03
}

/// Whether a device interface path is a real Fastboot interface (FF/42/03). True only when a standard
/// fastboot interface is confirmed; any open/init failure returns false so enumeration filters it out (e.g. ADB).
pub(crate) unsafe fn is_fastboot_interface(path: &str) -> bool {
    let pw: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    // Right after entering Fastboot or replugging, the WinUSB driver may not be bound yet and CreateFile
    // briefly returns ACCESS_DENIED(5); retries smooth over the transient state.
    let mut h = INVALID_HANDLE_VALUE;
    let mut last_err = 0u32;
    for _ in 0..4 {
        h = CreateFileW(
            pw.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        );
        if h != INVALID_HANDLE_VALUE {
            break;
        }
        last_err = GetLastError();
        if last_err != 5 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
    if h == INVALID_HANDLE_VALUE {
        debug!(
            "is_fastboot_interface: CreateFile failed (error code {})",
            last_err
        );
        return false;
    }

    let mut winusb_handle: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
    if WinUsb_Initialize(h, &mut winusb_handle) != TRUE {
        CloseHandle(h);
        return false;
    }

    let mut is_fb = iface_is_fastboot(winusb_handle, 0);
    if !is_fb {
        for iface in 1u8..=15 {
            let mut assoc: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
            if WinUsb_GetAssociatedInterface(winusb_handle, iface, &mut assoc) == TRUE {
                if iface_is_fastboot(assoc, 0) {
                    is_fb = true;
                    WinUsb_Free(assoc);
                    break;
                }
                WinUsb_Free(assoc);
            }
        }
    }

    WinUsb_Free(winusb_handle);
    CloseHandle(h);
    is_fb
}

/// Build a WinUSB client.
pub(super) unsafe fn make_winusb_client(
    interface: HANDLE,
    handle: WINUSB_INTERFACE_HANDLE,
    read_pipe: u8,
    write_pipe: u8,
    vid: u16,
    pid: u16,
) -> FastbootClient {
    FastbootClient {
        transport: Transport::WinUsb {
            interface,
            handle,
            read_pipe,
            write_pipe,
        },
        max_out: 1024 * 1024,
        max_in: 1024 * 1024,
        max_download: None,
        vid,
        pid,
    }
}

/// Set the WinUSB read-pipe transfer timeout so reads never block after an offline command.
pub(super) unsafe fn set_winusb_read_timeout(handle: WINUSB_INTERFACE_HANDLE, read_pipe: u8) {
    let t = READ_TIMEOUT_MS;
    WinUsb_SetPipePolicy(
        handle,
        read_pipe,
        PIPE_TRANSFER_TIMEOUT,
        std::mem::size_of::<u32>() as u32,
        &t as *const u32 as *const std::ffi::c_void,
    );
}

/// Open a device interface path via WinUSB, returning `(client, is_standard_fastboot)`.
pub(super) unsafe fn open_winusb_path(
    path: &str,
    vid: u16,
    pid: u16,
) -> Option<(FastbootClient, bool)> {
    let pw: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    let mut h = INVALID_HANDLE_VALUE;
    let mut last_err = 0u32;
    for _ in 0..4 {
        h = CreateFileW(
            pw.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        );
        if h != INVALID_HANDLE_VALUE {
            break;
        }
        last_err = GetLastError();
        if last_err != 5 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
    if h == INVALID_HANDLE_VALUE {
        debug!("CreateFile failed (error code {})", last_err);
        return None;
    }

    let mut winusb_handle: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
    if WinUsb_Initialize(h, &mut winusb_handle) != TRUE {
        let e = GetLastError();
        debug!("WinUsb_Initialize failed (error code {e}); the path may not be backed by WinUSB");
        CloseHandle(h);
        return None;
    }

    if let Some((read_pipe, write_pipe)) = query_pipes(winusb_handle, 0) {
        let canonical = iface_is_fastboot(winusb_handle, 0);
        debug!(
            "WinUSB interface 0 connected (r=0x{:02X} w=0x{:02X}, fastboot={})",
            read_pipe, write_pipe, canonical
        );
        set_winusb_read_timeout(winusb_handle, read_pipe);
        return Some((
            make_winusb_client(h, winusb_handle, read_pipe, write_pipe, vid, pid),
            canonical,
        ));
    }

    debug!("interface 0 has no usable pipes; trying associated interfaces");
    for iface in 1u8..=15 {
        let mut assoc: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
        if WinUsb_GetAssociatedInterface(winusb_handle, iface, &mut assoc) == TRUE {
            if let Some((read_pipe, write_pipe)) = query_pipes(assoc, 0) {
                let canonical = iface_is_fastboot(assoc, 0);
                debug!(
                    "WinUSB associated interface {} connected (r=0x{:02X} w=0x{:02X}, fastboot={})",
                    iface, read_pipe, write_pipe, canonical
                );
                set_winusb_read_timeout(assoc, read_pipe);
                return Some((
                    make_winusb_client(h, assoc, read_pipe, write_pipe, vid, pid),
                    canonical,
                ));
            }
            WinUsb_Free(assoc);
        }
    }

    debug!("no usable bulk pipes found on any interface");
    WinUsb_Free(winusb_handle);
    CloseHandle(h);
    None
}

/// Open the parent hub device (for querying endpoint descriptors).
pub(super) unsafe fn open_parent_hub(parent_devinst: DEVINST) -> Option<HANDLE> {
    let hub_dev_info = SetupDiGetClassDevsW(
        &GUID_USB_HUB as *const GUID,
        std::ptr::null(),
        std::ptr::null_mut(),
        DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
    );
    if hub_dev_info == -1 {
        return None;
    }
    let mut idx = 0u32;
    let mut result = None;
    loop {
        let mut hif: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
        hif.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        if SetupDiEnumDeviceInterfaces(
            hub_dev_info,
            std::ptr::null(),
            &GUID_USB_HUB as *const GUID,
            idx,
            &mut hif,
        ) == FALSE
        {
            break;
        }
        idx += 1;

        let mut req = 0u32;
        SetupDiGetDeviceInterfaceDetailW(
            hub_dev_info,
            &hif,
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
        let mut hdev: SP_DEVINFO_DATA = std::mem::zeroed();
        hdev.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;

        if SetupDiGetDeviceInterfaceDetailW(
            hub_dev_info,
            &hif,
            detail,
            req,
            std::ptr::null_mut(),
            &mut hdev,
        ) == FALSE
        {
            continue;
        }

        if hdev.DevInst != parent_devinst {
            continue;
        }
        let path = read_interface_path(detail);
        let pw: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let h = CreateFileW(
            pw.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if h != INVALID_HANDLE_VALUE {
            result = Some(h);
            break;
        }
    }
    SetupDiDestroyDeviceInfoList(hub_dev_info);
    result
}

/// Walk up the device tree to the USB hub and locate the matching connection (VID/PID), returning `(hub, port)`.
pub(super) unsafe fn find_hub_and_connection(
    vid: u16,
    pid: u16,
    devinst: DEVINST,
) -> Option<(HANDLE, u32)> {
    let mut cur = devinst;
    let mut hub: Option<HANDLE> = None;
    for _ in 0..6 {
        if let Some(h) = open_parent_hub(cur) {
            hub = Some(h);
            break;
        }
        let mut parent: DEVINST = 0;
        if CM_Get_Parent(&mut parent, cur, 0) != 0 {
            break;
        }
        cur = parent;
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    let hub = hub?;
    let mut conn = 0u32;
    let mut buf = vec![0u8; std::mem::size_of::<USB_NODE_CONNECTION_INFORMATION_EX>() + 64 * 32];
    for c in 1..=32u32 {
        let req = &mut *(buf.as_mut_ptr() as *mut USB_NODE_CONNECTION_INFORMATION_EX);
        *req = std::mem::zeroed();
        req.ConnectionIndex = c;
        let mut ret = 0u32;
        if DeviceIoControl(
            hub,
            IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX,
            buf.as_ptr() as *const _,
            std::mem::size_of::<USB_NODE_CONNECTION_INFORMATION_EX>() as u32,
            buf.as_mut_ptr() as *mut _,
            buf.len() as u32,
            &mut ret,
            std::ptr::null_mut(),
        ) == FALSE
        {
            continue;
        }
        let info = &*(buf.as_ptr() as *const USB_NODE_CONNECTION_INFORMATION_EX);
        if info.ConnectionStatus as u32 == USB_CONNECTION_STATUS_CONNECTED
            && info.DeviceDescriptor.idVendor == vid
            && (pid == 0 || info.DeviceDescriptor.idProduct == pid)
        {
            conn = c;
            break;
        }
    }
    if conn == 0 {
        CloseHandle(hub);
        return None;
    }
    Some((hub, conn))
}

/// Discover bulk IN/OUT endpoint numbers via the parent hub (androidusb.sys names pipes PIPE_<NN>).
pub(super) unsafe fn discover_endpoints(vid: u16, pid: u16, devinst: DEVINST) -> Result<(u8, u8)> {
    let (hub, conn) = find_hub_and_connection(vid, pid, devinst).ok_or_else(|| {
        anyhow!("cannot open device parent hub (device may be rebooting or USB state unstable; retry later)")
    })?;

    let req = USB_DESCRIPTOR_REQUEST {
        ConnectionIndex: conn,
        SetupPacket: USB_DESCRIPTOR_REQUEST_0 {
            bmRequest: 0x80,
            bRequest: 0x06,
            wValue: (USB_CONFIGURATION_DESCRIPTOR_TYPE as u16) << 8,
            wIndex: 0,
            wLength: 0x0200,
        },
        Data: [0],
    };
    let mut data_buf = vec![0u8; 4096];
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
        CloseHandle(hub);
        bail!(
            "failed to read configuration descriptor: error code {}",
            GetLastError()
        );
    }
    CloseHandle(hub);

    let desc_start = std::mem::size_of::<USB_DESCRIPTOR_REQUEST>() - 1;
    let data = &data_buf[desc_start.min(data_buf.len())..];
    let mut pos = 0usize;
    let mut in_fastboot = false;
    let mut out_index: i32 = -1;
    let mut in_index: i32 = -1;
    let mut ep_index: u8 = 0;
    while pos + 2 <= data.len() {
        let b_len = data[pos] as usize;
        let b_type = data[pos + 1] as u32;
        if b_len == 0 {
            break;
        }
        match b_type {
            USB_INTERFACE_DESCRIPTOR_TYPE => {
                let class = data[pos + 5];
                let sub = data[pos + 6];
                let proto = data[pos + 7];
                in_fastboot = class == 0xFF && sub == 0x42 && proto == 0x03;
                ep_index = 0;
            }
            USB_ENDPOINT_DESCRIPTOR_TYPE => {
                if in_fastboot {
                    let ep = data[pos + 2];
                    let attrs = data[pos + 3];
                    if attrs & 0x03 == ENDPOINT_TRANSFER_TYPE_BULK {
                        if ep & 0x80 != 0 {
                            in_index = ep_index as i32;
                        } else {
                            out_index = ep_index as i32;
                        }
                    }
                }
                ep_index += 1;
            }
            _ => {}
        }
        pos += b_len;
    }
    if out_index < 0 || in_index < 0 {
        bail!("fastboot bulk endpoints not found (out={out_index} in={in_index})");
    }
    Ok((out_index as u8, in_index as u8))
}

/// Open a bulk endpoint pipe: `<iface>\PIPE_<NN>` (androidusb.sys names pipes by endpoint number).
pub(super) unsafe fn open_pipe(device_name: &str, endpoint_index: u8) -> Result<HANDLE> {
    let base = format!("{}\\PIPE_", device_name);
    let candidates = [
        format!("{}{:02}", base, endpoint_index),
        format!("{}{}", base, endpoint_index),
        format!("{}{:02X}", base, endpoint_index),
    ];
    let mut last_err = 0u32;
    for path in &candidates {
        let pw: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let h = CreateFileW(
            pw.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if h != INVALID_HANDLE_VALUE {
            return Ok(h);
        }
        last_err = GetLastError();
    }
    bail!("cannot open endpoint pipes (error code {})", last_err)
}
