//! fastboot-rs -- a Fastboot tool implemented in pure Rust (no external DLLs, Windows-only).
//!
//! Design trade-offs (aligned with the project goals):
//! - Windows x64 only: the USB backend uses the built-in WinUSB / androidusb.sys, zero extra DLLs.
//! - Fully synchronous: Fastboot is a sequential request/response protocol, so no async runtime is needed (tokio removed).
//! - Hand-written CLI parsing: the command set is fixed, so clap is unnecessary, keeping the binary small and predictable.
//! - A self-contained error layer ([`crate::error`]) replaces `anyhow`, with zero external crate dependencies.

// Image-format constants (ext4/f2fs/sparse) and the platform stub are intentionally kept as shared building blocks.
#![allow(dead_code)]

/// Return an error early: `bail!("fmt", args...)` (self-implemented, replacing `anyhow::bail!`).
///
/// Defined at the crate root, so it is visible crate-wide (including `usb` submodules) without `use`.
macro_rules! bail {
    ($($arg:tt)*) => {
        return ::core::result::Result::Err($crate::error::Error::msg(::std::format!($($arg)*)))
    };
}

/// Build an error value (without returning early): `anyhow!("fmt", args...)` (replacing `anyhow::anyhow!`).
macro_rules! anyhow {
    ($($arg:tt)*) => {
        $crate::error::Error::msg(::std::format!($($arg)*))
    };
}

mod boot_image;
mod commands;
mod device;
mod error;
mod ext4;
mod fastboot_tcp;
mod flash;
mod fstoolkit;
mod i18n;
mod log;
mod ui;
#[cfg(windows)]
mod usb;
#[cfg(not(windows))]
#[path = "usb_dev_stub.rs"]
mod usb;
#[cfg(windows)]
mod winapi;

use std::process;
use std::time::Instant;

use crate::commands::{DispatchOpts, dispatch, run_command, wipe_data};
use crate::device::{connect_fastboot, list_devices};
use crate::error::Result;

fn main() {
    // Pre-scan argv: `-d` must take effect even when parsing itself fails.
    crate::log::init(std::env::args().any(|a| a == "-d" || a == "--debug"));
    process::exit(match run() {
        Ok(code) => code,
        Err(e) => {
            if crate::log::color_enabled() {
                eprintln!("{} fastboot: error: {e}", crate::log::red("✗"));
            } else {
                eprintln!("fastboot: error: {e}");
            }
            1
        }
    });
}

fn run() -> Result<i32> {
    let raw: Vec<String> = std::env::args().skip(1).collect();

    // ---------- parse global options and positional args ----------
    let mut serial: Option<String> = None;
    let mut slot: Option<String> = None;
    let mut _debug = false;
    let mut wipe = false;
    let mut help = false;
    let mut version = false;
    // Extended options matching official fastboot
    let mut cmdline: Option<String> = None; // -c/--cmdline
    let mut base: Option<String> = None; // -b/--base
    let mut sparse_limit: Option<String> = None; // -S/--sparse-limit
    let mut set_active: Option<String> = None; // --set-active[=<slot>]
    let mut disable_verity = false; // --disable-verity
    let mut disable_verification = false; // --disable-verification
    let mut skip_reboot = false; // --skip-reboot
    // Remaining options aligned with upstream fastboot
    let mut force = false; // --force
    let mut skip_secondary = false; // --skip-secondary
    let mut fs_options: Option<String> = None; // --fs-options
    let mut unbuffered = false; // --unbuffered
    let mut dtb_path: Option<String> = None; // --dtb
    let mut page_size: Option<String> = None; // --page-size
    let mut header_version: Option<String> = None; // --header-version
    let mut os_version: Option<String> = None; // --os-version
    let mut os_patch_level: Option<String> = None; // --os-patch-level
    let mut kernel_offset: Option<String> = None; // --kernel-offset
    let mut ramdisk_offset: Option<String> = None; // --ramdisk-offset
    let mut tags_offset: Option<String> = None; // --tags-offset
    let mut dtb_offset: Option<String> = None; // --dtb-offset
    let mut format_inline: Option<String> = None; // format[:FS[:SIZE]] inline syntax
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < raw.len() {
        let a = &raw[i];
        if a == "-w" || a == "--wipe" {
            wipe = true;
            i += 1;
        } else if a == "-v" || a == "--debug" {
            _debug = true;
            i += 1;
        } else if a == "-h" || a == "--help" {
            help = true;
            i += 1;
        } else if a == "-V" || a == "--version" {
            version = true;
            i += 1;
        } else if a == "-s" || a == "--serial" {
            serial = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("-s/--serial", i18n::text("n_serial"))),
            );
            i += 2;
        } else if a == "--slot" {
            slot = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--slot", i18n::text("n_slot"))),
            );
            i += 2;
        } else if a == "-c" || a == "--cmdline" {
            cmdline = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("-c/--cmdline", i18n::text("n_cmdline"))),
            );
            i += 2;
        } else if a == "-b" || a == "--base" {
            base = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("-b/--base", i18n::text("n_base"))),
            );
            i += 2;
        } else if a == "-S" || a == "--sparse-limit" {
            sparse_limit = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("-S/--sparse-limit", i18n::text("n_sparse_limit"))),
            );
            i += 2;
        } else if a == "--disable-verity" {
            disable_verity = true;
            i += 1;
        } else if a == "--disable-verification" {
            disable_verification = true;
            i += 1;
        } else if a == "--skip-reboot" {
            skip_reboot = true;
            i += 1;
        } else if a == "--force" {
            force = true;
            i += 1;
        } else if a == "--skip-secondary" {
            skip_secondary = true;
            i += 1;
        } else if a == "--unbuffered" {
            unbuffered = true;
            i += 1;
        } else if a == "--fs-options" {
            fs_options = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--fs-options", i18n::text("n_option"))),
            );
            i += 2;
        } else if let Some(v) = a.strip_prefix("--fs-options=") {
            fs_options = Some(v.to_string());
            i += 1;
        } else if a == "--dtb" {
            dtb_path = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--dtb", i18n::text("n_file"))),
            );
            i += 2;
        } else if a == "--page-size" {
            page_size = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--page-size", i18n::text("n_size"))),
            );
            i += 2;
        } else if a == "--header-version" {
            header_version = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--header-version", i18n::text("n_version"))),
            );
            i += 2;
        } else if a == "--os-version" {
            os_version = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--os-version", i18n::text("n_version"))),
            );
            i += 2;
        } else if a == "--os-patch-level" {
            os_patch_level = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--os-patch-level", i18n::text("n_date"))),
            );
            i += 2;
        } else if a == "--kernel-offset" {
            kernel_offset = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--kernel-offset", i18n::text("n_address"))),
            );
            i += 2;
        } else if a == "--ramdisk-offset" {
            ramdisk_offset = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--ramdisk-offset", i18n::text("n_address"))),
            );
            i += 2;
        } else if a == "--tags-offset" {
            tags_offset = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--tags-offset", i18n::text("n_address"))),
            );
            i += 2;
        } else if a == "--dtb-offset" {
            dtb_offset = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--dtb-offset", i18n::text("n_address"))),
            );
            i += 2;
        } else if let Some(v) = a.strip_prefix("format:") {
            // Official inline syntax: format[:FS_TYPE[:SIZE]] PARTITION
            format_inline = Some(v.to_string());
            positionals.push("format".to_string());
            i += 1;
        } else if a == "--set-active" {
            // --set-active may take a slot (--set-active=b) or a separate argument
            if let Some(next) = raw.get(i + 1) {
                if next.starts_with('-') || is_command_word(next) {
                    set_active = Some("a".to_string());
                    i += 1;
                } else {
                    set_active = Some(next.clone());
                    i += 2;
                }
            } else {
                set_active = Some("a".to_string());
                i += 1;
            }
        } else if let Some(v) = a.strip_prefix("--set-active=") {
            set_active = Some(v.to_string());
            i += 1;
        } else if let Some(v) = a.strip_prefix("--serial=") {
            serial = Some(v.to_string());
            i += 1;
        } else if let Some(v) = a.strip_prefix("--slot=") {
            slot = Some(v.to_string());
            i += 1;
        } else {
            positionals.push(a.clone());
            i += 1;
        }
    }

    if version {
        print_version();
        return Ok(0);
    }
    if help {
        print!("{}", i18n::help());
        return Ok(0);
    }

    if positionals.is_empty() {
        if wipe {
            let mut fb = connect_fastboot(&serial)?;
            wipe_data(&mut fb, Instant::now())?;
            return Ok(0);
        }
        print!("{}", i18n::help());
        return Ok(2);
    }

    let sub = &positionals[0];
    let rest = &positionals[1..];

    match sub.as_str() {
        "version" => {
            print_version();
            return Ok(0);
        }
        "help" => {
            print!("{}", i18n::help());
            return Ok(0);
        }
        "devices" => {
            list_devices(rest.iter().any(|a| a == "-l" || a == "--long"))?;
            return Ok(0);
        }
        _ => {}
    }

    // All remaining commands need a device; validate the command name first
    match sub.as_str() {
        "getvar"
        | "flash"
        | "erase"
        | "format"
        | "reboot"
        | "reboot-bootloader"
        | "reboot-recovery"
        | "reboot-fastboot"
        | "continue"
        | "set-active"
        | "set_active"
        | "flashing"
        | "oem"
        | "delete-logical-partition"
        | "resize-logical-partition"
        | "create-logical-partition"
        | "boot"
        | "stage"
        | "upload"
        | "fetch"
        | "get_staged"
        | "flashall"
        | "flash:raw"
        | "update"
        | "wipe-super"
        | "update-super"
        | "gsi"
        | "snapshot-update"
        | "signature" => {}
        _ => {
            eprintln!("{}", i18n::text_args("unknown_command", &[sub]));
            eprintln!("{}", i18n::text("see_help"));
            return Ok(2);
        }
    }

    usb::set_debug(_debug);

    let mut fb = connect_fastboot(&serial)?;

    // --set-active[=<slot>]: set the active slot before flashing (supported by official flashall and standalone)
    if let Some(active_slot) = &set_active {
        let start = Instant::now();
        run_command(
            &mut fb,
            &format!("set_active:{active_slot}"),
            start,
            Instant::now(),
            true,
        )?;
    }

    if wipe {
        wipe_data(&mut fb, Instant::now())?;
    }

    // --slot other resolves to "the other slot"; --slot all runs once per slot.
    if slot.as_deref() == Some("other") {
        let cur = fb
            .get_var("current-slot")
            .unwrap_or_default()
            .trim()
            .trim_start_matches('_')
            .to_string();
        let other = if cur == "b" { "a" } else { "b" };
        slot = Some(other.to_string());
    }

    let start_total = Instant::now();
    if slot.as_deref() == Some("all") {
        let mut target_slots: Vec<Option<String>> =
            vec![Some("a".to_string()), Some("b".to_string())];
        // flashall already iterates slots, so run it once here (avoid flashing the whole package per slot).
        if sub == "flashall" {
            target_slots = vec![Some("a".to_string())];
        }
        for sl in target_slots {
            dispatch(
                &mut fb,
                sub,
                rest,
                &sl,
                &serial,
                start_total,
                DispatchOpts {
                    cmdline: &cmdline,
                    base: &base,
                    sparse_limit: &sparse_limit,
                    disable_verity,
                    disable_verification,
                    wipe,
                    skip_reboot,
                    force,
                    skip_secondary,
                    fs_options: &fs_options,
                    unbuffered,
                    dtb: &dtb_path,
                    page_size: &page_size,
                    header_version: &header_version,
                    os_version: &os_version,
                    os_patch_level: &os_patch_level,
                    kernel_offset: &kernel_offset,
                    ramdisk_offset: &ramdisk_offset,
                    tags_offset: &tags_offset,
                    dtb_offset: &dtb_offset,
                    format_inline: &format_inline,
                },
            )?;
        }
        return Ok(0);
    }
    dispatch(
        &mut fb,
        sub,
        rest,
        &slot,
        &serial,
        start_total,
        DispatchOpts {
            cmdline: &cmdline,
            base: &base,
            sparse_limit: &sparse_limit,
            disable_verity,
            disable_verification,
            wipe,
            skip_reboot,
            force,
            skip_secondary,
            fs_options: &fs_options,
            unbuffered,
            dtb: &dtb_path,
            page_size: &page_size,
            header_version: &header_version,
            os_version: &os_version,
            os_patch_level: &os_patch_level,
            kernel_offset: &kernel_offset,
            ramdisk_offset: &ramdisk_offset,
            tags_offset: &tags_offset,
            dtb_offset: &dtb_offset,
            format_inline: &format_inline,
        },
    )?;
    Ok(0)
}

/// Exits with an error when a global option is missing its argument (returns nothing).
fn missing(flag: &str, what: &str) -> ! {
    eprintln!("{}", i18n::text_args("missing_value", &[flag, what]));
    process::exit(2);
}

/// Whether a word is a fastboot command name (disambiguates an argument after `--set-active`).
fn is_command_word(w: &str) -> bool {
    matches!(
        w,
        "devices"
            | "getvar"
            | "flash"
            | "erase"
            | "format"
            | "boot"
            | "stage"
            | "append"
            | "upload"
            | "fetch"
            | "get_staged"
            | "wipe"
            | "reboot"
            | "reboot-bootloader"
            | "reboot-recovery"
            | "reboot-fastboot"
            | "continue"
            | "powerdown"
            | "set-active"
            | "set_active"
            | "flashing"
            | "oem"
            | "create-logical-partition"
            | "delete-logical-partition"
            | "resize-logical-partition"
            | "wait-for-device"
            | "wait-for-bootloader"
            | "wait-for-fastboot"
            | "wait-for-fastbootd"
            | "wait-for-recovery"
            | "wait-for-disconnect"
            | "flashall"
            | "flash:raw"
            | "update"
            | "wipe-super"
            | "update-super"
            | "gsi"
            | "snapshot-update"
            | "signature"
            | "version"
            | "help"
    )
}

/// `--version` output (matching official `fastboot version X` + `Installed as <path>`).
fn print_version() {
    println!("fastboot version {}", env!("CARGO_PKG_VERSION"));
    if let Ok(exe) = std::env::current_exe() {
        println!("Installed as {}", exe.display());
    }
}

// ==================== official-style output ====================

/// Official fastboot aligns status (OKAY/FAILED) to column 51.
const STATUS_COL: usize = 51;
