//! Flashing primitives and partition-name helpers shared by the command handlers.

use std::fs;
use std::path::PathBuf;
use std::process;
use std::time::Instant;

use crate::device::FastbootClient;
use crate::error::Result;
use crate::i18n;
use crate::ui::{finished, step_failed, step_label, step_okay};

pub(crate) fn flash_partition(
    fb: &mut FastbootClient,
    partition: &str,
    image: &PathBuf,
    start_total: Instant,
) -> Result<()> {
    let data = fs::read(image)?;
    flash_data(fb, partition, &data, start_total)
}

/// Flash an in-memory image to a partition (reused by `flash:raw` / `update`).
pub(crate) fn flash_data(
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
    let mut piece_cb =
        |stage: crate::usb::PieceStage, idx: usize, n: usize, piece: usize| match stage {
            crate::usb::PieceStage::Sending => {
                // Multi-chunk sparse: one line per chunk, matching official "Sending sparse 'x' i/n (KB)".
                if n > 1 {
                    step_label(&format!(
                        "Sending sparse '{partition}' {idx}/{n} ({} KB)",
                        piece / 1024
                    ));
                    piece_start = Instant::now();
                }
            }
            crate::usb::PieceStage::Written => {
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
pub(crate) fn compute_flash_total(image_data: &[u8]) -> u64 {
    match crate::fstoolkit::image::sparse::SparseImage::parse(image_data) {
        Ok(img) => img.expanded_size(),
        Err(_) => image_data.len() as u64,
    }
}

/// Flash one partition image (used by flashall) with output identical to the `flash` command.
pub(crate) fn flash_image(
    fb: &mut FastbootClient,
    partition: &str,
    data: &[u8],
    start_total: Instant,
) -> Result<()> {
    flash_data(fb, partition, data, start_total)
}

/// Resolve an image path: prefer the `<slot>` suffix (boot_a.img), otherwise the bare name (boot.img).
/// Returns (partition name, optional existing image path).
pub(crate) fn resolve_image(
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
/// bit0 = HASHTREE_DISABLED (disable verity), bit1 = VERIFICATION_DISABLED (disable verification).
pub(crate) fn maybe_rewrite_vbmeta(
    mut data: Vec<u8>,
    disable_verity: bool,
    disable_verification: bool,
) -> Vec<u8> {
    if !disable_verity && !disable_verification {
        return data;
    }
    // Patch only AVB vbmeta images (magic "AVB0"); the header is 256 bytes and must at least cover flags (124 bytes).
    if data.len() < 124 || &data[..4] != b"AVB0" {
        return data;
    }
    let mut flags = u32::from_be_bytes([data[120], data[121], data[122], data[123]]);
    if disable_verity {
        flags |= 0x01;
    }
    if disable_verification {
        flags |= 0x02;
    }
    data[120..124].copy_from_slice(&flags.to_be_bytes());
    eprintln!(
        "{}",
        i18n::text_args("vbmeta_flags", &[&format!("{flags:08x}")])
    );
    data
}

/// Merge the slot suffix into a partition name (slot=_a, partition=boot -> boot_a).
/// Safely append the slot suffix to a partition name (AOSP `--slot` semantics).
///
/// Rules:
/// - Append `_<slot>` only to the **base token** (before `:`); a `:modifier` (e.g. `vendor_boot:default`)
///   stays at the end unchanged (AOSP's `vendor_boot:default` is preserved);
/// - Do not append again when the base token already carries that suffix (passing `system_b` with `b`);
/// - Return the name unchanged when `slot` is empty or `None`.
pub(crate) fn apply_slot(partition: &str, slot: &Option<String>) -> String {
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
pub(crate) fn resolve_partition(
    fb: &mut FastbootClient,
    partition: &str,
    slot: &Option<String>,
) -> String {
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
pub(crate) fn reboot_cmd(mode: &str) -> String {
    match mode {
        "" => "reboot:".to_string(),
        "bootloader" => "reboot-bootloader".to_string(),
        "recovery" => "reboot-recovery".to_string(),
        "fastboot" | "fastbootd" => "reboot-fastboot".to_string(),
        other => format!("reboot-{other}"),
    }
}

/// AOSP step label for a reboot target: "Rebooting" or "Rebooting into <target>".
pub(crate) fn reboot_label(mode: &str) -> String {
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
pub(crate) fn parse_size(s: &str) -> Result<u64> {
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
        .map_err(|_| anyhow!("{}", i18n::text_args("size_not_number", &[s])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_size_supports_suffix_and_hex() {
        assert_eq!(parse_size("4096").unwrap(), 4096);
        assert_eq!(parse_size("100M").unwrap(), 100 * 1024 * 1024);
        assert_eq!(parse_size("8K").unwrap(), 8192);
        assert_eq!(parse_size("1G").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_size("0x10000000").unwrap(), 0x1000_0000);
        assert!(parse_size("abc").is_err());
    }
}
