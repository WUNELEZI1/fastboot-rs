//! Boot image assembly for `flash:raw` and the OS version/patch field encoders.

use std::fs;

use crate::commands::DispatchOpts;
use crate::error::Result;
use crate::flash::parse_size;
use crate::i18n;

/// Parse a size: decimal or 0x hex with optional K/M/G suffix (official -S/--page-size/--dtb-offset semantics).
/// Parse `--os-version A[.B[.C]]` into the boot header os_version field (a<<14 | b<<7 | c).
pub(crate) fn parse_os_version_field(v: Option<&str>) -> Result<u32> {
    let Some(v) = v else { return Ok(0) };
    let mut parts = v.split('.');
    let a: u32 = parts
        .next()
        .unwrap_or("0")
        .parse()
        .map_err(|_| anyhow!("invalid --os-version: {v}"))?;
    let b: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let c: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    Ok(fs_toolkit::image::bootimg::encode_os_version(a, b, c))
}

/// Parse `--os-patch-level YYYY-MM-DD` into ((year-2000)<<4)|month.
pub(crate) fn parse_os_patch_level(v: Option<&str>) -> Result<u32> {
    let Some(v) = v else { return Ok(0) };
    let mut parts = v.split('-');
    let y: u32 = parts
        .next()
        .unwrap_or("2000")
        .parse()
        .map_err(|_| anyhow!("invalid --os-patch-level: {v}"))?;
    let m: u32 = parts.next().unwrap_or("1").parse().unwrap_or(1);
    Ok(fs_toolkit::image::bootimg::encode_os_patch_level(y, m))
}

/// Build a boot image with official mkbootimg semantics (for `flash:raw`).
pub(crate) fn build_boot_image(
    opts: &DispatchOpts<'_>,
    kernel: &[u8],
    ramdisk: &[u8],
    second: &[u8],
) -> Result<Vec<u8>> {
    use fs_toolkit::image::bootimg::{self, BootHeader, Part, Version};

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
            .map_err(|e| anyhow!("{}", i18n::text_args("read_file_failed", &[&e.to_string()])))?,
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
        os_version: fs_toolkit::image::bootimg::compose_boot_os_version(os_version, os_patch),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::DispatchOpts;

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
        let h = fs_toolkit::image::bootimg::parse_header(&img).unwrap();
        assert_eq!(h.version, fs_toolkit::image::bootimg::Version::V0);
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
        let h = fs_toolkit::image::bootimg::parse_header(&img).unwrap();
        assert_eq!(h.version, fs_toolkit::image::bootimg::Version::V4);
        assert_eq!(h.page_size, 4096);
        assert_eq!(h.kernel.size, 1024);
        assert_eq!(h.ramdisk.size, 512);
    }
}
