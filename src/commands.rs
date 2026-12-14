//! Fastboot command handlers: the per-subcommand dispatch plus the orchestration
//! flows (`flashall`, `update`, `-w`) built on top of [crate::flash].

use std::fs;
use std::path::PathBuf;
use std::process;
use std::time::Instant;

use crate::boot_image::build_boot_image;
use crate::device::FastbootClient;
use crate::error::Result;
use crate::flash::{
    apply_slot, flash_data, flash_image, flash_partition, maybe_rewrite_vbmeta, parse_size,
    reboot_cmd, reboot_label, resolve_image, resolve_partition,
};
use crate::i18n;
use crate::ui::{fail_text, finished, step_failed, step_label, step_okay};
use crate::usb::ResponseLine;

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
    _serial: &Option<String>,
    start_total: Instant,
    opts: DispatchOpts<'_>,
) -> Result<()> {
    match sub {
        "getvar" => {
            let name = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::text_args("missing_arg", &["getvar", i18n::text("n_var")])
                )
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
                    i18n::text_args("missing_arg", &["erase", i18n::text("n_partition")])
                )
            })?;
            let target = resolve_partition(fb, partition, slot);
            // Official fastboot reads the partition type before erase (for logging and logical detection); keep the same query order.
            let _ = fb.get_var(&format!("partition-type:{target}"));
            let start = Instant::now();
            step_label(&i18n::text_args("erasing", &[&target]));
            run_command(fb, &format!("erase:{target}"), start, start_total, true)?;
        }
        "flash" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::text_args("missing_arg", &["flash", i18n::text("n_partition")])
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
                        bail!(
                            "{}",
                            i18n::text_args("flash_no_image", &[&format!("{guessed:?}")])
                        );
                    }
                    guessed
                }
            };
            // -S/--sparse-limit: official limit for sparse chunk size. This tool already splits by
            // max-download-size automatically; -S is an explicit override hint (auto behaviour unchanged).
            if let Some(s) = &opts.sparse_limit {
                eprintln!("{}", i18n::text_args("sparse_limit_hint", &[s]));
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
                    i18n::text_args("missing_arg", &["flash:raw", i18n::text("n_partition")])
                )
            })?;
            let kernel = rest.get(1).ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::text_args("missing_arg", &["flash:raw", i18n::text("n_kernel")])
                )
            })?;
            let target = resolve_partition(fb, partition, slot);
            let kdata = fs::read(kernel).map_err(|e| {
                anyhow!(
                    "{}",
                    i18n::text_args("read_kernel_failed", &[&e.to_string()])
                )
            })?;
            let rdata = rest
                .get(2)
                .map(|p| {
                    fs::read(p).map_err(|e| {
                        anyhow!(
                            "{}",
                            i18n::text_args("read_ramdisk_failed", &[&e.to_string()])
                        )
                    })
                })
                .transpose()?
                .unwrap_or_default();
            let sdata = rest
                .get(3)
                .map(|p| {
                    fs::read(p).map_err(|e| {
                        anyhow!("{}", i18n::text_args("read_file_failed", &[&e.to_string()]))
                    })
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
                    i18n::text_args("missing_arg", &["format", i18n::text("n_partition")])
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
                eprintln!("{}", i18n::text_args("fs_options_hint", &[f]));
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
        }
        "flashing" => {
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
        }
        "oem" => {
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
        }
        // fastbootd-only commands (not implemented in bootloader mode): add/remove logical
        // partitions inside the super partition. In bootloader mode the device replies FAIL (e.g. "Unknown command"),
        // so hard_fail=true reports it faithfully and exits 1 instead of faking success.
        "delete-logical-partition" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::text_args(
                        "missing_arg",
                        &["delete-logical-partition", i18n::text("n_partition")]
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
                    i18n::text_args(
                        "missing_arg",
                        &["resize-logical-partition", i18n::text("n_partition")]
                    )
                )
            })?;
            let size_str = rest.get(1).ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::text_args(
                        "missing_arg",
                        &["resize-logical-partition", i18n::text("n_size")]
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
                    i18n::text_args(
                        "missing_arg",
                        &["create-logical-partition", i18n::text("n_partition")]
                    )
                )
            })?;
            let size_str = rest.get(1).ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::text_args(
                        "missing_arg",
                        &["create-logical-partition", i18n::text("n_size")]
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
                    i18n::text_args("missing_arg", &["boot", i18n::text("n_kernel")])
                )
            })?;
            // Official order: KERNEL [RAMDISK [SECOND]]; build a boot image host-side, then download and boot.
            let ramdisk = rest.get(1).map(|s| s.as_str());
            let second = rest.get(2).map(|s| s.as_str());
            let kdata = fs::read(kernel).map_err(|e| {
                anyhow!(
                    "{}",
                    i18n::text_args("read_kernel_failed", &[&e.to_string()])
                )
            })?;
            let rdata = ramdisk
                .map(|p| {
                    fs::read(p).map_err(|e| {
                        anyhow!(
                            "{}",
                            i18n::text_args("read_ramdisk_failed", &[&e.to_string()])
                        )
                    })
                })
                .transpose()?
                .unwrap_or_default();
            let sdata = second
                .map(|p| {
                    fs::read(p).map_err(|e| {
                        anyhow!("{}", i18n::text_args("read_file_failed", &[&e.to_string()]))
                    })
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
            let file = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::text_args("missing_arg", &[sub, i18n::text("n_file")])
                )
            })?;
            let data = fs::read(file).map_err(|e| {
                anyhow!("{}", i18n::text_args("read_file_failed", &[&e.to_string()]))
            })?;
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
                        i18n::text_args(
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
                    i18n::text_args("missing_arg", &[sub, i18n::text("n_partition")])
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
                        i18n::text_args(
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
            flash_all(fb, slot, start_total, &opts)?;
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
            let data = fs::read(&img_path).map_err(|e| {
                anyhow!(
                    "{}",
                    i18n::text_args("read_super_failed", &[&e.to_string()])
                )
            })?;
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
                anyhow!(
                    "{}",
                    i18n::text_args("missing_arg", &["update", i18n::text("n_zip")])
                )
            })?;
            apply_update(fb, zip_path, start_total, &opts, slot)?;
        }
        "update-super" => {
            let image = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::text_args("missing_arg", &["update-super", i18n::text("n_super_img")])
                )
            })?;
            let data = fs::read(image).map_err(|e| {
                anyhow!(
                    "{}",
                    i18n::text_args("read_super_failed", &[&e.to_string()])
                )
            })?;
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
                            i18n::text_args("missing_arg", &["gsi flash", i18n::text("n_gsi_img")])
                        )
                    })?;
                    let partition = rest.get(2).map(|s| s.as_str());
                    let data = fs::read(image).map_err(|e| {
                        anyhow!("{}", i18n::text_args("read_gsi_failed", &[&e.to_string()]))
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
                        .ok_or_else(|| anyhow!("{}", i18n::text("gsi_usage")))?;
                    let data = fs::read(image).map_err(|e| {
                        anyhow!("{}", i18n::text_args("read_gsi_failed", &[&e.to_string()]))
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
                    i18n::text_args("missing_arg", &["snapshot-update", i18n::text("n_action")])
                )
            })?;
            let action = action.as_str();
            if !matches!(action, "cancel" | "merge") {
                bail!("{}", i18n::text("snapshot_bad_action"));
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
                    i18n::text_args("missing_arg", &["signature", i18n::text("n_sig_file")])
                )
            })?;
            let data = fs::read(file).map_err(|e| {
                anyhow!("{}", i18n::text_args("read_sig_failed", &[&e.to_string()]))
            })?;
            if data.len() != 256 {
                bail!(
                    "{}",
                    i18n::text_args("signature_bad_size", &[&data.len().to_string()])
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
            eprintln!("{}", i18n::text_args("unknown_command", &[sub]));
            eprintln!("{}", i18n::text("see_help"));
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

/// `flashall`: scan `$ANDROID_PRODUCT_OUT` (or the CWD when unset),
/// flash the images that exist in official fastboot order (boot-critical -> OS partitions),
/// perform the android-info.txt product check, apply `--disable-verity/--disable-verification`
/// vbmeta flag changes, and `-w` data wiping.
fn flash_all(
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
        bail!(
            "{}",
            i18n::text_args("img_dir_missing", &[&format!("{dir:?}")])
        );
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
                            i18n::text_args(
                                "product_mismatch",
                                &[&format!("{vals:?}"), device_product]
                            )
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
        let data = fs::read(&path).map_err(|e| {
            anyhow!(
                "{}",
                i18n::text_args("read_named_image", &[name, &e.to_string()])
            )
        })?;
        let data = maybe_rewrite_vbmeta(data, opts.disable_verity, opts.disable_verification);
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
        let data = fs::read(&super_path).map_err(|e| {
            anyhow!(
                "{}",
                i18n::text_args("read_super_failed", &[&e.to_string()])
            )
        })?;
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
        let data = fs::read(&path).map_err(|e| {
            anyhow!(
                "{}",
                i18n::text_args("read_named_image", &[name, &e.to_string()])
            )
        })?;
        flash_image(fb, &partition, &data, start_total)?;
    }

    // 4) -w: wipe user data
    if opts.wipe {
        wipe_data(fb, start_total)?;
    }

    println!("--------------------------------------------");
    Ok(())
}

/// Wipe user data partitions, equivalent to native fastboot -w:
/// format userdata + erase metadata + erase md_udc + erase cache。
/// Any FAIL yields exit code 1, but steps are **not aborted mid-way**; each runs independently and failures are aggregated.
/// A missing partition (e.g. no cache on some MTK devices) is reported and skipped, not counted as fatal, matching upstream.
pub(crate) fn wipe_data(fb: &mut FastbootClient, start_total: Instant) -> Result<()> {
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
            eprintln!(
                "{}",
                i18n::text_args("format_userdata_failed", &[&e.to_string()])
            );
            failed = true;
        }
    }

    // 2) erase metadata / md_udc / cache (failures aggregated by -w instead of exiting immediately)
    for p in ["metadata", "md_udc", "cache"] {
        let start = Instant::now();
        step_label(&i18n::text_args("erasing", &[p]));
        match run_command(fb, &format!("erase:{p}"), start, start_total, false)? {
            CmdOutcome::Okay => {}
            // A missing partition (e.g. no cache on some MTK devices) matches native fastboot:
            // report it without counting it as fatal (official prints "partition not found" and continues).
            CmdOutcome::Fail(Some(msg))
                if msg.contains("doesn't exist")
                    || msg.contains("not found")
                    || msg.contains("Partition table") =>
            {
                eprintln!("{}", i18n::text_args("partition_not_exist", &[p, &msg]));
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

/// `update ZIP`: flash from a full OTA zip.
fn apply_update(
    fb: &mut FastbootClient,
    zip_path: &str,
    start_total: Instant,
    opts: &DispatchOpts<'_>,
    slot: &Option<String>,
) -> Result<()> {
    use crate::fstoolkit::archive::zip::ZipArchive;
    use crate::fstoolkit::io::MemImage;

    let raw = fs::read(zip_path)
        .map_err(|e| anyhow!("{}", i18n::text_args("read_file_failed", &[&e.to_string()])))?;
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
