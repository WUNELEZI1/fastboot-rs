//! Connection / transport / Fastboot protocol.
//!
//! Windows: a three-step open fallback chain over WinUSB / androidusb.sys.
//! The protocol layer is shared across platforms; only the low-level primitives switch per platform.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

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
use crate::usb::WinUsbDeviceInfo;
use crate::usb::enumerate::{collect_interface_paths, parse_vid_pid, read_interface_path};
use crate::usb::{DEVINST, FASTBOOT_ENUM_GUIDS, GUID_USB_HUB};

/// Bulk read timeout (ms), so `read_raw` never blocks forever after an offline command.
const READ_TIMEOUT_MS: u32 = 2000;
/// WinUSB pipe policy: transfer timeout (0x03 per usbioctl.h).
const PIPE_TRANSFER_TIMEOUT: u32 = 0x03;
/// USB endpoint transfer type: BULK.
const ENDPOINT_TRANSFER_TYPE_BULK: u8 = 0x02;
/// `USB_CONNECTION_STATUS::DeviceConnected`。
const USB_CONNECTION_STATUS_CONNECTED: u32 = 1;

/// Whether an error is an endpoint read timeout (121 / `ERROR_SEM_TIMEOUT`), used for bounded retries.
fn is_sem_timeout(e: &crate::error::Error) -> bool {
    e.to_string().contains("error code 121")
}

// ==================== transport backends ====================

enum Transport {
    /// androidusb.sys composite interface: interface handle plus bulk read/write pipe handles.
    Composite {
        interface: HANDLE,
        read_pipe: HANDLE,
        write_pipe: HANDLE,
    },
    /// WinUSB device: interface handle, WinUSB handle and pipe ids.
    WinUsb {
        interface: HANDLE,
        handle: WINUSB_INTERFACE_HANDLE,
        read_pipe: u8,
        write_pipe: u8,
    },
    /// Fastboot over TCP (official `-s tcp:HOST[:PORT]`).
    Tcp(crate::fastboot_tcp::TcpFastboot),
}

unsafe impl Send for Transport {}
unsafe impl Sync for Transport {}

impl Drop for Transport {
    fn drop(&mut self) {
        unsafe {
            match self {
                // TcpFastboot closes its socket on drop; nothing extra to do.
                Transport::Tcp(_) => {}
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

impl FastbootClient {
    /// Enumerate all Fastboot devices. Serials are read from USB descriptors without connecting, so this is synchronous.
    pub fn enumerate() -> Result<Vec<WinUsbDeviceInfo>> {
        Ok(unsafe { crate::usb::enumerate::find_fastboot_devices() })
    }

    /// Lightweight candidate enumeration: `(VID, PID)` of every real Fastboot interface (FF/42/03), polled after `reboot`.
    /// Validates interface descriptors only (no serial reads) with bounded cost; FF/42/03 checks reject ADB/MTP.
    pub fn enumerate_candidates() -> Vec<(u16, u16)> {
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

    /// Connect to a network device (official `-s tcp:HOST[:PORT]`). `udp:` is explicitly unsupported.
    pub fn connect_tcp(spec: &str) -> Result<Self> {
        if spec.starts_with("udp:") {
            return Err(crate::fastboot_tcp::unsupported_udp(spec));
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
    pub fn connect(info: &WinUsbDeviceInfo) -> Result<Self> {
        unsafe { windows_connect::connect_device(info) }
    }

    // ---- low-level USB communication ----

    fn send_data(&mut self, data: &[u8]) -> Result<()> {
        unsafe {
            match &mut self.transport {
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
                        bail!("endpoint write failed: error code {}", GetLastError());
                    }
                }
                Transport::Tcp(t) => {
                    t.send(data)?;
                }
                Transport::WinUsb {
                    handle, write_pipe, ..
                } => {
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
                }
            }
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
        let mut buf = vec![0u8; self.max_in.max(64).max(1024)];
        let mut transferred = 0u32;
        unsafe {
            match &mut self.transport {
                Transport::Tcp(t) => return t.read_response(),
                Transport::Composite { read_pipe, .. } => {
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
                }
                Transport::WinUsb {
                    handle, read_pipe, ..
                } => {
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
                }
            }
        }
        buf.truncate(transferred as usize);
        Ok(buf)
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

    /// Send a command without waiting (reboot/continue/powerdown), still attempting one read for confirmation.
    pub fn send_only(&mut self, cmd: &str) -> Result<()> {
        self.send_data(cmd.as_bytes())?;
        if let Ok(resp) = self.read_raw() {
            let _ = Self::parse_resp(&resp);
        }
        Ok(())
    }

    /// Close the USB connection and release handles so the device re-enumerates cleanly (required after reboot).
    pub fn close(&mut self) {
        unsafe {
            match &mut self.transport {
                Transport::Tcp(t) => {
                    t.close();
                }
                Transport::WinUsb { interface, .. } => {
                    // After an offline command the device is often in a surprise-removed state, where WinUsb_Free may block or
                    // fault; closing the underlying file handle releases the interface and process exit reclaims the rest.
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
            self.transport = Transport::Composite {
                interface: INVALID_HANDLE_VALUE,
                read_pipe: INVALID_HANDLE_VALUE,
                write_pipe: INVALID_HANDLE_VALUE,
            };
        }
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

    /// Flash a partition: auto-detect sparse and resparse into chunks when oversized.
    pub fn flash(
        &mut self,
        partition: &str,
        image_data: &[u8],
        progress: Option<Arc<AtomicU64>>,
        mut on_piece: Option<&mut dyn FnMut(PieceStage, usize, usize, usize)>,
    ) -> Result<()> {
        let block = self.safe_block_size();
        match crate::fstoolkit::image::sparse::SparseImage::parse(image_data) {
            Ok(img) => {
                self.maybe_resize_for_flash(partition, img.expanded_size())?;
                let max = self.max_download_size();
                if max > 0 && (image_data.len() as u32) <= max {
                    self.download_and_flash(partition, image_data, block, progress)
                } else {
                    let pieces = img.resparse(max as usize)?;
                    let total = pieces.len();
                    for (idx, piece) in pieces.iter().enumerate() {
                        if let Some(cb) = on_piece.as_mut() {
                            cb(PieceStage::Sending, idx + 1, total, piece.len());
                        }
                        let t0 = std::time::Instant::now();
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
            Err(crate::fstoolkit::image::sparse::SparseError::NotSparse) => {
                self.maybe_resize_for_flash(partition, image_data.len() as u64)?;
                let data = self.trim_avb_footer(partition, image_data);
                self.flash_raw(partition, data, block, progress)
            }
            Err(e) => bail!("failed to parse sparse image: {e}"),
        }
    }

    /// Before flashing a dynamic partition: resize up first when `need` exceeds `partition-size`.
    fn maybe_resize_for_flash(&mut self, partition: &str, need: u64) -> Result<()> {
        if need == 0 {
            return Ok(());
        }
        let is_logical = match self.get_var(&format!("is-logical:{partition}")) {
            Ok(v) => v.trim().eq_ignore_ascii_case("yes"),
            Err(_) => return Ok(()),
        };
        if !is_logical {
            return Ok(());
        }
        let cur = match self.get_var(&format!("partition-size:{partition}")) {
            Ok(v) => crate::parse_size(&v).unwrap_or(0),
            Err(_) => return Ok(()),
        };
        if cur > 0 && need > cur {
            let aligned = match self.get_var("erase-block-size") {
                Ok(v) => {
                    let eb = crate::parse_size(&v).unwrap_or(1);
                    if eb > 1 { need.div_ceil(eb) * eb } else { need }
                }
                Err(_) => need,
            };
            self.run_cmd_check(&format!("resize-logical-partition:{partition}:{aligned}"))?;
        }
        Ok(())
    }

    /// Erase a partition (checks the response so a refusal is not reported as success).
    pub fn erase(&mut self, partition: &str) -> Result<()> {
        self.run_cmd_check(&format!("erase:{partition}"))
    }

    /// Download data into the device buffer (for `stage` / `boot`, etc.).
    pub fn download(&mut self, data: &[u8], progress: Option<Arc<AtomicU64>>) -> Result<()> {
        let block = self.safe_block_size();
        self.max_out = block;
        let mut dl = self.start_download(data.len() as u32, progress)?;
        dl.send_all(data)?;
        dl.finish()?;
        Ok(())
    }

    /// Read `size` bytes from the device into `writer` (for `upload`; streaming avoids OOM on large partitions).
    fn read_data_to<W: std::io::Write>(&mut self, size: u32, writer: &mut W) -> Result<()> {
        let mut remaining = size;
        while remaining > 0 {
            let resp = self.read_raw()?;
            let take = resp.len().min(remaining as usize);
            if take > 0 {
                writer
                    .write_all(&resp[..take])
                    .map_err(|e| anyhow!("failed to write upload data: {e}"))?;
                remaining -= take as u32;
            }
            if remaining == 0 {
                break;
            }
        }
        loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => return Ok(()),
                FastbootResponse::Fail(reason) => bail!("upload finalize failed: {reason}"),
                FastbootResponse::Data(_) => {
                    bail!("unexpected upload response (DATA after data phase)")
                }
            }
        }
    }

    /// Read partition contents into a file (`upload` / `fetch`).
    pub fn upload_to_file(&mut self, partition: &str, out: &mut std::fs::File) -> Result<u64> {
        self.send_data(format!("upload:{partition}").as_bytes())?;
        let size = loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Data(sz) => break sz,
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => bail!("upload did not return DATA"),
                FastbootResponse::Fail(reason) => bail!("upload:{partition} failed: {reason}"),
            }
        };
        self.read_data_to(size, out)?;
        Ok(size as u64)
    }

    /// Read the device stage buffer into a file (the reverse of `stage`, which downloads a local file
    /// into the device buffer). Sends `get_staged`, reads `DATA<size>` and
    /// streams the payload into `out` (avoiding large buffers).
    pub fn get_staged_to_file(&mut self, out: &mut std::fs::File) -> Result<u64> {
        self.send_data(b"get_staged")?;
        let size = loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Data(sz) => break sz,
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => bail!("get_staged did not return DATA"),
                FastbootResponse::Fail(reason) => bail!("get_staged failed: {reason}"),
            }
        };
        self.read_data_to(size, out)?;
        Ok(size as u64)
    }

    /// Clear the GSI install state (fastbootd) by sending `gsi:wipe`.
    pub fn gsi_wipe(&mut self) -> Result<()> {
        self.run_cmd_check("gsi:wipe")
    }

    /// Download the kernel (and optional ramdisk) to the buffer, then send `boot` without flashing.
    /// Boot an already-built boot image from RAM (no flashing).
    ///
    /// Official fastboot sends `download:<size>` with the whole image and then a bare `boot`,
    /// not `boot:<kernel>:<ramdisk>:<second>`; the latter is a misuse found in some implementations
    /// (including older versions of this file); real devices accept only the former.
    pub fn boot(&mut self, image: &[u8]) -> Result<()> {
        self.download(image, None)?;
        self.run_cmd_check("boot")
    }

    /// Create a logical partition with size aligned to `erase-block-size`.
    pub fn create_logical_partition(&mut self, partition: &str, size: u64) -> Result<()> {
        let aligned = match self.get_var("erase-block-size") {
            Ok(s) => {
                let eb = crate::parse_size(&s).unwrap_or(1);
                if eb > 1 { size.div_ceil(eb) * eb } else { size }
            }
            Err(_) => size,
        };
        self.run_cmd_check(&format!("create-logical-partition:{partition}:{aligned}"))
    }

    /// Update the super partition: download the image and flash it; retrofit devices first send `oem allow-flash-super`.
    pub fn update_super(&mut self, data: &[u8]) -> Result<()> {
        if let Ok(name) = self.get_var("super-partition-name") {
            let name = name.trim();
            if !name.is_empty() && name != "super" {
                let _ = self.run_cmd_check("oem allow-flash-super");
            }
        }
        self.flash("super", data, None, None)
    }

    /// Install a GSI (download the image into the buffer, then send `gsi`).
    pub fn gsi(&mut self, data: &[u8]) -> Result<()> {
        self.download(data, None)?;
        self.run_cmd_check("gsi")
    }

    /// Run snapshot-update (`cancel` / `merge`).
    pub fn snapshot_update(&mut self, action: &str) -> Result<()> {
        let cmd = format!("snapshot-update {action}");
        self.send_data(cmd.as_bytes())?;
        loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Info(t) => eprintln!("(bootloader) {t}"),
                FastbootResponse::Text(t) => eprintln!("{t}"),
                FastbootResponse::Okay(_) => return Ok(()),
                FastbootResponse::Fail(reason) => bail!("{cmd} failed: {reason}"),
                _ => bail!("unexpected {cmd} response"),
            }
        }
    }

    /// Install a signature (download 256 bytes, then send `signature`).
    pub fn signature(&mut self, data: &[u8]) -> Result<()> {
        self.download(data, None)?;
        self.run_cmd_check("signature")
    }

    /// Format a partition with self-contained ext4 / f2fs / raw images (see [`crate::ext4`] and `fstoolkit::fs::f2fs`).
    /// Format a partition. `size_override` comes from `format:FS:SIZE`; when None the device's
    /// `partition-size` is queried.
    pub fn format_partition(
        &mut self,
        partition: &str,
        fs_type: Option<&str>,
        size_override: Option<u64>,
    ) -> Result<()> {
        let size = match size_override {
            Some(v) => v,
            None => {
                let size_str = self.get_var(&format!("partition-size:{partition}"))?;
                crate::ext4::parse_u64_hex(&size_str)?
            }
        };

        let fstype = match fs_type {
            Some(t) => t.to_string(),
            None => self
                .get_var(&format!("partition-type:{partition}"))
                .map(|t| t.trim().to_lowercase())
                .unwrap_or_else(|_| "ext4".to_string()),
        };

        match fstype.as_str() {
            "ext4" | "ext3" | "ext2" => {
                debug!(
                    "filesystem: {} (partition: '{}', size: {} bytes)",
                    fstype, partition, size
                );
                let prefix = crate::ext4::create_minimal_ext4(size);
                self.flash_sparse_from_prefix(partition, &prefix)?;
            }
            "f2fs" => {
                debug!(
                    "filesystem: f2fs (partition: '{}', size: {} bytes)",
                    partition, size
                );
                let prefix = crate::fstoolkit::fs::f2fs::create_minimal_f2fs(size);
                self.flash_sparse_from_prefix(partition, &prefix)?;
            }
            "raw" => {
                debug!(
                    "filesystem: raw (partition: '{}'), erasing directly",
                    partition
                );
                self.erase(partition)?;
            }
            s if s.contains("raw") => {
                debug!(
                    "filesystem: {} (partition: '{}'), treating as raw and erasing",
                    fstype, partition
                );
                self.erase(partition)?;
            }
            _ => bail!(
                "unsupported filesystem type: {} (supported: ext4/ext3/ext2/f2fs/raw)",
                fstype
            ),
        }
        Ok(())
    }

    // ---- sparse / logical partition helpers ----

    /// Wrap a structural prefix plus zeros as sparse and flash it: erase first, then write only structural blocks
    /// (`allow_dont_care=false` emits FILL(0) because some devices reject DONT_CARE).
    /// Flash a minimal host-generated filesystem prefix as sparse.
    ///
    /// Matches official `format`: **no erase first** (official builds an image with mke2fs
    /// and downloads+flashes it; erasing would add a device round-trip).
    fn flash_sparse_from_prefix(&mut self, partition: &str, prefix: &[u8]) -> Result<()> {
        let mut sparse = Vec::new();
        crate::fstoolkit::image::sparse::SparseImage::write_partition_sparse(
            prefix,
            4096,
            prefix.len() as u64,
            &mut sparse,
            false,
        )?;
        self.flash(partition, &sparse, None, None)
    }

    /// Official behaviour: when the image exceeds the partition and ends with an AVB footer, flash only
    /// `original_image_size` bytes (the footer is verification data and must not be written).
    ///
    /// The AVB footer is 64 bytes, ends with magic `AVBf`, and stores `original_image_size`
    /// at offset 12 (big-endian u64).
    fn trim_avb_footer<'a>(&mut self, partition: &str, data: &'a [u8]) -> &'a [u8] {
        if data.len() < 64 {
            return data;
        }
        let part_size = match self.get_var(&format!("partition-size:{partition}")) {
            Ok(s) => match crate::parse_size(&s) {
                Ok(v) if v > 0 => v,
                _ => return data,
            },
            Err(_) => return data,
        };
        if (data.len() as u64) <= part_size {
            return data;
        }
        let footer = &data[data.len() - 64..];
        if &footer[0..4] != b"AVBf" {
            return data;
        }
        let orig = u64::from_be_bytes([
            footer[12], footer[13], footer[14], footer[15], footer[16], footer[17], footer[18],
            footer[19],
        ]);
        if orig == 0 || orig > part_size || orig as usize >= data.len() {
            return data;
        }
        // Same warning text as official fastboot (partition name without the slot suffix).
        let base = partition
            .strip_suffix("_a")
            .or_else(|| partition.strip_suffix("_b"))
            .unwrap_or(partition);
        eprintln!(
            "Warning: skip copying {base} image avb footer ({base} partition size: {part_size}, {base} image size: {}).",
            data.len()
        );
        &data[..orig as usize]
    }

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

    /// Reassemble chunks into a byte stream and download+flash (CRC-checked before flashing).
    fn flash_sparse(
        &mut self,
        partition: &str,
        img: &crate::fstoolkit::image::sparse::SparseImage<'_>,
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        if let Err(e) = img.verify_crc() {
            bail!("sparse image verification failed, aborting flash: {e}");
        }
        for chunk in img.chunks() {
            match chunk {
                crate::fstoolkit::image::sparse::SparseChunk::Raw(d) => {
                    let mut off = 0;
                    while off < d.len() {
                        let n = (d.len() - off).min(block);
                        self.download_and_flash(
                            partition,
                            &d[off..off + n],
                            block,
                            progress.clone(),
                        )?;
                        off += n;
                    }
                }
                crate::fstoolkit::image::sparse::SparseChunk::Fill { value, bytes } => {
                    self.download_fill(partition, value, bytes, block, progress.clone())?;
                }
                crate::fstoolkit::image::sparse::SparseChunk::DontCare(bytes) => {
                    self.download_zero(partition, bytes, block, progress.clone())?;
                }
                crate::fstoolkit::image::sparse::SparseChunk::Crc(_) => {}
            }
        }
        Ok(())
    }

    /// Download one segment and flash it immediately (the bootloader keeps the offset and appends).
    fn download_and_flash(
        &mut self,
        partition: &str,
        data: &[u8],
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        self.max_out = block;
        let mut dl = self.start_download(data.len() as u32, progress)?;
        dl.send_all(data)?;
        dl.finish()?;
        self.run_cmd_check(&format!("flash:{partition}"))
    }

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

    /// Query and cache `max-download-size` (official queries it once per session).
    fn query_max_download(&mut self) -> u32 {
        if let Some(v) = self.max_download {
            return v;
        }
        let v = match self.get_var("max-download-size") {
            Ok(s) => crate::parse_size(&s).unwrap_or(0) as u32,
            Err(_) => 0,
        };
        self.max_download = Some(v);
        v
    }

    fn safe_block_size(&mut self) -> usize {
        const DEFAULT: usize = 4 * 1024 * 1024;
        const MIN: usize = 256 * 1024;
        const MAX: usize = 16 * 1024 * 1024;
        let v = self.query_max_download();
        if v == 0 {
            DEFAULT
        } else {
            (v as usize).clamp(MIN, MAX)
        }
    }

    fn max_download_size(&mut self) -> u32 {
        self.query_max_download()
    }

    fn start_download(
        &mut self,
        size: u32,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<DataDownload<'_>> {
        self.start_command_download(&format!("download:{size:08x}"), size, progress)
    }

    /// Send any command that answers DATA before receiving data (download / boot / flash:raw, etc.);
    /// [`DataDownload`] then splits by max-download-size and waits for OKAY.
    fn start_command_download(
        &mut self,
        cmd: &str,
        size: u32,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<DataDownload<'_>> {
        self.send_data(cmd.as_bytes())?;
        loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Data(_) => {
                    return Ok(DataDownload {
                        client: self,
                        size,
                        left: size,
                        progress,
                    });
                }
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => {
                    bail!("download setup failed: device returned OKAY (expected DATA)")
                }
                FastbootResponse::Fail(reason) => bail!("download setup failed: {reason}"),
            }
        }
    }
}

// ==================== download helpers ====================

struct DataDownload<'a> {
    client: &'a mut FastbootClient,
    size: u32,
    left: u32,
    progress: Option<Arc<AtomicU64>>,
}

impl DataDownload<'_> {
    fn send_all(&mut self, mut data: &[u8]) -> Result<()> {
        self.update_size(data.len() as u32)?;
        let max_out = self.client.max_out;
        while !data.is_empty() {
            let chunk_size = data.len().min(max_out);
            let chunk = &data[..chunk_size];
            self.client.send_data(chunk)?;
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
                "download exceeds expectation: {} bytes remaining, {} bytes written",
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
                "download size mismatch: expected {} bytes, {} bytes left unsent",
                self.size,
                self.left
            );
        }
        loop {
            let resp = self.client.read_raw()?;
            match FastbootClient::parse_resp(&resp)? {
                FastbootResponse::Okay(_) => return Ok(()),
                FastbootResponse::Fail(reason) => bail!("download failed: {reason}"),
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                _ => bail!("unexpected download response"),
            }
        }
    }
}

mod windows_connect {
    use super::*;

    // ==================== connection implementation ====================

    /// Query the bulk read/write pipes of a WinUSB interface (by index).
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

    /// Whether a WinUSB interface (by index) is an Android Fastboot vendor interface: class=0xFF,
    /// subclass=0x42、protocol=0x03。
    unsafe fn iface_is_fastboot(handle: WINUSB_INTERFACE_HANDLE, iface: u8) -> bool {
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
    unsafe fn make_winusb_client(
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

    /// Open a device interface path via WinUSB, returning `(client, is_standard_fastboot)`.
    unsafe fn open_winusb_path(path: &str, vid: u16, pid: u16) -> Option<(FastbootClient, bool)> {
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
            debug!(
                "WinUsb_Initialize failed (error code {e}); the path may not be backed by WinUSB"
            );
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
    unsafe fn open_parent_hub(parent_devinst: DEVINST) -> Option<HANDLE> {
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
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        let hub = hub?;
        let mut conn = 0u32;
        let mut buf =
            vec![0u8; std::mem::size_of::<USB_NODE_CONNECTION_INFORMATION_EX>() + 64 * 32];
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
    unsafe fn discover_endpoints(vid: u16, pid: u16, devinst: DEVINST) -> Result<(u8, u8)> {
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
        bail!("cannot open endpoint pipes (error code {})", last_err)
    }

    /// Read raw USB string descriptor bytes (unparsed).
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
            debug!(
                "read_usb_string_raw index={index} lang={lang} b_len={b_len} descriptor too short"
            );
            return None;
        }
        Some(data_buf[start..end].to_vec())
    }

    /// Read a USB string descriptor (serial, etc.) of the given index from the parent hub.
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

    /// Read the iSerialNumber string via the parent hub (the authoritative source used by system fastboot).
    pub(crate) unsafe fn read_serial_via_hub(
        vid: u16,
        pid: u16,
        devinst: DEVINST,
    ) -> Option<String> {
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
    unsafe fn try_connect_winusb_all(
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
    pub(crate) unsafe fn connect_device(info: &WinUsbDeviceInfo) -> Result<FastbootClient> {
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
}

pub(crate) use windows_connect::{
    is_fastboot_interface, read_serial_via_fastboot, read_serial_via_hub,
};
