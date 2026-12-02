#![allow(dead_code)]
//! 非 Windows 平台的 USB 后端占位实现。
//!
//! fastboot-rs 的真实 USB 后端基于 WinUSB / androidusb.sys，仅在 Windows 上可用。
//! 为了让「离线镜像处理命令」（`image ...`）以及全部纯逻辑单元测试能在
//! Linux/macOS 上编译与运行（`cargo test` / `cargo clippy`），这里提供一个
//! 与 [`crate::usb`] 同名同签名的 stub：任何设备操作都返回明确错误，
//! 而不会产生静默成功。命令分发层因此无需为平台差异写重复分支。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::error::{Error, Result};

/// 调试开关（与真实后端一致的接口）。
static DEBUG: AtomicBool = AtomicBool::new(false);

pub fn set_debug(on: bool) {
    DEBUG.store(on, Ordering::SeqCst);
}

pub fn is_debug() -> bool {
    DEBUG.load(Ordering::SeqCst)
}

fn unsupported() -> Error {
    Error::msg("设备操作仅在 Windows 平台可用；离线镜像处理命令（image ...）可跨平台使用")
}

/// 协议响应行（占位，签名与真实后端一致）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseLine {
    Info(String),
    Text(String),
    Okay(String),
    Fail(String),
    Data(u32),
}

/// 分片进度阶段（占位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceStage {
    Sending,
    Written,
}

/// 设备信息（占位，字段与真实后端一致）。
#[derive(Debug, Clone)]
pub struct WinUsbDeviceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: Option<String>,
    pub device_name: String,
}

/// 占位客户端：所有方法返回明确错误。
pub struct WinUsbFastbootClient {
    pub vid: u16,
    pub pid: u16,
}

impl WinUsbFastbootClient {
    pub fn enumerate() -> Result<Vec<WinUsbDeviceInfo>> {
        Err(unsupported())
    }

    pub fn enumerate_candidates() -> Vec<(u16, u16)> {
        Vec::new()
    }

    pub fn connect(_info: &WinUsbDeviceInfo) -> Result<Self> {
        Err(unsupported())
    }

    pub fn command(&mut self, _cmd: &str) -> Result<Vec<ResponseLine>> {
        Err(unsupported())
    }

    pub fn send_only(&mut self, _cmd: &str) -> Result<()> {
        Err(unsupported())
    }

    pub fn close(&mut self) {}

    pub fn get_var(&mut self, _name: &str) -> Result<String> {
        Err(unsupported())
    }

    pub fn run_cmd_check(&mut self, _cmd: &str) -> Result<()> {
        Err(unsupported())
    }

    pub fn flash(
        &mut self,
        _partition: &str,
        _image_data: &[u8],
        _progress: Option<Arc<AtomicU64>>,
        _on_piece: Option<&mut dyn FnMut(PieceStage, usize, usize, usize)>,
    ) -> Result<()> {
        Err(unsupported())
    }

    pub fn erase(&mut self, _partition: &str) -> Result<()> {
        Err(unsupported())
    }

    pub fn download(&mut self, _data: &[u8], _progress: Option<Arc<AtomicU64>>) -> Result<()> {
        Err(unsupported())
    }

    pub fn upload_to_file(&mut self, _partition: &str, _out: &mut std::fs::File) -> Result<u64> {
        Err(unsupported())
    }

    pub fn get_staged_to_file(&mut self, _out: &mut std::fs::File) -> Result<u64> {
        Err(unsupported())
    }

    pub fn gsi_wipe(&mut self) -> Result<()> {
        Err(unsupported())
    }

    pub fn boot(&mut self, _kernel: &[u8], _ramdisk: Option<&[u8]>) -> Result<()> {
        Err(unsupported())
    }

    pub fn create_logical_partition(&mut self, _partition: &str, _size: u64) -> Result<()> {
        Err(unsupported())
    }

    pub fn update_super(&mut self, _data: &[u8]) -> Result<()> {
        Err(unsupported())
    }

    pub fn gsi(&mut self, _data: &[u8]) -> Result<()> {
        Err(unsupported())
    }

    pub fn snapshot_update(&mut self, _action: &str) -> Result<()> {
        Err(unsupported())
    }

    pub fn signature(&mut self, _data: &[u8]) -> Result<()> {
        Err(unsupported())
    }

    pub fn format_partition(&mut self, _partition: &str, _fs_type: Option<&str>) -> Result<()> {
        Err(unsupported())
    }
}
