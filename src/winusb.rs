//! 纯 Rust Windows USB 后端（无 AdbWinApi.dll 依赖）
//!
//! 枚举：SetupAPI 枚举 ANDROID_USB_CLASS_ID 设备接口，拿到设备接口路径。
//! 传输：
//!   - androidusb.sys 设备（如本机 Google fastboot）：用 CreateFile 打开接口与批量
//!     管道，ReadFile/WriteFile 收发；端点地址通过父 hub 的描述符查询得到。
//!   - WinUSB 设备：用系统自带的 winusb.dll 的 WinUsb_* API（零额外文件）。
//!
//! 这样发布时只需一个 fastboot-rs.exe，无需附带任何 DLL。

#![allow(non_snake_case, non_upper_case_globals, dead_code, unsafe_op_in_unsafe_fn)]
#![allow(clippy::upper_case_acronyms, clippy::collapsible_if)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crate::error::Result;
use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Parent, SetupDiDestroyDeviceInfoList,
    SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
};
use windows_sys::Win32::Devices::Usb::{
    GUID_DEVINTERFACE_USB_HUB,
    IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION,
    IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX,     USB_CONFIGURATION_DESCRIPTOR_TYPE,
    USB_DESCRIPTOR_REQUEST, USB_DESCRIPTOR_REQUEST_0, USB_INTERFACE_DESCRIPTOR,
    USB_INTERFACE_DESCRIPTOR_TYPE, USB_ENDPOINT_DESCRIPTOR_TYPE, USB_NODE_CONNECTION_INFORMATION_EX,
    USB_STRING_DESCRIPTOR, USB_STRING_DESCRIPTOR_TYPE, WINUSB_INTERFACE_HANDLE,
    WINUSB_PIPE_INFORMATION, WinUsb_Free, WinUsb_GetAssociatedInterface, WinUsb_Initialize,
    WinUsb_QueryInterfaceSettings, WinUsb_QueryPipe, WinUsb_ReadPipe, WinUsb_SetPipePolicy,
    WinUsb_WritePipe,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, DEVPROPKEY, FALSE, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, TRUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, ReadFile, WriteFile, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

// ==================== 调试开关 ====================

/// 全局调试开关：开启后输出诊断信息（对应命令行 --debug）
static DEBUG: AtomicBool = AtomicBool::new(false);

/// 设置调试开关
pub fn set_debug(on: bool) {
    DEBUG.store(on, Ordering::SeqCst);
}

/// 读取调试开关（仅影响诊断/提示输出，不影响 stdout 的 fastboot 风格输出）
pub fn is_debug() -> bool {
    DEBUG.load(Ordering::SeqCst)
}

/// 调试日志（仅在 --debug 时输出到 stderr，不影响 stdout 的 fastboot 风格输出）
macro_rules! debug {
    ($($arg:tt)*) => {
        if DEBUG.load(Ordering::SeqCst) {
            eprintln!("[调试] {}", format_args!($($arg)*));
        }
    };
}

/// 设备节点实例句柄。windows-sys 0.61 未导出该类型；cfgmgr32 中其实质为 u32。
type DEVINST = u32;

/// 判断错误是否为「端点读超时」（错误码 121 / ERROR_SEM_TIMEOUT）。
/// 设备处理重操作（erase 大分区等）期间可能长时间不响应 bulk IN，此时 WinUSB 返回 121；
/// [`read_raw`] 据此对这类瞬态超时做有限重试。
fn is_sem_timeout(e: &crate::error::Error) -> bool {
    e.to_string().contains("错误码 121")
}

// ==================== GUIDs ====================

/// ANDROID_USB_CLASS_ID
/// {F72FE0D4-CBCB-407d-8814-9ED673D0DD6B}
const ANDROID_USB_CLASS_ID: GUID = GUID {
    data1: 0xF72FE0D4,
    data2: 0xCBCB,
    data3: 0x407d,
    data4: [0x88, 0x14, 0x9E, 0xD6, 0x73, 0xD0, 0xDD, 0x6B],
};

/// GUID_DEVINTERFACE_USB_DEVICE
/// {A5DCBF10-6530-11D2-901F-00C04FB951ED}
/// 所有 USB 设备接口（含复合设备的 `MI_xx` 子接口）都注册在该 GUID 下；这是 libusb 在 Windows
/// 上枚举 USB 设备接口所用的 GUID。本机 fastbootd 的 `18D1:4EE0` 未挂在 `ANDROID_USB_CLASS_ID`
/// 下、仅在此 GUID 可见，故用它替代「`DIGCF_ALLCLASSES` + NULL GUID」全接口枚举。
/// ⚠️ 实测 `DIGCF_ALLCLASSES` + NULL GUID 在本机 `SetupDiEnumDeviceInterfaces` 首调即返回
/// ERROR_INVALID_PARAMETER(87)，一个设备都枚举不到，是此前 `reboot fastboot` 轮询看不见
/// fastbootd 而超时的真正根因，已彻底弃用该组合。
const GUID_DEVINTERFACE_USB_DEVICE: GUID = GUID {
    data1: 0xA5DCBF10,
    data2: 0x6530,
    data3: 0x11D2,
    data4: [0x90, 0x1F, 0x00, 0xC0, 0x4F, 0xB9, 0x51, 0xED],
};

/// 枚举 Fastboot 设备接口时使用的接口类 GUID 列表（双路，均不用 ALLCLASSES）：
/// - `ANDROID_USB_CLASS_ID`：直接注册在该 class 下的接口（如本机 LK bootloader 0E8D:201C）。
/// - `GUID_DEVINTERFACE_USB_DEVICE`：所有 USB 设备接口（含复合设备 `MI_xx` 子接口）都在其下，
///   覆盖 `18D1:4EE0` 等未挂在 Android class 下的 fastbootd 接口。
const FASTBOOT_ENUM_GUIDS: &[&GUID] = &[&ANDROID_USB_CLASS_ID, &GUID_DEVINTERFACE_USB_DEVICE];

// USB 描述符属性常量
const ENDPOINT_TRANSFER_TYPE_BULK: u8 = 0x02;
/// USB_CONNECTION_STATUS::DeviceConnected
const USB_CONNECTION_STATUS_CONNECTED: u32 = 1;

/// IN（读）管道传输超时（毫秒）。用于离线命令（reboot/continue/powerdown）后设备直接断开、
/// 不回 OKAY 时，避免 `read_raw` 的阻塞 `ReadFile`/`WinUsb_ReadPipe` 无限挂起（典型：fastbootd
/// 用户态守护进程收到 `reboot` 后直接重启、不回包，导致进程卡在读取直到手动 Ctrl+C）。
/// 合法响应都是毫秒级到达，2s 超时不会影响正常协议交互。
const READ_TIMEOUT_MS: u32 = 2000;
/// WINUSB 管道策略：传输超时（windows-sys 可能未导出该常量，按 usbioctl.h 取值 0x03）。
const PIPE_TRANSFER_TIMEOUT: u32 = 0x03;

/// DEVPKEY_Device_SerialNumber —— Windows 设备序列号（注册表属性，字符串类型）。
/// 注意：它**不是** CM_DRP_* 注册表属性。CM_DRP_SERIAL=0x0F 实际对应
/// CM_DRP_PHYSICAL_DEVICE_OBJECT_NAME（会返回 `\Device\USBPDO-xx` 设备对象路径，
/// 而非序列号）。该 DEVPROPKEY 的 GUID 为 {a45c254e-df1c-4efd-8020-67d146a850e0}，
/// pid = 19（0x13）；pid = 16 是 DEVPKEY_Device_PDOName（PDO 路径），切勿混淆。
const DEVPKEY_Device_SerialNumber: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID {
        data1: 0xa45c254e,
        data2: 0xdf1c,
        data3: 0x4efd,
        data4: [0x80, 0x20, 0x67, 0xd1, 0x46, 0xa8, 0x50, 0xe0],
    },
    pid: 19,
};

// ==================== 设备信息 ====================

/// 枚举到的 Fastboot 设备信息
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

// ==================== 传输后端 ====================

enum Transport {
    /// androidusb.sys 复合接口：接口句柄 + 批量读写管道句柄
    Composite {
        interface: HANDLE,
        read_pipe: HANDLE,
        write_pipe: HANDLE,
    },
    /// WinUSB 设备：接口句柄 + WinUSB 句柄 + 管道 ID
    WinUsb {
        interface: HANDLE,
        handle: WINUSB_INTERFACE_HANDLE,
        read_pipe: u8,
        write_pipe: u8,
    },
}

unsafe impl Send for Transport {}
unsafe impl Sync for Transport {}

impl Drop for Transport {
    fn drop(&mut self) {
        unsafe {
            match self {
                Transport::Composite {
                    interface,
                    read_pipe,
                    write_pipe,
                } => {
                    if *read_pipe != INVALID_HANDLE_VALUE {
                        CloseHandle(*read_pipe);
                    }
                    if *write_pipe != INVALID_HANDLE_VALUE {
                        CloseHandle(*write_pipe);
                    }
                    if *interface != INVALID_HANDLE_VALUE {
                        CloseHandle(*interface);
                    }
                }
                Transport::WinUsb {
                    interface,
                    handle,
                    ..
                } => {
                    WinUsb_Free(*handle);
                    if *interface != INVALID_HANDLE_VALUE {
                        CloseHandle(*interface);
                    }
                }
            }
        }
    }
}

// ==================== 枚举辅助函数 ====================

/// 从设备接口路径中解析 VID/PID（路径形如 \\?\usb#vid_18d1&pid_d00d#...）
fn parse_vid_pid(path: &str) -> Option<(u16, u16)> {
    let lower = path.to_ascii_lowercase();
    let vid = u16::from_str_radix(lower.split("vid_").nth(1)?.get(..4)?, 16).ok()?;
    // 部分设备的接口路径只带 VID 不带 PID（如华为 fastboot 接口
    // `vid_12d1&subclass_42&prot_01#...`），此时 PID 视为 0，由调用方按 VID 匹配。
    let pid = lower
        .split("pid_")
        .nth(1)
        .and_then(|s| s.get(..4))
        .and_then(|s| u16::from_str_radix(s, 16).ok())
        .unwrap_or(0);
    Some((vid, pid))
}

/// 读取设备接口路径（SetupAPI 详情缓冲区中 cbSize 之后的 WCHAR 字符串）
unsafe fn read_interface_path(detail: *const SP_DEVICE_INTERFACE_DETAIL_DATA_W) -> String {
    let p = (detail as *const u8).add(4) as *const u16;
    let mut len = 0usize;
    while std::ptr::read_unaligned(p.add(len)) != 0 {
        len += 1;
    }
    let w: Vec<u16> = std::slice::from_raw_parts(p, len + 1).to_vec();
    String::from_utf16_lossy(&w[..len])
}

// 注：早期实现曾在此手搓 `&MI_xx` 复合子接口路径，但复合设备的子接口实例后缀与父接口
// 不同，手搓路径会得到 ERROR_FILE_NOT_FOUND(2)。正确做法是 `try_connect_winusb_all` 枚举
// 全部设备接口、由系统给出真实子接口路径，故 `derive_composite_paths` 已移除。

/// 打开父 hub 设备（用于查询端点描述符）
unsafe fn open_parent_hub(parent_devinst: DEVINST) -> Option<HANDLE> {
    let hub_dev_info = SetupDiGetClassDevsW(
        &GUID_DEVINTERFACE_USB_HUB as *const GUID,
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
            &GUID_DEVINTERFACE_USB_HUB as *const GUID,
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

/// 向上遍历设备树找到 USB hub 并定位匹配的 USB 连接（VID/PID），
/// 返回 (hub 句柄, 连接号)；调用者负责 CloseHandle。
unsafe fn find_hub_and_connection(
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
        // 设备可能正在重启/枚举，父 hub 短暂不可见，稍候重试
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
        // 部分设备的接口路径只带 VID 不带 PID（如华为 fastboot 接口
        // `vid_12d1&subclass_42&prot_01#...`），此时 pid 为 0，仅按 VID 匹配。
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

/// 通过父 hub 发现 Fastboot 接口的批量 IN/OUT 端点序号
unsafe fn discover_endpoints(vid: u16, pid: u16, devinst: DEVINST) -> Result<(u8, u8)> {
    let (hub, conn) = find_hub_and_connection(vid, pid, devinst).ok_or_else(|| {
        anyhow!("无法打开设备父集线器（设备可能正在重启或 USB 状态不稳定，请稍后重试）")
    })?;

    // 读取配置描述符，解析 FF/42/03 接口的批量端点序号
    // （androidusb.sys 按端点在接口中的序号命名管道: PIPE_<NN>）
    let req = USB_DESCRIPTOR_REQUEST {
        ConnectionIndex: conn,
        SetupPacket: windows_sys::Win32::Devices::Usb::USB_DESCRIPTOR_REQUEST_0 {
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
        bail!("读取配置描述符失败: 错误码 {}", GetLastError());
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
        bail!(
            "未找到 Fastboot 批量端点 (out={} in={})",
            out_index,
            in_index
        );
    }
    Ok((out_index as u8, in_index as u8))
}

/// 从接口节点开始向上遍历设备树，用 CM_Get_DevNode_PropertyW 读取
/// DEVPKEY_Device_SerialNumber（Windows 上的权威序列号注册表属性）。
/// 复合 USB 设备的序列号保存在「USB 设备节点」上（而非接口节点），
/// 因此若接口节点没有 Serial 属性，就沿父节点继续查找，直到找到为止。
/// 这样无需连接设备、也无需 getvar 往返，即可拿到与原生 fastboot 一致的序列号。
unsafe fn read_serial_walk(mut devinst: DEVINST) -> Option<String> {
    for _ in 0..8 {
        let mut buf = vec![0u16; 256];
        let mut len: u32 = (buf.len() * 2) as u32;
        let mut prop_type: u32 = 0;
        // CR_SUCCESS == 0
        let ret = CM_Get_DevNode_PropertyW(
            devinst,
            &DEVPKEY_Device_SerialNumber,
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

/// 从父 hub 读取指定索引的 USB 字符串描述符原始字节（不含解析）。
unsafe fn read_usb_string_raw(hub: HANDLE, conn: u32, index: u8, lang: u16) -> Option<Vec<u8>> {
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
        debug!("[str] index={} lang={:04X} DeviceIoControl FALSE err={}", index, lang, GetLastError());
        return None;
    }
    // IOCTL 把描述符写在 USB_DESCRIPTOR_REQUEST 的 Data 字段起始处（跳过请求头），
    // 与 discover_endpoints 一致：描述符实际位于缓冲区的 desc_start 偏移。
    let desc_start = std::mem::size_of::<USB_DESCRIPTOR_REQUEST>() - 1;
    let need = (desc_start as u32) + 2;
    if ret < need {
        debug!("[str] index={} lang={:04X} ret={} (<{})", index, lang, ret, need);
        return None;
    }
    data_buf.truncate(ret as usize);
    let start = desc_start.min(data_buf.len());
    let b_len = data_buf[start] as usize;
    let end = (start + b_len).min(data_buf.len());
    if b_len < 2 || end <= start + 1 {
        debug!("[str] index={} lang={:04X} b_len={} 描述符过短", index, lang, b_len);
        return None;
    }
    Some(data_buf[start..end].to_vec())
}

/// 从父 hub 读取指定索引的 USB 字符串描述符（序列号等）。
/// `lang` 为语言 ID（通常从字符串描述符 0 取得，默认 0x0409）。
unsafe fn read_usb_string(hub: HANDLE, conn: u32, index: u8, lang: u16) -> Option<String> {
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

/// 通过父 hub 读取 USB 设备描述符中的 iSerialNumber 字符串。
/// 这是与系统 fastboot 一致的权威来源（直接读设备描述符，而非驱动注册表属性）。
/// 若失败则回退到 `read_serial_walk`。
///
/// 注：少数设备的 hub 字符串描述符 IOCTL 会返回 ERROR_GEN_FAILURE（如部分华为接口），
/// 此时无法取得序列号——这并非工具缺陷，而是该设备未暴露序列号描述符。
unsafe fn read_serial_via_hub(vid: u16, pid: u16, devinst: DEVINST) -> Option<String> {
    let (hub, conn) = find_hub_and_connection(vid, pid, devinst)?;
    // 读取设备描述符以取得 iSerialNumber 索引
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
    // 语言 ID：先读字符串描述符 0，取设备支持的语言列表；失败则用 0x0409，并追加 0。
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
    // 兜底语言 ID：部分设备的字符串描述符对语言 ID 较敏感，
    // 若只按设备返回的语言列表读不到，再尝试常见语言 ID 与 0。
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

/// 打开某个批量端点管道：<接口路径>\PIPE_<NN>
/// androidusb.sys 按端点序号命名管道（子设备），尝试常见格式直到打开成功。
unsafe fn open_pipe(device_name: &str, endpoint_index: u8) -> Result<HANDLE> {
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
    bail!("无法打开端点管道 (错误码 {})", last_err)
}

// ==================== 枚举 ====================

/// 当 USB 描述符序列号为空时（典型场景：userspace fastbootd 模式下
/// `VID=18D1 PID=4EE0` 的 USB gadget 描述符不含 serial 字符串），回退到
/// 协议层 `getvar serialno` 读取序列号。
///
/// 该值由设备固件/系统提供，与 `getvar all` 中的 `serialno` 一致，能正确
/// 覆盖 fastbootd 模式，使 `devices` 也能显示序列号（且让 `-s` 按序列号筛选在
/// fastbootd 下同样可用）。
///
/// 代价：需打开一次 WinUSB 连接并发送一条只读查询。仅当 hub/walk 描述符读取均
/// 失败时触发，且对正常连接的设备是安全的（只读，不会扰动设备状态）。
unsafe fn read_serial_via_fastboot(path: &str) -> Option<String> {
    let (vid, pid) = parse_vid_pid(path).unwrap_or((0, 0));
    let (mut client, _) = open_winusb_path(path, vid, pid)?;
    let result = client
        .get_var("serialno")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    // 仅关闭底层文件句柄释放 USB 接口；残留 WinUSB 句柄由进程退出时 OS 回收
    // （对齐 send_no_resp 的 close() 策略，避免 surprise-removed 过渡态下
    // WinUsb_Free 可能触发的崩溃/阻塞）。
    client.close();
    result
}

/// 已知会暴露 Fastboot/Android USB 接口的厂商 VID。
/// 用于「全接口枚举」路径的预过滤：仅对这些厂商的设备调用 `is_fastboot_interface`
/// （其内部会 `CreateFile` + `WinUsb_Initialize`），避免对任意 USB 外设（鼠标/键盘/
/// 摄像头等）做打开尝试——既拖慢枚举，又可能在独占设备上触发 ACCESS_DENIED 重试风暴。
const FASTBOOT_VIDS: &[u16] = &[
    0x18D1, // Google
    0x0E8D, // MediaTek
    0x04E8, // Samsung
    0x22B8, // Motorola
    0x0BB4, // HTC
    0x0FCE, // Sony Mobile
    0x12D1, // Huawei
    0x05C6, // Qualcomm
    0x1949, // Amazon
    0x2717, // Xiaomi
    0x2A70, // OnePlus
    0x2207, // Rockchip
    0x1F3A, // Allwinner
    0x0489, // Foxconn
    0x0B05, // ASUS
    0x2916, // Qualcomm (alt)
    0x2931, // Qualcomm (alt)
    0x2949, // Qualcomm (alt)
];

/// 校验 `path` 是否为 Fastboot 接口（FF/42/03），是则读取序列号并加入设备列表。
/// 读取序列号按「hub 描述符 -> 设备树 walk -> 协议层 getvar」三级回退（见各函数注释）。
unsafe fn try_add_fastboot_device(
    devices: &mut Vec<WinUsbDeviceInfo>,
    path: String,
    devinst: DEVINST,
) {
    let (vid, pid) = parse_vid_pid(&path).unwrap_or((0, 0));
    if !is_fastboot_interface(&path) {
        debug!("接口 '{}' 不是 Fastboot 接口（可能是 ADB 等），跳过", path);
        return;
    }
    let serial = read_serial_via_hub(vid, pid, devinst)
        .or_else(|| read_serial_walk(devinst))
        .or_else(|| read_serial_via_fastboot(&path));
    debug!(
        "设备接口: '{}' VID={:04X} PID={:04X} 序列号={:?}",
        path, vid, pid, serial
    );
    debug!("匹配 Fastboot 设备");
    devices.push(WinUsbDeviceInfo {
        vendor_id: vid,
        product_id: pid,
        serial_number: serial,
        device_name: path,
        devinst,
        interface_number: 0,
    });
}

/// 通过 SetupAPI 枚举所有 Fastboot 设备接口（双路：ANDROID_USB_CLASS_ID + GUID_DEVINTERFACE_USB_DEVICE）。
///
/// - 路径① `ANDROID_USB_CLASS_ID`：覆盖直接注册在该 class 下的接口（如本机 LK bootloader
///   0E8D:201C）。最便宜的一路，与原生 fastboot 行为一致。
/// - 路径② `GUID_DEVINTERFACE_USB_DEVICE`：所有 USB 设备接口（含复合设备的 `MI_xx` 子接口）
///   都注册在该 GUID 下（libusb 在 Windows 上即用它枚举 USB 设备接口）。实测本机 fastbootd 的
///   `18D1:4EE0` 未挂在 Android class 下、仅靠路径①抓不到，必须从该 GUID 枚举才能看见；此前
///   `reboot fastboot` 后轮询超时，正是因误用 `DIGCF_ALLCLASSES`+NULL GUID（本机实测首调即
///   返回 ERROR_INVALID_PARAMETER(87)，枚举不到任何设备）所致，本次改用此具体 GUID 修复。
///
/// 两路候选都经 `try_add_fastboot_device` 做 FF/42/03 校验，ADB/MTP 等接口（同为 Google VID
/// 18D1）会被拒，不会误报就绪。
///
/// 同物理设备的不同接口路径（如复合设备的父路径与子接口 `MI_xx` 路径）VID/PID/序列号一致，
/// 故按 `(VID,PID,序列号)` 去重，避免 `devices` 把同一设备列出两次；不同序列号的多设备各自保留。
unsafe fn find_fastboot_devices() -> Vec<WinUsbDeviceInfo> {
    let mut devices: Vec<WinUsbDeviceInfo> = Vec::new();

    // 双路枚举：ANDROID_USB_CLASS_ID（路径①）+ GUID_DEVINTERFACE_USB_DEVICE（路径②，覆盖
    // 未挂在 Android class 下的 fastboot 接口，如本机 fastbootd 18D1:4EE0）。每条候选都经
    // try_add_fastboot_device 做 FF/42/03 校验，ADB/MTP 会被拒，不会误报就绪。
    for &guid in FASTBOOT_ENUM_GUIDS {
        for (path, devinst) in collect_interface_paths(guid) {
            try_add_fastboot_device(&mut devices, path, devinst);
        }
    }

    // 按 (VID,PID,序列号) 去重：双路可能各自枚举到同一物理设备的不同接口路径，
    // 其 VID/PID/序列号一致，需合并；不同序列号的多设备则分别保留。
    let mut seen = std::collections::HashSet::new();
    devices.retain(|d| {
        seen.insert((d.vendor_id, d.product_id, d.serial_number.clone()))
    });

    devices
}

/// 枚举给定接口类 `guid`（如 `ANDROID_USB_CLASS_ID` 或 `GUID_DEVINTERFACE_USB_DEVICE`）下的所有
/// 设备接口路径及其 `DEVINST`。仅返回已知 Fastboot/Android 厂商(见 `FASTBOOT_VIDS`)的
/// 接口路径，避免对无关 USB 设备做后续 `is_fastboot_interface` 打开尝试。
///
/// ⚠️ 此处**不**使用 `DIGCF_ALLCLASSES`+NULL GUID 做全接口枚举：该组合在本机 `SetupDiEnumDeviceInterfaces`
/// 首调即返回 ERROR_INVALID_PARAMETER(87)，枚举不到任何设备（已实测验证）。改用具体接口类 GUID
/// 即可正确枚举，且同样能覆盖复合设备的 `MI_xx` 子接口。
unsafe fn collect_interface_paths(guid: &GUID) -> Vec<(String, DEVINST)> {
    let mut out: Vec<(String, DEVINST)> = Vec::new();
    let flags = DIGCF_PRESENT | DIGCF_DEVICEINTERFACE;
    let dev_info = SetupDiGetClassDevsW(
        guid as *const GUID,
        std::ptr::null(),
        std::ptr::null_mut(),
        flags,
    );
    if dev_info == -1 {
        debug!("SetupDiGetClassDevsW 失败 (错误码: {})", GetLastError());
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

    // 正常结束(枚举到末尾)时 GetLastError 为 ERROR_NO_MORE_ITEMS(259)，属预期，不打印，
    // 避免每轮轮询都刷出一条 err=259 噪音。仅在确有异常时输出诊断。
    let err = GetLastError();
    if err != 259 {
        debug!(
            "SetupDiEnumDeviceInterfaces 结束 (index={}, err={})",
            index, err
        );
    }

    SetupDiDestroyDeviceInfoList(dev_info);
    out
}

// ==================== 客户端 ====================

/// 基于纯 Windows API 的 Fastboot 客户端（无外部 DLL 依赖）
pub struct WinUsbFastbootClient {
    transport: Transport,
    max_out: usize,
    max_in: usize,
    /// 连接时记录的设备 VID/PID，用于 reboot 后判断"是否已切换到不同 PID 的新模式"
    /// （如 bootloader 0E8D:201C -> fastbootd 18D1:4EE0）。
    pub(crate) vid: u16,
    pub(crate) pid: u16,
}

impl WinUsbFastbootClient {
    /// 枚举所有 Fastboot 设备。序列号直接读取 USB 设备描述符（与系统 fastboot 一致），
    /// 无需连接设备，因此同步返回。
    pub fn enumerate() -> Result<Vec<WinUsbDeviceInfo>> {
        Ok(unsafe { find_fastboot_devices() })
    }

    /// 轻量候选枚举：返回所有「真正 Fastboot 接口」(FF/42/03) 的 `(VID, PID)`，供 reboot 后
    /// 轮询感知"是否已切换到 fastbootd"。双路枚举（ANDROID_USB_CLASS_ID + GUID_DEVINTERFACE_USB_DEVICE），
    /// 覆盖未挂在该 Android class 下的 fastbootd(18D1:4EE0)——此前误用 `DIGCF_ALLCLASSES`+NULL GUID
    /// （本机实测首调即返回 ERROR_INVALID_PARAMETER(87)，一个设备都枚举不到）导致 `reboot fastboot`
    /// 后轮询看不见 18D1:4EE0 而超时，本次改用具体接口类 GUID 修复。
    ///
    /// 每条候选都经 `is_fastboot_interface` 做 FF/42/03 校验，ADB/MTP 等（同 VID 18D1）会被拒，
    /// 避免设备进 Android 时误报"已切换到 fastbootd"。相比完整 `enumerate()`，这里只校验接口
    /// 描述符、不读序列号，开销可控；轮询时实际候选仅少数，不会明显滞后。
    pub fn enumerate_candidates() -> Vec<(u16, u16)> {
        // 双路：ANDROID_USB_CLASS_ID + GUID_DEVINTERFACE_USB_DEVICE（覆盖未挂在该 Android class
        // 下的 fastbootd 18D1:4EE0）。每条候选都做 FF/42/03 校验，拒绝 ADB/MTP，防误报就绪。
        let mut out: Vec<(u16, u16)> = Vec::new();
        for guid in FASTBOOT_ENUM_GUIDS {
            let paths = unsafe { collect_interface_paths(guid) };
            for (path, _) in paths {
                if !unsafe { is_fastboot_interface(&path) } {
                    continue; // 非 FF/42/03（ADB/MTP 等），跳过，防误报
                }
                if let Some((v, p)) = parse_vid_pid(&path) {
                    if !out.contains(&(v, p)) {
                        out.push((v, p));
                    }
                }
            }
        }
        out
    }

    /// 连接到 Fastboot 设备
    pub fn connect(info: &WinUsbDeviceInfo) -> Result<Self> {
        unsafe { connect_device(info) }
    }

    // ==================== 底层 USB 通信 ====================

    /// 发送原始数据到 OUT 端点（Win32 阻塞调用，顺序协议无需异步运行时）
    fn send_data(&mut self, data: &[u8]) -> Result<()> {
        unsafe {
            match &self.transport {
                Transport::Composite { write_pipe, .. } => {
                    let mut written = 0u32;
                    if WriteFile(
                        *write_pipe,
                        data.as_ptr(),
                        data.len() as u32,
                        &mut written,
                        std::ptr::null_mut(),
                    ) == FALSE
                    {
                        bail!("写入端点失败: 错误码 {}", GetLastError());
                    }
                }
                Transport::WinUsb { handle, write_pipe, .. } => {
                    let mut written = 0u32;
                    if WinUsb_WritePipe(
                        *handle,
                        *write_pipe,
                        data.as_ptr(),
                        data.len() as u32,
                        &mut written,
                        std::ptr::null_mut(),
                    ) == FALSE
                    {
                        bail!("写入端点失败: 错误码 {}", GetLastError());
                    }
                }
            }
        }
        Ok(())
    }

    /// 从 IN 端点读取原始响应数据（Win32 阻塞调用）。
    ///
    /// 设备处理重操作（如 erase 大分区 userdata）期间可能长时间不响应 bulk IN，导致
    /// WinUSB 返回超时（错误码 121 / ERROR_SEM_TIMEOUT）。这里对超时做有限重试，
    /// 给设备足够时间完成内部操作后返回响应，避免误报"读取失败"。
    fn read_raw(&mut self) -> Result<Vec<u8>> {
        const MAX_TIMEOUT_RETRIES: u32 = 60;
        for attempt in 0..MAX_TIMEOUT_RETRIES {
            match self.read_raw_once() {
                Err(e) if is_sem_timeout(&e) && attempt + 1 < MAX_TIMEOUT_RETRIES => {
                    // 设备忙（erase 大分区等），短暂等待后重试
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    continue;
                }
                other => return other,
            }
        }
        unreachable!()
    }

    /// 单次阻塞读取（不重试），供 [`Self::read_raw`] 调用。
    fn read_raw_once(&mut self) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; self.max_in.max(64).max(1024)];
        let mut transferred = 0u32;
        unsafe {
            match &self.transport {
                Transport::Composite { read_pipe, .. } => {
                    if ReadFile(
                        *read_pipe,
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                        &mut transferred,
                        std::ptr::null_mut(),
                    ) == FALSE
                    {
                        bail!("读取端点失败: 错误码 {}", GetLastError());
                    }
                }
                Transport::WinUsb { handle, read_pipe, .. } => {
                    if WinUsb_ReadPipe(
                        *handle,
                        *read_pipe,
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                        &mut transferred,
                        std::ptr::null_mut(),
                    ) == FALSE
                    {
                        bail!("读取端点失败: 错误码 {}", GetLastError());
                    }
                }
            }
        }
        buf.truncate(transferred as usize);
        Ok(buf)
    }

    // ==================== Fastboot 响应解析 ====================

    /// 解析单条响应: 4字节状态码 + 数据
    fn parse_resp(bytes: &[u8]) -> Result<FastbootResponse> {
        if bytes.len() < 4 {
            bail!("USB 响应太短: {} 字节", bytes.len());
        }
        let status = std::str::from_utf8(&bytes[..4])
            .map_err(|e| anyhow!("响应状态解析失败: {e}"))?;
        let data_end = bytes[4..]
            .iter()
            .position(|&b| b == 0x00)
            .unwrap_or(bytes.len() - 4);
        let data = std::str::from_utf8(&bytes[4..4 + data_end])
            .map_err(|e| anyhow!("响应数据解析失败: {e}"))?
            .trim();
        match status {
            "OKAY" => Ok(FastbootResponse::Okay(data.to_string())),
            "FAIL" => Ok(FastbootResponse::Fail(data.to_string())),
            "INFO" => Ok(FastbootResponse::Info(data.to_string())),
            "TEXT" => Ok(FastbootResponse::Text(data.to_string())),
            "DATA" => {
                let size = u32::from_str_radix(data, 16)
                    .map_err(|_| anyhow!("DATA 响应长度解析失败: {data}"))?;
                Ok(FastbootResponse::Data(size))
            }
            _ => bail!("未知响应类型: {status}"),
        }
    }

    // 响应循环: 处理 INFO/TEXT 跳过, OKAY/FAIL 终结
    // ==================== 公共 API ====================

    /// 发送一条 Fastboot 命令并收集全部响应行（INFO/TEXT/Okay/Fail/Data）。
    /// 这是通用入口，由 main 层据此渲染成与原生 fastboot 一致的格式。
    pub fn command(&mut self, cmd: &str) -> Result<Vec<ResponseLine>> {
        self.send_data(cmd.as_bytes())?;
        let mut out = Vec::new();
        loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Info(t) => out.push(ResponseLine::Info(t)),
                FastbootResponse::Text(t) => out.push(ResponseLine::Text(t)),
                FastbootResponse::Okay(d) => {
                    out.push(ResponseLine::Okay(d));
                    break;
                }
                FastbootResponse::Fail(r) => {
                    out.push(ResponseLine::Fail(r));
                    break;
                }
                FastbootResponse::Data(sz) => {
                    out.push(ResponseLine::Data(sz));
                    break;
                }
            }
        }
        Ok(out)
    }

    /// 只发送命令、不等待响应（用于 reboot/continue/powerdown 等会让设备离线的命令）。
    /// 发送后仍会尽力读取一次设备响应（通常是 OKAY），让设备确认命令已被接收并提交动作；
    /// 若设备已断开导致读取失败（离线命令本就会让设备消失），则忽略，不视为错误。
    pub fn send_only(&mut self, cmd: &str) -> Result<()> {
        self.send_data(cmd.as_bytes())?;
        if let Ok(resp) = self.read_raw() {
            let _ = Self::parse_resp(&resp);
        }
        Ok(())
    }

    /// 主动关闭 USB 连接，释放 WinUSB / 文件句柄，让设备能干净地重新枚举。
    ///
    /// 用途：reboot/continue/powerdown 等离线命令发送后，原生 fastboot 会立即关闭 USB transport，
    /// 设备据此干净地完成模式切换（如 bootloader → fastbootd）并重新枚举。若保持句柄打开，
    /// 本工具会一直占用该 USB 接口，导致设备无法进入 fastbootd 而回退到普通启动（进系统）。
    pub fn close(&mut self) {
        unsafe {
            match &self.transport {
                Transport::WinUsb { interface, .. } => {
                    // 注意：此处【不】调用 WinUsb_Free(*handle)。
                    // 设备刚收到 reboot/continue/powerdown 等离线命令后通常处于 "surprise-removed"
                    // 过渡态，此时对仍在过渡中的 WinUSB 句柄调用 WinUsb_Free 会阻塞甚至触发
                    // ACCESS_VIOLATION（0xc0000005），并拖住整个进程。只需关闭底层文件句柄即可
                    // 释放 USB 接口、让设备干净地重新枚举；残留的 WinUSB 句柄由进程退出时 OS 回收。
                    if *interface != INVALID_HANDLE_VALUE {
                        CloseHandle(*interface);
                    }
                }
                Transport::Composite {
                    interface,
                    read_pipe,
                    write_pipe,
                } => {
                    if *read_pipe != INVALID_HANDLE_VALUE {
                        CloseHandle(*read_pipe);
                    }
                    if *write_pipe != INVALID_HANDLE_VALUE {
                        CloseHandle(*write_pipe);
                    }
                    if *interface != INVALID_HANDLE_VALUE {
                        CloseHandle(*interface);
                    }
                }
            }
            // 置为已关闭态（Composite 哨兵，所有句柄均为无效值），Drop 再次执行时不重复关闭
            self.transport = Transport::Composite {
                interface: INVALID_HANDLE_VALUE,
                read_pipe: INVALID_HANDLE_VALUE,
                write_pipe: INVALID_HANDLE_VALUE,
            };
        }
    }

    /// 获取单个变量（内部使用，如 format 前查询分区大小/类型）。
    /// 优先返回 OKAY 数据，其次返回 INFO 文本。
    pub fn get_var(&mut self, name: &str) -> Result<String> {
        let lines = self.command(&format!("getvar:{name}"))?;
        let mut info_acc = String::new();
        let mut okay = String::new();
        for l in lines {
            match l {
                ResponseLine::Info(t) | ResponseLine::Text(t) => {
                    if !info_acc.is_empty() {
                        info_acc.push('\n');
                    }
                    info_acc.push_str(&t);
                }
                ResponseLine::Okay(d) => okay = d,
                ResponseLine::Fail(r) => bail!("获取变量失败: {r}"),
                ResponseLine::Data(_) => {}
            }
        }
        if !okay.is_empty() {
            Ok(okay)
        } else if !info_acc.is_empty() {
            Ok(info_acc)
        } else {
            bail!("获取变量失败: {name}")
        }
    }

    /// 发送一条非离线命令并等待响应，设备返回 FAIL 时返回错误（仅携带设备原因字符串，
    /// 不含命令名前缀，以便上层统一渲染成原生 fastboot 的 "FAILED (remote: '<reason>')"）。
    /// 用于 flash/erase 等会改变设备状态的命令：确保设备拒绝（如分区只读、空间不足、
    /// image 不匹配）时如实报错，而不是像 `send_only` 那样忽略响应、谎报成功。
    fn run_cmd_check(&mut self, cmd: &str) -> Result<()> {
        let lines = self.command(cmd)?;
        for l in &lines {
            if let ResponseLine::Fail(r) = l {
                debug!("命令 '{cmd}' 被设备拒绝: {r}");
                bail!("{r}");
            }
        }
        Ok(())
    }

    /// 刷写分区。自动识别 sparse 镜像（Android sparse 格式）并刷写；原始镜像则整体下载后 `flash`。
    ///
    /// **sparse 刷写协议（对齐 AOSP fastboot）**：
    /// - 整个 sparse 字节流 ≤ `max-download-size` → **一次** `download` 整个 sparse 字节 +
    ///   一次 `flash:<part>`，设备端解析 sparse，DONT_CARE 由设备跳过。
    /// - 超大 sparse → **resparse 分片**（对齐官方 `Sending sparse N/M`）：重切为多个 ≤
    ///   `max-download-size` 的 sparse 分片，每片一次 `download`+`flash`（片间用 DONT_CARE 空洞
    ///   跳转偏移）。这比逐 chunk download+flash 快得多（每片大块连续传输，往返少）。
    ///
    /// `on_piece`：每片 download 前调用 `(片号1起始, 总片数, 该片packed字节数)`，供上层输出
    /// 官方风格的分片进度（如 `Sending sparse 1/22`）。
    pub fn flash(
        &mut self,
        partition: &str,
        image_data: &[u8],
        progress: Option<Arc<AtomicU64>>,
        mut on_piece: Option<&mut dyn FnMut(PieceStage, usize, usize, usize)>,
    ) -> Result<()> {
        // 仅查询一次 max-download-size，并据其作为单次 USB 写入块大小（减少 WritePipe 调用次数）
        let block = self.safe_block_size();
        match crate::sparse::SparseImage::parse(image_data) {
            Ok(img) => {
                // 动态分区（super 内逻辑分区，fastbootd 下）：若镜像展开大小超出当前分区大小，
                // 先 resize 扩容（对齐官方 flash 前的 "Resizing '<part>'" 行为），避免 flash 失败。
                self.maybe_resize_for_flash(partition, img.expanded_size())?;
                let max = self.max_download_size();
                if max > 0 && (image_data.len() as u32) <= max {
                    // 整包发送（format 生成的小 sparse 走这里，快）
                    self.download_and_flash(partition, image_data, block, progress)
                } else {
                    // 超大 sparse：resparse 分片，每片一次 download+flash
                    let pieces = img.resparse(max as usize)?;
                    let total = pieces.len();
                    for (idx, piece) in pieces.iter().enumerate() {
                        if let Some(cb) = on_piece.as_mut() {
                            cb(PieceStage::Sending, idx + 1, total, piece.len());
                        }
                        let t0 = std::time::Instant::now();
                        // 分片也是独立 sparse：download 整片字节 + flash
                        self.download_and_flash(partition, piece, block, progress.clone())?;
                        if let Some(cb) = on_piece.as_mut() {
                            cb(
                                PieceStage::Written,
                                idx + 1,
                                total,
                                t0.elapsed().as_millis() as usize,
                            );
                        }
                    }
                    Ok(())
                }
            }
            Err(crate::sparse::SparseError::NotSparse) => {
                // 动态分区：raw 镜像按文件长度判断是否需要 resize
                self.maybe_resize_for_flash(partition, image_data.len() as u64)?;
                self.flash_raw(partition, image_data, block, progress)
            }
            Err(e) => bail!("sparse 镜像解析失败: {e}"),
        }
    }

    /// 动态分区（super 内逻辑分区）刷写前：若 `need` 超过当前 `partition-size`，先 resize 扩容
    /// （对齐官方 fastboot 刷写动态分区前的 "Resizing '<part>'" 行为）。非逻辑分区直接跳过。
    fn maybe_resize_for_flash(&mut self, partition: &str, need: u64) -> Result<()> {
        if need == 0 {
            return Ok(());
        }
        let is_logical = match self.get_var(&format!("is-logical:{partition}")) {
            Ok(v) => v.trim().eq_ignore_ascii_case("yes"),
            Err(_) => return Ok(()), // 非 fastbootd / 变量不支持：跳过
        };
        if !is_logical {
            return Ok(());
        }
        let cur = match self.get_var(&format!("partition-size:{partition}")) {
            Ok(v) => Self::parse_size(&v).unwrap_or(0),
            Err(_) => return Ok(()),
        };
        if cur > 0 && need > cur {
            debug!(
                "动态分区 {partition} 需 {} 字节 > 当前 {} 字节，先 resize",
                need, cur
            );
            // 向上对齐到 erase-block-size（官方 resize 也做对齐）
            let aligned = match self.get_var("erase-block-size") {
                Ok(v) => {
                    let eb = Self::parse_size(&v).unwrap_or(1);
                    if eb > 1 {
                        need.div_ceil(eb) * eb
                    } else {
                        need
                    }
                }
                Err(_) => need,
            };
            self.run_cmd_check(&format!("resize-logical-partition:{partition}:{aligned}"))?;
        }
        Ok(())
    }

    /// 擦除分区。erase 非离线命令，需检查设备响应，避免设备拒绝时谎报成功。
    pub fn erase(&mut self, partition: &str) -> Result<()> {
        self.run_cmd_check(&format!("erase:{partition}"))
    }

    /// 把数据下载到设备 buffer（不刷写，用于 `stage`/`boot` 等）。发送 `download:<size>` 后
    /// 逐块发送数据，最后等待设备 OKAY 确认接收完整。
    pub fn download(&mut self, data: &[u8], progress: Option<Arc<AtomicU64>>) -> Result<()> {
        let block = self.safe_block_size();
        self.max_out = block;
        let mut dl = self.start_download(data.len() as u32, progress)?;
        dl.send_all(data)?;
        dl.finish()?;
        Ok(())
    }

    /// 读取设备返回的 `size` 字节原始数据并写入 `writer`（`upload` 回读用，流式避免大分区 OOM）。
    ///
    /// 协议（对齐官方 `fastboot_driver.cpp::RunAndReadBuffer`）：host 发 `upload:<part>` 后，
    /// 设备先回 `DATA<size>`，随后发送 `size` 字节分区内容，**最后再回一个 `OKAY`/`FAIL`**。
    /// 本函数读取 `size` 字节（分块写入 writer），随后读取末尾状态响应确认上传成功。
    fn read_data_to<W: std::io::Write>(&mut self, size: u32, writer: &mut W) -> Result<()> {
        let mut remaining = size;
        while remaining > 0 {
            let resp = self.read_raw()?;
            let take = resp.len().min(remaining as usize);
            if take > 0 {
                writer
                    .write_all(&resp[..take])
                    .map_err(|e| anyhow!("写入上传数据失败: {e}"))?;
                remaining -= take as u32;
            }
            if remaining == 0 {
                break;
            }
        }
        // 读取末尾状态：OKAY 成功 / FAIL 失败（可能穿插 INFO/TEXT）
        loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => return Ok(()),
                FastbootResponse::Fail(reason) => bail!("upload 完成确认失败: {reason}"),
                FastbootResponse::Data(_) => bail!("upload 响应异常（数据阶段后出现 DATA）"),
            }
        }
    }

    /// 读取分区内容并写入文件（`upload`/`fetch` 命令）。发送 `upload:<partition>`，解析 DATA 长度后
    /// 流式回读分区字节到文件（大分区不占内存），并读取末尾 OKAY。
    pub fn upload_to_file(&mut self, partition: &str, out: &mut std::fs::File) -> Result<u64> {
        self.send_data(format!("upload:{partition}").as_bytes())?;
        let size = loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Data(sz) => break sz,
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => bail!("upload 未返回 DATA"),
                FastbootResponse::Fail(reason) => bail!("upload:{partition} 失败: {reason}"),
            }
        };
        self.read_data_to(size, out)?;
        Ok(size as u64)
    }

    /// 下载内核（及可选 ramdisk）到设备 buffer 后发送 `boot` 命令，不刷写分区。
    pub fn boot(&mut self, kernel: &[u8], ramdisk: Option<&[u8]>) -> Result<()> {
        self.download(kernel, None)?;
        if let Some(rd) = ramdisk {
            self.download(rd, None)?;
        }
        self.run_cmd_check("boot")
    }

    /// 创建动态分区（super 内逻辑分区）。size 向上对齐到设备 `erase-block-size`（与官方
    /// fastboot 一致），发送 `create-logical-partition:<partition>:<size>`。
    pub fn create_logical_partition(&mut self, partition: &str, size: u64) -> Result<()> {
        // 向上对齐到 erase-block-size（若设备提供）
        let aligned = match self.get_var("erase-block-size") {
            Ok(s) => {
                let eb = Self::parse_size(&s).unwrap_or(1);
                if eb > 1 {
                    size.div_ceil(eb) * eb
                } else {
                    size
                }
            }
            Err(_) => size,
        };
        self.run_cmd_check(&format!("create-logical-partition:{partition}:{aligned}"))
    }

    /// 更新 super 分区（`update-super`）。下载 super 镜像到 buffer 后刷写 `super` 分区。
    ///
    /// 官方实现（UpdateSuperTask）：生成 super 镜像后 `download` + `flash:<super>`；
    /// retrofit 设备（super 分区名非 "super"）先发 `oem allow-flash-super`。
    pub fn update_super(&mut self, data: &[u8]) -> Result<()> {
        // retrofit 设备（super 分区名非 "super"）需先授权
        if let Ok(name) = self.get_var("super-partition-name") {
            let name = name.trim();
            if !name.is_empty() && name != "super" {
                let _ = self.run_cmd_check("oem allow-flash-super");
            }
        }
        self.flash("super", data, None, None)
    }

    /// 安装 GSI（`gsi <file>`，fastbootd 模式）。下载 GSI 镜像到 buffer 后发送 `gsi` 命令。
    pub fn gsi(&mut self, data: &[u8]) -> Result<()> {
        self.download(data, None)?;
        self.run_cmd_check("gsi")
    }

    /// 执行 snapshot-update 操作（`cancel` / `merge`，fastbootd 模式）。
    /// 发送 `snapshot-update <action>` 原始命令（官方 `SnapshotUpdateCommand`）。
    pub fn snapshot_update(&mut self, action: &str) -> Result<()> {
        let cmd = format!("snapshot-update {action}");
        self.send_data(cmd.as_bytes())?;
        // 读取响应（INFO/OKAY/FAIL 终结）
        loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Info(t) => eprintln!("(bootloader) {t}"),
                FastbootResponse::Text(t) => eprintln!("{t}"),
                FastbootResponse::Okay(_) => return Ok(()),
                FastbootResponse::Fail(reason) => bail!("{cmd} 失败: {reason}"),
                _ => bail!("{cmd} 响应异常"),
            }
        }
    }

    /// 安装签名（`signature <file>`）。下载 256 字节签名到 buffer 后发送 `signature` 命令
    /// （官方：`fb->Download("signature", data)` + `fb->RawCommand("signature")`）。
    pub fn signature(&mut self, data: &[u8]) -> Result<()> {
        self.download(data, None)?;
        self.run_cmd_check("signature")
    }

    /// 格式化分区
    pub fn format_partition(&mut self, partition: &str, fs_type: Option<&str>) -> Result<()> {
        let size_str = self.get_var(&format!("partition-size:{partition}"))?;
        let size = crate::ext4::parse_u64_hex(&size_str)?;

        let fstype = match fs_type {
            Some(t) => t.to_string(),
            None => self
                .get_var(&format!("partition-type:{partition}"))
                                .map(|t| t.trim().to_lowercase())
                .unwrap_or_else(|_| "ext4".to_string()),
        };

        match fstype.as_str() {
            "ext4" | "ext3" | "ext2" => {
                debug!("文件系统: {} (分区: '{}', 大小: {} 字节)", fstype, partition, size);
                let prefix = crate::ext4::create_minimal_ext4(size);
                self.flash_sparse_from_prefix(partition, &prefix, size)?;
                debug!("分区 '{}' 已格式化为 {}", partition, fstype);
            }
            "f2fs" => {
                debug!("文件系统: f2fs (分区: '{}', 大小: {} 字节)", partition, size);
                let prefix = crate::f2fs::create_minimal_f2fs(size);
                self.flash_sparse_from_prefix(partition, &prefix, size)?;
                debug!("分区 '{}' 已格式化为 f2fs", partition);
            }
            "raw" => {
                debug!("文件系统: raw (分区: '{}'), 直接擦除", partition);
                self.erase(partition)?;
                debug!("分区 '{}' 已擦除", partition);
            }
            s if s.contains("raw") => {
                // "raw data" 等：分区无文件系统，按 raw 处理即直接擦除
                debug!("文件系统: {} (分区: '{}'), 按 raw 处理直接擦除", fstype, partition);
                self.erase(partition)?;
                debug!("分区 '{}' 已擦除", partition);
            }
            _ => {
                bail!(
                    "不支持的文件系统类型: {} (仅支持 ext4/ext3/ext2/f2fs/raw)",
                    fstype
                );
            }
        }
        Ok(())
    }

    // ==================== sparse / 逻辑分区 辅助 ====================

    /// 用「文件系统结构前缀 + 其余全零」封装成覆盖整个分区的 sparse 后刷写。
    ///
    /// format 场景使用：结构前缀只占结构区内存（ext4 ~80KB / f2fs ~16MB），剩余区域以
    /// sparse `DONT_CARE` 表示（设备端解析 sparse 时跳过，不刷写全分区）。整个 sparse 很小，
    /// 一次 `download` 即完成——**不会**像逐块刷零那样写满整个分区。
    /// format 刷写：先擦除分区（设备原生 erase，极快，清空旧数据），再刷写文件系统结构块。
    ///
    /// **关键**：不生成覆盖整个分区的 sparse（结构 + 巨大 DONT_CARE）——本机 MediaTek LK /
    /// fastbootd 对 sparse 的 DONT_CARE 区域是**写零**而非跳过（实测 `format system_b` 5.6GB
    /// 花了 13 秒 ≈ 430MB/s 写零，userdata 238GB 直接无响应）。改为：erase 清空剩余区域
    /// （fastboot 协议原生 erase，毫秒级）+ 只写结构块（几十 KB），快且正确（mkfs 语义下
    /// 未分配块内容无关紧要）。
    fn flash_sparse_from_prefix(
        &mut self,
        partition: &str,
        prefix: &[u8],
        _partition_size: u64,
    ) -> Result<()> {
        // 1) 先擦除分区，清空旧数据（设备原生 erase，快）。失败不致命：分区可能不支持 erase，
        //    此时结构块仍会写入，未分配区保留旧数据（mkfs 语义可接受）。
        if let Err(e) = self.erase(partition) {
            debug!("format 前 erase {partition} 失败（忽略，继续写结构）: {e}");
        }
        // 2) 只写文件系统结构块：total_size = prefix.len()，不生成 DONT_CARE 尾，
        //    设备端只写入结构块，不会刷整个分区。
        let mut sparse = Vec::new();
        crate::sparse::SparseImage::write_partition_sparse(
            prefix,
            4096,
            prefix.len() as u64,
            &mut sparse,
        )?;
        self.flash(partition, &sparse, None, None)
    }

    /// 原始（非 sparse）镜像：按大块分段 download+flash。
    ///
    /// download 块大小取设备 `max-download-size`（如 256MB），减少往返（官方 flash 分片同量级）；
    /// `block`（safe_block_size，≤16MB）仍作为单次 USB 写入块（max_out）。
    fn flash_raw(
        &mut self,
        partition: &str,
        data: &[u8],
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        let dl_block = self.max_download_size().max(block as u32) as usize;
        let mut off = 0;
        while off < data.len() {
            let n = (data.len() - off).min(dl_block);
            self.download_and_flash(partition, &data[off..off + n], block, progress.clone())?;
            off += n;
        }
        Ok(())
    }

    /// sparse 镜像：逐 chunk 还原为字节流并 download+flash（bootloader 追加写入）。
    fn flash_sparse(
        &mut self,
        partition: &str,
        img: &crate::sparse::SparseImage<'_>,
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        // 刷写前先做 CRC-32 预校验：展开后的原始数据若与镜像自带的 CRC32 chunk 不符，
        // 说明镜像已损坏，应在写入设备前即报错（避免把坏数据刷进去）。
        if let Err(e) = img.verify_crc() {
            bail!("sparse 镜像校验失败，取消刷写: {e}");
        }
        for chunk in img.chunks() {
            match chunk {
                crate::sparse::SparseChunk::Raw(d) => {
                    let mut off = 0;
                    while off < d.len() {
                        let n = (d.len() - off).min(block);
                        self.download_and_flash(partition, &d[off..off + n], block, progress.clone())?;
                        off += n;
                    }
                }
                crate::sparse::SparseChunk::Fill { value, bytes } => {
                    self.download_fill(partition, value, bytes, block, progress.clone())?;
                }
                crate::sparse::SparseChunk::DontCare(bytes) => {
                    self.download_zero(partition, bytes, block, progress.clone())?;
                }
                crate::sparse::SparseChunk::Crc(_) => { /* 已由 verify_crc 在刷写前校验，此处无需重复处理 */ }
            }
        }
        Ok(())
    }

    /// 下载一段数据并立即 flash 到分区（bootloader 在多次 flash 间保持偏移、顺序追加）。
    fn download_and_flash(
        &mut self,
        partition: &str,
        data: &[u8],
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        // 用安全块大小作为单次 USB 写入上限，减少 WritePipe 调用（默认 1MiB 过小）
        self.max_out = block;
        let mut dl = self.start_download(data.len() as u32, progress)?;
        dl.send_all(data)?;
        dl.finish()?;
        // flash 命令：设备返回 OKAY(成功) 或 FAIL(失败)，必须检查响应，
        // 否则设备拒绝时仍会打印 OKAY + Finished，谎报刷写成功。
        self.run_cmd_check(&format!("flash:{partition}"))
    }

    /// 以 4 字节填充值展开后分段 download+flash（FILL chunk）。
    fn download_fill(
        &mut self,
        partition: &str,
        value: u32,
        bytes: u64,
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        let pattern = value.to_le_bytes();
        let mut buf = vec![0u8; block];
        for i in 0..block / 4 {
            buf[i * 4..i * 4 + 4].copy_from_slice(&pattern);
        }
        let mut remaining = bytes;
        while remaining > 0 {
            let n = (remaining as usize).min(block);
            self.download_and_flash(partition, &buf[..n], block, progress.clone())?;
            remaining -= n as u64;
        }
        Ok(())
    }

    /// DONT_CARE 区域：下载零并 flash 以推进写入偏移（与原生 fastboot 行为一致）。
    fn download_zero(
        &mut self,
        partition: &str,
        bytes: u64,
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        let zeros = vec![0u8; block];
        let mut remaining = bytes;
        while remaining > 0 {
            let n = (remaining as usize).min(block);
            self.download_and_flash(partition, &zeros[..n], block, progress.clone())?;
            remaining -= n as u64;
        }
        Ok(())
    }

    /// 确定安全的单段下载大小：取设备 max-download-size 与本地上限的较小值，
    /// 避免超出 bootloader 单次 download 上限。无法获取时回退到 4 MiB。
    fn safe_block_size(&mut self) -> usize {
        const DEFAULT: usize = 4 * 1024 * 1024;
        const MIN: usize = 256 * 1024;
        const MAX: usize = 16 * 1024 * 1024;
        match self.get_var("max-download-size") {
            Ok(s) => {
                let v = Self::parse_size(&s).unwrap_or(DEFAULT as u64);
                v.clamp(MIN as u64, MAX as u64) as usize
            }
            Err(_) => DEFAULT,
        }
    }

    /// 设备声明的 `max-download-size`（原始值，不做 clamp）。用于判断一次 `download` 能容纳的数据
    /// 上限（本机 MediaTek LK 为 0x8000000 = 128MB）。
    fn max_download_size(&mut self) -> u32 {
        match self.get_var("max-download-size") {
            Ok(s) => Self::parse_size(&s).unwrap_or(0) as u32,
            Err(_) => 0,
        }
    }

    /// 解析 fastboot 返回的大小字符串（支持十六进制 0x… 或十进制）。
    fn parse_size(s: &str) -> Option<u64> {
        let s = s.trim();
        if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            u64::from_str_radix(hex, 16).ok()
        } else {
            s.parse::<u64>().ok()
        }
    }

    // ==================== 内部辅助 ====================

    /// 启动下载
    fn start_download(
        &mut self,
        size: u32,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<WinUsbDataDownload<'_>> {
        self.send_data(format!("download:{size:08x}").as_bytes())
            ?;
        loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Data(_) => {
                    return Ok(WinUsbDataDownload {
                        client: self,
                        size,
                        left: size,
                        progress,
                    });
                }
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => {
                    bail!("下载准备失败: 设备返回 OKAY (预期 DATA)")
                }
                FastbootResponse::Fail(reason) => bail!("下载准备失败: {reason}"),
            }
        }
    }
}

// ==================== 响应类型 ====================

#[derive(Debug, PartialEq, Eq)]
enum FastbootResponse {
    Okay(String),
    Info(String),
    Text(String),
    Fail(String),
    Data(u32),
}

/// 一条 Fastboot 响应行的语义化表示，供 main 层渲染成原生 fastboot 格式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseLine {
    /// INFO 响应，渲染为 "(bootloader) <text>"
    Info(String),
    /// TEXT 响应，原样输出
    Text(String),
    /// OKAY 响应（含可能的 OKAY 数据）
    Okay(String),
    /// FAIL 响应（含设备返回的原因）
    Fail(String),
    /// DATA 响应（含后续下载字节数）
    Data(u32),
}

/// sparse 分片刷写的阶段事件，供 `flash` 的 `on_piece` 回调渲染官方风格输出：
/// - `Sending`：该片开始下载，`data` 为该片 packed 字节数
/// - `Written`：该片 download+flash 完成，`data` 为该片耗时（毫秒）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceStage {
    Sending,
    Written,
}

// ==================== 下载辅助 ====================

struct WinUsbDataDownload<'a> {
    client: &'a mut WinUsbFastbootClient,
    size: u32,
    left: u32,
    progress: Option<Arc<AtomicU64>>,
}

impl WinUsbDataDownload<'_> {
    fn send_all(&mut self, mut data: &[u8]) -> Result<()> {
        self.update_size(data.len() as u32)?;
        let max_out = self.client.max_out;

        while !data.is_empty() {
            let chunk_size = data.len().min(max_out);
            let chunk = &data[..chunk_size];
            self.client.send_data(chunk)?;
            // 累加已发送字节，供进度条渲染线程显示（主同步 + 异步进度条）。
            if let Some(p) = &self.progress {
                p.fetch_add(chunk_size as u64, Ordering::Relaxed);
            }
            data = &data[chunk_size..];
        }
        Ok(())
    }

    fn update_size(&mut self, size: u32) -> Result<()> {
        if size > self.left {
            bail!(
                "下载数据量超过预期: 预期剩余 {} 字节, 实际写入 {} 字节",
                self.left,
                size
            );
        }
        self.left -= size;
        Ok(())
    }

    fn finish(self) -> Result<()> {
        if self.left != 0 {
            bail!(
                "下载数据量不匹配: 预期 {} 字节, 剩余 {} 字节未发送",
                self.size,
                self.left
            );
        }
        loop {
            let resp = self.client.read_raw()?;
            match WinUsbFastbootClient::parse_resp(&resp)? {
                FastbootResponse::Okay(_) => return Ok(()),
                FastbootResponse::Fail(reason) => bail!("下载失败: {reason}"),
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                _ => bail!("下载响应异常"),
            }
        }
    }
}

// ==================== 连接实现 ====================

/// 查询某个 WinUSB 接口（由 iface 索引，0=主接口）的批量读写管道。
/// 找到则返回 (read_pipe_id, write_pipe_id)，否则 None。
unsafe fn query_pipes(handle: WINUSB_INTERFACE_HANDLE, iface: u8) -> Option<(u8, u8)> {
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

/// 判断某个 WinUSB 接口（iface 索引）是否为 Android Fastboot 供应商接口：
/// class=0xFF、subclass=0x42、protocol=0x03（fastboot 接口的标准描述符特征）。
/// 这是与原生 fastboot/ADB 一致的设备侧约定，用来在复合设备的多个 WinUSB 接口中
/// 准确挑出 fastboot 接口，避免连到 modem/diag/ADB 等别的接口。
unsafe fn iface_is_fastboot(handle: WINUSB_INTERFACE_HANDLE, iface: u8) -> bool {
    let mut if_desc: USB_INTERFACE_DESCRIPTOR = std::mem::zeroed();
    if WinUsb_QueryInterfaceSettings(handle, iface, &mut if_desc) != TRUE {
        return false;
    }
    if_desc.bInterfaceClass == 0xFF
        && if_desc.bInterfaceSubClass == 0x42
        && if_desc.bInterfaceProtocol == 0x03
}

/// 判断某个设备接口路径是否对应真正的 Fastboot 接口（FF/42/03）。
///
/// 用途：`ANDROID_USB_CLASS_ID` 同时覆盖 ADB 接口（二者共享同一 USB 端口与 class GUID），
/// `devices` 枚举时若不区分就会把「ADB 模式下的设备」也列为 fastboot。`is_fastboot_interface`
/// 打开该接口、初始化 WinUSB、在接口 0 及关联接口中校验描述符 class/subclass/protocol，
/// 校验后关闭句柄释放资源（不会长期占用设备，故不影响后续的 `connect`）。
///
/// 注意：仅当能确认是标准 fastboot 接口时才返回 true；任何打开/初始化失败（如驱动未就绪、
/// 接口被占用、或背后是 ADB 等非 fastboot 接口）都返回 false，从而被枚举过滤掉。
unsafe fn is_fastboot_interface(path: &str) -> bool {
    let pw: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    // 设备刚进入 Fastboot / 刚插拔时 WinUSB 驱动可能尚未绑定，CreateFile 会短暂返回
    // ACCESS_DENIED(5)。重试若干次平滑瞬态，避免把"驱动未就绪"误判为非 fastboot。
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
        debug!("is_fastboot_interface: CreateFile 失败 (错误码 {})", last_err);
        return false;
    }

    let mut winusb_handle: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
    if WinUsb_Initialize(h, &mut winusb_handle) != TRUE {
        // 非 WinUSB 驱动（如 usbccgp 父接口、ADB 驱动等）→ 不是 fastboot 接口
        CloseHandle(h);
        return false;
    }

    let mut is_fb = iface_is_fastboot(winusb_handle, 0);
    if !is_fb {
        // 复合设备：在关联接口 1..=15 中查找 fastboot 接口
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

/// 构造 WinUSB 客户端（减少重复）
unsafe fn make_winusb_client(
    interface: HANDLE,
    handle: WINUSB_INTERFACE_HANDLE,
    read_pipe: u8,
    write_pipe: u8,
    vid: u16,
    pid: u16,
) -> WinUsbFastbootClient {
    WinUsbFastbootClient {
        transport: Transport::WinUsb {
            interface,
            handle,
            read_pipe,
            write_pipe,
        },
        max_out: 1024 * 1024,
        // 读取缓冲 1MiB：upload 回读大分区时避免每 1KB 一次 ReadFile/WinUsb_ReadPipe
        // （此前固定 1024 字节，百 MB 分区需数十万次小读，极慢）。响应包通常很小，大缓冲无副作用。
        max_in: 1024 * 1024,
        vid,
        pid,
    }
}

/// 为 WinUSB 读管道设置传输超时，避免离线命令后设备不回包时读取无限阻塞。
unsafe fn set_winusb_read_timeout(handle: WINUSB_INTERFACE_HANDLE, read_pipe: u8) {
    let t = READ_TIMEOUT_MS;
    WinUsb_SetPipePolicy(
        handle,
        read_pipe,
        PIPE_TRANSFER_TIMEOUT,
        std::mem::size_of::<u32>() as u32,
        &t as *const u32 as *const std::ffi::c_void,
    );
}

/// 以 WinUSB 方式打开一个设备接口路径，返回 `(客户端, 是否 fastboot 标准接口)`。
///
/// 打开策略严格对齐 libusb 的 Windows WinUSB 后端（windows_winusb.c）：
/// 1. `CreateFileW(GENERIC_READ | GENERIC_WRITE, FILE_FLAG_OVERLAPPED, ...)`——
///    WinUsb_Initialize 硬性要求句柄以重叠 I/O 打开，否则返回错误码 6（非 WinUSB 设备）。
///    libusb 不做 GENERIC_WRITE 回退：若驱动拒绝读访问，该句柄本就无法 ReadPipe，跳过才正确。
/// 2. `WinUsb_Initialize` 成功后，在接口 0 及其关联接口（复合设备）中查找含读写批量管道的接口，
///    并用 `iface_is_fastboot` 校验该接口是否为 fastboot 标准接口（FF/42/03）。
///
/// 返回 bool = 是否为标准 fastboot 接口：上层据此在「多个 WinUSB 接口」的复合设备上
/// 优先选择 fastboot 接口，找不到时再退回到任意含批量端点的 WinUSB 接口。
/// `vid`/`pid` 仅用于记录到客户端，供 reboot 后判断设备是否已切换到不同 PID 的新模式。
unsafe fn open_winusb_path(path: &str, vid: u16, pid: u16) -> Option<(WinUsbFastbootClient, bool)> {
    let pw: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    // 第 1 步：打开设备句柄（必须 FILE_FLAG_OVERLAPPED，理由同上）。
    // 注意：设备刚进入 Fastboot 模式 / 刚插拔时，WinUSB 驱动可能尚未完成绑定，
    // CreateFile 会短暂返回 ACCESS_DENIED(5)。此时重试若干次即可平滑这一瞬态，
    // 避免把"驱动未就绪"误判为"非 WinUSB 设备"而放弃整个连接。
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
        // 仅对 ACCESS_DENIED 重试（驱动未就绪）；其他错误（如路径不存在=2）立即放弃
        if last_err != 5 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
    if h == INVALID_HANDLE_VALUE {
        debug!("CreateFile 打开失败 (错误码 {})", last_err);
        return None;
    }

    // 第 2 步：WinUsb_Initialize
    let mut winusb_handle: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
    if WinUsb_Initialize(h, &mut winusb_handle) != TRUE {
        // 错误码 6 = ERROR_INVALID_HANDLE：句柄有效但背后驱动不是 WinUSB
        // （如 usbccgp 父接口），需改用复合子接口 MI_xx 路径。
        let e = GetLastError();
        debug!(
            "WinUsb_Initialize 失败 (错误码 {}{})，该路径背后可能不是 WinUSB 驱动",
            e,
            if e == 6 { "：非 WinUSB 设备" } else { "" }
        );
        CloseHandle(h);
        return None;
    }

    // 第 3 步：在接口 0 及关联接口中查找读写管道，并校验是否为 fastboot 标准接口。
    // 主接口（索引 0）
    if let Some((read_pipe, write_pipe)) = query_pipes(winusb_handle, 0) {
        let canonical = iface_is_fastboot(winusb_handle, 0);
        debug!(
            "WinUSB 接口0 连接成功 (r=0x{:02X} w=0x{:02X}, fastboot接口={})",
            read_pipe, write_pipe, canonical
        );
        // 为读管道设置传输超时，防止离线命令后设备不回包时 read_raw 一直阻塞。
        set_winusb_read_timeout(winusb_handle, read_pipe);
        return Some((make_winusb_client(h, winusb_handle, read_pipe, write_pipe, vid, pid), canonical));
    }

    // 复合设备：遍历关联接口 1..=15
    debug!("接口 0 无可用读写管道，尝试关联接口 (WinUsb_GetAssociatedInterface)");
    for iface in 1u8..=15 {
        let mut assoc: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
        if WinUsb_GetAssociatedInterface(winusb_handle, iface, &mut assoc) == TRUE {
            if let Some((read_pipe, write_pipe)) = query_pipes(assoc, 0) {
                let canonical = iface_is_fastboot(assoc, 0);
                debug!(
                    "WinUSB 关联接口{} 连接成功 (r=0x{:02X} w=0x{:02X}, fastboot接口={})",
                    iface, read_pipe, write_pipe, canonical
                );
                set_winusb_read_timeout(assoc, read_pipe);
                return Some((make_winusb_client(h, assoc, read_pipe, write_pipe, vid, pid), canonical));
            }
            WinUsb_Free(assoc);
        }
    }

    debug!("未在任何接口找到可用的读写批量管道");
    WinUsb_Free(winusb_handle);
    CloseHandle(h);
    None
}

/// 通过枚举 USB 设备接口连接设备（libusb 在 Windows 上处理复合 USB 设备的做法）。
///
/// 关键：复合 USB 设备（如联发科 k69v1_64_k419）每个子接口（`MI_xx`）作为独立设备接口注册在
/// `GUID_DEVINTERFACE_USB_DEVICE` 下（usbccgp 为每个接口创建子 PDO）。枚举该具体接口类 GUID
/// 即可同时拿到父路径与 `&MI_xx` 子接口路径，对每个路径尝试 `open_winusb_path`：父路径背后是
/// usbccgp（非 WinUSB），`WinUsb_Initialize` 返回错误码 6 被跳过；`&MI_xx` 子接口路径
/// `WinUsb_Initialize` 成功，即真正的 fastboot 接口。
///
/// 注意：**不能用** `DIGCF_ALLCLASSES`+NULL GUID——本机实测该组合在 `SetupDiEnumDeviceInterfaces`
/// 首调即返回 ERROR_INVALID_PARAMETER(87)，枚举不到任何设备。改用具体接口类 GUID 替代。
///
/// `skip`：已在前面步骤尝试过、必失败的父路径，跳过以避免重复尝试与噪音。
unsafe fn try_connect_winusb_all(vid: u16, pid: u16, skip: Option<&str>) -> Option<WinUsbFastbootClient> {
    // 仅返回「标准 fastboot 接口」(FF/42/03)。严格排除 ADB 接口（同为 WinUSB 但协议为 0x01），
    // 避免 connect 误连到 ADB / modem / diag 等非 fastboot 接口。
    let mut canonical: Option<WinUsbFastbootClient> = None;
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
            // VID 必须匹配；PID 可选（某些路径不含 PID 时按 VID 匹配即可）
            if dvid != vid || (pid != 0 && dpid != 0 && dpid != pid) {
                continue;
            }
            debug!("[枚举] 匹配 VID/PID 的接口路径: {}", path);
            if let Some((client, true)) = open_winusb_path(&path, dvid, dpid) {
                canonical = Some(client);
            }
        }
        SetupDiDestroyDeviceInfoList(dev_info);
    }
    canonical
}

/// 打开设备接口的连接回退链：
///   1. ANDROID_USB_CLASS_ID 裸接口（Google 等单接口设备直接用此路径 WinUsb_Initialize 成功）
///   2. 枚举「全部设备接口」（复合设备子接口在此被系统枚举为独立路径；联发科 k69v1_64_k419
///      等复合 USB 设备的真实 WinUSB 接口是某个 MI_xx 子接口，必须走这一步才能拿到正确路径）
///   3. androidusb.sys 复合管道路径 <接口>\PIPE_<NN>（最后回退）
unsafe fn connect_device(info: &WinUsbDeviceInfo) -> Result<WinUsbFastbootClient> {
    // 第 1 步：尝试 ANDROID_USB_CLASS_ID 裸接口
    debug!("尝试 ANDROID_USB_CLASS_ID 裸接口: {}", info.device_name);
    if let Some((client, true)) =
        open_winusb_path(&info.device_name, info.vendor_id, info.product_id)
    {
        return Ok(client);
    }

    // 第 2 步：枚举全部设备接口，按 VID/PID 过滤后逐个 WinUsb_Initialize。
    // 复合设备（联发科等）的父接口背后是 usbccgp（非 WinUSB），真正的 WinUSB 接口是某个
    // MI_xx 子接口；系统只在此枚举中给出子接口的真实路径（手搓 &MI_xx 会得到错误码 2）。
    debug!(
        "ANDROID 裸接口不可用（非 WinUSB），枚举全部设备接口寻找 WinUSB 子接口 (VID={:04X} PID={:04X})",
        info.vendor_id, info.product_id
    );
    if let Some(client) =
        try_connect_winusb_all(info.vendor_id, info.product_id, Some(&info.device_name))
    {
        return Ok(client);
    }

    // 第 3 步：androidusb.sys 复合管道路径（最后回退）
    debug!("尝试 androidusb.sys 复合管道路径");
    if let Ok((out_index, in_index)) =
        discover_endpoints(info.vendor_id, info.product_id, info.devinst)
    {
        if let Ok(read_pipe) = open_pipe(&info.device_name, in_index) {
            if let Ok(write_pipe) = open_pipe(&info.device_name, out_index) {
                return Ok(WinUsbFastbootClient {
                    transport: Transport::Composite {
                        interface: INVALID_HANDLE_VALUE,
                        read_pipe,
                        write_pipe,
                    },
                    max_out: 1024 * 1024,
                    max_in: 1024 * 1024,
                    vid: info.vendor_id,
                    pid: info.product_id,
                });
            }
            CloseHandle(read_pipe);
        }
    }

    // 三路回退全部失败：给出清晰、可操作的报错，区分"设备没找到"和"找到了但打不开"。
    bail!(
        "无法打开 Fastboot 设备接口：设备已发现，但三种打开方式（ANDROID 裸接口 / WinUSB 子接口 / androidusb.sys 管道）均失败。\n\
         常见原因：\n\
           1) 设备未处于 Fastboot 模式（确认屏幕显示 fastboot 或 `devices` 能列出）；\n\
           2) WinUSB 驱动尚未就绪（刚插拔/重启后稍候几秒再试）；\n\
           3) 接口被其他程序占用（如原生 fastboot、ADB、刷机工具），请关闭后重试。"
    )
}
