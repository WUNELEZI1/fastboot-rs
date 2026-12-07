//! 连接 / 传输 / Fastboot 协议。
//!
//! Windows：WinUSB / androidusb.sys 三条打开回退链。
//! Linux/macOS：vendored libusb（见 `libusb_backend`）；协议层对两平台通用，仅底层原语按平台切换。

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

/// 批量传输（读）超时（毫秒）。离线命令后设备不回包时，避免 `read_raw` 无限阻塞。
const READ_TIMEOUT_MS: u32 = 2000;
/// WinUSB 管道策略：传输超时（按 usbioctl.h 取值 0x03）。
const PIPE_TRANSFER_TIMEOUT: u32 = 0x03;
/// USB 端点传输类型：BULK。
const ENDPOINT_TRANSFER_TYPE_BULK: u8 = 0x02;
/// `USB_CONNECTION_STATUS::DeviceConnected`。
const USB_CONNECTION_STATUS_CONNECTED: u32 = 1;

/// 判断错误是否为「端点读超时」（错误码 121 / `ERROR_SEM_TIMEOUT`），用于重操作期间的有限重试。
fn is_sem_timeout(e: &crate::error::Error) -> bool {
    e.to_string().contains("错误码 121")
}

// ==================== 传输后端 ====================

enum Transport {
    /// androidusb.sys 复合接口：接口句柄 + 批量读写管道句柄。
    Composite {
        interface: HANDLE,
        read_pipe: HANDLE,
        write_pipe: HANDLE,
    },
    /// WinUSB 设备：接口句柄 + WinUSB 句柄 + 管道 ID。
    WinUsb {
        interface: HANDLE,
        handle: WINUSB_INTERFACE_HANDLE,
        read_pipe: u8,
        write_pipe: u8,
    },
    /// Fastboot over TCP（官方 `-s tcp:HOST[:PORT]`）。
    Tcp(crate::fastboot_tcp::TcpFastboot),
}

unsafe impl Send for Transport {}
unsafe impl Sync for Transport {}

impl Drop for Transport {
    fn drop(&mut self) {
        unsafe {
            match self {
                // TcpFastboot 自身 drop 时关闭 socket，无需额外处理。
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

// ==================== Fastboot 响应类型 ====================

#[derive(Debug, PartialEq, Eq)]
enum FastbootResponse {
    Okay(String),
    Info(String),
    Text(String),
    Fail(String),
    Data(u32),
}

/// 一条 Fastboot 响应行的语义化表示，供上层渲染成原生 fastboot 格式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseLine {
    /// INFO 响应，渲染为 `(bootloader) <text>`。
    Info(String),
    /// TEXT 响应，原样输出。
    Text(String),
    /// OKAY 响应（含可能的 OKAY 数据）。
    Okay(String),
    /// FAIL 响应（含设备返回的原因）。
    Fail(String),
    /// DATA 响应（含后续下载字节数）。
    Data(u32),
}

/// sparse 分片刷写的阶段事件，供 `flash` 的 `on_piece` 回调渲染官方风格输出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceStage {
    Sending,
    Written,
}

// ==================== 客户端 ====================

/// 跨平台 Fastboot 客户端：Windows 走 WinUSB，其他平台走 vendored libusb。
pub struct FastbootClient {
    transport: Transport,
    max_out: usize,
    max_in: usize,
    /// `max-download-size` 缓存。官方 fastboot 只在会话开始时查询一次，
    /// 这里同样缓存，避免每条命令前重复 getvar（也保证与官方的命令序列一致）。
    max_download: Option<u32>,
    /// 连接时记录的设备 VID/PID，用于 reboot 后判断"是否已切换到不同 PID 的新模式"。
    pub(crate) vid: u16,
    pub(crate) pid: u16,
}

impl FastbootClient {
    /// 枚举所有 Fastboot 设备。序列号直接读取 USB 设备描述符，无需连接设备，故同步返回。
    pub fn enumerate() -> Result<Vec<WinUsbDeviceInfo>> {
        Ok(unsafe { crate::usb::enumerate::find_fastboot_devices() })
    }

    /// 轻量候选枚举：返回所有「真正 Fastboot 接口」(FF/42/03) 的 `(VID, PID)`，`reboot` 后轮询用。
    /// 只校验接口描述符、不读序列号，开销可控；每条候选都做 FF/42/03 校验，拒绝 ADB/MTP。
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

    /// 连接网络设备（官方 `-s tcp:HOST[:PORT]`）。`udp:` 明确报不支持。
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

    /// 连接到 Fastboot 设备。
    pub fn connect(info: &WinUsbDeviceInfo) -> Result<Self> {
        unsafe { windows_connect::connect_device(info) }
    }

    // ---- 底层 USB 通信 ----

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
                        bail!("写入端点失败: 错误码 {}", GetLastError());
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
                        bail!("写入端点失败: 错误码 {}", GetLastError());
                    }
                }
            }
        }
        Ok(())
    }

    /// 从 IN 端点读取响应。`SEM_TIMEOUT(121)` 时有限重试，给设备留出重操作时间。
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
                        bail!("读取端点失败: 错误码 {}", GetLastError());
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
                        bail!("读取端点失败: 错误码 {}", GetLastError());
                    }
                }
            }
        }
        buf.truncate(transferred as usize);
        Ok(buf)
    }

    // ---- 协议 ----

    fn parse_resp(bytes: &[u8]) -> Result<FastbootResponse> {
        if bytes.len() < 4 {
            bail!("USB 响应太短: {} 字节", bytes.len());
        }
        let status =
            std::str::from_utf8(&bytes[..4]).map_err(|e| anyhow!("响应状态解析失败: {e}"))?;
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
            // AOSP fastboot treats an unrecognised status word as a FAILED
            // response with this exact reason (e.g. U-Boot `getvar all`
            // returning MORE). Rendering it as Fail makes every caller show
            // the official `FAILED (Device sent unknown status code: X)` line.
            _ => Ok(FastbootResponse::Fail(format!(
                "Device sent unknown status code: {status}"
            ))),
        }
    }

    /// 发送一条命令并收集全部响应行（INFO/TEXT/Okay/Fail/Data）。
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

    /// 只发送命令、不等待响应（用于 reboot/continue/powerdown）。发送后仍尽力读取一次确认。
    pub fn send_only(&mut self, cmd: &str) -> Result<()> {
        self.send_data(cmd.as_bytes())?;
        if let Ok(resp) = self.read_raw() {
            let _ = Self::parse_resp(&resp);
        }
        Ok(())
    }

    /// 主动关闭 USB 连接，释放句柄，让设备干净地重新枚举（reboot 后必需）。
    pub fn close(&mut self) {
        unsafe {
            match &mut self.transport {
                Transport::Tcp(t) => {
                    t.close();
                }
                Transport::WinUsb { interface, .. } => {
                    // 离线命令后设备多处于 surprise-removed 过渡态，此时 WinUsb_Free 可能阻塞或
                    // 触发访问冲突；只需关闭底层文件句柄即可释放接口，残留 WinUSB 句柄由进程退出回收。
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

    /// 获取单个变量（优先 OKAY 数据，其次 INFO 文本）。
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

    pub fn run_cmd_check(&mut self, cmd: &str) -> Result<()> {
        let lines = self.command(cmd)?;
        for l in &lines {
            if let ResponseLine::Fail(r) = l {
                debug!("命令 '{cmd}' 被设备拒绝: {r}");
                bail!("{r}");
            }
        }
        Ok(())
    }

    /// 刷写分区：自动识别 sparse，超大则 resparse 分片。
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
            Err(e) => bail!("sparse 镜像解析失败: {e}"),
        }
    }

    /// 动态分区刷写前：若 `need` 超过当前 `partition-size`，先 resize 扩容。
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

    /// 擦除分区（需检查响应，避免设备拒绝时谎报成功）。
    pub fn erase(&mut self, partition: &str) -> Result<()> {
        self.run_cmd_check(&format!("erase:{partition}"))
    }

    /// 下载数据到设备 buffer（用于 `stage` / `boot` 等）。
    pub fn download(&mut self, data: &[u8], progress: Option<Arc<AtomicU64>>) -> Result<()> {
        let block = self.safe_block_size();
        self.max_out = block;
        let mut dl = self.start_download(data.len() as u32, progress)?;
        dl.send_all(data)?;
        dl.finish()?;
        Ok(())
    }

    /// 读取设备返回的 `size` 字节并写入 `writer`（`upload` 回读用，流式避免大分区 OOM）。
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

    /// 读取分区内容到文件（`upload` / `fetch`）。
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

    /// 读取设备 stage buffer 到文件（与 `stage` 反向：`stage` 把本地文件下载到设备
    /// buffer，`get_staged` 把设备 buffer 读回本地文件）。发送 `get_staged`，读取
    /// `DATA<size>` 后按 size 读取数据并写入 `out`（流式，避免大 buffer OOM）。
    pub fn get_staged_to_file(&mut self, out: &mut std::fs::File) -> Result<u64> {
        self.send_data(b"get_staged")?;
        let size = loop {
            let resp = self.read_raw()?;
            match Self::parse_resp(&resp)? {
                FastbootResponse::Data(sz) => break sz,
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                FastbootResponse::Okay(_) => bail!("get_staged 未返回 DATA"),
                FastbootResponse::Fail(reason) => bail!("get_staged 失败: {reason}"),
            }
        };
        self.read_data_to(size, out)?;
        Ok(size as u64)
    }

    /// 清空设备上的 GSI 安装状态（fastbootd）：发送 `gsi:wipe`。
    pub fn gsi_wipe(&mut self) -> Result<()> {
        self.run_cmd_check("gsi:wipe")
    }

    /// 下载内核（及可选 ramdisk）到 buffer 后发送 `boot`，不刷写分区。
    /// 从 RAM 启动已打包好的 boot 镜像（不刷写）。
    ///
    /// 官方 fastboot 的实现是「先 `download:<size>` 下发整包，再发送裸 `boot`」，
    /// 而不是 `boot:<kernel>:<ramdisk>:<second>`——后者是部分实现（含旧版本本文
    /// 实现）的误用，真实设备只认前者。
    pub fn boot(&mut self, image: &[u8]) -> Result<()> {
        self.download(image, None)?;
        self.run_cmd_check("boot")
    }

    /// 创建动态分区，size 对齐到 `erase-block-size`。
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

    /// 更新 super 分区：下载 super 镜像后刷写；retrofit 设备先发 `oem allow-flash-super`。
    pub fn update_super(&mut self, data: &[u8]) -> Result<()> {
        if let Ok(name) = self.get_var("super-partition-name") {
            let name = name.trim();
            if !name.is_empty() && name != "super" {
                let _ = self.run_cmd_check("oem allow-flash-super");
            }
        }
        self.flash("super", data, None, None)
    }

    /// 安装 GSI（下载镜像到 buffer 后发送 `gsi`）。
    pub fn gsi(&mut self, data: &[u8]) -> Result<()> {
        self.download(data, None)?;
        self.run_cmd_check("gsi")
    }

    /// 执行 snapshot-update（`cancel` / `merge`）。
    pub fn snapshot_update(&mut self, action: &str) -> Result<()> {
        let cmd = format!("snapshot-update {action}");
        self.send_data(cmd.as_bytes())?;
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

    /// 安装签名（下载 256 字节签名后发送 `signature`）。
    pub fn signature(&mut self, data: &[u8]) -> Result<()> {
        self.download(data, None)?;
        self.run_cmd_check("signature")
    }

    /// 格式化分区，自实现 ext4 / f2fs / raw 镜像（见 [`crate::ext4`] 与 `fstoolkit::fs::f2fs`）。
    /// 格式化分区。`size_override` 来自 `format:FS:SIZE` 内联语法；为 None 时查询设备
    /// 的 `partition-size`。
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
                    "文件系统: {} (分区: '{}', 大小: {} 字节)",
                    fstype, partition, size
                );
                let prefix = crate::ext4::create_minimal_ext4(size);
                self.flash_sparse_from_prefix(partition, &prefix)?;
            }
            "f2fs" => {
                debug!(
                    "文件系统: f2fs (分区: '{}', 大小: {} 字节)",
                    partition, size
                );
                let prefix = crate::fstoolkit::fs::f2fs::create_minimal_f2fs(size);
                self.flash_sparse_from_prefix(partition, &prefix)?;
            }
            "raw" => {
                debug!("文件系统: raw (分区: '{}'), 直接擦除", partition);
                self.erase(partition)?;
            }
            s if s.contains("raw") => {
                debug!(
                    "文件系统: {} (分区: '{}'), 按 raw 处理直接擦除",
                    fstype, partition
                );
                self.erase(partition)?;
            }
            _ => bail!(
                "不支持的文件系统类型: {} (仅支持 ext4/ext3/ext2/f2fs/raw)",
                fstype
            ),
        }
        Ok(())
    }

    // ---- sparse / 逻辑分区辅助 ----

    /// 用「结构前缀 + 其余全零」封装 sparse 后刷写：先 erase 清旧数据，再只写结构块
    /// （`allow_dont_care=false` 用 FILL(0) 写零，规避部分设备拒绝 DONT_CARE 的问题）。
    /// 把主机侧生成的最小文件系统前缀以 sparse 形式刷入。
    ///
    /// 与官方 `format` 一致：**不先 erase**（官方在 bootloader 模式下直接用
    /// mke2fs 生成镜像后 download+flash，擦除会多一次设备往返）。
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

    /// 官方行为：镜像大于分区、且尾部带 AVB footer 时，只刷 `original_image_size`
    /// 指定的部分（footer 属于校验信息，不该写进分区）。
    ///
    /// AVB footer 固定 64 字节，结尾 magic 为 `AVBf`，`original_image_size`
    /// 位于其偏移 12 处（u64 大端）。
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
        // 与官方 fastboot 相同的告警文本（分区名去掉槽位后缀）。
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

    /// 逐 chunk 还原为字节流并 download+flash（刷写前先 CRC 校验）。
    fn flash_sparse(
        &mut self,
        partition: &str,
        img: &crate::fstoolkit::image::sparse::SparseImage<'_>,
        block: usize,
        progress: Option<Arc<AtomicU64>>,
    ) -> Result<()> {
        if let Err(e) = img.verify_crc() {
            bail!("sparse 镜像校验失败，取消刷写: {e}");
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

    /// 下载一段数据并立即 flash 到分区（bootloader 在多次 flash 间保持偏移、顺序追加）。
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

    /// 查询并缓存 `max-download-size`（官方只在会话开始时查一次）。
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

    /// 发送任意「先回 DATA 再收数据」的命令（download / boot / flash:raw 等），
    /// 随后由 [`DataDownload`] 负责按 max-download-size 分片下发并等待 OKAY。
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
                FastbootResponse::Okay(_) => bail!("下载准备失败: 设备返回 OKAY (预期 DATA)"),
                FastbootResponse::Fail(reason) => bail!("下载准备失败: {reason}"),
            }
        }
    }
}

// ==================== 下载辅助 ====================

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
            match FastbootClient::parse_resp(&resp)? {
                FastbootResponse::Okay(_) => return Ok(()),
                FastbootResponse::Fail(reason) => bail!("下载失败: {reason}"),
                FastbootResponse::Info(_) | FastbootResponse::Text(_) => continue,
                _ => bail!("下载响应异常"),
            }
        }
    }
}

mod windows_connect {
    use super::*;

    // ==================== 连接实现 ====================

    /// 查询某个 WinUSB 接口（iface 索引）的批量读写管道。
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

    /// 判断某个 WinUSB 接口（iface 索引）是否为 Android Fastboot 供应商接口：class=0xFF、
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

    /// 判断某个设备接口路径是否对应真正的 Fastboot 接口（FF/42/03）。仅当能确认是标准 fastboot
    /// 接口时才返回 true；任何打开/初始化失败都返回 false，从而被枚举过滤掉（排除 ADB 等）。
    pub(crate) unsafe fn is_fastboot_interface(path: &str) -> bool {
        let pw: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        // 设备刚进入 Fastboot / 刚插拔时 WinUSB 驱动可能尚未绑定，CreateFile 会短暂返回
        // ACCESS_DENIED(5)，重试若干次平滑瞬态。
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
                "is_fastboot_interface: CreateFile 失败 (错误码 {})",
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

    /// 构造 WinUSB 客户端。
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

    /// 以 WinUSB 方式打开一个设备接口路径，返回 `(客户端, 是否标准 fastboot 接口)`。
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
            debug!("CreateFile 打开失败 (错误码 {})", last_err);
            return None;
        }

        let mut winusb_handle: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
        if WinUsb_Initialize(h, &mut winusb_handle) != TRUE {
            let e = GetLastError();
            debug!("WinUsb_Initialize 失败 (错误码 {e})，该路径背后可能不是 WinUSB 驱动");
            CloseHandle(h);
            return None;
        }

        if let Some((read_pipe, write_pipe)) = query_pipes(winusb_handle, 0) {
            let canonical = iface_is_fastboot(winusb_handle, 0);
            debug!(
                "WinUSB 接口0 连接成功 (r=0x{:02X} w=0x{:02X}, fastboot接口={})",
                read_pipe, write_pipe, canonical
            );
            set_winusb_read_timeout(winusb_handle, read_pipe);
            return Some((
                make_winusb_client(h, winusb_handle, read_pipe, write_pipe, vid, pid),
                canonical,
            ));
        }

        debug!("接口 0 无可用读写管道，尝试关联接口");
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
                    return Some((
                        make_winusb_client(h, assoc, read_pipe, write_pipe, vid, pid),
                        canonical,
                    ));
                }
                WinUsb_Free(assoc);
            }
        }

        debug!("未在任何接口找到可用的读写批量管道");
        WinUsb_Free(winusb_handle);
        CloseHandle(h);
        None
    }

    /// 打开父 hub 设备（用于查询端点描述符）。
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

    /// 向上遍历设备树找到 USB hub 并定位匹配的 USB 连接（VID/PID），返回 `(hub 句柄, 连接号)`。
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

    /// 通过父 hub 发现 Fastboot 接口的批量 IN/OUT 端点序号（androidusb.sys 按序号命名管道 PIPE_<NN>）。
    unsafe fn discover_endpoints(vid: u16, pid: u16, devinst: DEVINST) -> Result<(u8, u8)> {
        let (hub, conn) = find_hub_and_connection(vid, pid, devinst).ok_or_else(|| {
            anyhow!("无法打开设备父集线器（设备可能正在重启或 USB 状态不稳定，请稍后重试）")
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
            bail!("未找到 Fastboot 批量端点 (out={out_index} in={in_index})");
        }
        Ok((out_index as u8, in_index as u8))
    }

    /// 打开某个批量端点管道：`<接口>\PIPE_<NN>`（androidusb.sys 按端点序号命名）。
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

    /// 读取 USB 字符串描述符原始字节（不含解析）。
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
            debug!("read_usb_string_raw index={index} lang={lang} b_len={b_len} 描述符过短");
            return None;
        }
        Some(data_buf[start..end].to_vec())
    }

    /// 从父 hub 读取指定索引的 USB 字符串描述符（序列号等）。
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

    /// 通过父 hub 读取 USB 设备描述符中的 iSerialNumber 字符串（与系统 fastboot 一致的权威来源）。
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

    /// 当 USB 描述符序列号为空（如 fastbootd 的 gadget 描述符不含 serial）时，回退到协议层 `getvar serialno`。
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

    /// 枚举全部设备接口连接设备：复合设备（联发科等）的父接口背后是 usbccgp（非 WinUSB），真正的
    /// WinUSB 接口是某个 `MI_xx` 子接口，必须走这一步拿到正确路径。只返回「标准 fastboot 接口」(FF/42/03)。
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
    ///   1. `ANDROID_USB_CLASS_ID` 裸接口（WinUSB）→ 2. 枚举全部设备接口找 WinUSB 子接口（复合设备）→
    ///   3. androidusb.sys 复合管道路径 `\\PIPE_<NN>`（最后回退）。
    pub(crate) unsafe fn connect_device(info: &WinUsbDeviceInfo) -> Result<FastbootClient> {
        debug!("尝试 ANDROID_USB_CLASS_ID 裸接口: {}", info.device_name);
        if let Some((client, true)) =
            open_winusb_path(&info.device_name, info.vendor_id, info.product_id)
        {
            return Ok(client);
        }

        debug!(
            "ANDROID 裸接口不可用（非 WinUSB），枚举全部设备接口寻找 WinUSB 子接口 (VID={:04X} PID={:04X})",
            info.vendor_id, info.product_id
        );
        if let Some(client) =
            try_connect_winusb_all(info.vendor_id, info.product_id, Some(&info.device_name))
        {
            return Ok(client);
        }

        debug!("尝试 androidusb.sys 复合管道路径");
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
            "无法打开 Fastboot 设备接口：设备已发现，但三种打开方式（ANDROID 裸接口 / WinUSB 子接口 / androidusb.sys 管道）均失败。\n\
         常见原因：\n\
           1) 设备未处于 Fastboot 模式；\n\
           2) WinUSB 驱动尚未就绪（刚插拔/重启后稍候几秒再试）；\n\
           3) 接口被其他程序占用（如原生 fastboot、ADB、刷机工具）。"
        )
    }
}

pub(crate) use windows_connect::{
    is_fastboot_interface, read_serial_via_fastboot, read_serial_via_hub,
};
