//! Reboot / mode-control handlers: `reboot*`, `continue`, `set-active`,
//! `flashing`, `oem`, plus the shared offline-command helpers.

use std::process;
use std::time::Instant;

use crate::device::FastbootClient;
use crate::error::Result;
use crate::flash::{reboot_cmd, reboot_label};
use crate::i18n;
use crate::ui::{fail_text, step_label};
use crate::usb::ResponseLine;

use super::run_command;

/// Send an offline-style command (reboot / reboot-* / continue) and wait for the
/// response, matching AOSP fastboot's `RawCommand`: INFO/TEXT lines are printed,
/// OKAY prints "OKAY"/"Finished", a device FAIL prints "FAILED (...)" plus
/// "fastboot: error: Command failed" with exit code 1.
///
/// The transport is closed afterwards so the device can switch modes and
/// re-enumerate cleanly (native fastboot closes it right after reboot).
fn send_offline_command(
    fb: &mut FastbootClient,
    dev_cmd: &str,
    label: &str,
    start_total: Instant,
) -> Result<()> {
    let start_cmd = Instant::now();
    // AOSP prints the step label first and appends OKAY/FAILED at column 51.
    step_label(label);
    let lines = match fb.command(dev_cmd) {
        Ok(lines) => lines,
        Err(e) => {
            // AOSP prints FAILED (<error>) and exits 1 when the transport dies
            // before a response (e.g. a bootloader that drops the link on reboot).
            fb.close();
            eprintln!("FAILED ({e})");
            eprintln!("fastboot: error: Command failed");
            process::exit(1);
        }
    };
    for l in &lines {
        match l {
            ResponseLine::Info(t) => println!("(bootloader) {t}"),
            ResponseLine::Text(t) => println!("{t}"),
            _ => {}
        }
    }
    for l in &lines {
        if let ResponseLine::Fail(r) = l {
            fb.close();
            eprintln!("{}", fail_text(r));
            eprintln!("fastboot: error: Command failed");
            process::exit(1);
        }
    }
    println!(
        "{}",
        crate::log::green(&format!(
            "OKAY [{:7.3}s]",
            start_cmd.elapsed().as_secs_f64()
        ))
    );
    println!(
        "Finished. Total time: {:.3}s",
        start_total.elapsed().as_secs_f64()
    );
    fb.close();
    Ok(())
}

/// Whether the device is already in userspace fastbootd (is-userspace:yes).
/// Returns false when unsupported or the query fails (treat as bootloader mode).
fn is_already_fastbootd(fb: &mut FastbootClient) -> bool {
    match fb.get_var("is-userspace") {
        Ok(v) => v.to_ascii_lowercase().contains("yes"),
        Err(_) => false,
    }
}

/// Debug hint before sending `reboot-fastboot` in bootloader mode: the device switches to userspace fastbootd
/// (18D1:4EE0) and re-enumerates; the tool then polls for it.
/// If the device actually boots Android (no switch), use `adb reboot fastboot` to reach fastbootd.
fn hint_reboot_to_fastboot(fb: &mut FastbootClient) {
    // Hint only in debug mode: nothing is printed to stderr otherwise.
    if !crate::usb::is_debug() {
        return;
    }
    if is_already_fastbootd(fb) {
        return; // already in fastbootd; reboot-fastboot would restart it in place
    }
    // Already in bootloader: after reboot-fastboot the device should switch to fastbootd (18D1:4EE0) and re-enumerate;
    // the tool then polls until it reappears.
    eprintln!("{}", i18n::text("fastbootd_hint"));
}

pub(super) fn reboot(fb: &mut FastbootClient, rest: &[String], start_total: Instant) -> Result<()> {
    let mode = rest.first().map(|s| s.as_str()).unwrap_or("");
    let orig = (fb.vid, fb.pid);
    // Native fastboot treats an unknown reboot target as a plain reboot (into the system) and replies OKAY,
    // which can silently boot the system after a typo. We emit an explicit warning.
    if !mode.is_empty() && !matches!(mode, "bootloader" | "recovery" | "fastboot" | "fastbootd") {
        eprintln!("{}", i18n::text_args("reboot_unknown", &[mode]));
        eprintln!("{}", i18n::text("reboot_valid_targets"));
    }
    // Before entering fastbootd (fastboot/fastbootd targets): query as official fastboot does
    // for is-userspace; if already in fastbootd, finish without sending a reboot.
    if matches!(mode, "fastboot" | "fastbootd") {
        if is_already_fastbootd(fb) {
            let start_cmd = Instant::now();
            println!(
                "{}",
                crate::log::green(&format!(
                    "OKAY [{:7.3}s]",
                    start_cmd.elapsed().as_secs_f64()
                ))
            );
            println!(
                "Finished. Total time: {:.3}s",
                start_total.elapsed().as_secs_f64()
            );
            return Ok(());
        }
        hint_reboot_to_fastboot(fb);
    }
    // Matches official: send the reboot, print OKAY and exit immediately without waiting for re-enumeration
    // (waiting would block scripts needlessly, and official never waits).
    let _ = orig;
    send_offline_command(fb, &reboot_cmd(mode), &reboot_label(mode), start_total)?;
    Ok(())
}

// Hyphenated reboot-* forms are aliases of reboot <mode>, all generated via reboot_cmd so
// both spellings send identical bytes (reboot-recovery previously sent
// "reboot-recovery" instead of "reboot:recovery", diverging from reboot recovery).
pub(super) fn reboot_bootloader(fb: &mut FastbootClient, start_total: Instant) -> Result<()> {
    // send_offline_command calls fb.close() to release the old USB handle: native fastboot closes the
    // transport right after reboot so the device can switch modes and re-enumerate cleanly
    // (e.g. PID 0E8D:201C -> 18D1:4EE0 in fastbootd). Keeping the handle open would occupy the port,
    // preventing re-enumeration and breaking reconnection.
    send_offline_command(
        fb,
        &reboot_cmd("bootloader"),
        "Rebooting into bootloader",
        start_total,
    )?;
    Ok(())
}

pub(super) fn reboot_recovery(fb: &mut FastbootClient, start_total: Instant) -> Result<()> {
    send_offline_command(
        fb,
        &reboot_cmd("recovery"),
        "Rebooting into recovery",
        start_total,
    )?;
    Ok(())
}

pub(super) fn reboot_fastboot(fb: &mut FastbootClient, start_total: Instant) -> Result<()> {
    // Official behaviour: query is-userspace first; no reboot needed when already in fastbootd.
    if is_already_fastbootd(fb) {
        let start_cmd = Instant::now();
        println!(
            "{}",
            crate::log::green(&format!(
                "OKAY [{:7.3}s]",
                start_cmd.elapsed().as_secs_f64()
            ))
        );
        println!(
            "Finished. Total time: {:.3}s",
            start_total.elapsed().as_secs_f64()
        );
        return Ok(());
    }
    hint_reboot_to_fastboot(fb);
    send_offline_command(
        fb,
        &reboot_cmd("fastboot"),
        "Rebooting into fastboot",
        start_total,
    )?;
    Ok(())
}

pub(super) fn continue_boot(fb: &mut FastbootClient, start_total: Instant) -> Result<()> {
    send_offline_command(fb, "continue", "Resuming boot", start_total)?;
    Ok(())
}

pub(super) fn set_active(
    fb: &mut FastbootClient,
    rest: &[String],
    start_total: Instant,
) -> Result<()> {
    let slot_name = rest.first().ok_or_else(|| {
        anyhow!(
            "{}",
            i18n::text_args("missing_arg", &["set-active", i18n::text("n_slot")])
        )
    })?;
    // Official fastboot confirms the slot count reported by the device before setting the active slot.
    let _ = fb.get_var("slot-count");
    let start = Instant::now();
    run_command(
        fb,
        &format!("set_active:{slot_name}"),
        start,
        start_total,
        true,
    )?;
    Ok(())
}

pub(super) fn flashing(
    fb: &mut FastbootClient,
    rest: &[String],
    start_total: Instant,
) -> Result<()> {
    let action = rest.first().ok_or_else(|| {
        anyhow!(
            "{}",
            i18n::text_args("missing_arg", &["flashing", i18n::text("n_action")])
        )
    })?;
    let dev_cmd = match action.as_str() {
        "unlock" => "flashing unlock",
        "lock" => "flashing lock",
        "unlock_critical" => "flashing unlock_critical",
        "lock_critical" => "flashing lock_critical",
        "get_unlock_ability" => "flashing get_unlock_ability",
        other => bail!("{}", i18n::text_args("flashing_unknown", &[other])),
    };
    let start = Instant::now();
    run_command(fb, dev_cmd, start, start_total, true)?;
    Ok(())
}

pub(super) fn oem(fb: &mut FastbootClient, rest: &[String], start_total: Instant) -> Result<()> {
    if rest.is_empty() {
        bail!(
            "{}",
            i18n::text_args("missing_arg", &["oem", i18n::text("n_command")])
        );
    }
    let cmd = rest.join(" ");
    let start = Instant::now();
    // oem is an intent command: a FAIL such as "already unlocked" still answers and is not a crash
    run_command(fb, &format!("oem {cmd}"), start, start_total, false)?;
    Ok(())
}
