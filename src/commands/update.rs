//! `update ZIP` flow aligned with AOSP `FlashAllTool` (image order, slot activation,
//! snapshot cancellation, super_empty/update-super handling and requirements).

use std::fs;
use std::process;
use std::time::Instant;

use crate::device::FastbootClient;
use crate::error::Result;
use crate::flash::{flash_data, maybe_rewrite_vbmeta, resolve_partition};
use crate::i18n;
use crate::ui::{finished, step_failed, step_label, step_okay};

use super::DispatchOpts;

/// Fixed flash order from AOSP `images` table (partition, archive filename).
const BOOT_IMAGES: &[(&str, &str)] = &[
    ("boot", "boot.img"),
    ("init_boot", "init_boot.img"),
    ("dtbo", "dtbo.img"),
    ("dts", "dt.img"),
    ("pvmfw", "pvmfw.img"),
    ("recovery", "recovery.img"),
    ("vbmeta", "vbmeta.img"),
    ("vbmeta_system", "vbmeta_system.img"),
    ("vbmeta_vendor", "vbmeta_vendor.img"),
    ("vendor_boot", "vendor_boot.img"),
    ("vendor_kernel_boot", "vendor_kernel_boot.img"),
];

const OS_IMAGES: &[(&str, &str)] = &[
    ("system", "system.img"),
    ("system_dlkm", "system_dlkm.img"),
    ("system_ext", "system_ext.img"),
    ("odm", "odm.img"),
    ("odm_dlkm", "odm_dlkm.img"),
    ("product", "product.img"),
    ("vendor", "vendor.img"),
    ("vendor_dlkm", "vendor_dlkm.img"),
];

fn is_userspace(fb: &mut FastbootClient) -> bool {
    fb.get_var("is-userspace")
        .map(|v| v.trim().eq_ignore_ascii_case("yes"))
        .unwrap_or(false)
}

/// Reboot into userspace fastboot (fastbootd) when needed, matching AOSP
/// `reboot_to_userspace_fastboot`, then reconnect.
fn ensure_userspace(fb: &mut FastbootClient, serial: &Option<String>) -> Result<()> {
    if is_userspace(fb) {
        return Ok(());
    }
    let _ = fb.command("reboot-fastboot");
    fb.close();
    for _ in 0..40 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        if let Ok(mut candidate) = crate::device::connect_fastboot(serial)
            && is_userspace(&mut candidate)
        {
            *fb = candidate;
            return Ok(());
        }
    }
    bail!("Failed to boot into userspace fastboot; one or more components might be unbootable.");
}

fn supports_ab(fb: &mut FastbootClient) -> bool {
    fb.get_var("slot-count")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .is_some_and(|n| n >= 2)
}

/// Activate the target slot when the device supports A/B (AOSP `set_active` helper).
pub(super) fn set_active_slot(fb: &mut FastbootClient, slot: &Option<String>) -> Result<()> {
    if !supports_ab(fb) {
        return Ok(());
    }
    let target = match slot.as_deref().filter(|s| !s.is_empty()) {
        Some("all") => "a".to_string(),
        Some(s) => s.to_string(),
        None => fb
            .get_var("current-slot")
            .map(|s| s.trim().trim_start_matches('_').to_string())
            .unwrap_or_default(),
    };
    if !target.is_empty() {
        fb.run_cmd_check(&format!("set_active:{target}"))?;
    }
    Ok(())
}

/// Cancel any in-progress snapshot merge before flashing (AOSP `CancelSnapshotIfNeeded`).
pub(super) fn cancel_snapshot_if_needed(fb: &mut FastbootClient) {
    if let Ok(status) = fb.get_var("snapshot-update-status") {
        let status = status.trim();
        if !status.is_empty() && !status.eq_ignore_ascii_case("none") {
            let _ = fb.snapshot_update("cancel");
        }
    }
}

/// Parse an AOSP `android-info.txt` and verify requirements. `force` downgrades
/// failures to warnings (`--force`).
pub(super) fn check_requirements(fb: &mut FastbootClient, text: &str, force: bool) -> Result<()> {
    let product = fb.get_var("product").unwrap_or_default();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let (invert, spec): (bool, String) = if let Some(rest) = line.strip_prefix("require ") {
            (false, rest.to_string())
        } else if let Some(rest) = line.strip_prefix("reject ") {
            (true, rest.to_string())
        } else if let Some(rest) = line.strip_prefix("require-for-product:") {
            let mut parts = rest.split_whitespace();
            let want = parts.next().unwrap_or_default();
            let rest = parts.collect::<Vec<_>>().join(" ");
            if want != product.trim() {
                continue;
            }
            (false, rest)
        } else {
            // Non-requirement lines (e.g. "product: x") are ignored like AOSP syntax errors.
            continue;
        };
        let Some((key, values)) = spec.split_once('=') else {
            eprintln!("android-info.txt syntax error: {line}");
            continue;
        };
        let key = key.trim();
        let key = if key == "board" { "product" } else { key };
        let options: Vec<String> = values
            .split('|')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if key == "partition-exists" {
            let Some(part) = options.first() else {
                continue;
            };
            let has = fb.get_var(&format!("has-slot:{part}")).unwrap_or_default();
            let has = has.trim();
            if has != "yes" && has != "no" {
                bail!("device doesn't have required partition {}!", part);
            }
            continue;
        }
        let current = fb.get_var(key).unwrap_or_default();
        let current = current.trim();
        let mut matched = false;
        for opt in &options {
            if opt == current
                || (opt.ends_with('*') && current.starts_with(&opt[..opt.len().saturating_sub(1)]))
            {
                matched = true;
                break;
            }
        }
        if invert {
            matched = !matched;
        }
        if !matched {
            if force {
                eprintln!("requirements not met! but proceeding due to --force");
            } else {
                bail!(
                    "requirements not met! Device {key} is '{current}', update requires {:?}",
                    options
                );
            }
        }
    }
    Ok(())
}

fn flash_zip_image<T: AsRef<[u8]>>(
    fb: &mut FastbootClient,
    zip: &mut crate::fstoolkit::archive::zip::ZipArchive,
    mem: &mut crate::fstoolkit::io::MemImage<T>,
    image: (&str, &str),
    slot: &Option<String>,
    opts: &DispatchOpts<'_>,
    start_total: Instant,
) -> Result<()> {
    let (partition, archive_name) = image;
    let data = zip
        .read(mem, archive_name, true)
        .map_err(|e| anyhow!("failed to read {archive_name}: {e}"))?;
    let data = if partition.starts_with("vbmeta") {
        maybe_rewrite_vbmeta(data, opts.disable_verity, opts.disable_verification)
    } else {
        data
    };
    let target = resolve_partition(fb, partition, slot);
    flash_data(fb, &target, &data, start_total)
}

/// AOSP `UpdateSuperTask`: requires `super_empty.img`, switches to userspace fastboot,
/// downloads it and sends `update-super:<name>[:wipe]`.
pub(super) fn update_super_task(
    fb: &mut FastbootClient,
    serial: &Option<String>,
    super_empty: &[u8],
    wipe: bool,
    start_total: Instant,
) -> Result<()> {
    ensure_userspace(fb, serial)?;
    let name = fb
        .get_var("super-partition-name")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "super".to_string());
    fb.download(super_empty, None)?;
    let mut cmd = format!("update-super:{name}");
    if wipe {
        cmd.push_str(":wipe");
    }
    let start = Instant::now();
    step_label("Updating super partition");
    match fb.run_cmd_check(&cmd) {
        Ok(()) => {
            step_okay(start);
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

/// `update [ZIP]`: defaults to `update.zip` like official fastboot.
pub(super) fn apply_update(
    fb: &mut FastbootClient,
    zip_path: Option<&str>,
    serial: &Option<String>,
    start_total: Instant,
    opts: &DispatchOpts<'_>,
    slot: &Option<String>,
) -> Result<()> {
    use crate::fstoolkit::archive::zip::ZipArchive;
    use crate::fstoolkit::io::MemImage;

    let zip_path = zip_path.unwrap_or("update.zip");
    let raw = fs::read(zip_path)
        .map_err(|e| anyhow!("{}", i18n::text_args("read_file_failed", &[&e.to_string()])))?;
    let mut mem = MemImage::new(&raw);
    let mut zip =
        ZipArchive::open(&mut mem).map_err(|e| anyhow!("failed to open zip file: {e}"))?;

    // DumpInfo (same header as flashall / official update)
    let bootloader_ver = fb.get_var("version-bootloader").unwrap_or_default();
    let baseband_ver = fb.get_var("version-baseband").unwrap_or_default();
    let serialno = fb.get_var("serialno").unwrap_or_default();
    println!("{}", "-".repeat(44));
    println!("Bootloader Version...: {}", bootloader_ver.trim());
    println!("Baseband Version.....: {}", baseband_ver.trim());
    println!("Serial Number........: {}", serialno.trim());
    println!("{}", "-".repeat(44));

    // android-info.txt is required by official FlashAllTool::CheckRequirements.
    let info = zip
        .read(&mut mem, "android-info.txt", true)
        .map_err(|_| anyhow!("could not read android-info.txt"))?;
    let info_text = String::from_utf8_lossy(&info).into_owned();
    check_requirements(fb, &info_text, opts.force)?;
    set_active_slot(fb, slot)?;
    cancel_snapshot_if_needed(fb);

    // Boot-critical images first.
    for (part, file) in BOOT_IMAGES {
        if zip.find(file).is_some() {
            flash_zip_image(
                fb,
                &mut zip,
                &mut mem,
                (*part, *file),
                slot,
                opts,
                start_total,
            )?;
        }
    }

    // UpdateSuperTask when the package carries super_empty.img.
    if zip.find("super_empty.img").is_some() {
        let data = zip
            .read(&mut mem, "super_empty.img", true)
            .map_err(|e| anyhow!("failed to read super_empty.img: {e}"))?;
        update_super_task(fb, serial, &data, opts.wipe, start_total)?;
    }

    // OS images.
    for (part, file) in OS_IMAGES {
        if zip.find(file).is_some() {
            flash_zip_image(
                fb,
                &mut zip,
                &mut mem,
                (*part, *file),
                slot,
                opts,
                start_total,
            )?;
        }
    }

    if !opts.skip_reboot {
        let _ = fb.command("reboot");
    }
    Ok(())
}
