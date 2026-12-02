//! 设备枚举：SetupAPI 枚举 Fastboot 接口，并读取序列号（USB 描述符 → 设备树 → 协议层三级回退）。

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Parent, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW,
};
use windows_sys::core::GUID;

use crate::usb::transport::{is_fastboot_interface, read_serial_via_fastboot, read_serial_via_hub};
use crate::usb::{DEVINST, DEVPKEY_SERIAL, FASTBOOT_ENUM_GUIDS, FASTBOOT_VIDS};

/// 枚举到的 Fastboot 设备信息。
#[derive(Debug, Clone)]
pub struct WinUsbDeviceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: Option<String>,
    /// 设备接口路径（用于 CreateFile / 打开管道）
    pub(crate) device_name: String,
    /// 设备节点实例（用于查询父 hub 端点）
    pub(crate) devinst: DEVINST,
    /// Fastboot 接口编号
    pub(crate) interface_number: u8,
}

/// 从设备接口路径中解析 VID/PID（路径形如 `\\?\usb#vid_18d1&pid_d00d#...`）。
pub(crate) fn parse_vid_pid(path: &str) -> Option<(u16, u16)> {
    let lower = path.to_ascii_lowercase();
    let vid = u16::from_str_radix(lower.split("vid_").nth(1)?.get(..4)?, 16).ok()?;
    // 部分设备的接口路径只带 VID 不带 PID（如华为 `vid_12d1&subclass_42&prot_01#...`），此时
    // PID 视为 0，由调用方按 VID 匹配。
    let pid = lower
        .split("pid_")
        .nth(1)
        .and_then(|s| s.get(..4))
        .and_then(|s| u16::from_str_radix(s, 16).ok())
        .unwrap_or(0);
    Some((vid, pid))
}

/// 读取设备接口路径（SetupAPI 详情缓冲区中 `cbSize` 之后的 WCHAR 字符串）。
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

/// 从接口节点向上遍历设备树，读取 `DEVPKEY_Device_SerialNumber`。
/// 复合 USB 设备的序列号保存在「USB 设备节点」上（而非接口节点），故若接口节点没有该属性就沿
/// 父节点继续查找，无需连接设备即可拿到与原生 fastboot 一致的序列号。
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
            let wlen = (len as usize / 2) - 1; // 去掉末尾 null 终止符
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

/// 枚举给定接口类 `guid` 下的所有设备接口路径及其 `DEVINST`。仅返回已知 Fastboot / Android
/// 厂商（见 [`FASTBOOT_VIDS`]）的接口路径，避免对无关 USB 设备做后续打开尝试。
///
/// 注：本机实测 `DIGCF_ALLCLASSES` + NULL GUID 在 `SetupDiEnumDeviceInterfaces` 首调即返回
/// `ERROR_INVALID_PARAMETER(87)` 且枚不到任何设备，故改用具体接口类 GUID。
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
            "SetupDiGetClassDevsW 失败 (错误码: {})",
            windows_sys::Win32::Foundation::GetLastError()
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
        ) == windows_sys::Win32::Foundation::FALSE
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
        ) == windows_sys::Win32::Foundation::FALSE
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

    let err = windows_sys::Win32::Foundation::GetLastError();
    if err != 259 {
        debug!("SetupDiEnumDeviceInterfaces 结束 (index={index}, err={err})");
    }

    SetupDiDestroyDeviceInfoList(dev_info);
    out
}

/// 校验 `path` 是否为 Fastboot 接口（FF/42/03），读取序列号并加入设备列表。
/// 序列号按「hub 描述符 → 设备树 walk → 协议层 getvar」三级回退。
pub(crate) unsafe fn try_add_fastboot_device(
    devices: &mut Vec<WinUsbDeviceInfo>,
    path: String,
    devinst: DEVINST,
) {
    let (vid, pid) = parse_vid_pid(&path).unwrap_or((0, 0));
    if !is_fastboot_interface(&path) {
        debug!("接口 '{}' 不是 Fastboot 接口，跳过", path);
        return;
    }
    let serial = read_serial_via_hub(vid, pid, devinst)
        .or_else(|| read_serial_walk(devinst))
        .or_else(|| read_serial_via_fastboot(&path));
    debug!(
        "设备接口: '{}' VID={:04X} PID={:04X} 序列号={:?}",
        path, vid, pid, serial
    );
    devices.push(WinUsbDeviceInfo {
        vendor_id: vid,
        product_id: pid,
        serial_number: serial,
        device_name: path,
        devinst,
        interface_number: 0,
    });
}

/// 通过 SetupAPI 枚举所有 Fastboot 设备接口（双路：`ANDROID_USB_CLASS_ID` + `GUID_USB_DEVICE`）。
/// 每条候选都经 `try_add_fastboot_device` 做 FF/42/03 校验；最后按 `(VID, PID, 序列号)` 去重。
pub(crate) unsafe fn find_fastboot_devices() -> Vec<WinUsbDeviceInfo> {
    let mut devices: Vec<WinUsbDeviceInfo> = Vec::new();
    for &guid in FASTBOOT_ENUM_GUIDS {
        for (path, devinst) in collect_interface_paths(guid) {
            try_add_fastboot_device(&mut devices, path, devinst);
        }
    }
    let mut seen = std::collections::HashSet::new();
    devices.retain(|d| seen.insert((d.vendor_id, d.product_id, d.serial_number.clone())));
    devices
}
