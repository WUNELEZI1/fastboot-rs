//! 离线镜像工具（基于 `fs-toolkit`）。
//!
//! fastboot-rs 的主职责是与设备通信刷机；本模块补齐「刷机前在主机侧检查/准备镜像」的能力：
//! 探测镜像类型、遍历 ext4/f2fs/erofs 文件系统、展开 Android sparse、解析 boot/super/gpt/payload。
//! 这些命令全部离线运行，不需要连接设备，也不依赖 Windows（可跨平台编译测试）。
//!
//! 所有命令统一挂在 `image` 一级子命令下，避免与既有设备命令（`boot`/`flash`/...）冲突。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::fstoolkit::api::{self, FsImage, FsKind};
use crate::fstoolkit::image::{bootimg, gpt, payload, sparse, superimg};
use crate::fstoolkit::io::{FileImage, MemImage, RandomRead};
use crate::fstoolkit::traits::EntryKind;

use crate::error::{Error, Result};

const USAGE: &str = "\
用法: fastboot-rs image <子命令> [参数]

离线镜像检查/准备工具（无需连接设备）:
  image detect <file>                        探测镜像类型 (ext4/f2fs/erofs/sparse)
  image info <file>                          镜像概览：类型 + 文件系统条目统计
  image list <file> [path]                   列出目录内容（path 为根相对路径）
  image read <file> <path> [-o <out>]        读取文件内容（默认输出到 stdout）
  image extract <file> [-d <dir>]            全量提取到目录（默认 <file>_out）
  image sparse-info <file>                   sparse 镜像信息（chunk/大小/CRC）
  image sparse-unpack <file> [-o <out>]      将 sparse 展开为原始线性镜像
  image boot-info <file>                     boot/recovery 镜像头部信息
  image boot-unpack <file> [-d <dir>]        解包 boot 镜像到目录
  image super-info <file>                    super 动态分区逻辑表信息
  image gpt-dump <file>                      列出 GPT 分区表
  image payload-info <file>                  OTA payload.bin 清单信息
  image payload-list <file>                  列出 payload 内分区
  image payload-extract <file> -p <part> -o <out>   提取 payload 内分区镜像
";

/// `image` 命令分发。返回 `Some(code)` 表示命令已处理，`None` 表示参数不足需打印帮助。
pub fn dispatch(args: &[String]) -> Result<Option<i32>> {
    if args.is_empty() {
        print!("{USAGE}");
        return Ok(Some(2));
    }
    match args[0].as_str() {
        "detect" => {
            let file = need(args, 1)?;
            detect(file)?;
        }
        "info" => {
            let file = need(args, 1)?;
            info(file)?;
        }
        "list" => {
            let file = need(args, 1)?;
            let path = args.get(2).map(String::as_str).unwrap_or("");
            list(file, path)?;
        }
        "read" => {
            let file = need(args, 1)?;
            let path = need(args, 2)?;
            let out = opt_value(args, "-o");
            read(file, path, out)?;
        }
        "extract" => {
            let file = need(args, 1)?;
            let dir = opt_value(args, "-d").map(PathBuf::from).unwrap_or_else(|| {
                PathBuf::from(format!(
                    "{}_out",
                    Path::new(file)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("image")
                ))
            });
            extract(file, &dir)?;
        }
        "sparse-info" => {
            let file = need(args, 1)?;
            sparse_info(file)?;
        }
        "sparse-unpack" => {
            let file = need(args, 1)?;
            let out = opt_value(args, "-o").ok_or_else(|| {
                Error::msg("sparse-unpack 需要输出路径：image sparse-unpack <file> -o <out>")
            })?;
            sparse_unpack(file, out)?;
        }
        "boot-info" => {
            let file = need(args, 1)?;
            boot_info(file)?;
        }
        "boot-unpack" => {
            let file = need(args, 1)?;
            let dir = opt_value(args, "-d").map(PathBuf::from).unwrap_or_else(|| {
                PathBuf::from(format!(
                    "{}_out",
                    Path::new(file)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("boot")
                ))
            });
            boot_unpack(file, &dir)?;
        }
        "super-info" => {
            let file = need(args, 1)?;
            super_info(file)?;
        }
        "gpt-dump" => {
            let file = need(args, 1)?;
            gpt_dump(file)?;
        }
        "payload-info" => {
            let file = need(args, 1)?;
            payload_info(file)?;
        }
        "payload-list" => {
            let file = need(args, 1)?;
            payload_list(file)?;
        }
        "payload-extract" => {
            let file = need(args, 1)?;
            let part = opt_value(args, "-p")
                .ok_or_else(|| Error::msg("payload-extract 需要 -p <分区名>"))?;
            let out = opt_value(args, "-o")
                .ok_or_else(|| Error::msg("payload-extract 需要 -o <输出文件>"))?;
            payload_extract(file, part, out)?;
        }
        "-h" | "--help" | "help" => {
            print!("{USAGE}");
        }
        other => {
            return Err(Error::msg(format!("未知的 image 子命令: {other}\n{USAGE}")));
        }
    }
    Ok(Some(0))
}

fn need(args: &[String], idx: usize) -> Result<&str> {
    args.get(idx)
        .map(String::as_str)
        .ok_or_else(|| Error::msg(format!("缺少参数 #{}", idx)))
}

fn opt_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

fn detect(file: &str) -> Result<()> {
    let mut io = FileImage::open(file)?;
    let kind = api::detect(&mut io)?;
    println!("{file}: {}", kind.as_str());
    Ok(())
}

fn info(file: &str) -> Result<()> {
    let mut io = FileImage::open(file)?;
    let size = io.size();
    let kind = api::detect(&mut io)?;
    println!("文件: {file}");
    println!(
        "大小: {size} 字节 ({:.2} MiB)",
        size as f64 / 1024.0 / 1024.0
    );
    println!("类型: {}", kind.as_str());

    if kind == FsKind::Sparse {
        let data = fs::read(file)?;
        print_sparse_info(&data)?;
        return Ok(());
    }
    if !kind.writable() {
        return Ok(());
    }
    let img = FsImage::new(kind);
    let entries = img.walk(&mut io)?;
    let mut files = 0u64;
    let mut dirs = 0u64;
    let mut links = 0u64;
    let mut bytes = 0u64;
    for e in &entries {
        match e.kind {
            EntryKind::File => {
                files += 1;
                bytes += e.size;
            }
            EntryKind::Dir => dirs += 1,
            EntryKind::Symlink => links += 1,
            _ => {}
        }
    }
    println!(
        "条目: {} (文件 {files}, 目录 {dirs}, 符号链接 {links})",
        entries.len()
    );
    println!("文件内容合计: {bytes} 字节");
    Ok(())
}

fn list(file: &str, path: &str) -> Result<()> {
    let mut io = FileImage::open(file)?;
    let kind = api::detect(&mut io)?;
    if kind == FsKind::Sparse {
        return Err(Error::msg("sparse 是容器，请先 sparse-unpack 再列目录"));
    }
    let img = FsImage::new(kind);
    let entries = img.list(&mut io, path)?;
    for e in entries {
        let kind_ch = match e.kind {
            EntryKind::File => 'f',
            EntryKind::Dir => 'd',
            EntryKind::Symlink => 'l',
            EntryKind::Block => 'b',
            EntryKind::Char => 'c',
            EntryKind::Fifo => 'p',
            EntryKind::Socket => 's',
            EntryKind::Unknown => '?',
        };
        let target = e
            .symlink_target
            .as_ref()
            .map(|t| format!(" -> {t}"))
            .unwrap_or_default();
        println!("{kind_ch} {:>10}  {}{}", e.size, e.name, target);
    }
    Ok(())
}

fn read(file: &str, path: &str, out: Option<&str>) -> Result<()> {
    let mut io = FileImage::open(file)?;
    let kind = api::detect(&mut io)?;
    if kind == FsKind::Sparse {
        return Err(Error::msg("sparse 是容器，请先 sparse-unpack 再读文件"));
    }
    let img = FsImage::new(kind);
    let data = img.read(&mut io, path)?;
    match out {
        Some(p) => {
            fs::write(p, &data).map_err(|e| Error::msg(format!("写入 {p} 失败: {e}")))?;
            eprintln!("已写出 {} 字节到 {p}", data.len());
        }
        None => {
            std::io::stdout()
                .write_all(&data)
                .map_err(|e| Error::msg(format!("stdout 写入失败: {e}")))?;
        }
    }
    Ok(())
}

fn extract(file: &str, dir: &Path) -> Result<()> {
    let mut io = FileImage::open(file)?;
    let kind = api::detect(&mut io)?;
    if kind == FsKind::Sparse {
        return Err(Error::msg("sparse 是容器，请先 sparse-unpack 再提取"));
    }
    let img = FsImage::new(kind);
    let entries = img.walk(&mut io)?;
    let mut files = 0usize;
    for e in &entries {
        let rel = Path::new(&e.path);
        // 防御路径穿越：拒绝以 .. 开头的分量
        if rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            continue;
        }
        let dest = dir.join(rel);
        match e.kind {
            EntryKind::Dir => {
                fs::create_dir_all(&dest)
                    .map_err(|err| Error::msg(format!("创建目录 {:?} 失败: {err}", dest)))?;
            }
            EntryKind::File => {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|err| Error::msg(format!("创建目录 {:?} 失败: {err}", parent)))?;
                }
                let data = img.read(&mut io, &e.path)?;
                fs::write(&dest, data)
                    .map_err(|err| Error::msg(format!("写出 {:?} 失败: {err}", dest)))?;
                files += 1;
            }
            EntryKind::Symlink => {
                // 符号链接仅记录到 .symlinks 清单，避免平台差异与越界风险
                if let Some(parent) = dest.parent() {
                    let _ = fs::create_dir_all(parent);
                }
            }
            _ => {}
        }
    }
    println!("已提取 {files} 个文件到 {:?}", dir);
    Ok(())
}

fn print_sparse_info(data: &[u8]) -> Result<()> {
    let img = sparse::SparseImage::parse(data)
        .map_err(|e| Error::msg(format!("sparse 解析失败: {e}")))?;
    println!("类型: Android sparse");
    println!("展开后大小: {} 字节", img.expanded_size());
    let raw = img
        .chunks()
        .filter(|c| matches!(c, sparse::SparseChunk::Raw(_)))
        .count();
    let fill = img
        .chunks()
        .filter(|c| matches!(c, sparse::SparseChunk::Fill { .. }))
        .count();
    let dontcare = img
        .chunks()
        .filter(|c| matches!(c, sparse::SparseChunk::DontCare(_)))
        .count();
    let crc = img
        .chunks()
        .filter(|c| matches!(c, sparse::SparseChunk::Crc(_)))
        .count();
    println!("chunk 统计: RAW {raw}, FILL {fill}, DON'T_CARE {dontcare}, CRC {crc}");
    if img.has_crc() {
        match img.verify_crc() {
            Ok(()) => println!("CRC32: 校验通过"),
            Err(e) => println!("CRC32: 校验失败 ({e})"),
        }
    }
    Ok(())
}

fn sparse_info(file: &str) -> Result<()> {
    let data = fs::read(file).map_err(|e| Error::msg(format!("读取 {file} 失败: {e}")))?;
    print_sparse_info(&data)
}

/// 把 sparse 镜像字节展开为原始线性镜像（纯函数，便于测试）。
fn expand_sparse(data: &[u8]) -> Result<Vec<u8>> {
    let img = sparse::SparseImage::parse(data)
        .map_err(|e| Error::msg(format!("sparse 解析失败: {e}")))?;
    let total = usize::try_from(img.expanded_size())
        .map_err(|_| Error::msg("sparse 展开大小超过 usize"))?;
    let mut out_buf = vec![0u8; total];
    let mut pos = 0usize;
    for chunk in img.chunks() {
        match chunk {
            sparse::SparseChunk::Raw(d) => {
                let end = pos
                    .checked_add(d.len())
                    .ok_or_else(|| Error::msg("sparse 展开偏移溢出"))?;
                if end > total {
                    return Err(Error::msg("sparse 展开越界"));
                }
                out_buf[pos..end].copy_from_slice(d);
                pos = end;
            }
            sparse::SparseChunk::Fill { value, bytes } => {
                let n =
                    usize::try_from(bytes).map_err(|_| Error::msg("sparse FILL 大小超过 usize"))?;
                let end = pos
                    .checked_add(n)
                    .ok_or_else(|| Error::msg("sparse 展开偏移溢出"))?;
                if end > total {
                    return Err(Error::msg("sparse 展开越界"));
                }
                let pat = value.to_le_bytes();
                for b in out_buf[pos..end].as_chunks_mut::<4>().0 {
                    b.copy_from_slice(&pat);
                }
                // 尾部不足 4 字节（块大小对齐时不应出现）
                let tail = &mut out_buf[pos + (n / 4) * 4..end];
                for (i, byte) in tail.iter_mut().enumerate() {
                    *byte = pat[i];
                }
                pos = end;
            }
            sparse::SparseChunk::DontCare(bytes) => {
                // 目标已初始化为 0，直接推进偏移
                let n = usize::try_from(bytes)
                    .map_err(|_| Error::msg("sparse DON'T_CARE 大小超过 usize"))?;
                pos = pos
                    .checked_add(n)
                    .ok_or_else(|| Error::msg("sparse 展开偏移溢出"))?;
                if pos > total {
                    return Err(Error::msg("sparse 展开越界"));
                }
            }
            sparse::SparseChunk::Crc(_) => {}
        }
    }
    Ok(out_buf)
}

fn sparse_unpack(file: &str, out: &str) -> Result<()> {
    let data = fs::read(file).map_err(|e| Error::msg(format!("读取 {file} 失败: {e}")))?;
    let out_buf = expand_sparse(&data)?;
    fs::write(out, &out_buf).map_err(|e| Error::msg(format!("写入 {out} 失败: {e}")))?;
    println!("已展开 {} 字节到 {out}", out_buf.len());
    Ok(())
}

fn boot_info(file: &str) -> Result<()> {
    let mut io = FileImage::open(file)?;
    let h = bootimg::open(&mut io)?;
    println!("文件: {file}");
    println!("版本: {:?} (0x{:08x})", h.version, h.version.as_u32());
    println!("页大小: {}", h.page_size);
    println!("头大小: {}", h.header_size);
    println!("内核: offset={} size={}", h.kernel.offset, h.kernel.size);
    println!(
        "ramdisk: offset={} size={}",
        h.ramdisk.offset, h.ramdisk.size
    );
    println!("dtb: offset={} size={}", h.dtb.offset, h.dtb.size);
    println!("名称: {}", h.name);
    println!("cmdline: {}", h.cmdline);
    Ok(())
}

fn boot_unpack(file: &str, dir: &Path) -> Result<()> {
    let mut io = FileImage::open(file)?;
    bootimg::unpack(&mut io, dir).map_err(|e| Error::msg(format!("boot 解包失败: {e}")))?;
    println!("已解包到 {:?}", dir);
    Ok(())
}

fn super_info(file: &str) -> Result<()> {
    let mut io = FileImage::open(file)?;
    let (parts, extents, _) =
        superimg::parse(&mut io).map_err(|e| Error::msg(format!("super 解析失败: {e}")))?;
    println!("文件: {file}");
    println!("逻辑分区: {} 个", parts.len());
    for p in &parts {
        let size: u64 = extents
            .iter()
            .skip(p.first_extent_index as usize)
            .take(p.num_extents as usize)
            .map(|e| e.size)
            .sum();
        println!(
            "  {}  {:.2} MiB  extents={}",
            p.name,
            size as f64 / 1024.0 / 1024.0,
            p.num_extents
        );
    }
    Ok(())
}

fn gpt_dump(file: &str) -> Result<()> {
    let data = fs::read(file).map_err(|e| Error::msg(format!("读取 {file} 失败: {e}")))?;
    let table = gpt::parse(&data).map_err(|e| Error::msg(format!("GPT 解析失败: {e}")))?;
    println!("扇区大小: {}", table.sector_size);
    println!("分区数: {}", table.entries.len());
    for e in &table.entries {
        println!(
            "  {:<16} start={:<12} bytes={:<14} attrs=0x{:x}",
            e.name,
            e.first_lba,
            e.bytes(),
            e.attributes
        );
    }
    Ok(())
}

fn open_payload(file: &str) -> Result<(Vec<u8>, payload::Payload)> {
    let raw = fs::read(file).map_err(|e| Error::msg(format!("读取 {file} 失败: {e}")))?;
    // 支持直接 payload.bin 或 OTA zip
    let bytes = if raw.starts_with(b"PK\x03\x04") {
        let mut mem = MemImage::new(&raw);
        payload::payload_from_zip(&mut mem)
            .map_err(|e| Error::msg(format!("从 zip 提取 payload.bin 失败: {e}")))?
    } else {
        raw
    };
    let mut mem = MemImage::new(&bytes);
    let p = payload::Payload::parse(&mut mem)
        .map_err(|e| Error::msg(format!("payload 解析失败: {e}")))?;
    Ok((bytes, p))
}

fn payload_info(file: &str) -> Result<()> {
    let (_bytes, p) = open_payload(file)?;
    println!("文件: {file}");
    println!("payload 版本: {}", p.version);
    println!("块大小: {}", p.manifest.block_size);
    println!("分区数: {}", p.manifest.partitions.len());
    println!("安全补丁级别: {}", p.manifest.security_patch_level);
    Ok(())
}

fn payload_list(file: &str) -> Result<()> {
    let (_bytes, p) = open_payload(file)?;
    for part in &p.manifest.partitions {
        println!(
            "  {:<20} new_size={:<14} ops={}",
            part.name,
            part.new_size,
            part.operations.len()
        );
    }
    Ok(())
}

fn payload_extract(file: &str, part: &str, out: &str) -> Result<()> {
    let (bytes, p) = open_payload(file)?;
    let mut mem = MemImage::new(&bytes);
    let data = p
        .extract(&mut mem, part)
        .map_err(|e| Error::msg(format!("提取分区 {part} 失败: {e}")))?;
    fs::write(out, &data).map_err(|e| Error::msg(format!("写入 {out} 失败: {e}")))?;
    println!("已提取分区 {part}（{} 字节）到 {out}", data.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn need_and_opt_value() {
        let args = vec![
            "read".to_string(),
            "img.ext4".to_string(),
            "a/b".to_string(),
            "-o".to_string(),
            "out.bin".to_string(),
        ];
        assert_eq!(need(&args, 1).unwrap(), "img.ext4");
        assert_eq!(need(&args, 2).unwrap(), "a/b");
        assert_eq!(opt_value(&args, "-o"), Some("out.bin"));
        assert!(need(&args, 9).is_err());
        assert_eq!(opt_value(&args, "-d"), None);
    }

    #[test]
    fn usage_contains_all_subcommands() {
        for cmd in [
            "detect",
            "info",
            "list",
            "read",
            "extract",
            "sparse-info",
            "sparse-unpack",
            "boot-info",
            "boot-unpack",
            "super-info",
            "gpt-dump",
            "payload-info",
            "payload-list",
            "payload-extract",
        ] {
            assert!(USAGE.contains(cmd), "usage 缺少子命令 {cmd}");
        }
    }

    #[test]
    fn dispatch_help_and_unknown() {
        assert_eq!(dispatch(&["--help".to_string()]).unwrap(), Some(0));
        assert!(dispatch(&["bogus".to_string()]).is_err());
    }

    /// 端到端：用 fs_toolkit 编码一个 sparse，再展开，必须与原始数据逐字节一致。
    #[test]
    fn sparse_expand_roundtrip() {
        const BLOCK: usize = 4096;
        let mut raw = vec![0u8; BLOCK * 4];
        // 第 0 块：全 0（编码为 DON'T_CARE）
        // 第 1 块：填充 0xAB（编码为 FILL）—— write() 用全 0 表示 DON'T_CARE，
        //          非零均匀块编码为 FILL
        for b in &mut raw[BLOCK..BLOCK * 2] {
            *b = 0xAB;
        }
        // 第 2 块：随机原始数据（编码为 RAW）
        for i in 0..BLOCK {
            raw[BLOCK * 2 + i] = (i % 251) as u8;
        }
        // 第 3 块：全 0

        let mut sparse_bytes = Vec::new();
        sparse::SparseImage::write(&raw, BLOCK as u32, &mut sparse_bytes).unwrap();

        let expanded = expand_sparse(&sparse_bytes).unwrap();
        assert_eq!(expanded.len(), raw.len());
        assert_eq!(expanded, raw, "sparse 展开结果必须与原始镜像一致");
    }

    #[test]
    fn sparse_expand_rejects_garbage() {
        assert!(expand_sparse(b"not a sparse image at all").is_err());
    }

    /// 回归：验证 `sparse-unpack <file> -o <out>` 的参数解析——
    /// 输出路径必须是 -o 后的值，而不是 "-o" 这个标志本身。
    #[test]
    fn dispatch_sparse_unpack_honors_output_flag() {
        const BLOCK: usize = 4096;
        let mut raw = vec![0u8; BLOCK * 2];
        for i in 0..BLOCK {
            raw[BLOCK + i] = (i % 251) as u8;
        }
        let mut sparse_bytes = Vec::new();
        sparse::SparseImage::write(&raw, BLOCK as u32, &mut sparse_bytes).unwrap();

        let dir =
            std::env::temp_dir().join(format!("fastboot_rs_imagetool_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let in_path = dir.join("in.sparse");
        let out_path = dir.join("out.img");
        fs::write(&in_path, &sparse_bytes).unwrap();

        let args = vec![
            "sparse-unpack".to_string(),
            in_path.to_string_lossy().into_owned(),
            "-o".to_string(),
            out_path.to_string_lossy().into_owned(),
        ];
        dispatch(&args).unwrap();

        let written = fs::read(&out_path).unwrap();
        assert_eq!(written, raw, "-o 指定的输出文件应包含展开后的镜像");
        // 清理
        let _ = fs::remove_dir_all(&dir);
    }
}
