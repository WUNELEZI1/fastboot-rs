//! Console output helpers shared by command implementations.
//!
//! Layout matches AOSP fastboot: status aligns to column 51 and FAIL reasons get
//! the `remote: '...'` wrapper except for local protocol errors.

use std::time::Instant;

/// Official fastboot aligns status (OKAY/FAILED) to column 51.
const STATUS_COL: usize = 51;

/// Print a left-aligned label (no newline); [`okay`]/[`failed`] then completes the status.
pub(crate) fn step_label(text: &str) {
    use std::io::Write as _;
    print!("{text:<STATUS_COL$}");
    let _ = std::io::stdout().flush();
}

/// Print `OKAY [  x.xxxs]` and a newline.
pub(crate) fn step_okay(start: Instant) {
    println!(
        "{}",
        crate::log::green(&format!("OKAY [{:7.3}s]", start.elapsed().as_secs_f64()))
    );
}

/// Print `FAILED (reason)` and a newline.
pub(crate) fn step_failed(reason: &str) {
    println!("FAILED ({reason})");
}

/// Render a FAIL reason, matching AOSP fastboot:
/// A genuine device FAIL is `FAILED (remote: '<reason>')`, while a local protocol error (e.g.
/// unknown status `Device sent unknown status code: MORE`) has no `remote:` wrapper.
pub(crate) fn fail_text(reason: &str) -> String {
    if reason.starts_with("Device sent unknown status code:") {
        format!("FAILED ({reason})")
    } else {
        format!("FAILED (remote: '{reason}')")
    }
}

/// Print `Finished. Total time: x.xxxs`.
pub(crate) fn finished(start_total: Instant) {
    println!(
        "Finished. Total time: {:.3}s",
        start_total.elapsed().as_secs_f64()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fail_text_matches_aosp_wrapper_rules() {
        // Device FAIL gets remote: wrapper; local protocol errors do not.
        assert_eq!(
            fail_text("Value not set"),
            "FAILED (remote: 'Value not set')"
        );
        assert_eq!(
            fail_text("Device sent unknown status code: MORE"),
            "FAILED (Device sent unknown status code: MORE)"
        );
    }
}
