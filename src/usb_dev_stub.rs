//! **Development-only compile stub (unsupported platforms).**
//!
//! fastboot-rs officially supports Windows only (32/64-bit); the real USB backend is [`crate::usb`].
//! This module provides an empty `usb`-named implementation on non-Windows development machines
//! (e.g. Linux CI runners) so **pure-logic unit tests** (sparse codec, image parsing, i18n,
//! CLI parsing) compile and run. Every device operation returns an explicit error; no real I/O exists.
//!
//! This is not cross-platform support: released artifacts and feature promises remain Windows-only.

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
    Error::msg(
        "fastboot-rs supports Windows only; this is a development stub without device support",
    )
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

    pub fn boot(&mut self, _image: &[u8]) -> Result<()> {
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
