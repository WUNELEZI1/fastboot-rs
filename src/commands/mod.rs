//! Fastboot command dispatch: routes each subcommand to its handler module and
//! holds the shared command plumbing (`DispatchOpts`, `CmdOutcome`, `run_command`).

use std::process;
use std::time::Instant;

use crate::device::FastbootClient;
use crate::error::Result;
use crate::i18n;
use crate::ui::fail_text;
use crate::usb::ResponseLine;

mod control;
mod flows;
mod image;
mod logical;
mod query;
mod transfer;
mod update;

pub(crate) use flows::wipe_data;

pub(crate) enum CmdOutcome {
    Okay,
    /// The device returned FAIL, carrying its message (if any) so callers like `-w` can treat "partition does not exist" as ignorable.
    Fail(Option<String>),
}

/// Global options needed by commands such as flashall / boot (parsed by run() and passed in).
pub(crate) struct DispatchOpts<'a> {
    pub(crate) cmdline: &'a Option<String>,
    pub(crate) base: &'a Option<String>,
    pub(crate) sparse_limit: &'a Option<String>,
    pub(crate) disable_verity: bool,
    pub(crate) disable_verification: bool,
    pub(crate) wipe: bool,
    pub(crate) skip_reboot: bool,
    pub(crate) force: bool,
    pub(crate) skip_secondary: bool,
    pub(crate) fs_options: &'a Option<String>,
    pub(crate) unbuffered: bool,
    pub(crate) dtb: &'a Option<String>,
    pub(crate) page_size: &'a Option<String>,
    pub(crate) header_version: &'a Option<String>,
    pub(crate) os_version: &'a Option<String>,
    pub(crate) os_patch_level: &'a Option<String>,
    pub(crate) kernel_offset: &'a Option<String>,
    pub(crate) ramdisk_offset: &'a Option<String>,
    pub(crate) tags_offset: &'a Option<String>,
    pub(crate) dtb_offset: &'a Option<String>,
    pub(crate) format_inline: &'a Option<String>,
}

/// Dispatch every subcommand that needs a device.
pub(crate) fn dispatch(
    fb: &mut FastbootClient,
    sub: &str,
    rest: &[String],
    slot: &Option<String>,
    serial: &Option<String>,
    start_total: Instant,
    opts: DispatchOpts<'_>,
) -> Result<()> {
    match sub {
        "getvar" => query::getvar(fb, rest, start_total),
        "erase" => query::erase(fb, rest, slot, start_total),
        "flash" => image::flash(fb, rest, slot, &opts, start_total),
        "flash:raw" => image::flash_raw(fb, rest, slot, &opts, start_total),
        "format" => query::format(fb, rest, slot, &opts, start_total),
        "reboot" => control::reboot(fb, rest, start_total),
        "reboot-bootloader" => control::reboot_bootloader(fb, start_total),
        "reboot-recovery" => control::reboot_recovery(fb, start_total),
        "reboot-fastboot" => control::reboot_fastboot(fb, start_total),
        "continue" => control::continue_boot(fb, start_total),
        "set-active" | "set_active" => control::set_active(fb, rest, start_total),
        "flashing" => control::flashing(fb, rest, start_total),
        "oem" => control::oem(fb, rest, start_total),
        "delete-logical-partition" => {
            logical::delete_logical_partition(fb, rest, slot, start_total)
        }
        "resize-logical-partition" => {
            logical::resize_logical_partition(fb, rest, slot, start_total)
        }
        "create-logical-partition" => {
            logical::create_logical_partition(fb, rest, slot, start_total)
        }
        "boot" => image::boot(fb, rest, &opts, start_total),
        "stage" => transfer::stage(fb, sub, rest, start_total),
        "get_staged" => transfer::get_staged(fb, rest, start_total),
        "upload" | "fetch" => transfer::upload(fb, sub, rest, slot, start_total),
        "flashall" => image::flashall(fb, rest, serial, slot, &opts, start_total),
        "wipe-super" => logical::wipe_super(fb, rest, start_total),
        "update" => image::update(fb, rest, serial, slot, &opts, start_total),
        "update-super" => logical::update_super(fb, rest, start_total),
        "gsi" => logical::gsi(fb, rest, start_total),
        "snapshot-update" => logical::snapshot_update(fb, rest, start_total),
        "signature" => query::signature(fb, rest, start_total),
        _ => {
            eprintln!("{}", i18n::text_args("unknown_command", &[sub]));
            eprintln!("{}", i18n::text("see_help"));
            process::exit(2);
        }
    }
}

/// Run a command that returns a response, printing in native fastboot format;
/// returns Okay/Fail.
///
/// `hard_fail` controls behaviour when the device replies FAIL:
/// - `true` (write commands: erase/flash/format/set-active/flashing/logical partitions):
///   print "FAILED ..." and "fastboot: error: Command failed", then exit 1.
/// - `false` (query/intent commands such as getvar/oem): the device merely answered rather than failing, so
///   only "FAILED ..." is printed for the user and the tool exits normally (not treated as a crash).
pub(crate) fn run_command(
    fb: &mut FastbootClient,
    cmd: &str,
    start_cmd: Instant,
    start_total: Instant,
    hard_fail: bool,
) -> Result<CmdOutcome> {
    let lines = fb.command(cmd)?;
    for l in &lines {
        match l {
            ResponseLine::Info(t) => println!("(bootloader) {t}"),
            ResponseLine::Text(t) => println!("{t}"),
            _ => {}
        }
    }
    for l in &lines {
        if let ResponseLine::Fail(r) = l {
            eprintln!("{}", fail_text(r));
            if hard_fail {
                eprintln!("fastboot: error: Command failed");
                process::exit(1);
            }
            return Ok(CmdOutcome::Fail(Some(r.clone())));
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
    Ok(CmdOutcome::Okay)
}
