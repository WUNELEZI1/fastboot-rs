//! High-level orchestration flows shared by multiple subcommands: `flashall`,
//! `update` (OTA zip) and `-w` (wipe userdata + metadata).

use std::fs;
use std::process;
use std::time::Instant;

use crate::device::FastbootClient;
use crate::error::Result;
use crate::flash::{
    flash_data, flash_image, maybe_rewrite_vbmeta, resolve_image, resolve_partition,
};
use crate::i18n;
use crate::ui::step_label;

use super::{CmdOutcome, DispatchOpts, run_command};

/// `flashall`: scan `$ANDROID_PRODUCT_OUT` (or the CWD when unset),
/// flash the images that exist in official fastboot order (boot-critical -> OS partitions),
/// perform the android-info.txt product check, apply `--disable-verity/--disable-verification`
/// vbmeta flag changes, and `-w` data wiping.
pub(super) fn flash_all(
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
/// format userdata + erase metadata + erase md_udc + erase cache.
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
pub(super) fn apply_update(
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
