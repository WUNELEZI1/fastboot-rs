//! Android boot / recovery image parsing, unpacking and packing (v0-v4), zero dependencies.
//!
//! Based on AOSP `system/tools/mkbootimg/include/bootimg/bootimg.h` and `mkbootimg.py`.
//! Parsing reads only the header and slice offsets (never the whole image); images are also built mkbootimg-style.
//!
//! Layout notes:
//! - v0-v2: headers of 1632/1648/1660 bytes padded to `page_size`; kernel / ramdisk / second
//!   / recovery_dtbo / dtb follow page-aligned.
//! - v3/v4: headers of 1580/1584 bytes, page size fixed at 4096; kernel / ramdisk / signature
//!   follow page-aligned; no second / dtb / dtbo (dtb moved to vendor_boot).
//! - v3/v4 have no `page_size` in the header, `header_version` sits at 40 and cmdline is 1536 bytes.

use crate::fstoolkit::error::{Error, Result};
use crate::fstoolkit::io::RandomRead;

const BOOT_MAGIC: &[u8; 8] = b"ANDROID!";
const BOOT_NAME_SIZE: usize = 16;
const BOOT_ARGS_SIZE: usize = 512;
const BOOT_EXTRA_ARGS_SIZE: usize = 1024;
const V3_CMDLINE_SIZE: usize = BOOT_ARGS_SIZE + BOOT_EXTRA_ARGS_SIZE; // 1536

const V0_HEADER_SIZE: u32 = 1632;
const V3_HEADER_SIZE: u32 = 1580;
const V4_HEADER_SIZE: u32 = 1584;
const V3_PAGE_SIZE: u32 = 4096;

/// Header version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    V0,
    V1,
    V2,
    V3,
    V4,
}

impl Version {
    pub fn from_u32(v: u32) -> Result<Self> {
        Ok(match v {
            0 => Self::V0,
            1 => Self::V1,
            2 => Self::V2,
            3 => Self::V3,
            4 => Self::V4,
            _ => return Err(Error::msg(format!("unknown boot header version {v}"))),
        })
    }

    pub fn as_u32(self) -> u32 {
        match self {
            Self::V0 => 0,
            Self::V1 => 1,
            Self::V2 => 2,
            Self::V3 => 3,
            Self::V4 => 4,
        }
    }

    fn is_legacy(self) -> bool {
        matches!(self, Self::V0 | Self::V1 | Self::V2)
    }

    pub fn default_header_size(self) -> u32 {
        match self {
            Self::V0 => V0_HEADER_SIZE,
            Self::V1 => 1648,
            Self::V2 => 1660,
            Self::V3 => V3_HEADER_SIZE,
            Self::V4 => V4_HEADER_SIZE,
        }
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}",
            match self {
                Self::V0 => "v0",
                Self::V1 => "v1",
                Self::V2 => "v2",
                Self::V3 => "v3",
                Self::V4 => "v4",
            }
        )
    }
}

/// Location of one partition inside the image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Part {
    pub offset: u64,
    pub size: u64,
}

/// Parsed boot image header.
#[derive(Debug, Clone)]
pub struct BootHeader {
    pub version: Version,
    pub page_size: u32,
    pub header_size: u32,
    pub kernel: Part,
    pub ramdisk: Part,
    pub second: Part,
    pub dtb: Part,
    pub dtbo: Part,
    /// v4 AVB signature section.
    pub signature: Part,
    pub name: String,
    pub cmdline: String,
    pub extra_cmdline: String,
    pub os_version: u32,
    pub kernel_addr: u32,
    pub ramdisk_addr: u32,
    pub second_addr: u32,
    pub tags_addr: u32,
    pub dtb_addr: u64,
    pub recovery_dtbo_offset: u64,
    /// Eight u32 image ids for v0-v2; empty for v3/v4.
    pub id: [u32; 8],
    /// v3/v4 reserved[4].
    pub reserved: [u32; 4],
}

/// Raw bytes of a named section: kernel / ramdisk / second / dtb / dtbo / signature.
pub const PART_NAMES: [&str; 6] = ["kernel", "ramdisk", "second", "dtb", "dtbo", "signature"];

fn align_up(x: u64, a: u64) -> u64 {
    if a == 0 {
        return x;
    }
    x.div_ceil(a) * a
}

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

fn rd32(buf: &[u8], off: usize) -> Result<u32> {
    buf.get(off..off + 4)
        .map(|s| u32::from_le_bytes(s.try_into().expect("len=4")))
        .ok_or_else(|| Error::msg(format!("boot header read out of bounds @{off}")))
}

fn rd64(buf: &[u8], off: usize) -> Result<u64> {
    buf.get(off..off + 8)
        .map(|s| u64::from_le_bytes(s.try_into().expect("len=8")))
        .ok_or_else(|| Error::msg(format!("boot header read out of bounds @{off}")))
}

/// Parse the boot header from the first 4096 bytes (page size, section offsets).
pub fn parse_header(buf: &[u8]) -> Result<BootHeader> {
    if buf.len() < 48 {
        return Err(Error::msg("boot image header smaller than 48 bytes"));
    }
    if &buf[0..8] != BOOT_MAGIC {
        return Err(Error::msg(format!("bad boot magic: {:02X?}", &buf[0..8])));
    }
    let version = Version::from_u32(rd32(buf, 40)?)?;
    if version.is_legacy() {
        parse_legacy(buf, version)
    } else {
        parse_modern(buf, version)
    }
}

fn parse_legacy(buf: &[u8], version: Version) -> Result<BootHeader> {
    let page_size = rd32(buf, 36)?;
    if page_size == 0 || !page_size.is_power_of_two() {
        return Err(Error::msg(format!("invalid page_size: {page_size}")));
    }
    let header_size = if version == Version::V0 {
        V0_HEADER_SIZE
    } else {
        rd32(buf, 1644)?
    };
    let ps = page_size as u64;
    let kernel_size = rd32(buf, 8)? as u64;
    let ramdisk_size = rd32(buf, 16)? as u64;
    let second_size = rd32(buf, 24)? as u64;

    let kernel_off = ps;
    let ramdisk_off = kernel_off + align_up(kernel_size, ps);
    let second_off = ramdisk_off + align_up(ramdisk_size, ps);
    let mut cur = second_off + align_up(second_size, ps);

    let (dtbo, dtb) = if version == Version::V0 {
        (Part::default(), Part::default())
    } else {
        let dtbo_size = rd32(buf, 1632)? as u64;
        let dtbo_offset_field = rd64(buf, 1636)?;
        let dtbo_off = if dtbo_size == 0 {
            0
        } else if dtbo_offset_field != 0 {
            // Prefer in-header offsets (written by mkbootimg), else use sequential layout.
            dtbo_offset_field
        } else {
            align_up(cur, ps)
        };
        if dtbo_size > 0 {
            cur = align_up(cur, ps) + align_up(dtbo_size, ps);
        }
        let dtb_size = if version == Version::V2 {
            rd32(buf, 1648)? as u64
        } else {
            0
        };
        let dtb_off = if dtb_size > 0 { align_up(cur, ps) } else { 0 };
        (
            Part {
                offset: dtbo_off,
                size: dtbo_size,
            },
            Part {
                offset: dtb_off,
                size: dtb_size,
            },
        )
    };

    let mut id = [0u32; 8];
    for (i, slot) in id.iter_mut().enumerate() {
        *slot = rd32(buf, 576 + i * 4)?;
    }

    Ok(BootHeader {
        version,
        page_size,
        header_size,
        kernel: Part {
            offset: kernel_off,
            size: kernel_size,
        },
        ramdisk: Part {
            offset: ramdisk_off,
            size: ramdisk_size,
        },
        second: Part {
            offset: second_off,
            size: second_size,
        },
        dtb,
        dtbo,
        signature: Part::default(),
        name: cstr(&buf[48..64]),
        cmdline: cstr(&buf[64..64 + BOOT_ARGS_SIZE]),
        extra_cmdline: cstr(&buf[608..608 + BOOT_EXTRA_ARGS_SIZE]),
        os_version: rd32(buf, 44)?,
        kernel_addr: rd32(buf, 12)?,
        ramdisk_addr: rd32(buf, 20)?,
        second_addr: rd32(buf, 28)?,
        tags_addr: rd32(buf, 32)?,
        dtb_addr: if version == Version::V2 {
            rd64(buf, 1652)?
        } else {
            0
        },
        recovery_dtbo_offset: if version == Version::V0 {
            0
        } else {
            rd64(buf, 1636)?
        },
        id,
        reserved: [0; 4],
    })
}

fn parse_modern(buf: &[u8], version: Version) -> Result<BootHeader> {
    // v3/v4: page size is fixed at 4096; the header has no page_size field.
    let page_size = V3_PAGE_SIZE;
    let header_size = rd32(buf, 20)?;
    let ps = page_size as u64;
    let kernel_size = rd32(buf, 8)? as u64;
    let ramdisk_size = rd32(buf, 12)? as u64;

    let kernel_off = ps;
    let ramdisk_off = kernel_off + align_up(kernel_size, ps);
    let mut cur = ramdisk_off + align_up(ramdisk_size, ps);

    let signature_size = if version == Version::V4 {
        rd32(buf, 1580)?
    } else {
        0
    };
    let signature = if signature_size > 0 {
        let off = align_up(cur, ps);
        cur = off + align_up(signature_size as u64, ps);
        Part {
            offset: off,
            size: signature_size as u64,
        }
    } else {
        Part::default()
    };
    let _ = cur;

    let mut reserved = [0u32; 4];
    for (i, slot) in reserved.iter_mut().enumerate() {
        *slot = rd32(buf, 24 + i * 4)?;
    }

    Ok(BootHeader {
        version,
        page_size,
        header_size,
        kernel: Part {
            offset: kernel_off,
            size: kernel_size,
        },
        ramdisk: Part {
            offset: ramdisk_off,
            size: ramdisk_size,
        },
        second: Part::default(),
        dtb: Part::default(),
        dtbo: Part::default(),
        signature,
        name: String::new(),
        cmdline: cstr(&buf[44..44 + V3_CMDLINE_SIZE]),
        extra_cmdline: String::new(),
        os_version: rd32(buf, 16)?,
        kernel_addr: 0,
        ramdisk_addr: 0,
        second_addr: 0,
        tags_addr: 0,
        dtb_addr: 0,
        recovery_dtbo_offset: 0,
        id: [0; 8],
        reserved,
    })
}

/// Open a boot image: read the first 4096 bytes and parse.
pub fn open<R: RandomRead + ?Sized>(io: &mut R) -> Result<BootHeader> {
    let head = io.read_at(0, 4096)?;
    parse_header(&head)
}

fn part_of(h: &BootHeader, name: &str) -> Result<Part> {
    Ok(match name {
        "kernel" => h.kernel,
        "ramdisk" => h.ramdisk,
        "second" => h.second,
        "dtb" => h.dtb,
        "dtbo" => h.dtbo,
        "signature" => h.signature,
        _ => return Err(Error::msg(format!("unknown boot partition: {name}"))),
    })
}

/// Raw bytes of a named section.
pub fn part<R: RandomRead + ?Sized>(io: &mut R, h: &BootHeader, name: &str) -> Result<Vec<u8>> {
    let p = part_of(h, name)?;
    if p.size == 0 {
        return Ok(Vec::new());
    }
    io.read_at(p.offset, p.size)
}

/// Extract ramdisk cpio entries: read the ramdisk section -> auto-decompress -> parse newc.
pub fn build_image(
    h: &BootHeader,
    kernel: &[u8],
    ramdisk: &[u8],
    second: &[u8],
    dtbo: &[u8],
    dtb: &[u8],
    signature: &[u8],
) -> Result<Vec<u8>> {
    let ps = h.page_size as u64;
    if ps == 0 || !h.page_size.is_power_of_two() {
        return Err(Error::msg(format!("invalid page_size: {}", h.page_size)));
    }
    let mut out: Vec<u8> = Vec::new();

    // header (reserve the max size, then trim/pad per version)
    let mut hb = vec![0u8; h.version.default_header_size() as usize];
    hb[0..8].copy_from_slice(BOOT_MAGIC);
    if h.version.is_legacy() {
        put32(&mut hb, 8, kernel.len() as u32);
        put32(&mut hb, 12, h.kernel_addr);
        put32(&mut hb, 16, ramdisk.len() as u32);
        put32(&mut hb, 20, h.ramdisk_addr);
        put32(&mut hb, 24, second.len() as u32);
        put32(&mut hb, 28, h.second_addr);
        put32(&mut hb, 32, h.tags_addr);
        put32(&mut hb, 36, h.page_size);
        put32(&mut hb, 40, h.version.as_u32());
        put32(&mut hb, 44, h.os_version);
        put_cstr(&mut hb, 48, BOOT_NAME_SIZE, &h.name);
        put_cstr(&mut hb, 64, BOOT_ARGS_SIZE, &h.cmdline);
        for (i, v) in h.id.iter().enumerate() {
            put32(&mut hb, 576 + i * 4, *v);
        }
        put_cstr(&mut hb, 608, BOOT_EXTRA_ARGS_SIZE, &h.extra_cmdline);
        if !matches!(h.version, Version::V0) {
            put32(&mut hb, 1632, dtbo.len() as u32);
            put64(&mut hb, 1636, 0); // offset is layout-derived; 0 lets the parser compute it sequentially
            put32(&mut hb, 1644, h.header_size);
        }
        if h.version == Version::V2 {
            put32(&mut hb, 1648, dtb.len() as u32);
            put64(&mut hb, 1652, h.dtb_addr);
        }
    } else {
        put32(&mut hb, 8, kernel.len() as u32);
        put32(&mut hb, 12, ramdisk.len() as u32);
        put32(&mut hb, 16, h.os_version);
        put32(&mut hb, 20, h.header_size);
        for (i, v) in h.reserved.iter().enumerate() {
            put32(&mut hb, 24 + i * 4, *v);
        }
        put32(&mut hb, 40, h.version.as_u32());
        put_cstr(&mut hb, 44, V3_CMDLINE_SIZE, &h.cmdline);
        if h.version == Version::V4 {
            put32(&mut hb, 1580, signature.len() as u32);
        }
    }
    out.extend_from_slice(&hb);
    // The header must be padded to page_size before the kernel starts on the next page.
    let head_pad = align_up(out.len() as u64, ps) as usize - out.len();
    out.resize(out.len() + head_pad, 0);

    let push_padded = |out: &mut Vec<u8>, data: &[u8]| {
        out.extend_from_slice(data);
        let pad = align_up(out.len() as u64, ps) as usize - out.len();
        out.resize(out.len() + pad, 0);
    };
    push_padded(&mut out, kernel);
    push_padded(&mut out, ramdisk);
    if h.version.is_legacy() {
        push_padded(&mut out, second);
        if !matches!(h.version, Version::V0) {
            push_padded(&mut out, dtbo);
        }
        if h.version == Version::V2 {
            push_padded(&mut out, dtb);
        }
    } else if h.version == Version::V4 {
        push_padded(&mut out, signature);
    }
    Ok(out)
}

fn put32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn put_cstr(buf: &mut [u8], off: usize, size: usize, s: &str) {
    let b = s.as_bytes();
    let n = b.len().min(size.saturating_sub(1));
    buf[off..off + n].copy_from_slice(&b[..n]);
    // leave the rest as 0
}
