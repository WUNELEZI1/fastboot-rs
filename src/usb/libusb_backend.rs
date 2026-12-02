//! 跨平台 USB 后端（基于 `rusb` / vendored libusb）。
//!
//! Windows 主后端仍使用 WinUSB / androidusb.sys（已真机验证、零 DLL）；
//! 本模块为 Linux / macOS 提供等价的 Fastboot 传输能力：
//! - 按 USB 接口类 `FF/42/03` 识别 Fastboot（含 fastbootd）；
//! - 从标准字符串描述符读取序列号；
//! - bulk IN/OUT 读写 + 必要的 ZLP（整包长度时显式补零长度包）；
//! - 读取内核驱动自动剥离，避免 Linux 上被 usbfs 占用。
//!
//! libusb 以 `vendored` 方式静态编译，运行时不依赖系统 libusb 动态库。

use std::sync::Arc;
use std::time::Duration;

use rusb::{
    Context, Device, DeviceHandle, Direction, TransferType, UsbContext,
    constants::LIBUSB_CLASS_VENDOR_SPEC,
};

use crate::error::{Error, Result};

/// Fastboot 接口签名：vendor-specific class / subclass / protocol。
const FB_CLASS: u8 = LIBUSB_CLASS_VENDOR_SPEC;
const FB_SUBCLASS: u8 = 0x42;
const FB_PROTOCOL: u8 = 0x03;

/// 已知会暴露 Fastboot 接口的 VID，用于枚举预过滤（与 Windows 后端一致）。
const FASTBOOT_VIDS: &[u16] = &[
    0x18D1, // Google
    0x0E8D, // MediaTek
    0x04E8, // Samsung
    0x22B8, // Motorola
    0x0BB4, // HTC
    0x0FCE, // Sony
    0x12D1, // Huawei
    0x05C6, // Qualcomm
    0x1949, // Amazon
    0x2717, // Xiaomi
    0x2A70, // OnePlus
    0x2207, // Rockchip
    0x1F3A, // Allwinner
];

/// 枚举到的 Fastboot 设备（字段与 Windows 后端 `WinUsbDeviceInfo` 对齐）。
#[derive(Debug, Clone)]
pub struct LibusbDeviceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: Option<String>,
    pub device_name: String,
    /// libusb device（可克隆，连接时重新 open）。
    pub(crate) device: Device<Context>,
    pub(crate) iface: u8,
    pub(crate) bulk_in: u8,
    pub(crate) bulk_out: u8,
    pub(crate) max_packet_out: usize,
}

impl std::fmt::Display for LibusbDeviceInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.device_name)
    }
}

/// 枚举所有 Fastboot 设备（同步；libusb 调用是阻塞的）。
pub fn enumerate_devices() -> Result<Vec<LibusbDeviceInfo>> {
    let ctx = Context::new().map_err(|e| {
        Error::msg(format!(
            "初始化 libusb 失败: {e}。\n\
             提示：Linux 上请确认 libusb 可用；普通用户访问设备通常需要 udev 规则\
             （以 Google adb 的 51-android.rules 为例，将 MODE 设为 0666 并重载 udev）。"
        ))
    })?;
    let devices = ctx
        .devices()
        .map_err(|e| Error::msg(format!("枚举 USB 设备失败: {e}")))?;
    let mut out = Vec::new();
    for device in devices.iter() {
        let des = match device.device_descriptor() {
            Ok(d) => d,
            Err(_) => continue,
        };
        // 仅预过滤已知 VID 可漏掉小众设备；这里改为按接口类精确识别，
        // VID 白名单只作为快速跳过（保留但允许未知 VID 继续检查接口）。
        let _ = FASTBOOT_VIDS;
        let Some((iface, bulk_in, bulk_out, mps_out)) = find_fastboot_interface(&device, &des)
        else {
            continue;
        };
        let serial = device
            .open()
            .ok()
            .and_then(|h| read_serial(&h, &des))
            .filter(|s| !s.is_empty());
        out.push(LibusbDeviceInfo {
            vendor_id: des.vendor_id(),
            product_id: des.product_id(),
            serial_number: serial,
            device_name: format!("{:04x}:{:04x}", des.vendor_id(), des.product_id()),
            device,
            iface,
            bulk_in,
            bulk_out,
            max_packet_out: mps_out,
        });
    }
    Ok(out)
}

/// 轻量候选枚举：`reboot` 后轮询用，只返回 (VID, PID)。
pub fn enumerate_candidates() -> Vec<(u16, u16)> {
    enumerate_devices()
        .map(|devs| {
            let mut v = Vec::new();
            for d in devs {
                let pair = (d.vendor_id, d.product_id);
                if !v.contains(&pair) {
                    v.push(pair);
                }
            }
            v
        })
        .unwrap_or_default()
}

fn find_fastboot_interface(
    device: &Device<Context>,
    des: &rusb::DeviceDescriptor,
) -> Option<(u8, u8, u8, usize)> {
    for n in 0..des.num_configurations() {
        let config = match device.config_descriptor(n) {
            Ok(c) => c,
            Err(_) => continue,
        };
        for interface in config.interfaces() {
            for idesc in interface.descriptors() {
                if idesc.class_code() != FB_CLASS
                    || idesc.sub_class_code() != FB_SUBCLASS
                    || idesc.protocol_code() != FB_PROTOCOL
                {
                    continue;
                }
                let mut bulk_in = 0u8;
                let mut bulk_out = 0u8;
                let mut mps_out = 0usize;
                for ep in idesc.endpoint_descriptors() {
                    if ep.transfer_type() != TransferType::Bulk {
                        continue;
                    }
                    match ep.direction() {
                        Direction::In => bulk_in = ep.address(),
                        Direction::Out => {
                            bulk_out = ep.address();
                            mps_out = ep.max_packet_size() as usize;
                        }
                    }
                }
                if bulk_in != 0 && bulk_out != 0 {
                    return Some((idesc.interface_number(), bulk_in, bulk_out, mps_out.max(1)));
                }
            }
        }
    }
    None
}

fn read_serial(handle: &DeviceHandle<Context>, des: &rusb::DeviceDescriptor) -> Option<String> {
    handle
        .read_serial_number_string_ascii(des)
        .ok()
        .map(|s| s.trim().to_string())
}

/// 已连接的 libusb 传输句柄。
pub struct LibusbTransport {
    pub(crate) handle: Arc<Handle>,
    pub(crate) bulk_in: u8,
    pub(crate) bulk_out: u8,
    pub(crate) max_packet_out: usize,
}

pub struct Handle {
    inner: DeviceHandle<Context>,
    iface: u8,
}

impl Handle {
    /// 打开设备、必要时剥离内核驱动、声明接口。
    pub fn open(info: &LibusbDeviceInfo) -> Result<Self> {
        let handle = info
            .device
            .open()
            .map_err(|e| Error::msg(format!("打开 USB 设备失败: {e}")))?;
        // Linux 上内核驱动可能占用接口；自动剥离对 Windows/macOS 无副作用。
        let _ = handle.set_auto_detach_kernel_driver(true);
        handle
            .claim_interface(info.iface)
            .map_err(|e| Error::msg(format!("声明 Fastboot 接口失败: {e}")))?;
        Ok(Self {
            inner: handle,
            iface: info.iface,
        })
    }

    pub fn write_bulk(&self, addr: u8, data: &[u8], timeout: Duration) -> Result<usize> {
        self.inner
            .write_bulk(addr, data, timeout)
            .map_err(|e| Error::msg(format!("bulk OUT 写入失败: {e}")))
    }

    pub fn read_bulk(&self, addr: u8, buf: &mut [u8], timeout: Duration) -> Result<usize> {
        self.inner
            .read_bulk(addr, buf, timeout)
            .map_err(|e| Error::msg(format!("bulk IN 读取失败: {e}")))
    }

    pub fn clear_halt(&self, addr: u8) {
        let _ = self.inner.clear_halt(addr);
    }

    pub fn release(&self) {
        let _ = self.inner.release_interface(self.iface);
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.inner.release_interface(self.iface);
    }
}

/// 把一段数据写入 bulk OUT，长度恰为 max packet 整数倍时补一个 ZLP。
pub fn write_chunked(
    handle: &Handle,
    addr: u8,
    data: &[u8],
    mps: usize,
    timeout: Duration,
) -> Result<()> {
    let mps = mps.max(1);
    let mut offset = 0usize;
    while offset < data.len() {
        let end = (offset + mps).min(data.len());
        let written = handle.write_bulk(addr, &data[offset..end], timeout)?;
        if written == 0 {
            return Err(Error::msg("bulk OUT 零字节写入，设备可能已断开"));
        }
        offset += written;
    }
    if !data.is_empty() && data.len().is_multiple_of(mps) {
        let _ = handle.write_bulk(addr, &[], timeout);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_aosp_fastboot() {
        assert_eq!(FB_CLASS, 0xFF);
        assert_eq!(FB_SUBCLASS, 0x42);
        assert_eq!(FB_PROTOCOL, 0x03);
    }

    #[test]
    fn enumerate_does_not_panic_without_device() {
        // 无设备时应返回空列表或明确错误，不得 panic。
        let _ = enumerate_devices();
    }
}
