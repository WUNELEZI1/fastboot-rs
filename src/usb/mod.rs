//! 跨平台 USB 后端：设备枚举 + Fastboot 传输。
//!
//! - Windows：WinUSB / androidusb.sys（零外部 DLL，真机验证）。
//! - Linux/macOS：vendored libusb（`libusb_backend`）。协议层对两者通用。

#![allow(
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    unsafe_op_in_unsafe_fn
)]
#![allow(clippy::upper_case_acronyms, clippy::collapsible_if)]

use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

#[cfg(windows)]
use windows_sys::Win32::Devices::Usb::GUID_DEVINTERFACE_USB_DEVICE;
#[cfg(windows)]
use windows_sys::Win32::Devices::Usb::GUID_DEVINTERFACE_USB_HUB;
#[cfg(windows)]
use windows_sys::Win32::Foundation::DEVPROPKEY;
#[cfg(windows)]
use windows_sys::core::GUID;

#[macro_use]
mod macros;
#[cfg(windows)]
mod enumerate;
#[cfg(not(windows))]
pub(crate) mod libusb_backend;
mod transport;

/// 调试开关（对应命令行 `--debug`）。
pub(crate) static DEBUG: AtomicBool = AtomicBool::new(false);

/// 开启 / 关闭调试输出。
pub fn set_debug(on: bool) {
    DEBUG.store(on, Ordering::SeqCst);
}

/// 当前是否处于调试模式。
pub fn is_debug() -> bool {
    DEBUG.load(Ordering::SeqCst)
}

#[cfg(windows)]
mod windows_constants {
    use super::*;
    /// 设备节点实例句柄（cfgmgr32 中实质为 `u32`，32 位与 64 位 Windows 均为 `u32`）。
    pub(crate) type DEVINST = u32;

    /// `ANDROID_USB_CLASS_ID` —— 直接注册在该 class 下的 Fastboot 接口（如 MTK LK bootloader）。
    pub(crate) const ANDROID_USB_CLASS_ID: GUID = GUID {
        data1: 0xF72FE0D4,
        data2: 0xCBCB,
        data3: 0x407d,
        data4: [0x88, 0x14, 0x9E, 0xD6, 0x73, 0xD0, 0xDD, 0x6B],
    };

    /// `GUID_DEVINTERFACE_USB_DEVICE` —— 所有 USB 设备接口（含复合设备 `MI_xx` 子接口）都注册于此，
    /// 覆盖未挂在 `ANDROID_USB_CLASS_ID` 下的 fastbootd（如 `18D1:4EE0`）。
    pub(crate) const GUID_USB_DEVICE: GUID = GUID_DEVINTERFACE_USB_DEVICE;

    /// 枚举时使用的 `GUID_DEVINTERFACE_USB_HUB`，用于打开父 hub 查询端点与字符串描述符。
    pub(crate) const GUID_USB_HUB: GUID = GUID_DEVINTERFACE_USB_HUB;

    /// 已知会暴露 Fastboot / Android USB 接口的厂商 VID，用于枚举预过滤。
    pub(crate) const FASTBOOT_VIDS: &[u16] = &[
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

    /// 枚举 Fastboot 设备接口时使用的接口类 GUID 列表（双路，均不使用 `DIGCF_ALLCLASSES`）。
    pub(crate) const FASTBOOT_ENUM_GUIDS: &[&GUID] = &[&ANDROID_USB_CLASS_ID, &GUID_USB_DEVICE];

    /// `DEVPKEY_Device_SerialNumber` —— Windows 设备序列号（注册表属性）。
    /// 注意 `CM_DRP_SERIAL=0x0F` 实际对应 `CM_DRP_PHYSICAL_DEVICE_OBJECT_NAME`，并非序列号；
    /// 真正的序列号属性 GUID 为 `{a45c254e-df1c-4efd-8020-67d146a850e0}`、pid = 19。
    pub(crate) const DEVPKEY_SERIAL: DEVPROPKEY = DEVPROPKEY {
        fmtid: GUID {
            data1: 0xa45c254e,
            data2: 0xdf1c,
            data3: 0x4efd,
            data4: [0x80, 0x20, 0x67, 0xd1, 0x46, 0xa8, 0x50, 0xe0],
        },
        pid: 19,
    };
}
#[cfg(windows)]
#[allow(unused_imports)]
pub use enumerate::WinUsbDeviceInfo;
#[cfg(not(windows))]
pub use libusb_backend::LibusbDeviceInfo as WinUsbDeviceInfo;
pub use transport::{FastbootClient as WinUsbFastbootClient, PieceStage, ResponseLine};
#[cfg(windows)]
pub(crate) use windows_constants::*;
