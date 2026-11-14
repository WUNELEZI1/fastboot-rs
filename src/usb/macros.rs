//! 内部 `debug!` 宏：`--debug` 开启时输出诊断到 stderr，不影响 stdout 的协议输出。

macro_rules! debug {
    ($($arg:tt)*) => {
        if crate::usb::is_debug() {
            eprintln!("[调试] {}", format_args!($($arg)*));
        }
    };
}
