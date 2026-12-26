//! Image flashing handlers: `flash`, `flash:raw`, `boot`, `flashall`, `update`.

use std::fs;
use std::path::PathBuf;
use std::process;
use std::time::Instant;

use crate::boot_image::build_boot_image;
use crate::device::FastbootClient;
use crate::error::Result;
use crate::flash::{flash_data, flash_partition, resolve_partition};
use crate::i18n;
use crate::ui::{finished, step_failed, step_label, step_okay};

use super::DispatchOpts;
use super::flows::flash_all;
use super::update::apply_update;

pub(super) fn flash(
    fb: &mut FastbootClient,
    rest: &[String],
    slot: &Option<String>,
    opts: &DispatchOpts<'_>,
    start_total: Instant,
) -> Result<()> {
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
    Ok(())
}

// flash:raw PARTITION KERNEL [RAMDISK [SECOND]]
// Build the boot image host-side with official mkbootimg semantics, then flash (supports --dtb/--cmdline/
// --base/--page-size/--header-version/--os-version/--os-patch-level and offsets).
pub(super) fn flash_raw(
    fb: &mut FastbootClient,
    rest: &[String],
    slot: &Option<String>,
    opts: &DispatchOpts<'_>,
    start_total: Instant,
) -> Result<()> {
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
            fs::read(p)
                .map_err(|e| anyhow!("{}", i18n::text_args("read_file_failed", &[&e.to_string()])))
        })
        .transpose()?
        .unwrap_or_default();
    let img = build_boot_image(opts, &kdata, &rdata, &sdata)?;
    flash_data(fb, &target, &img, start_total)?;
    Ok(())
}

// Download the kernel (plus optional ramdisk) to the device buffer and boot it without flashing.
pub(super) fn boot(
    fb: &mut FastbootClient,
    rest: &[String],
    opts: &DispatchOpts<'_>,
    start_total: Instant,
) -> Result<()> {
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
            fs::read(p)
                .map_err(|e| anyhow!("{}", i18n::text_args("read_file_failed", &[&e.to_string()])))
        })
        .transpose()?
        .unwrap_or_default();
    println!("creating boot image...");
    let img = build_boot_image(opts, &kdata, &rdata, &sdata)?;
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
    Ok(())
}

// flashall: scan the image dir (-p / $ANDROID_PRODUCT_OUT / CWD) and flash every image
// in official order, optionally rebooting afterwards.
pub(super) fn flashall(
    fb: &mut FastbootClient,
    _rest: &[String],
    serial: &Option<String>,
    slot: &Option<String>,
    opts: &DispatchOpts<'_>,
    start_total: Instant,
) -> Result<()> {
    flash_all(fb, serial, slot, start_total, opts)?;
    if !opts.skip_reboot {
        let _ = fb.command("reboot");
    }
    Ok(())
}

// update ZIP: same as official -- flash each *.img inside the zip to its mapped partition.
pub(super) fn update(
    fb: &mut FastbootClient,
    rest: &[String],
    serial: &Option<String>,
    slot: &Option<String>,
    opts: &DispatchOpts<'_>,
    start_total: Instant,
) -> Result<()> {
    apply_update(
        fb,
        rest.first().map(String::as_str),
        serial,
        start_total,
        opts,
        slot,
    )?;
    Ok(())
}
