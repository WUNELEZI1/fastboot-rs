//! Cross-platform fastboot USB backend for Linux/macOS using `nusb`.
//!
//! Windows keeps the in-tree WinUSB / androidusb.sys backend as the high-speed
//! native path. Here nusb drives usbfs (Linux) or IOKit (macOS); the fastboot
//! protocol layer stays shared and unchanged.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use nusb::transfer::{Bulk, In, Out, TransferError};
use nusb::{Device, DeviceId, DeviceInfo, Interface, MaybeFuture};

use crate::error::Result;

const FASTBOOT_CLASS: u8 = 0xFF;
const FASTBOOT_SUBCLASS: u8 = 0x42;
const FASTBOOT_PROTOCOL: u8 = 0x03;
const STREAM_CHUNK: usize = 64 * 1024;
const READ_TIMEOUT: Duration = Duration::from_millis(500);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const READ_TOTAL_TIMEOUT: Duration = Duration::from_secs(120);

/// Enumerated Fastboot device information.
#[derive(Debug, Clone)]
pub struct FastbootDeviceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: Option<String>,
    pub device_name: String,
    id: DeviceId,
    interface: u8,
}

fn interface_matches(class: u8, subclass: u8, protocol: u8) -> bool {
    class == FASTBOOT_CLASS && subclass == FASTBOOT_SUBCLASS && protocol == FASTBOOT_PROTOCOL
}

fn find_fastboot_interface(info: &DeviceInfo) -> Option<u8> {
    if let Some(i) = info
        .interfaces()
        .find(|i| interface_matches(i.class(), i.subclass(), i.protocol()))
    {
        return Some(i.interface_number());
    }
    // Vendor-class devices on macOS may need configuration 1 before descriptors
    // are visible; open only as a fallback.
    let device = info.open().wait().ok()?;
    if device.active_configuration().is_err() {
        let _ = device.set_configuration(1).wait();
    }
    let cfg = device.active_configuration().ok()?;
    for group in cfg.interfaces() {
        for alt in group.alt_settings() {
            if interface_matches(alt.class(), alt.subclass(), alt.protocol()) {
                return Some(group.interface_number());
            }
        }
    }
    None
}

/// Enumerate Fastboot USB devices.
pub(super) fn enumerate_devices() -> Vec<FastbootDeviceInfo> {
    let infos = match nusb::list_devices().wait() {
        Ok(i) => i,
        Err(e) => {
            debug!("nusb list_devices failed: {e}");
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    for info in infos {
        let Some(interface) = find_fastboot_interface(&info) else {
            continue;
        };
        let serial = info
            .serial_number()
            .map(str::to_string)
            .or_else(|| info.get_serial_number_string().wait().ok().flatten());
        let device_name = format!("{}:{}", info.bus_id(), info.device_address());
        out.push(FastbootDeviceInfo {
            vendor_id: info.vendor_id(),
            product_id: info.product_id(),
            serial_number: serial,
            device_name,
            id: info.id(),
            interface,
        });
    }
    out
}

/// Transport over claimed bulk endpoints.
pub struct NusbTransport {
    inner: Option<NusbInner>,
}

struct NusbInner {
    _device: Device,
    _interface: Interface,
    reader: nusb::io::EndpointRead<Bulk>,
    writer: nusb::io::EndpointWrite<Bulk>,
}

impl NusbTransport {
    pub(super) fn send(&mut self, data: &[u8]) -> Result<()> {
        let inner = self
            .inner
            .as_mut()
            .ok_or_else(|| crate::error::Error::msg("USB transport closed"))?;
        inner
            .writer
            .write_all(data)
            .and_then(|_| inner.writer.flush())
            .map_err(|e| crate::error::Error::msg(format!("USB bulk write failed: {e}")))?;
        Ok(())
    }

    /// Read one fastboot USB response transfer, waiting up to 120 s across idle timeouts.
    pub(super) fn read_response(&mut self) -> Result<Vec<u8>> {
        let inner = self
            .inner
            .as_mut()
            .ok_or_else(|| crate::error::Error::msg("USB transport closed"))?;
        let mut buf = vec![0u8; STREAM_CHUNK];
        let deadline = Instant::now() + READ_TOTAL_TIMEOUT;
        loop {
            match inner.reader.read(&mut buf) {
                Ok(0) => {
                    if Instant::now() >= deadline {
                        bail!("timed out waiting for USB response");
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(n) => return Ok(buf[..n].to_vec()),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                    if Instant::now() >= deadline {
                        bail!("timed out waiting for USB response");
                    }
                }
                Err(e)
                    if matches!(
                        e.get_ref().and_then(|r| r.downcast_ref::<TransferError>()),
                        Some(TransferError::Cancelled)
                    ) => {}
                Err(e) => bail!("USB bulk read failed: {e}"),
            }
        }
    }

    pub(super) fn close(&mut self) {
        self.inner.take();
    }
}

/// Open the device/interface and build a synchronous transport.
pub(super) fn open_transport(info: &FastbootDeviceInfo) -> Result<NusbTransport> {
    let dev_info = nusb::list_devices()
        .wait()
        .map_err(|e| crate::error::Error::msg(format!("failed to list USB devices: {e}")))?
        .find(|d| d.id() == info.id)
        .ok_or_else(|| crate::error::Error::msg("USB device disappeared"))?;
    let device = dev_info
        .open()
        .wait()
        .map_err(|e| crate::error::Error::msg(format!("open USB device failed: {e}")))?;
    if device.active_configuration().is_err() {
        device
            .set_configuration(1)
            .wait()
            .map_err(|e| crate::error::Error::msg(format!("set USB configuration failed: {e}")))?;
    }
    let interface = device
        .detach_and_claim_interface(info.interface)
        .wait()
        .map_err(|e| crate::error::Error::msg(format!("claim fastboot interface failed: {e}")))?;
    let desc = interface
        .descriptor()
        .ok_or_else(|| crate::error::Error::msg("missing USB interface descriptor"))?;
    let mut bulk_in = None;
    let mut bulk_out = None;
    for ep in desc.endpoints() {
        if ep.transfer_type() != nusb::descriptors::TransferType::Bulk {
            continue;
        }
        let addr = ep.address();
        if addr & 0x80 != 0 {
            bulk_in.get_or_insert(addr);
        } else {
            bulk_out.get_or_insert(addr);
        }
    }
    let bulk_in = bulk_in
        .ok_or_else(|| crate::error::Error::msg("fastboot interface has no bulk-IN endpoint"))?;
    let bulk_out = bulk_out
        .ok_or_else(|| crate::error::Error::msg("fastboot interface has no bulk-OUT endpoint"))?;
    let ep_in = interface
        .endpoint::<Bulk, In>(bulk_in)
        .map_err(|e| crate::error::Error::msg(format!("open bulk-IN endpoint failed: {e}")))?;
    let ep_out = interface
        .endpoint::<Bulk, Out>(bulk_out)
        .map_err(|e| crate::error::Error::msg(format!("open bulk-OUT endpoint failed: {e}")))?;
    let reader = ep_in.reader(STREAM_CHUNK).with_read_timeout(READ_TIMEOUT);
    let writer = ep_out
        .writer(STREAM_CHUNK)
        .with_write_timeout(WRITE_TIMEOUT);
    Ok(NusbTransport {
        inner: Some(NusbInner {
            _device: device,
            _interface: interface,
            reader,
            writer,
        }),
    })
}
