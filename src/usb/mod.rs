//! Cross-platform USB backend: native WinUSB on Windows, nusb on Linux/macOS.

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
use crate::winapi::{DEVPROPKEY, GUID, GUID_DEVINTERFACE_USB_DEVICE, GUID_DEVINTERFACE_USB_HUB};

#[macro_use]
mod macros;
#[cfg(windows)]
mod enumerate;
#[cfg(not(windows))]
mod nusb_backend;
mod transport;

/// Debug switch (command-line `--debug`).
pub(crate) static DEBUG: AtomicBool = AtomicBool::new(false);

/// Enable / disable debug output.
pub fn set_debug(on: bool) {
    DEBUG.store(on, Ordering::SeqCst);
}

/// Whether debug mode is active.
pub fn is_debug() -> bool {
    DEBUG.load(Ordering::SeqCst)
}

#[cfg(windows)]
mod windows_constants {
    use super::*;
    /// Device node instance handle (actually a `u32` in cfgmgr32, on both 32- and 64-bit Windows).
    pub(crate) type DEVINST = u32;

    /// `ANDROID_USB_CLASS_ID` -- Fastboot interfaces registered under this class (e.g. MTK LK bootloader).
    pub(crate) const ANDROID_USB_CLASS_ID: GUID = GUID {
        data1: 0xF72FE0D4,
        data2: 0xCBCB,
        data3: 0x407d,
        data4: [0x88, 0x14, 0x9E, 0xD6, 0x73, 0xD0, 0xDD, 0x6B],
    };

    /// `GUID_DEVINTERFACE_USB_DEVICE` -- every USB interface (including `MI_xx` children) registers here,
    /// covering fastbootd devices not under `ANDROID_USB_CLASS_ID` (e.g. `18D1:4EE0`).
    pub(crate) const GUID_USB_DEVICE: GUID = GUID_DEVINTERFACE_USB_DEVICE;

    /// `GUID_DEVINTERFACE_USB_HUB` used in enumeration to open the parent hub for endpoints and strings.
    pub(crate) const GUID_USB_HUB: GUID = GUID_DEVINTERFACE_USB_HUB;

    /// Vendor VIDs known to expose Fastboot / Android USB interfaces, used for pre-filtering.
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

    /// Interface-class GUIDs used for enumeration (two paths, neither uses `DIGCF_ALLCLASSES`).
    pub(crate) const FASTBOOT_ENUM_GUIDS: &[&GUID] = &[&ANDROID_USB_CLASS_ID, &GUID_USB_DEVICE];

    /// `DEVPKEY_Device_SerialNumber` -- the Windows device serial (registry property).
    /// Note `CM_DRP_SERIAL=0x0F` actually maps to `CM_DRP_PHYSICAL_DEVICE_OBJECT_NAME`, not the serial;
    /// the real serial property GUID is `{a45c254e-df1c-4efd-8020-67d146a850e0}` with pid = 19.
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
pub use enumerate::FastbootDeviceInfo;
#[cfg(not(windows))]
pub use nusb_backend::FastbootDeviceInfo;
pub use transport::{FastbootClient, PieceStage, ResponseLine};
#[cfg(windows)]
pub(crate) use windows_constants::*;
