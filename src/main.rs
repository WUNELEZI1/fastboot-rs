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

mod error;
mod ext4;
mod fastboot_tcp;
mod fstoolkit;
mod i18n;
mod log;
#[cfg(windows)]
mod usb;
#[cfg(not(windows))]
#[path = "usb_dev_stub.rs"]
mod usb;
#[cfg(windows)]
mod winapi;

use std::fs;
use std::path::PathBuf;
use std::process;
use std::time::Instant;

use crate::error::Result;
use usb::{ResponseLine, WinUsbFastbootClient};

/// Client type used by device command dispatch (Windows WinUSB backend).
type FastbootClient = WinUsbFastbootClient;

/// Command result (lets the caller decide whether to exit non-zero).
enum CmdOutcome {
    Okay,
    /// The device returned FAIL, carrying its message (if any) so callers like `-w` can treat "partition does not exist" as ignorable.
    Fail(Option<String>),
}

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
                    .unwrap_or_else(|| missing("-s/--serial", i18n::t("n_serial"))),
            );
            i += 2;
        } else if a == "--slot" {
            slot = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--slot", i18n::t("n_slot"))),
            );
            i += 2;
        } else if a == "-c" || a == "--cmdline" {
            cmdline = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("-c/--cmdline", i18n::t("n_cmdline"))),
            );
            i += 2;
        } else if a == "-b" || a == "--base" {
            base = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("-b/--base", i18n::t("n_base"))),
            );
            i += 2;
        } else if a == "-S" || a == "--sparse-limit" {
            sparse_limit = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("-S/--sparse-limit", i18n::t("n_sparse_limit"))),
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
                    .unwrap_or_else(|| missing("--fs-options", i18n::t("n_option"))),
            );
            i += 2;
        } else if let Some(v) = a.strip_prefix("--fs-options=") {
            fs_options = Some(v.to_string());
            i += 1;
        } else if a == "--dtb" {
            dtb_path = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--dtb", i18n::t("n_file"))),
            );
            i += 2;
        } else if a == "--page-size" {
            page_size = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--page-size", i18n::t("n_size"))),
            );
            i += 2;
        } else if a == "--header-version" {
            header_version = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--header-version", i18n::t("n_version"))),
            );
            i += 2;
        } else if a == "--os-version" {
            os_version = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--os-version", i18n::t("n_version"))),
            );
            i += 2;
        } else if a == "--os-patch-level" {
            os_patch_level = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--os-patch-level", i18n::t("n_date"))),
            );
            i += 2;
        } else if a == "--kernel-offset" {
            kernel_offset = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--kernel-offset", i18n::t("n_address"))),
            );
            i += 2;
        } else if a == "--ramdisk-offset" {
            ramdisk_offset = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--ramdisk-offset", i18n::t("n_address"))),
            );
            i += 2;
        } else if a == "--tags-offset" {
            tags_offset = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--tags-offset", i18n::t("n_address"))),
            );
            i += 2;
        } else if a == "--dtb-offset" {
            dtb_offset = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("--dtb-offset", i18n::t("n_address"))),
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
            do_wipe(&mut fb, Instant::now())?;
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
            eprintln!("{}", i18n::tr("unknown_command", &[sub]));
            eprintln!("{}", i18n::t("see_help"));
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
        do_wipe(&mut fb, Instant::now())?;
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

/// Global options needed by commands such as flashall / boot (parsed by run() and passed in).
struct DispatchOpts<'a> {
    cmdline: &'a Option<String>,
    base: &'a Option<String>,
    sparse_limit: &'a Option<String>,
    disable_verity: bool,
    disable_verification: bool,
    wipe: bool,
    skip_reboot: bool,
    force: bool,
    skip_secondary: bool,
    fs_options: &'a Option<String>,
    unbuffered: bool,
    dtb: &'a Option<String>,
    page_size: &'a Option<String>,
    header_version: &'a Option<String>,
    os_version: &'a Option<String>,
    os_patch_level: &'a Option<String>,
    kernel_offset: &'a Option<String>,
    ramdisk_offset: &'a Option<String>,
    tags_offset: &'a Option<String>,
    dtb_offset: &'a Option<String>,
    format_inline: &'a Option<String>,
}

/// Exits with an error when a global option is missing its argument (returns nothing).
fn missing(flag: &str, what: &str) -> ! {
    eprintln!("{}", i18n::tr("missing_value", &[flag, what]));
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

/// Dispatch every subcommand that needs a device.
fn dispatch(
    fb: &mut FastbootClient,
    sub: &str,
    rest: &[String],
    slot: &Option<String>,
    _serial: &Option<String>,
    start_total: Instant,
    opts: DispatchOpts<'_>,
) -> Result<()> {
    match sub {
        "getvar" => {
            let name = rest.first().ok_or_else(|| {
                anyhow!("{}", i18n::tr("missing_arg", &["getvar", i18n::t("n_var")]))
            })?;
            let fast = if name.eq_ignore_ascii_case("all") {
                "getvar:all".to_string()
            } else {
                format!("getvar:{name}")
            };
            // getvar is a query: a FAIL reply still answers the question and is not treated as a crash.
            // Official fastboot prints the data carried by OKAY as "<name>: <value>";
            // run_command ignores Okay data, so this is rendered separately.
            let lines = fb.command(&fast)?;
            let label = format!("getvar:{name}");
            let fail = lines.iter().find_map(|l| match l {
                ResponseLine::Fail(r) => Some(r.clone()),
                _ => None,
            });
            if let Some(r) = fail {
                // Official adb left-aligns the label to 51 columns on FAILED (see other FAILED paths in main.rs)
                println!("{:<50} {}", label, fail_text(&r));
            } else {
                for l in &lines {
                    match l {
                        ResponseLine::Info(t) => println!("(bootloader) {t}"),
                        ResponseLine::Text(t) => println!("{t}"),
                        ResponseLine::Okay(d) if !d.is_empty() => println!("{name}: {d}"),
                        _ => {}
                    }
                }
            }
            println!(
                "Finished. Total time: {:.3}s",
                start_total.elapsed().as_secs_f64()
            );
        }
        "erase" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["erase", i18n::t("n_partition")])
                )
            })?;
            let target = resolve_partition(fb, partition, slot);
            // Official fastboot reads the partition type before erase (for logging and logical detection); keep the same query order.
            let _ = fb.get_var(&format!("partition-type:{target}"));
            let start = Instant::now();
            step_label(&i18n::tr("erasing", &[&target]));
            run_command(fb, &format!("erase:{target}"), start, start_total, true)?;
        }
        "flash" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["flash", i18n::t("n_partition")])
                )
            })?;
            let target = resolve_partition(fb, partition, slot);
            // Official fastboot allows `flash <partition>` without an image: it then reads
            // `<partition>.img` from the image dir (`-p` -> `$ANDROID_PRODUCT_OUT` -> CWD).
            let image_path = match rest.get(1) {
                Some(p) => PathBuf::from(p.as_str()),
                None => {
                    let dir = match std::env::var("ANDROID_PRODUCT_OUT") {
                        Ok(out) => PathBuf::from(out),
                        Err(_) => PathBuf::from("."),
                    };
                    let guessed = dir.join(format!("{partition}.img"));
                    if !guessed.is_file() {
                        bail!("{}", i18n::tr("flash_no_image", &[&format!("{guessed:?}")]));
                    }
                    guessed
                }
            };
            // -S/--sparse-limit: official limit for sparse chunk size. This tool already splits by
            // max-download-size automatically; -S is an explicit override hint (auto behaviour unchanged).
            if let Some(s) = &opts.sparse_limit {
                eprintln!("{}", i18n::tr("sparse_limit_hint", &[s]));
            }
            flash_partition(fb, &target, &image_path, start_total)?;
        }
        // flash:raw PARTITION KERNEL [RAMDISK [SECOND]]
        // Build the boot image host-side with official mkbootimg semantics, then flash (supports --dtb/--cmdline/
        // --base/--page-size/--header-version/--os-version/--os-patch-level and offsets).
        "flash:raw" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["flash:raw", i18n::t("n_partition")])
                )
            })?;
            let kernel = rest.get(1).ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["flash:raw", i18n::t("n_kernel")])
                )
            })?;
            let target = resolve_partition(fb, partition, slot);
            let kdata = fs::read(kernel)
                .map_err(|e| anyhow!("{}", i18n::tr("read_kernel_failed", &[&e.to_string()])))?;
            let rdata = rest
                .get(2)
                .map(|p| {
                    fs::read(p).map_err(|e| {
                        anyhow!("{}", i18n::tr("read_ramdisk_failed", &[&e.to_string()]))
                    })
                })
                .transpose()?
                .unwrap_or_default();
            let sdata = rest
                .get(3)
                .map(|p| {
                    fs::read(p)
                        .map_err(|e| anyhow!("{}", i18n::tr("read_file_failed", &[&e.to_string()])))
                })
                .transpose()?
                .unwrap_or_default();
            let img = build_boot_image(&opts, &kdata, &rdata, &sdata)?;
            flash_data(fb, &target, &img, start_total)?;
        }
        "format" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["format", i18n::t("n_partition")])
                )
            })?;
            let target = resolve_partition(fb, partition, slot);
            // Official order: partition-type -> partition-size -> format.
            let _ = fb.get_var(&format!("partition-type:{target}"));
            // Official inline syntax format[:FS_TYPE[:SIZE]] takes precedence; otherwise use the positional fs_type.
            let (inline_fs, inline_size) = match opts.format_inline.as_deref() {
                Some(v) => {
                    let mut it = v.splitn(2, ':');
                    let fs = it.next().filter(|s| !s.is_empty());
                    let size = it.next().filter(|s| !s.is_empty());
                    (fs.map(str::to_string), size.map(str::to_string))
                }
                None => (None, None),
            };
            let fs_type = inline_fs
                .as_deref()
                .or_else(|| rest.get(1).map(|s| s.as_str()));
            let size_override = match inline_size.as_deref() {
                Some(v) => Some(parse_size(v)?),
                None => None,
            };
            if let Some(f) = opts.fs_options.as_deref() {
                // The device-side format does not accept fs-options, and the host-side minimal image builder
                // does not use them either; we warn as official does instead of silently ignoring.
                eprintln!("{}", i18n::tr("fs_options_hint", &[f]));
            }
            let start = Instant::now();
            match fb.format_partition(&target, fs_type, size_override) {
                Ok(()) => {
                    println!(
                        "{}",
                        crate::log::green(&format!(
                            "OKAY [{:7.3}s]",
                            start.elapsed().as_secs_f64()
                        ))
                    );
                    println!(
                        "Finished. Total time: {:.3}s",
                        start_total.elapsed().as_secs_f64()
                    );
                }
                Err(e) => {
                    eprintln!("FAILED (remote: '{e}')");
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        "reboot" => {
            let mode = rest.first().map(|s| s.as_str()).unwrap_or("");
            let orig = (fb.vid, fb.pid);
            // Native fastboot treats an unknown reboot target as a plain reboot (into the system) and replies OKAY,
            // which can silently boot the system after a typo. We emit an explicit warning.
            if !mode.is_empty()
                && !matches!(mode, "bootloader" | "recovery" | "fastboot" | "fastbootd")
            {
                eprintln!("{}", i18n::tr("reboot_unknown", &[mode]));
                eprintln!("{}", i18n::t("reboot_valid_targets"));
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
        }
        // Hyphenated reboot-* forms are aliases of reboot <mode>, all generated via reboot_cmd so
        // both spellings send identical bytes (reboot-recovery previously sent
        // "reboot-recovery" instead of "reboot:recovery", diverging from reboot recovery).
        "reboot-bootloader" => {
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
        }
        "reboot-recovery" => send_offline_command(
            fb,
            &reboot_cmd("recovery"),
            "Rebooting into recovery",
            start_total,
        )?,
        "reboot-fastboot" => {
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
        }
        "continue" => send_offline_command(fb, "continue", "Resuming boot", start_total)?,
        "set-active" | "set_active" => {
            let slot_name = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["set-active", i18n::t("n_slot")])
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
        }
        "flashing" => {
            let action = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["flashing", i18n::t("n_action")])
                )
            })?;
            let dev_cmd = match action.as_str() {
                "unlock" => "flashing unlock",
                "lock" => "flashing lock",
                "unlock_critical" => "flashing unlock_critical",
                "lock_critical" => "flashing lock_critical",
                "get_unlock_ability" => "flashing get_unlock_ability",
                other => bail!("{}", i18n::tr("flashing_unknown", &[other])),
            };
            let start = Instant::now();
            run_command(fb, dev_cmd, start, start_total, true)?;
        }
        "oem" => {
            if rest.is_empty() {
                bail!(
                    "{}",
                    i18n::tr("missing_arg", &["oem", i18n::t("n_command")])
                );
            }
            let cmd = rest.join(" ");
            let start = Instant::now();
            // oem is an intent command: a FAIL such as "already unlocked" still answers and is not a crash
            run_command(fb, &format!("oem {cmd}"), start, start_total, false)?;
        }
        // fastbootd-only commands (not implemented in bootloader mode): add/remove logical
        // partitions inside the super partition. In bootloader mode the device replies FAIL (e.g. "Unknown command"),
        // so hard_fail=true reports it faithfully and exits 1 instead of faking success.
        "delete-logical-partition" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr(
                        "missing_arg",
                        &["delete-logical-partition", i18n::t("n_partition")]
                    )
                )
            })?;
            let target = apply_slot(partition, slot);
            let start = Instant::now();
            run_command(
                fb,
                &format!("delete-logical-partition:{target}"),
                start,
                start_total,
                true,
            )?;
        }
        // fastbootd-only command (like delete-logical-partition): resize a logical partition in super.
        // size accepts decimal or 0x hex (parsed by parse_size).
        "resize-logical-partition" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr(
                        "missing_arg",
                        &["resize-logical-partition", i18n::t("n_partition")]
                    )
                )
            })?;
            let size_str = rest.get(1).ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr(
                        "missing_arg",
                        &["resize-logical-partition", i18n::t("n_size")]
                    )
                )
            })?;
            let size = parse_size(size_str)?;
            let target = apply_slot(partition, slot);
            let start = Instant::now();
            run_command(
                fb,
                &format!("resize-logical-partition:{target}:{size}"),
                start,
                start_total,
                true,
            )?;
        }
        // fastbootd-only command: create a logical partition in super. size aligns to erase-block-size.
        "create-logical-partition" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr(
                        "missing_arg",
                        &["create-logical-partition", i18n::t("n_partition")]
                    )
                )
            })?;
            let size_str = rest.get(1).ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr(
                        "missing_arg",
                        &["create-logical-partition", i18n::t("n_size")]
                    )
                )
            })?;
            let size = parse_size(size_str)?;
            let target = apply_slot(partition, slot);
            let start = Instant::now();
            match fb.create_logical_partition(&target, size) {
                Ok(()) => {
                    println!(
                        "{}",
                        crate::log::green(&format!(
                            "OKAY [{:7.3}s]",
                            start.elapsed().as_secs_f64()
                        ))
                    );
                    println!(
                        "Finished. Total time: {:.3}s",
                        start_total.elapsed().as_secs_f64()
                    );
                }
                Err(e) => {
                    eprintln!("FAILED (remote: '{e}')");
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        // Download the kernel (plus optional ramdisk) to the device buffer and boot it without flashing.
        "boot" => {
            let kernel = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["boot", i18n::t("n_kernel")])
                )
            })?;
            // Official order: KERNEL [RAMDISK [SECOND]]; build a boot image host-side, then download and boot.
            let ramdisk = rest.get(1).map(|s| s.as_str());
            let second = rest.get(2).map(|s| s.as_str());
            let kdata = fs::read(kernel)
                .map_err(|e| anyhow!("{}", i18n::tr("read_kernel_failed", &[&e.to_string()])))?;
            let rdata = ramdisk
                .map(|p| {
                    fs::read(p).map_err(|e| {
                        anyhow!("{}", i18n::tr("read_ramdisk_failed", &[&e.to_string()]))
                    })
                })
                .transpose()?
                .unwrap_or_default();
            let sdata = second
                .map(|p| {
                    fs::read(p)
                        .map_err(|e| anyhow!("{}", i18n::tr("read_file_failed", &[&e.to_string()])))
                })
                .transpose()?
                .unwrap_or_default();
            println!("creating boot image...");
            let img = build_boot_image(&opts, &kdata, &rdata, &sdata)?;
            println!("creating boot image - {} bytes", img.len());
            step_label(&format!(
                "Sending 'boot.img' ({} KB)",
                img.len().div_ceil(1024)
            ));
            let start = Instant::now();
            match fb.boot(&img) {
                Ok(()) => {
                    step_okay(start);
                    finished(start_total);
                }
                Err(e) => {
                    step_failed(&format!("remote: '{e}'"));
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        // Download data into the device buffer (no flash, no boot). `append` equals `stage`:
        // from the host's view both download into the buffer; only whether the device overwrites or appends
        // differs, as decided device-side (AOSP fastboot treats append as a synonym of stage).
        "stage" => {
            let file = rest
                .first()
                .ok_or_else(|| anyhow!("{}", i18n::tr("missing_arg", &[sub, i18n::t("n_file")])))?;
            let data = fs::read(file)
                .map_err(|e| anyhow!("{}", i18n::tr("read_file_failed", &[&e.to_string()])))?;
            let start = Instant::now();
            match fb.download(&data, None) {
                Ok(()) => {
                    println!(
                        "{}",
                        crate::log::green(&format!(
                            "OKAY [{:7.3}s]",
                            start.elapsed().as_secs_f64()
                        ))
                    );
                    println!(
                        "Finished. Total time: {:.3}s",
                        start_total.elapsed().as_secs_f64()
                    );
                }
                Err(e) => {
                    eprintln!("FAILED (remote: '{e}')");
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        // Read the device stage buffer into a local file (the reverse of `stage`: pull back data
        // already uploaded). fastbootd often uses it to verify staged content.
        "get_staged" => {
            let out_file = rest
                .first()
                .map(|s| PathBuf::from(s.as_str()))
                .unwrap_or_else(|| PathBuf::from("staged.img"));
            let start = Instant::now();
            let mut f = match fs::File::create(&out_file) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!(
                        "{}",
                        i18n::tr(
                            "local_create_failed",
                            &[&format!("{out_file:?}"), &e.to_string()]
                        )
                    );
                    process::exit(1);
                }
            };
            match fb.get_staged_to_file(&mut f) {
                Ok(size) => {
                    println!("Got staged ({size} bytes) to {out_file:?}");
                    println!(
                        "{}",
                        crate::log::green(&format!(
                            "OKAY [{:7.3}s]",
                            start.elapsed().as_secs_f64()
                        ))
                    );
                    println!(
                        "Finished. Total time: {:.3}s",
                        start_total.elapsed().as_secs_f64()
                    );
                }
                Err(e) => {
                    eprintln!("FAILED (remote: '{e}')");
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        "upload" | "fetch" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &[sub, i18n::t("n_partition")])
                )
            })?;
            let target = resolve_partition(fb, partition, slot);
            let out_file = rest
                .get(1)
                .map(|s| PathBuf::from(s.as_str()))
                .unwrap_or_else(|| PathBuf::from(format!("{target}.img")));
            let start = Instant::now();
            let mut f = match fs::File::create(&out_file) {
                Ok(f) => f,
                Err(e) => {
                    eprintln!(
                        "{}",
                        i18n::tr(
                            "local_create_failed",
                            &[&format!("{out_file:?}"), &e.to_string()]
                        )
                    );
                    process::exit(1);
                }
            };
            match fb.upload_to_file(&target, &mut f) {
                Ok(size) => {
                    println!("Uploaded {target} ({size} bytes) to {out_file:?}");
                    println!(
                        "{}",
                        crate::log::green(&format!(
                            "OKAY [{:7.3}s]",
                            start.elapsed().as_secs_f64()
                        ))
                    );
                    println!(
                        "Finished. Total time: {:.3}s",
                        start_total.elapsed().as_secs_f64()
                    );
                }
                Err(e) => {
                    eprintln!("FAILED (remote: '{e}')");
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        // flashall: scan the image dir (-p / $ANDROID_PRODUCT_OUT / CWD) and flash every image
        // in official order, optionally rebooting afterwards.
        "flashall" => {
            do_flashall(fb, slot, start_total, &opts)?;
            if !opts.skip_reboot {
                let _ = fb.command("reboot");
            }
        }
        // update-super <super.img>: download a super image and flash the super partition (fastbootd orchestration).
        // wipe-super [SUPER_EMPTY]: wipe the super dynamic partitions (fastbootd).
        // Optionally download super_empty.img to the device buffer first, then send wipe-super.
        "wipe-super" => {
            // Official semantics: without an argument read `$ANDROID_PRODUCT_OUT/super_empty.img`;
            // if the variable is unset, exit with an error and **send no command to the device**.
            let img_path = match rest.first() {
                Some(p) => p.clone(),
                None => match std::env::var("ANDROID_PRODUCT_OUT") {
                    Ok(dir) => {
                        let sep = if dir.ends_with(['/', '\\']) { "" } else { "/" };
                        format!("{dir}{sep}super_empty.img")
                    }
                    Err(_) => {
                        eprintln!("fastboot: error: ANDROID_PRODUCT_OUT not set");
                        process::exit(1);
                    }
                },
            };
            let data = fs::read(&img_path)
                .map_err(|e| anyhow!("{}", i18n::tr("read_super_failed", &[&e.to_string()])))?;
            fb.download(&data, None)?;
            let start = Instant::now();
            match fb.run_cmd_check("wipe-super") {
                Ok(()) => {
                    println!(
                        "{}",
                        crate::log::green(&format!(
                            "OKAY [{:7.3}s]",
                            start.elapsed().as_secs_f64()
                        ))
                    );
                    println!(
                        "Finished. Total time: {:.3}s",
                        start_total.elapsed().as_secs_f64()
                    );
                }
                Err(e) => {
                    eprintln!("FAILED (remote: '{e}')");
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        // update ZIP: same as official -- flash each *.img inside the zip to its mapped partition.
        "update" => {
            let zip_path = rest.first().ok_or_else(|| {
                anyhow!("{}", i18n::tr("missing_arg", &["update", i18n::t("n_zip")]))
            })?;
            do_update(fb, zip_path, start_total, &opts, slot)?;
        }
        "update-super" => {
            let image = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["update-super", i18n::t("n_super_img")])
                )
            })?;
            let data = fs::read(image)
                .map_err(|e| anyhow!("{}", i18n::tr("read_super_failed", &[&e.to_string()])))?;
            let start = Instant::now();
            match fb.update_super(&data) {
                Ok(()) => {
                    println!(
                        "{}",
                        crate::log::green(&format!(
                            "OKAY [{:7.3}s]",
                            start.elapsed().as_secs_f64()
                        ))
                    );
                    println!(
                        "Finished. Total time: {:.3}s",
                        start_total.elapsed().as_secs_f64()
                    );
                }
                Err(e) => {
                    eprintln!("FAILED (remote: '{e}')");
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        // gsi subcommands (fastbootd):
        //   gsi wipe                      clear the device GSI install state (sends gsi:wipe)
        //   gsi flash [<partition>] <img> download a GSI image and send gsi:flash[:partition]
        //   gsi <img>                     legacy form: download and send gsi (= gsi flash without a partition)
        "gsi" => {
            let start = Instant::now();
            match rest.first().map(|s| s.as_str()) {
                Some("disable") => match fb.run_cmd_check("gsi:disable") {
                    Ok(()) => {
                        println!(
                            "{}",
                            crate::log::green(&format!(
                                "OKAY [{:7.3}s]",
                                start.elapsed().as_secs_f64()
                            ))
                        );
                        println!(
                            "Finished. Total time: {:.3}s",
                            start_total.elapsed().as_secs_f64()
                        );
                    }
                    Err(e) => {
                        eprintln!("FAILED (remote: '{e}')");
                        eprintln!("fastboot: error: Command failed");
                        process::exit(1);
                    }
                },
                Some("wipe") => match fb.gsi_wipe() {
                    Ok(()) => {
                        println!(
                            "{}",
                            crate::log::green(&format!(
                                "OKAY [{:7.3}s]",
                                start.elapsed().as_secs_f64()
                            ))
                        );
                        println!(
                            "Finished. Total time: {:.3}s",
                            start_total.elapsed().as_secs_f64()
                        );
                    }
                    Err(e) => {
                        eprintln!("FAILED (remote: '{e}')");
                        eprintln!("fastboot: error: Command failed");
                        process::exit(1);
                    }
                },
                Some("flash") => {
                    let image = rest.get(1).ok_or_else(|| {
                        anyhow!(
                            "{}",
                            i18n::tr("missing_arg", &["gsi flash", i18n::t("n_gsi_img")])
                        )
                    })?;
                    let partition = rest.get(2).map(|s| s.as_str());
                    let data = fs::read(image).map_err(|e| {
                        anyhow!("{}", i18n::tr("read_gsi_failed", &[&e.to_string()]))
                    })?;
                    fb.download(&data, None)?;
                    let cmd = format!(
                        "gsi:flash{}",
                        partition.map(|p| format!(":{p}")).unwrap_or_default()
                    );
                    match fb.run_cmd_check(&cmd) {
                        Ok(()) => {
                            println!(
                                "{}",
                                crate::log::green(&format!(
                                    "OKAY [{:7.3}s]",
                                    start.elapsed().as_secs_f64()
                                ))
                            );
                            println!(
                                "Finished. Total time: {:.3}s",
                                start_total.elapsed().as_secs_f64()
                            );
                        }
                        Err(e) => {
                            eprintln!("FAILED (remote: '{e}')");
                            eprintln!("fastboot: error: Command failed");
                            process::exit(1);
                        }
                    }
                }
                _ => {
                    let image = rest
                        .first()
                        .ok_or_else(|| anyhow!("{}", i18n::t("gsi_usage")))?;
                    let data = fs::read(image).map_err(|e| {
                        anyhow!("{}", i18n::tr("read_gsi_failed", &[&e.to_string()]))
                    })?;
                    match fb.gsi(&data) {
                        Ok(()) => {
                            println!(
                                "{}",
                                crate::log::green(&format!(
                                    "OKAY [{:7.3}s]",
                                    start.elapsed().as_secs_f64()
                                ))
                            );
                            println!(
                                "Finished. Total time: {:.3}s",
                                start_total.elapsed().as_secs_f64()
                            );
                        }
                        Err(e) => {
                            eprintln!("FAILED (remote: '{e}')");
                            eprintln!("fastboot: error: Command failed");
                            process::exit(1);
                        }
                    }
                }
            }
        }
        // snapshot-update <cancel|merge>: manage snapshot updates (fastbootd).
        "snapshot-update" => {
            let action = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["snapshot-update", i18n::t("n_action")])
                )
            })?;
            let action = action.as_str();
            if !matches!(action, "cancel" | "merge") {
                bail!("{}", i18n::t("snapshot_bad_action"));
            }
            let start = Instant::now();
            match fb.snapshot_update(action) {
                Ok(()) => {
                    println!(
                        "{}",
                        crate::log::green(&format!(
                            "OKAY [{:7.3}s]",
                            start.elapsed().as_secs_f64()
                        ))
                    );
                    println!(
                        "Finished. Total time: {:.3}s",
                        start_total.elapsed().as_secs_f64()
                    );
                }
                Err(e) => {
                    eprintln!("FAILED (remote: '{e}')");
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        // signature <file>: download a 256-byte signature and send the signature command (for vbmeta signing).
        "signature" => {
            let file = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["signature", i18n::t("n_sig_file")])
                )
            })?;
            let data = fs::read(file)
                .map_err(|e| anyhow!("{}", i18n::tr("read_sig_failed", &[&e.to_string()])))?;
            if data.len() != 256 {
                bail!(
                    "{}",
                    i18n::tr("signature_bad_size", &[&data.len().to_string()])
                );
            }
            let start = Instant::now();
            match fb.signature(&data) {
                Ok(()) => {
                    println!(
                        "{}",
                        crate::log::green(&format!(
                            "OKAY [{:7.3}s]",
                            start.elapsed().as_secs_f64()
                        ))
                    );
                    println!(
                        "Finished. Total time: {:.3}s",
                        start_total.elapsed().as_secs_f64()
                    );
                }
                Err(e) => {
                    eprintln!("FAILED (remote: '{e}')");
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        _ => {
            eprintln!("{}", i18n::tr("unknown_command", &[sub]));
            eprintln!("{}", i18n::t("see_help"));
            process::exit(2);
        }
    }
    Ok(())
}

/// Run a command that returns a response, printing in native fastboot format;
/// returns Okay/Fail.
///
/// `hard_fail` controls behaviour when the device replies FAIL:
/// - `true` (write commands: erase/flash/format/set-active/flashing/logical partitions):
///   print "FAILED ..." and "fastboot: error: Command failed", then exit 1.
/// - `false` (query/intent commands such as getvar/oem): the device merely answered rather than failing, so
///   only "FAILED ..." is printed for the user and the tool exits normally (not treated as a crash).
fn run_command(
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

/// Send commands that take the device offline (reboot/continue/powerdown) without waiting,
/// printing OKAY + Finished directly. The USB connection is closed right after sending so the
/// device can switch modes and re-enumerate cleanly (native fastboot closes the USB transport after reboot,
/// otherwise the device cannot enter fastbootd and falls back to a normal boot).
/// Send an offline-style command (reboot/reboot-*/continue) and wait for the
/// response, matching AOSP fastboot's `RawCommand`: INFO/TEXT lines are printed,
/// OKAY prints "OKAY"/"Finished", and a device FAIL prints "FAILED (...)" plus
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
    if !usb::is_debug() {
        return;
    }
    if is_already_fastbootd(fb) {
        return; // already in fastbootd; reboot-fastboot would restart it in place
    }
    // Already in bootloader: after reboot-fastboot the device should switch to fastbootd (18D1:4EE0) and re-enumerate;
    // the tool then polls until it reappears.
    eprintln!("{}", i18n::t("fastbootd_hint"));
}

fn flash_partition(
    fb: &mut FastbootClient,
    partition: &str,
    image: &PathBuf,
    start_total: Instant,
) -> Result<()> {
    let data = fs::read(image)?;
    flash_data(fb, partition, &data, start_total)
}

/// Flash an in-memory image to a partition (reused by `flash:raw` / `update`).
fn flash_data(
    fb: &mut FastbootClient,
    partition: &str,
    data: &[u8],
    start_total: Instant,
) -> Result<()> {
    // Same as upstream: the label is aligned to column 51, then OKAY/FAILED is printed.
    let is_sparse = crate::fstoolkit::image::sparse::SparseImage::parse(data).is_ok();
    let kb = data.len().div_ceil(1024);
    if is_sparse {
        step_label(&format!("Sending sparse '{partition}' (1/1) ({kb} KB)"));
    } else {
        step_label(&format!("Sending '{partition}' ({kb} KB)"));
    }
    let start_send = Instant::now();
    let mut piece_start = Instant::now();
    let mut piece_cb = |stage: usb::PieceStage, idx: usize, n: usize, piece: usize| match stage {
        usb::PieceStage::Sending => {
            // Multi-chunk sparse: one line per chunk, matching official "Sending sparse 'x' i/n (KB)".
            if n > 1 {
                step_label(&format!(
                    "Sending sparse '{partition}' {idx}/{n} ({} KB)",
                    piece / 1024
                ));
                piece_start = Instant::now();
            }
        }
        usb::PieceStage::Written => {
            if n > 1 {
                step_okay(piece_start);
            }
        }
    };
    match fb.flash(partition, data, None, Some(&mut piece_cb)) {
        Ok(()) => {
            step_okay(start_send);
            step_label(&format!("Writing '{partition}'"));
            step_okay(Instant::now());
            finished(start_total);
            Ok(())
        }
        Err(e) => {
            step_failed(&format!("remote: '{e}'"));
            eprintln!("fastboot: error: Command failed");
            process::exit(1);
        }
    }
}

/// Compute total bytes to flash for the progress bar:
/// - sparse image -> sum of expanded bytes per chunk (Raw uses data length; Fill/DontCare use expanded size).
/// - raw image -> file length.
fn compute_flash_total(image_data: &[u8]) -> u64 {
    match crate::fstoolkit::image::sparse::SparseImage::parse(image_data) {
        Ok(img) => img.expanded_size(),
        Err(_) => image_data.len() as u64,
    }
}

/// `flashall`: scan `$ANDROID_PRODUCT_OUT` (or the CWD when unset),
/// flash the images that exist in official fastboot order (boot-critical -> OS partitions),
/// perform the android-info.txt product check, apply `--disable-verity/--disable-verification`
/// vbmeta flag changes, and `-w` data wiping.
fn do_flashall(
    fb: &mut FastbootClient,
    slot: &Option<String>,
    start_total: Instant,
    opts: &DispatchOpts<'_>,
) -> Result<()> {
    // 1) Official prints the device version header first (independent of finding an image dir).
    let bootloader_ver = fb.get_var("version-bootloader").unwrap_or_default();
    let baseband_ver = fb.get_var("version-baseband").unwrap_or_default();
    let serialno = fb.get_var("serialno").unwrap_or_default();
    println!("{}", "-".repeat(44));
    println!("Bootloader Version...: {}", bootloader_ver.trim());
    println!("Baseband Version.....: {}", baseband_ver.trim());
    println!("Serial Number........: {}", serialno.trim());
    println!("{}", "-".repeat(44));

    // 2) Official semantics: the image dir comes only from $ANDROID_PRODUCT_OUT; unset is an error.
    let dir = match std::env::var("ANDROID_PRODUCT_OUT") {
        Ok(v) => v,
        Err(_) => {
            eprintln!("fastboot: error: ANDROID_PRODUCT_OUT not set");
            process::exit(1);
        }
    };
    let dir = std::path::Path::new(&dir);
    if !dir.is_dir() {
        bail!("{}", i18n::tr("img_dir_missing", &[&format!("{dir:?}")]));
    }

    // 3) android-info.txt check (simplified: match require product=...; skip when absent)
    let info_path = dir.join("android-info.txt");
    if info_path.is_file()
        && let Ok(text) = fs::read_to_string(&info_path)
    {
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("require ")
                && let Some(eq) = rest.find('=')
            {
                let var = rest[..eq].trim();
                let vals: Vec<&str> = rest[eq + 1..].split('|').collect();
                if var == "product" && !vals.is_empty() {
                    let device_product = fb
                        .get_var("product")
                        .unwrap_or_else(|_| "unknown".to_string());
                    let device_product = device_product.trim();
                    if !vals.iter().any(|v| v.trim() == device_product) {
                        bail!(
                            "{}",
                            i18n::tr("product_mismatch", &[&format!("{vals:?}"), device_product])
                        );
                    }
                }
            }
        }
    }

    // 3) Official flash order (CollectTasksFromImageList)
    let boot_images = [
        "boot",
        "init_boot",
        "dtbo",
        "dts",
        "pvmfw",
        "recovery",
        "vbmeta",
        "vbmeta_system",
        "vbmeta_vendor",
        "vendor_boot",
        "vendor_kernel_boot",
    ];
    let os_images = [
        "system",
        "system_dlkm",
        "system_ext",
        "odm",
        "odm_dlkm",
        "product",
        "vendor",
        "vendor_dlkm",
        "vendor_other",
    ];

    // Without --slot, query current-slot once as the default A/B slot (avoid a getvar per partition)
    let eff_slot: Option<String> = slot.clone().filter(|s| !s.is_empty()).or_else(|| {
        fb.get_var("current-slot")
            .ok()
            .map(|s| s.trim().trim_start_matches('_').to_string())
            .filter(|s| !s.is_empty())
    });

    // 3a) flash boot-critical partitions first
    for name in boot_images {
        let (partition, path) = resolve_image(dir, name, &eff_slot);
        let Some(path) = path else { continue };
        let partition = eff_slot
            .as_ref()
            .filter(|_| !partition.ends_with("_a") && !partition.ends_with("_b"))
            .map(|s| format!("{partition}_{s}"))
            .unwrap_or(partition);
        println!("--------------------------------------------");
        println!("Flashing {partition}");
        let data = fs::read(&path)
            .map_err(|e| anyhow!("{}", i18n::tr("read_named_image", &[name, &e.to_string()])))?;
        let data = maybe_rewrite_vbmeta(data, opts);
        flash_image(fb, &partition, &data, start_total)?;
    }

    // 3a.5) sync the super partition (official UpdateSuperTask): flash super.img / super_empty.img when present
    let super_img = ["super.img", "super_empty.img"]
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file());
    if let Some(super_path) = super_img {
        println!("--------------------------------------------");
        println!("Flashing super");
        let data = fs::read(&super_path)
            .map_err(|e| anyhow!("{}", i18n::tr("read_super_failed", &[&e.to_string()])))?;
        let start_cmd = Instant::now();
        match fb.update_super(&data) {
            Ok(()) => {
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
            }
            Err(e) => {
                eprintln!("FAILED (remote: '{e}')");
                process::exit(1);
            }
        }
    }

    // 3b) flash OS partitions
    for name in os_images {
        let (partition, path) = resolve_image(dir, name, &eff_slot);
        let Some(path) = path else { continue };
        let partition = eff_slot
            .as_ref()
            .filter(|_| !partition.ends_with("_a") && !partition.ends_with("_b"))
            .map(|s| format!("{partition}_{s}"))
            .unwrap_or(partition);
        println!("--------------------------------------------");
        println!("Flashing {partition}");
        let data = fs::read(&path)
            .map_err(|e| anyhow!("{}", i18n::tr("read_named_image", &[name, &e.to_string()])))?;
        flash_image(fb, &partition, &data, start_total)?;
    }

    // 4) -w: wipe user data
    if opts.wipe {
        do_wipe(fb, start_total)?;
    }

    println!("--------------------------------------------");
    Ok(())
}

/// Flash one partition image (used by flashall) with output identical to the `flash` command.
fn flash_image(
    fb: &mut FastbootClient,
    partition: &str,
    data: &[u8],
    start_total: Instant,
) -> Result<()> {
    flash_data(fb, partition, data, start_total)
}

/// Resolve an image path: prefer the `<slot>` suffix (boot_a.img), otherwise the bare name (boot.img).
/// Returns (partition name, optional existing image path).
fn resolve_image(
    dir: &std::path::Path,
    name: &str,
    slot: &Option<String>,
) -> (String, Option<std::path::PathBuf>) {
    if let Some(s) = slot
        && !s.is_empty()
        && s != "all"
    {
        let suffixed = format!("{name}_{}", s.trim_start_matches('_'));
        let p = dir.join(format!("{suffixed}.img"));
        if p.is_file() {
            return (suffixed, Some(p));
        }
    }
    // no slot or no slot-specific file -> bare name
    let p = dir.join(format!("{name}.img"));
    if p.is_file() {
        (name.to_string(), Some(p))
    } else {
        (name.to_string(), None)
    }
}

/// Apply --disable-verity / --disable-verification: patch the vbmeta flags field.
///
/// In the AVB vbmeta header, flags is a **big-endian** u32 at offset **120** (bytes 120..124).
/// Field layout (see AOSP `external/avb/libavb/avb_vbmeta_image.h`):
///   magic[4]@0 + required_libavb_version_major(u32)@4 + _minor(u32)@8
///   + authentication_data_block_size(u64)@12 + auxiliary_data_block_size(u64)@20
///   + algorithm_type(u32)@28 + u64 offset fields@32..112 + rollback_index(u64)@112
///   + **flags(u32)@120** + reserved0[4]@124 + release_string@128 ...
///
/// bit0 = HASHTREE_DISABLED（disable verity），bit1 = VERIFICATION_DISABLED（disable verification）。
fn maybe_rewrite_vbmeta(mut data: Vec<u8>, opts: &DispatchOpts<'_>) -> Vec<u8> {
    if !opts.disable_verity && !opts.disable_verification {
        return data;
    }
    // Patch only AVB vbmeta images (magic "AVB0"); the header is 256 bytes and must at least cover flags (124 bytes).
    if data.len() < 124 || &data[..4] != b"AVB0" {
        return data;
    }
    let mut flags = u32::from_be_bytes([data[120], data[121], data[122], data[123]]);
    if opts.disable_verity {
        flags |= 0x01;
    }
    if opts.disable_verification {
        flags |= 0x02;
    }
    data[120..124].copy_from_slice(&flags.to_be_bytes());
    eprintln!("{}", i18n::tr("vbmeta_flags", &[&format!("{flags:08x}")]));
    data
}

/// Wipe user data partitions, equivalent to native fastboot -w:
/// format userdata + erase metadata + erase md_udc + erase cache。
/// Any FAIL yields exit code 1, but steps are **not aborted mid-way**; each runs independently and failures are aggregated.
/// A missing partition (e.g. no cache on some MTK devices) is reported and skipped, not counted as fatal, matching upstream.
fn do_wipe(fb: &mut FastbootClient, start_total: Instant) -> Result<()> {
    let mut failed = false;

    // 1) format userdata (build a minimal ext4 image and flash it); failures are recorded but do not abort later steps.
    let start = Instant::now();
    match fb.format_partition("userdata", None, None) {
        Ok(()) => {
            println!(
                "{}",
                crate::log::green(&format!("OKAY [{:7.3}s]", start.elapsed().as_secs_f64()))
            );
            println!(
                "Finished. Total time: {:.3}s",
                start_total.elapsed().as_secs_f64()
            );
        }
        Err(e) => {
            eprintln!("{}", i18n::tr("format_userdata_failed", &[&e.to_string()]));
            failed = true;
        }
    }

    // 2) erase metadata / md_udc / cache (failures aggregated by -w instead of exiting immediately)
    for p in ["metadata", "md_udc", "cache"] {
        let start = Instant::now();
        step_label(&i18n::tr("erasing", &[p]));
        match run_command(fb, &format!("erase:{p}"), start, start_total, false)? {
            CmdOutcome::Okay => {}
            // A missing partition (e.g. no cache on some MTK devices) matches native fastboot:
            // report it without counting it as fatal (official prints "partition not found" and continues).
            CmdOutcome::Fail(Some(msg))
                if msg.contains("doesn't exist")
                    || msg.contains("not found")
                    || msg.contains("Partition table") =>
            {
                eprintln!("{}", i18n::tr("partition_not_exist", &[p, &msg]));
            }
            CmdOutcome::Fail(_) => {
                failed = true;
            }
        }
    }

    if failed {
        // Matches native -w: return a non-zero code when a step failed, without extra error text here.
        process::exit(1);
    }
    Ok(())
}

/// Merge the slot suffix into a partition name (slot=_a, partition=boot -> boot_a).
/// Safely append the slot suffix to a partition name (AOSP `--slot` semantics).
///
/// Rules:
/// - Append `_<slot>` only to the **base token** (before `:`); a `:modifier` (e.g. `vendor_boot:default`)
///   stays at the end unchanged (AOSP's `vendor_boot:default` is preserved);
/// - Do not append again when the base token already carries that suffix (passing `system_b` with `b`);
/// - Return the name unchanged when `slot` is empty or `None`.
fn apply_slot(partition: &str, slot: &Option<String>) -> String {
    match slot {
        Some(s) if !s.is_empty() => {
            let s = s.trim_start_matches('_');
            // Split base token and :modifier; append the suffix to the base token only
            let (base, modifier) = match partition.split_once(':') {
                Some((b, m)) => (b, Some(m)),
                None => (partition, None),
            };
            // skip when the base token already has the suffix
            if base.ends_with(&format!("_{s}")) {
                return partition.to_string();
            }
            let suffixed = format!("{base}_{s}");
            match modifier {
                Some(m) => format!("{suffixed}:{m}"),
                None => suffixed,
            }
        }
        _ => partition.to_string(),
    }
}

/// Resolve target partition names for flash/erase/format: use `--slot` when given; otherwise, if the
/// partition is A/B (`has-slot:<part>` is yes), append `current-slot` (e.g. `system` ->
/// `system_b` in fastbootd, matching official `do_for_partitions`).
fn resolve_partition(fb: &mut FastbootClient, partition: &str, slot: &Option<String>) -> String {
    if slot.as_ref().is_some_and(|s| !s.is_empty()) {
        return apply_slot(partition, slot);
    }
    // Return unchanged when the name already has a slot (system_b / system_a, or vendor_boot:default_b).
    // Inspect only the base token (before `:`), so `vendor_boot:default` is not misread.
    {
        let base = partition
            .split_once(':')
            .map(|(b, _)| b)
            .unwrap_or(partition);
        if base.ends_with("_a") || base.ends_with("_b") {
            return partition.to_string();
        }
    }
    // No explicit slot: query has-slot and append current-slot for A/B partitions
    if let Ok(has) = fb.get_var(&format!("has-slot:{partition}"))
        && has.trim().eq_ignore_ascii_case("yes")
        && let Ok(cur) = fb.get_var("current-slot")
    {
        let cur = cur.trim().trim_start_matches('_');
        if !cur.is_empty() {
            return format!("{partition}_{cur}");
        }
    }
    partition.to_string()
}

/// Map a reboot mode to the device command.
/// Note: MediaTek LK bootloaders parse reboot subcommands as `reboot-<mode>` (hyphen),
/// consistent with the boardswarm/wuxign Rust implementations; AOSP's host uses `reboot:recovery`
/// (colon), which LK does not recognise (observed: `reboot recovery` does nothing), so hyphens are used.
/// - bootloader -> "reboot-bootloader" (verified working)
/// - recovery   -> "reboot-recovery" (the colon form does not work on LK, hence hyphen)
/// - fastboot   -> "reboot-fastboot" (confirmed via official wire capture)
///
/// A plain reboot (no argument) still uses AOSP's "reboot:" (colon, empty target).
fn reboot_cmd(mode: &str) -> String {
    match mode {
        "" => "reboot:".to_string(),
        "bootloader" => "reboot-bootloader".to_string(),
        "recovery" => "reboot-recovery".to_string(),
        "fastboot" | "fastbootd" => "reboot-fastboot".to_string(),
        other => format!("reboot-{other}"),
    }
}

/// AOSP step label for a reboot target: "Rebooting" or "Rebooting into <target>".
fn reboot_label(mode: &str) -> String {
    match mode {
        "" => "Rebooting".to_string(),
        "fastbootd" => "Rebooting into fastboot".to_string(),
        other => format!("Rebooting into {other}"),
    }
}

/// Parse a partition size string (hex 0x... or decimal).
/// Parse a size string: decimal or `0x` hex, optional `K`/`M`/`G` suffix
/// (case-insensitive, binary multiples). Shared by CLI args and transport
/// `getvar` values so both interpret `max-download-size` identically.
fn parse_size(s: &str) -> Result<u64> {
    let t = s.trim();
    let (num, mul): (&str, u64) = match t.chars().last() {
        Some('k') | Some('K') => (&t[..t.len() - 1], 1024),
        Some('m') | Some('M') => (&t[..t.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&t[..t.len() - 1], 1024 * 1024 * 1024),
        _ => (t, 1),
    };
    let v = if let Some(h) = num.strip_prefix("0x").or_else(|| num.strip_prefix("0X")) {
        u64::from_str_radix(h, 16)
    } else {
        num.parse::<u64>()
    };
    v.map(|v| v.saturating_mul(mul))
        .map_err(|_| anyhow!("{}", i18n::tr("size_not_number", &[s])))
}

/// List connected devices in native fastboot format: <serial>\t<state>.
fn list_devices(long: bool) -> Result<()> {
    let mut devices = FastbootClient::enumerate()?;
    // Enumeration may be briefly empty (replug/reboot); retry a few times to smooth jitter
    for _ in 0..2 {
        if !devices.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
        devices = FastbootClient::enumerate()?;
    }
    if devices.is_empty() {
        return Ok(());
    }
    for d in &devices {
        let sn = d.serial_number.clone().unwrap_or_default();
        if long {
            println!("{sn}\tfastboot\t{}", d.device_name);
        } else {
            println!("{sn}\tfastboot");
        }
    }
    Ok(())
}

/// Wait for a Fastboot device to come online (forever; Ctrl-C to abort), used by `wait-for-*`.
/// Matches native fastboot's `< waiting for any device >`: returns immediately when one is present.
fn wait_for_device_online(serial: &Option<String>) {
    eprintln!("{}", i18n::t("wait_device"));
    loop {
        let present = match FastbootClient::enumerate() {
            Ok(devs) => match serial {
                Some(s) => devs
                    .iter()
                    .any(|d| d.serial_number.as_deref() == Some(s.as_str())),
                None => !devs.is_empty(),
            },
            Err(_) => false,
        };
        if present {
            eprintln!("{}", i18n::t("device_ready"));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

/// Wait for the device to disappear from USB (forever; Ctrl-C to abort), used by `wait-for-disconnect`.
fn wait_for_disconnect() {
    eprintln!("{}", i18n::t("wait_device"));
    loop {
        let present = match FastbootClient::enumerate() {
            Ok(devs) => !devs.is_empty(),
            Err(_) => false,
        };
        if !present {
            eprintln!("{}", i18n::t("device_gone"));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

/// Connect to a Fastboot device, optionally filtered by serial (Windows / WinUSB backend).
/// Enumeration/interfaces may briefly be unavailable during reboot or replug, so the whole attempt retries.
fn connect_fastboot(serial: &Option<String>) -> Result<FastbootClient> {
    // Matches official: print `< waiting for any device >` and keep waiting while no device is ready,
    // never exiting (Ctrl-C aborts). Ambiguity errors return immediately.
    match try_connect_once(serial) {
        Ok(c) => Ok(c),
        Err(e) => {
            let msg = e.to_string();
            let waiting = msg.contains("no Fastboot device found") || msg.contains("not found");
            if !waiting {
                return Err(e);
            }
            eprintln!("{}", i18n::t("wait_device"));
            loop {
                std::thread::sleep(std::time::Duration::from_millis(400));
                if let Ok(c) = try_connect_once(serial) {
                    return Ok(c);
                }
            }
        }
    }
}

/// One connection attempt: enumerate -> filter by serial -> open the interface.
fn try_connect_once(serial: &Option<String>) -> Result<FastbootClient> {
    // Network devices (official `-s tcp:HOST[:PORT]` / `udp:`) skip USB enumeration.
    if let Some(spec) = serial.as_deref()
        && (spec.starts_with("tcp:") || spec.starts_with("udp:"))
    {
        return FastbootClient::connect_tcp(spec);
    }
    let devices = FastbootClient::enumerate()?;

    let info = if let Some(serial) = serial {
        devices
            .into_iter()
            .find(|d| d.serial_number.as_deref() == Some(serial.as_str()))
            .ok_or_else(|| anyhow!("{}", i18n::tr("no_device_serial", &[serial])))?
    } else if devices.is_empty() {
        bail!("{}", i18n::t("no_device_hint"))
    } else if devices.len() > 1 {
        eprintln!("{}", i18n::t("multiple_list"));
        for d in &devices {
            eprintln!("  {}", d.serial_number.clone().unwrap_or_default());
        }
        bail!("{}", i18n::t("multiple_devices"))
    } else {
        devices.into_iter().next().unwrap()
    };

    FastbootClient::connect(&info)
}

// ==================== official option/command helpers ====================

/// Parse a size: decimal or 0x hex with optional K/M/G suffix (official -S/--page-size/--dtb-offset semantics).
/// Parse `--os-version A[.B[.C]]` into the boot header os_version field (a<<14 | b<<7 | c).
fn parse_os_version_field(v: Option<&str>) -> Result<u32> {
    let Some(v) = v else { return Ok(0) };
    let mut parts = v.split('.');
    let a: u32 = parts
        .next()
        .unwrap_or("0")
        .parse()
        .map_err(|_| anyhow!("invalid --os-version: {v}"))?;
    let b: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let c: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    Ok(((a & 0x7f) << 14) | ((b & 0x7f) << 7) | (c & 0x7f))
}

/// Parse `--os-patch-level YYYY-MM-DD` into ((year-2000)<<4)|month.
fn parse_os_patch_level(v: Option<&str>) -> Result<u32> {
    let Some(v) = v else { return Ok(0) };
    let mut parts = v.split('-');
    let y: u32 = parts
        .next()
        .unwrap_or("2000")
        .parse()
        .map_err(|_| anyhow!("invalid --os-patch-level: {v}"))?;
    let m: u32 = parts.next().unwrap_or("1").parse().unwrap_or(1);
    Ok((((y.saturating_sub(2000)) & 0x7f) << 4) | (m & 0xf))
}

/// Build a boot image with official mkbootimg semantics (for `flash:raw`).
fn build_boot_image(
    opts: &DispatchOpts<'_>,
    kernel: &[u8],
    ramdisk: &[u8],
    second: &[u8],
) -> Result<Vec<u8>> {
    use crate::fstoolkit::image::bootimg::{self, BootHeader, Part, Version};

    let version = match opts.header_version.as_deref() {
        Some(v) => {
            let n = parse_size(v)?;
            Version::from_u32(n as u32)
                .map_err(|e| anyhow!("unsupported --header-version: {v} ({e})"))?
        }
        None => Version::V0,
    };
    let page_size = match opts.page_size.as_deref() {
        Some(v) => parse_size(v)? as u32,
        None => 2048,
    };
    let base = match opts.base.as_deref() {
        Some(v) => parse_size(v)?,
        None => 0x1000_0000,
    };
    let off = |v: &Option<String>, d: u64| -> Result<u64> {
        match v.as_deref() {
            Some(s) => parse_size(s),
            None => Ok(d),
        }
    };
    let kernel_offset = off(opts.kernel_offset, 0x0000_8000)?;
    let ramdisk_offset = off(opts.ramdisk_offset, 0x0100_0000)?;
    let tags_offset = off(opts.tags_offset, 0x0000_0100)?;
    let dtb_offset = off(opts.dtb_offset, 0x0110_0000)?;
    // AOSP mkbootimg defaults second to offset 0x00f00000 (no separate CLI option).
    const SECOND_OFFSET: u64 = 0x00f0_0000;

    let dtb = match opts.dtb.as_deref() {
        Some(p) => fs::read(p)
            .map_err(|e| anyhow!("{}", i18n::tr("read_file_failed", &[&e.to_string()])))?,
        None => Vec::new(),
    };

    let os_version = parse_os_version_field(opts.os_version.as_deref())?;
    let os_patch = parse_os_patch_level(opts.os_patch_level.as_deref())?;

    let hdr = BootHeader {
        version,
        page_size,
        header_size: version.default_header_size(),
        kernel: Part::default(),
        ramdisk: Part::default(),
        second: Part::default(),
        dtb: Part::default(),
        dtbo: Part::default(),
        signature: Part::default(),
        name: String::new(),
        cmdline: opts.cmdline.clone().unwrap_or_default(),
        extra_cmdline: String::new(),
        os_version: (os_version << 11) | os_patch,
        kernel_addr: (base + kernel_offset) as u32,
        ramdisk_addr: (base + ramdisk_offset) as u32,
        second_addr: (base + SECOND_OFFSET) as u32,
        tags_addr: (base + tags_offset) as u32,
        dtb_addr: base + dtb_offset,
        recovery_dtbo_offset: 0,
        id: [0; 8],
        reserved: [0; 4],
    };
    bootimg::build_image(&hdr, kernel, ramdisk, second, &[], &dtb, &[])
        .map_err(|e| anyhow!("failed to build boot image: {e}"))
}

/// `update ZIP`: flash from a full OTA zip.
fn do_update(
    fb: &mut FastbootClient,
    zip_path: &str,
    start_total: Instant,
    opts: &DispatchOpts<'_>,
    slot: &Option<String>,
) -> Result<()> {
    use crate::fstoolkit::archive::zip::ZipArchive;
    use crate::fstoolkit::io::MemImage;

    let raw = fs::read(zip_path)
        .map_err(|e| anyhow!("{}", i18n::tr("read_file_failed", &[&e.to_string()])))?;
    let mut mem = MemImage::new(&raw);
    let zip = ZipArchive::open(&mut mem).map_err(|e| anyhow!("failed to parse update.zip: {e}"))?;

    // android-info.txt: print product/version so users can check the package matches (not enforced).
    if zip.find("android-info.txt").is_some()
        && let Ok(info) = zip.read(&mut mem, "android-info.txt", true)
    {
        {
            let text = String::from_utf8_lossy(&info);
            for line in text.lines() {
                let line = line.trim();
                if let Some((k, v)) = line.split_once('=') {
                    let k = k.trim();
                    if k == "product" || k == "version" || k == "board" {
                        eprintln!("{k}: {}", v.trim());
                    }
                }
            }
        }
    }

    // Traditional package: map partitions by *.img filename.
    let mut flashed = 0usize;
    let names: Vec<String> = zip.names().into_iter().map(str::to_string).collect();
    for name in names {
        let Some(stem) = name.strip_suffix(".img") else {
            continue;
        };
        if stem.is_empty() || stem.contains('/') {
            continue;
        }
        let data = zip
            .read(&mut mem, &name, true)
            .map_err(|e| anyhow!("failed to read {name}: {e}"))?;
        let target = resolve_partition(fb, stem, slot);
        flash_data(fb, &target, &data, start_total)?;
        flashed += 1;
    }
    if flashed == 0 {
        bail!("no flashable *.img or payload.bin found in update.zip");
    }
    if !opts.skip_reboot {
        let _ = fb.command("reboot");
    }
    Ok(())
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

/// Print a left-aligned label (no newline); [`okay`]/[`failed`] then completes the status.
fn step_label(text: &str) {
    use std::io::Write as _;
    print!("{text:<STATUS_COL$}");
    let _ = std::io::stdout().flush();
}

/// Print `OKAY [  x.xxxs]` and a newline.
fn step_okay(start: Instant) {
    println!(
        "{}",
        crate::log::green(&format!("OKAY [{:7.3}s]", start.elapsed().as_secs_f64()))
    );
}

/// Print `FAILED (reason)` and a newline.
fn step_failed(reason: &str) {
    println!("FAILED ({reason})");
}

/// Render a FAIL reason, matching AOSP fastboot:
/// A genuine device FAIL is `FAILED (remote: '<reason>')`, while a local protocol error (e.g.
/// unknown status `Device sent unknown status code: MORE`) has no `remote:` wrapper.
fn fail_text(reason: &str) -> String {
    if reason.starts_with("Device sent unknown status code:") {
        format!("FAILED ({reason})")
    } else {
        format!("FAILED (remote: '{reason}')")
    }
}

/// Print `Finished. Total time: x.xxxs`.
fn finished(start_total: Instant) {
    println!(
        "Finished. Total time: {:.3}s",
        start_total.elapsed().as_secs_f64()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts<'a>(
        base: &'a Option<String>,
        cmdline: &'a Option<String>,
        page_size: &'a Option<String>,
        header_version: &'a Option<String>,
        dtb: &'a Option<String>,
    ) -> DispatchOpts<'a> {
        DispatchOpts {
            cmdline,
            base,
            sparse_limit: &None,
            disable_verity: false,
            disable_verification: false,
            wipe: false,
            skip_reboot: false,
            force: false,
            skip_secondary: false,
            fs_options: &None,
            unbuffered: false,
            dtb,
            page_size,
            header_version,
            os_version: &None,
            os_patch_level: &None,
            kernel_offset: &None,
            ramdisk_offset: &None,
            tags_offset: &None,
            dtb_offset: &None,
            format_inline: &None,
        }
    }

    #[test]
    fn parse_size_supports_suffix_and_hex() {
        assert_eq!(parse_size("4096").unwrap(), 4096);
        assert_eq!(parse_size("100M").unwrap(), 100 * 1024 * 1024);
        assert_eq!(parse_size("8K").unwrap(), 8192);
        assert_eq!(parse_size("1G").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_size("0x10000000").unwrap(), 0x1000_0000);
        assert!(parse_size("abc").is_err());
    }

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

    #[test]
    fn os_version_and_patch_level_encoding() {
        // (11 << 14) | (2 << 7) | 3
        assert_eq!(
            parse_os_version_field(Some("11.2.3")).unwrap(),
            (11 << 14) | (2 << 7) | 3
        );
        assert_eq!(parse_os_version_field(None).unwrap(), 0);
        // ((2024-2000) << 4) | 6
        assert_eq!(parse_os_patch_level(Some("2024-06")).unwrap(), 0x186);
        assert_eq!(parse_os_patch_level(None).unwrap(), 0);
    }

    #[test]
    fn build_boot_image_v0_roundtrips() {
        let kernel = vec![0xAAu8; 4096];
        let ramdisk = vec![0xBBu8; 2048];
        let cmd = Some("console=ttyMSM0".to_string());
        let base = Some("0x10000000".to_string());
        let o = opts(&base, &cmd, &None, &None, &None);
        let img = build_boot_image(&o, &kernel, &ramdisk, &[]).unwrap();
        let h = crate::fstoolkit::image::bootimg::parse_header(&img).unwrap();
        assert_eq!(h.version, crate::fstoolkit::image::bootimg::Version::V0);
        assert_eq!(h.page_size, 2048);
        assert_eq!(h.kernel.size, 4096);
        assert_eq!(h.ramdisk.size, 2048);
        assert_eq!(h.cmdline, "console=ttyMSM0");
        assert_eq!(h.kernel_addr, 0x1000_8000);
        assert_eq!(h.ramdisk_addr, 0x1100_0000);
    }

    #[test]
    fn build_boot_image_v4_roundtrips() {
        let kernel = vec![0x11u8; 1024];
        let ramdisk = vec![0x22u8; 512];
        let hv = Some("4".to_string());
        let ps = Some("4096".to_string());
        let o = opts(&None, &None, &ps, &hv, &None);
        let img = build_boot_image(&o, &kernel, &ramdisk, &[]).unwrap();
        let h = crate::fstoolkit::image::bootimg::parse_header(&img).unwrap();
        assert_eq!(h.version, crate::fstoolkit::image::bootimg::Version::V4);
        assert_eq!(h.page_size, 4096);
        assert_eq!(h.kernel.size, 1024);
        assert_eq!(h.ramdisk.size, 512);
    }
}
