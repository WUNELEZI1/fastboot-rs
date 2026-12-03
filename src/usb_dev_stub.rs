//! **开发期编译桩（非支持平台）**。
//!
//! fastboot-rs 的正式支持平台只有 Windows（32/64 位），真实 USB 后端见 [`crate::usb`]。
//! 本模块仅在非 Windows 开发机（如 CI 的 Linux runner）上提供与 `usb` 同名的空实现，
//! 目的是让**纯逻辑单元测试**（sparse 编解码、镜像解析、i18n、CLI 参数解析等）能够
//! 编译并运行。任何设备操作都会返回明确错误，不存在真实通信能力。
//!
//! 这不构成跨平台支持：发布产物与功能承诺仍仅限 Windows。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::error::{Error, Result};

static DEBUG: AtomicBool = AtomicBool::new(false);

pub fn set_debug(on: bool) {
    DEBUG.store(on, Ordering::SeqCst);
}

pub fn is_debug() -> bool {
    DEBUG.load(Ordering::SeqCst)
}

fn unsupported() -> Error {
    Error::msg("fastboot-rs 仅支持 Windows；当前平台为开发期编译桩，无设备能力")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseLine {
    Info(String),
    Text(String),
    Okay(String),
    Fail(String),
    Data(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceStage {
    Sending,
    Written,
}

#[derive(Debug, Clone)]
pub struct WinUsbDeviceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: Option<String>,
    pub device_name: String,
}

pub struct WinUsbFastbootClient {
    pub(crate) vid: u16,
    pub(crate) pid: u16,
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

    pub fn connect_tcp(_spec: &str) -> Result<Self> {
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

    pub fn boot(
        &mut self,
        _kernel: &[u8],
        _ramdisk: Option<&[u8]>,
        _second: Option<&[u8]>,
    ) -> Result<()> {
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

    pub fn format_partition(
        &mut self,
        _partition: &str,
        _fs_type: Option<&str>,
        _size_override: Option<u64>,
    ) -> Result<()> {
        Err(unsupported())
    }
}
