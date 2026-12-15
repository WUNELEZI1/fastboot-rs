//! Logical-partition and super-partition handlers: `*-logical-partition`,
//! `wipe-super`, `update-super`, `snapshot-update`, `gsi`.

use std::fs;
use std::process;
use std::time::Instant;

use crate::device::FastbootClient;
use crate::error::Result;
use crate::flash::{apply_slot, parse_size};
use crate::i18n;

use super::run_command;

// fastbootd-only commands (not implemented in bootloader mode): add/remove logical
// partitions inside the super partition. In bootloader mode the device replies FAIL (e.g. "Unknown command"),
// so hard_fail=true reports it faithfully and exits 1 instead of faking success.
pub(super) fn delete_logical_partition(
    fb: &mut FastbootClient,
    rest: &[String],
    slot: &Option<String>,
    start_total: Instant,
) -> Result<()> {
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
    Ok(())
}

// fastbootd-only command (like delete-logical-partition): resize a logical partition in super.
// size accepts decimal or 0x hex (parsed by parse_size).
pub(super) fn resize_logical_partition(
    fb: &mut FastbootClient,
    rest: &[String],
    slot: &Option<String>,
    start_total: Instant,
) -> Result<()> {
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
    Ok(())
}

// fastbootd-only command: create a logical partition in super. size aligns to erase-block-size.
pub(super) fn create_logical_partition(
    fb: &mut FastbootClient,
    rest: &[String],
    slot: &Option<String>,
    start_total: Instant,
) -> Result<()> {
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
                crate::log::green(&format!("OKAY [{:7.3}s]", start.elapsed().as_secs_f64()))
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
    Ok(())
}

// update-super <super.img>: download a super image and flash the super partition (fastbootd orchestration).
// wipe-super [SUPER_EMPTY]: wipe the super dynamic partitions (fastbootd).
// Optionally download super_empty.img to the device buffer first, then send wipe-super.
pub(super) fn wipe_super(
    fb: &mut FastbootClient,
    rest: &[String],
    start_total: Instant,
) -> Result<()> {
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
                crate::log::green(&format!("OKAY [{:7.3}s]", start.elapsed().as_secs_f64()))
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
    Ok(())
}

pub(super) fn update_super(
    fb: &mut FastbootClient,
    rest: &[String],
    start_total: Instant,
) -> Result<()> {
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
                crate::log::green(&format!("OKAY [{:7.3}s]", start.elapsed().as_secs_f64()))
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
    Ok(())
}

// snapshot-update <cancel|merge>: manage snapshot updates (fastbootd).
pub(super) fn snapshot_update(
    fb: &mut FastbootClient,
    rest: &[String],
    start_total: Instant,
) -> Result<()> {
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
                crate::log::green(&format!("OKAY [{:7.3}s]", start.elapsed().as_secs_f64()))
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
    Ok(())
}

// gsi subcommands (fastbootd):
//   gsi wipe                      clear the device GSI install state (sends gsi:wipe)
//   gsi flash [<partition>] <img> download a GSI image and send gsi:flash[:partition]
//   gsi <img>                     legacy form: download and send gsi (= gsi flash without a partition)
pub(super) fn gsi(fb: &mut FastbootClient, rest: &[String], start_total: Instant) -> Result<()> {
    let start = Instant::now();
    match rest.first().map(|s| s.as_str()) {
        Some("disable") => match fb.run_cmd_check("gsi:disable") {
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
                eprintln!("FAILED (remote: '{e}')");
                eprintln!("fastboot: error: Command failed");
                process::exit(1);
            }
        },
        Some("wipe") => match fb.gsi_wipe() {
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
    Ok(())
}
