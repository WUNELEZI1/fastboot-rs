//! Minimal debug logging with colours.
//!
//! `--debug` / `-d` turns it on; everything goes to stderr so protocol output on
//! stdout stays byte-identical to the official tool. Colour is only used when
//! stderr is a terminal and `NO_COLOR` is unset.

use std::io::IsTerminal;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

static DEBUG: AtomicBool = AtomicBool::new(false);
static COLOR: AtomicBool = AtomicBool::new(false);
static START: OnceLock<std::time::Instant> = OnceLock::new();

pub fn init(debug: bool) {
    DEBUG.store(debug, Ordering::Relaxed);
    COLOR.store(color_supported(), Ordering::Relaxed);
}

pub fn enabled() -> bool {
    DEBUG.load(Ordering::Relaxed)
}

pub fn color_enabled() -> bool {
    COLOR.load(Ordering::Relaxed)
}

fn stamp() -> String {
    let start = START.get_or_init(std::time::Instant::now);
    format!("[{:>9.3}s]", start.elapsed().as_secs_f64())
}

/// One trace record, tagged with the calling module.
pub fn emit(module: &str, msg: &str) {
    if !enabled() {
        return;
    }
    let short = module.rsplit("::").next().unwrap_or(module);
    use std::io::Write;
    let mut err = std::io::stderr();
    if color_enabled() {
        let _ = writeln!(
            err,
            "\x1b[90m{}\x1b[0m \x1b[1;34mTRACE\x1b[0m \x1b[35m{:<16}\x1b[0m {}",
            stamp(),
            short,
            msg
        );
    } else {
        let _ = writeln!(err, "{} TRACE {:<16} {}", stamp(), short, msg);
    }
}

pub fn green(s: &str) -> String {
    paint(s, "1;32")
}

pub fn red(s: &str) -> String {
    paint(s, "1;31")
}

pub fn cyan(s: &str) -> String {
    paint(s, "1;36")
}

pub fn dim(s: &str) -> String {
    paint(s, "90")
}

fn paint(s: &str, code: &str) -> String {
    if color_enabled() {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

fn color_supported() -> bool {
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if std::env::var("TERM").map(|t| t == "dumb").unwrap_or(false) {
        return false;
    }
    if !std::io::stderr().is_terminal() {
        return false;
    }
    #[cfg(windows)]
    enable_vt();
    true
}

#[cfg(windows)]
fn enable_vt() {
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> *mut core::ffi::c_void;
        fn GetConsoleMode(handle: *mut core::ffi::c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: *mut core::ffi::c_void, mode: u32) -> i32;
    }
    unsafe {
        let handle = GetStdHandle(STD_ERROR_HANDLE);
        let mut mode = 0u32;
        if GetConsoleMode(handle, &mut mode) != 0 {
            SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}

#[macro_export]
macro_rules! trace {
    ($($arg:tt)*) => {{
        $crate::log::emit(module_path!(), &format!($($arg)*));
    }};
}
