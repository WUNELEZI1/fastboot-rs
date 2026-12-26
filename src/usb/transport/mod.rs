//! Connection / transport / Fastboot protocol.
//!
//! Windows: a three-step open fallback chain over WinUSB / androidusb.sys.
//! The protocol layer is shared across platforms; only the low-level primitives switch per platform.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(windows)]
use crate::winapi::{
    CM_Get_Parent, CloseHandle, CreateFileW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, DeviceIoControl,
    FALSE, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_READ, GENERIC_WRITE,
    GUID, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION, IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX,
    OPEN_EXISTING, ReadFile, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW, TRUE,
    USB_CONFIGURATION_DESCRIPTOR_TYPE, USB_DESCRIPTOR_REQUEST, USB_DESCRIPTOR_REQUEST_0,
    USB_ENDPOINT_DESCRIPTOR_TYPE, USB_INTERFACE_DESCRIPTOR, USB_INTERFACE_DESCRIPTOR_TYPE,
    USB_NODE_CONNECTION_INFORMATION_EX, USB_STRING_DESCRIPTOR, USB_STRING_DESCRIPTOR_TYPE,
    WINUSB_INTERFACE_HANDLE, WINUSB_PIPE_INFORMATION, WinUsb_Free, WinUsb_GetAssociatedInterface,
    WinUsb_Initialize, WinUsb_QueryInterfaceSettings, WinUsb_QueryPipe, WinUsb_ReadPipe,
    WinUsb_SetPipePolicy, WinUsb_WritePipe, WriteFile,
};

use crate::error::Result;
use crate::usb::FastbootDeviceInfo;
#[cfg(windows)]
use crate::usb::enumerate::{collect_interface_paths, parse_vid_pid, read_interface_path};
#[cfg(windows)]
use crate::usb::{DEVINST, FASTBOOT_ENUM_GUIDS, GUID_USB_HUB};

/// Bulk read timeout (ms), so `read_raw` never blocks forever after an offline command.
#[cfg(windows)]
const READ_TIMEOUT_MS: u32 = 2000;
/// WinUSB pipe policy: transfer timeout (0x03 per usbioctl.h).
#[cfg(windows)]
const PIPE_TRANSFER_TIMEOUT: u32 = 0x03;
/// USB endpoint transfer type: BULK.
#[cfg(windows)]
const ENDPOINT_TRANSFER_TYPE_BULK: u8 = 0x02;
/// `USB_CONNECTION_STATUS::DeviceConnected`.
#[cfg(windows)]
const USB_CONNECTION_STATUS_CONNECTED: u32 = 1;

/// Whether an error is an endpoint read timeout (121 / `ERROR_SEM_TIMEOUT`), used for bounded retries.
fn is_sem_timeout(e: &crate::error::Error) -> bool {
    #[cfg(windows)]
    {
        e.to_string().contains("error code 121")
    }
    #[cfg(not(windows))]
    {
        let _ = e;
        false
    }
}

// ==================== transport backends ====================

enum Transport {
    /// androidusb.sys composite interface: interface handle plus bulk read/write pipe handles.
    #[cfg(windows)]
    Composite {
        interface: HANDLE,
        read_pipe: HANDLE,
        write_pipe: HANDLE,
    },
    /// WinUSB device: interface handle, WinUSB handle and pipe ids.
    #[cfg(windows)]
    WinUsb {
        interface: HANDLE,
        handle: WINUSB_INTERFACE_HANDLE,
        read_pipe: u8,
        write_pipe: u8,
    },
    /// Fastboot over TCP (official `-s tcp:HOST[:PORT]`).
    Tcp(crate::fastboot_tcp::TcpFastboot),
    /// Fastboot over UDP (official `-s udp:HOST[:PORT]`).
    Udp(crate::fastboot_udp::UdpFastboot),
    /// Fastboot over USB via nusb (Linux/macOS).
    #[cfg(not(windows))]
    Nusb(Box<crate::usb::nusb_backend::NusbTransport>),
    /// Closed / released transport.
    Closed,
}

unsafe impl Send for Transport {}
unsafe impl Sync for Transport {}

impl Drop for Transport {
    fn drop(&mut self) {
        #[cfg(windows)]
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
                    interface, handle, ..
                } => {
                    WinUsb_Free(*handle);
                    if *interface != INVALID_HANDLE_VALUE {
                        CloseHandle(*interface);
                    }
                }
                // Network transports and the closed state need no explicit teardown.
                Transport::Tcp(_) | Transport::Udp(_) | Transport::Closed => {}
            }
        }
    }
}

// ==================== Fastboot response types ====================

#[derive(Debug, PartialEq, Eq)]
enum FastbootResponse {
    Okay(String),
    Info(String),
    Text(String),
    Fail(String),
    Data(u32),
}

/// Semantic form of one Fastboot response line, rendered upstream in native fastboot format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseLine {
    /// INFO response, rendered as `(bootloader) <text>`.
    Info(String),
    /// TEXT response, printed verbatim.
    Text(String),
    /// OKAY response (possibly with OKAY data).
    Okay(String),
    /// FAIL response (with the device-provided reason).
    Fail(String),
    /// DATA response (with the number of bytes that follow).
    Data(u32),
}

/// Stage events during sparse chunk flashing, rendered by `flash`'s `on_piece` callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceStage {
    Sending,
    Written,
}

// ==================== client ====================

/// Fastboot client: WinUSB on Windows, vendored libusb elsewhere.
pub struct FastbootClient {
    transport: Transport,
    max_out: usize,
    max_in: usize,
    /// `max-download-size` cache. Official fastboot queries it once per session;
    /// caching likewise avoids a getvar per command (and keeps the command sequence identical).
    max_download: Option<u32>,
    /// Device VID/PID recorded at connect time, used after reboot to detect a new mode with a different PID.
    pub(crate) vid: u16,
    pub(crate) pid: u16,
}

#[cfg(windows)]
mod connect;
mod flash_ops;
mod ops;
#[cfg(windows)]
mod winusb;

impl FastbootClient {
    /// Enumerate all Fastboot devices. Serials are read from USB descriptors without connecting, so this is synchronous.
    pub fn enumerate() -> Result<Vec<FastbootDeviceInfo>> {
        #[cfg(windows)]
        {
            Ok(unsafe { crate::usb::enumerate::find_fastboot_devices() })
        }
        #[cfg(not(windows))]
        {
            Ok(crate::usb::nusb_backend::enumerate_devices())
        }
    }

    /// Lightweight candidate enumeration: `(VID, PID)` of every real Fastboot interface (FF/42/03), polled after `reboot`.
    /// Validates interface descriptors only (no serial reads) with bounded cost; FF/42/03 checks reject ADB/MTP.
    pub fn enumerate_candidates() -> Vec<(u16, u16)> {
        #[cfg(windows)]
        {
            let mut out: Vec<(u16, u16)> = Vec::new();
            for guid in FASTBOOT_ENUM_GUIDS {
                let paths = unsafe { collect_interface_paths(guid) };
                for (path, _) in paths {
                    if !unsafe { is_fastboot_interface(&path) } {
                        continue;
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
        #[cfg(not(windows))]
        {
            let mut out: Vec<(u16, u16)> = Vec::new();
            for d in Self::enumerate().unwrap_or_default() {
                let pair = (d.vendor_id, d.product_id);
                if !out.contains(&pair) {
                    out.push(pair);
                }
            }
            out
        }
    }

    /// Connect to a network device (official `-s tcp:HOST[:PORT]` or `udp:HOST[:PORT]`).
    pub fn connect_tcp(spec: &str) -> Result<Self> {
        if spec.starts_with("udp:") {
            let (host, port) = crate::fastboot_udp::parse_udp_spec(spec)?;
            let u = crate::fastboot_udp::UdpFastboot::connect(&host, port)?;
            return Ok(Self {
                transport: Transport::Udp(u),
                max_out: 8192,
                max_in: 1 << 20,
                max_download: None,
                vid: 0,
                pid: 0,
            });
        }
        let (host, port) = crate::fastboot_tcp::parse_tcp_spec(spec)?;
        let t = crate::fastboot_tcp::TcpFastboot::connect(&host, port)?;
        Ok(Self {
            transport: Transport::Tcp(t),
            max_out: 1 << 20,
            max_in: 1 << 20,
            max_download: None,
            vid: 0,
            pid: 0,
        })
    }

    /// Connect to a Fastboot device.
    pub fn connect(info: &FastbootDeviceInfo) -> Result<Self> {
        #[cfg(windows)]
        {
            unsafe { connect::connect_device(info) }
        }
        #[cfg(not(windows))]
        {
            let transport = crate::usb::nusb_backend::open_transport(info)?;
            Ok(Self {
                transport: Transport::Nusb(Box::new(transport)),
                max_out: 1 << 20,
                max_in: 1 << 20,
                max_download: None,
                vid: info.vendor_id,
                pid: info.product_id,
            })
        }
    }

    // ---- low-level USB communication ----

    fn send_data(&mut self, data: &[u8]) -> Result<()> {
        if crate::usb::is_debug() {
            crate::trace!("usb write {} bytes", data.len());
        }
        match &mut self.transport {
            Transport::Tcp(t) => t.send(data)?,
            Transport::Udp(u) => u.send(data)?,
            #[cfg(not(windows))]
            Transport::Nusb(n) => n.send(data)?,
            #[cfg(windows)]
            Transport::Composite { write_pipe, .. } => unsafe {
                let mut written = 0u32;
                if WriteFile(
                    *write_pipe,
                    data.as_ptr(),
                    data.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                ) == FALSE
                {
                    bail!("endpoint write failed: error code {}", GetLastError());
                }
            },
            #[cfg(windows)]
            Transport::WinUsb {
                handle, write_pipe, ..
            } => unsafe {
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
                    bail!("endpoint write failed: error code {}", GetLastError());
                }
            },
            Transport::Closed => bail!("transport closed"),
        }
        Ok(())
    }

    /// Read a response from the IN endpoint. `SEM_TIMEOUT(121)` triggers bounded retries for long operations.
    fn read_raw(&mut self) -> Result<Vec<u8>> {
        const MAX_TIMEOUT_RETRIES: u32 = 60;
        for attempt in 0..MAX_TIMEOUT_RETRIES {
            match self.read_raw_once() {
                Err(e) if is_sem_timeout(&e) && attempt + 1 < MAX_TIMEOUT_RETRIES => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    continue;
                }
                other => return other,
            }
        }
        unreachable!()
    }

    fn read_raw_once(&mut self) -> Result<Vec<u8>> {
        match &mut self.transport {
            Transport::Tcp(t) => t.read_response(),
            Transport::Udp(u) => u.read_response(),
            #[cfg(not(windows))]
            Transport::Nusb(n) => n.read_response(),
            #[cfg(windows)]
            Transport::Composite { read_pipe, .. } => unsafe {
                let mut buf = vec![0u8; self.max_in.max(64).max(1024)];
                let mut transferred = 0u32;
                if ReadFile(
                    *read_pipe,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut transferred,
                    std::ptr::null_mut(),
                ) == FALSE
                {
                    bail!("endpoint read failed: error code {}", GetLastError());
                }
                buf.truncate(transferred as usize);
                Ok(buf)
            },
            #[cfg(windows)]
            Transport::WinUsb {
                handle, read_pipe, ..
            } => unsafe {
                let mut buf = vec![0u8; self.max_in.max(64).max(1024)];
                let mut transferred = 0u32;
                if WinUsb_ReadPipe(
                    *handle,
                    *read_pipe,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut transferred,
                    std::ptr::null_mut(),
                ) == FALSE
                {
                    bail!("endpoint read failed: error code {}", GetLastError());
                }
                buf.truncate(transferred as usize);
                Ok(buf)
            },
            Transport::Closed => bail!("transport closed"),
        }
    }

    // ---- protocol ----

    fn parse_resp(bytes: &[u8]) -> Result<FastbootResponse> {
        if bytes.len() < 4 {
            bail!("USB response too short: {} bytes", bytes.len());
        }
        let status = std::str::from_utf8(&bytes[..4])
            .map_err(|e| anyhow!("failed to parse response status: {e}"))?;
        let data_end = bytes[4..]
            .iter()
            .position(|&b| b == 0x00)
            .unwrap_or(bytes.len() - 4);
        let data = std::str::from_utf8(&bytes[4..4 + data_end])
            .map_err(|e| anyhow!("failed to parse response data: {e}"))?
            .trim();
        match status {
            "OKAY" => Ok(FastbootResponse::Okay(data.to_string())),
            "FAIL" => Ok(FastbootResponse::Fail(data.to_string())),
            "INFO" => Ok(FastbootResponse::Info(data.to_string())),
            "TEXT" => Ok(FastbootResponse::Text(data.to_string())),
            "DATA" => {
                let size = u32::from_str_radix(data, 16)
                    .map_err(|_| anyhow!("failed to parse DATA response length: {data}"))?;
                Ok(FastbootResponse::Data(size))
            }
            // AOSP fastboot treats an unrecognised status word as a FAILED
            // response with this exact reason (e.g. U-Boot `getvar all`
            // returning MORE). Rendering it as Fail makes every caller show
            // the official `FAILED (Device sent unknown status code: X)` line.
            _ => Ok(FastbootResponse::Fail(format!(
                "Device sent unknown status code: {status}"
            ))),
        }
    }

    /// Send a command and collect all response lines (INFO/TEXT/Okay/Fail/Data).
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

    /// Close the USB connection and release handles so the device re-enumerates cleanly (required after reboot).
    pub fn close(&mut self) {
        match &mut self.transport {
            Transport::Tcp(t) => t.close(),
            Transport::Udp(u) => u.close(),
            #[cfg(not(windows))]
            Transport::Nusb(n) => n.close(),
            #[cfg(windows)]
            Transport::WinUsb { interface, .. } => unsafe {
                // After an offline command the device is often in a surprise-removed state, where WinUsb_Free may block or
                // fault; closing the underlying file handle releases the interface and process exit reclaims the rest.
                if *interface != INVALID_HANDLE_VALUE {
                    CloseHandle(*interface);
                }
            },
            #[cfg(windows)]
            Transport::Composite {
                interface,
                read_pipe,
                write_pipe,
            } => unsafe {
                if *read_pipe != INVALID_HANDLE_VALUE {
                    CloseHandle(*read_pipe);
                }
                if *write_pipe != INVALID_HANDLE_VALUE {
                    CloseHandle(*write_pipe);
                }
                if *interface != INVALID_HANDLE_VALUE {
                    CloseHandle(*interface);
                }
            },
            Transport::Closed => {}
        }
        self.transport = Transport::Closed;
    }

    /// Fetch a single variable (prefer OKAY data, then INFO text).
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
                ResponseLine::Fail(r) => bail!("getvar failed: {r}"),
                ResponseLine::Data(_) => {}
            }
        }
        if !okay.is_empty() {
            Ok(okay)
        } else if !info_acc.is_empty() {
            Ok(info_acc)
        } else {
            bail!("getvar failed: {name}")
        }
    }

    pub fn run_cmd_check(&mut self, cmd: &str) -> Result<()> {
        let lines = self.command(cmd)?;
        for l in &lines {
            if let ResponseLine::Fail(r) = l {
                debug!("command '{cmd}' rejected by device: {r}");
                bail!("{r}");
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
pub(crate) use connect::{read_serial_via_fastboot, read_serial_via_hub};
#[cfg(windows)]
pub(crate) use winusb::is_fastboot_interface;
