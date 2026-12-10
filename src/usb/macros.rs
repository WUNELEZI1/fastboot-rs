//! Internal `debug!` macro: with `--debug`, diagnostics go to stderr and never pollute protocol output on stdout.

macro_rules! debug {
    ($($arg:tt)*) => {
        if crate::usb::is_debug() {
            eprintln!("[debug] {}", format_args!($($arg)*));
        }
    };
}
