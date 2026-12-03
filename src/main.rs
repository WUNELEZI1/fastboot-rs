//! fastboot-rs — 纯 Rust 实现的 Fastboot 工具（无外部 DLL 依赖，Windows 专用）
//!
//! 设计取舍（对齐项目目标）：
//! - 仅 Windows 64 位：USB 后端用系统自带 WinUSB / androidusb.sys，零额外 DLL。
//! - 纯同步：Fastboot 协议是顺序请求/响应，无需异步运行时（移除 tokio）。
//! - 手写 CLI 解析：命令集固定，无需 clap，进一步缩减体积、保持可控。
//! - 自实现错误层（[`crate::error`]）替代 `anyhow`，零外部 crate 依赖。

// 镜像格式常量（ext4/f2fs/sparse）与平台占位接口属有意保留的公共构建块。
#![allow(dead_code)]

/// 提前返回错误：`bail!("fmt", args...)`（自实现，替代 `anyhow::bail!`）。
///
/// 定义于 crate 根，故对整个 crate（含 `usb` 等子模块）可见，无需 `use`。
macro_rules! bail {
    ($($arg:tt)*) => {
        return ::core::result::Result::Err($crate::error::Error::msg(::std::format!($($arg)*)))
    };
}

/// 构造错误值（不提前返回）：`anyhow!("fmt", args...)`（替代 `anyhow::anyhow!`）。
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
mod imagetool;
mod progress;
#[cfg(windows)]
mod usb;
#[cfg(not(windows))]
#[path = "usb_dev_stub.rs"]
mod usb;

use std::fs;
use std::path::PathBuf;
use std::process;
use std::time::Instant;

use crate::error::Result;
use progress::Progress;
use usb::{ResponseLine, WinUsbFastbootClient};

/// 设备命令分发使用的客户端类型（Windows WinUSB 后端）。
type FastbootClient = WinUsbFastbootClient;

/// 命令执行结果（供调用方决定是否以非零退出码结束）。
enum CmdOutcome {
    Okay,
    /// 设备返回 FAIL。携带设备侧错误消息（若有），供 `-w` 等场景判断是否「分区不存在」等可忽略错误。
    Fail(Option<String>),
}

fn main() {
    process::exit(match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("fastboot: error: {e}");
            1
        }
    });
}

fn run() -> Result<i32> {
    i18n::detect_env();
    let raw: Vec<String> = i18n::extract_from_args(std::env::args().skip(1).collect());

    // ---------- 解析全局选项 + 位置参数 ----------
    let mut serial: Option<String> = None;
    let mut slot: Option<String> = None;
    let mut debug = false;
    let mut wipe = false;
    let mut help = false;
    let mut version = false;
    // 对齐官方 fastboot 的扩展参数
    let mut cmdline: Option<String> = None; // -c/--cmdline
    let mut base: Option<String> = None; // -b/--base
    let mut product: Option<String> = None; // -p/--product（flashall 镜像目录）
    let mut sparse_limit: Option<String> = None; // -S/--sparse-limit
    let mut set_active: Option<String> = None; // --set-active[=<slot>]
    let mut disable_verity = false; // --disable-verity
    let mut disable_verification = false; // --disable-verification
    let mut skip_reboot = false; // --skip-reboot
    // 与原版 fastboot 对齐的其余选项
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
    let mut format_inline: Option<String> = None; // format[:FS[:SIZE]] 内联语法
    let mut positionals: Vec<String> = Vec::new();

    let mut i = 0;
    while i < raw.len() {
        let a = &raw[i];
        if a == "-w" || a == "--wipe" {
            wipe = true;
            i += 1;
        } else if a == "-v" || a == "--debug" {
            debug = true;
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
        } else if a == "-p" || a == "--product" {
            product = Some(
                raw.get(i + 1)
                    .cloned()
                    .unwrap_or_else(|| missing("-p/--product", i18n::t("n_product"))),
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
            // 官方内联语法：format[:FS_TYPE[:SIZE]] PARTITION
            format_inline = Some(v.to_string());
            positionals.push("format".to_string());
            i += 1;
        } else if a == "--set-active" {
            // --set-active 后可能跟槽位（--set-active=b）或独立参数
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

    // `image` 为离线镜像工具族：必须在全局 help/version 之前拦截，
    // 这样 `image --help` 走镜像工具自己的帮助，而非全局帮助。
    if positionals.first().map(String::as_str) == Some("image") {
        let mut img_args: Vec<String> = positionals[1..].to_vec();
        if help {
            img_args.push("--help".to_string());
        }
        return imagetool::dispatch(&img_args).map(|code| code.unwrap_or(0));
    }

    if version {
        println!("fastboot-rs 0.1.0");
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
            println!("fastboot-rs 0.1.0");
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

    // 其余命令均需连接设备；先校验命令是否已知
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
        | "powerdown"
        | "set-active"
        | "set_active"
        | "flashing"
        | "oem"
        | "delete-logical-partition"
        | "resize-logical-partition"
        | "create-logical-partition"
        | "boot"
        | "stage"
        | "append"
        | "upload"
        | "fetch"
        | "get_staged"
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
        | "wipe" => {}
        _ => {
            eprintln!("{}", i18n::tr("unknown_command", &[sub]));
            eprintln!("{}", i18n::t("see_help"));
            return Ok(2);
        }
    }

    usb::set_debug(debug);

    // wait-for-* 系列：设备可能尚未出现，先做状态等待（无限，Ctrl-C 中断），再走正常流程。
    // wait-for-disconnect 等设备消失后直接返回，无需连接。
    if sub == "wait-for-disconnect" {
        wait_for_disconnect();
        let start_total = Instant::now();
        let start = Instant::now();
        println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
        println!(
            "Finished. Total time: {:.3}s",
            start_total.elapsed().as_secs_f64()
        );
        return Ok(0);
    }
    if matches!(
        sub.as_str(),
        "wait-for-device"
            | "wait-for-bootloader"
            | "wait-for-fastboot"
            | "wait-for-fastbootd"
            | "wait-for-recovery"
    ) {
        wait_for_device_online(&serial);
    }

    let mut fb = connect_fastboot(&serial)?;

    // --set-active[=<slot>]：刷写前先设置活跃槽位（官方 flashall 与独立用法均支持）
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

    // --slot other：解析为「非当前槽位」；--slot all：对两个槽位各执行一次。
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
        // flashall 自身会遍历槽位，这里只跑一次即可（避免每槽重复整包）。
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
                    product: &product,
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
            product: &product,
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

/// flashall / boot 等命令所需的全局选项（由 run() 从命令行解析后传入）。
struct DispatchOpts<'a> {
    product: &'a Option<String>,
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

/// 全局选项缺少参数时直接报错退出（无返回值）。
fn missing(flag: &str, what: &str) -> ! {
    eprintln!("{}", i18n::tr("missing_value", &[flag, what]));
    process::exit(2);
}

/// 判断一个词是否为 fastboot 命令名（用于 `--set-active` 后跟独立槽位还是命令的歧义消解）。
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

/// 分发所有需要连接设备的子命令。
fn dispatch(
    fb: &mut FastbootClient,
    sub: &str,
    rest: &[String],
    slot: &Option<String>,
    serial: &Option<String>,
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
            let start = Instant::now();
            // getvar 是查询命令：设备返回 FAIL 也是"回答了"，不当作崩溃
            run_command(fb, &fast, start, start_total, false)?;
        }
        "erase" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["erase", i18n::t("n_partition")])
                )
            })?;
            let target = resolve_partition(fb, partition, slot);
            let start = Instant::now();
            let p = Progress::spinner(&i18n::tr("erasing", &[&target]));
            run_command(fb, &format!("erase:{target}"), start, start_total, true)?;
            p.finish();
        }
        "flash" => {
            let partition = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["flash", i18n::t("n_partition")])
                )
            })?;
            let target = resolve_partition(fb, partition, slot);
            // 官方 fastboot 允许 `flash <partition>` 省略镜像路径：此时从镜像目录
            // （`-p` → `$ANDROID_PRODUCT_OUT` → 当前目录）读取 `<partition>.img`。
            let image_path = match rest.get(1) {
                Some(p) => PathBuf::from(p.as_str()),
                None => {
                    let dir = if let Some(p) = opts.product {
                        PathBuf::from(p.as_str())
                    } else if let Ok(out) = std::env::var("ANDROID_PRODUCT_OUT") {
                        PathBuf::from(out)
                    } else {
                        PathBuf::from(".")
                    };
                    let guessed = dir.join(format!("{partition}.img"));
                    if !guessed.is_file() {
                        bail!("{}", i18n::tr("flash_no_image", &[&format!("{guessed:?}")]));
                    }
                    guessed
                }
            };
            // -S/--sparse-limit：官方用于限制 sparse 分片大小。本工具已按设备 max-download-size
            // 自动整包/分片，-S 作为显式覆盖提示（不改变自动行为，避免误用）。
            if let Some(s) = &opts.sparse_limit {
                eprintln!("{}", i18n::tr("sparse_limit_hint", &[s]));
            }
            flash_partition(fb, &target, &image_path, start_total)?;
        }
        // flash:raw PARTITION KERNEL [RAMDISK [SECOND]]
        // 主机侧按官方 mkbootimg 语义打包 boot 镜像后刷写（支持 --dtb/--cmdline/
        // --base/--page-size/--header-version/--os-version/--os-patch-level/各 offset）。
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
            // 官方内联语法 format[:FS_TYPE[:SIZE]] 优先；否则取位置参数 fs_type。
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
                Some(v) => Some(parse_size_arg(v)?),
                None => None,
            };
            if let Some(f) = opts.fs_options.as_deref() {
                // 设备端 format 不接受 fs-options；本工具的主机侧最小镜像构建也不使用
                // 这些特性，这里按官方语义仅提示，不静默忽略。
                eprintln!("{}", i18n::tr("fs_options_hint", &[f]));
            }
            let start = Instant::now();
            match fb.format_partition(&target, fs_type, size_override) {
                Ok(()) => {
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
            // 原生 fastboot 对未知重启目标只是按普通重启处理（进入系统）并回 OKAY，
            // 容易因手误而"悄悄进了系统"。这里给出明确警告，避免用户误以为已重启到目标模式。
            if !mode.is_empty()
                && !matches!(mode, "bootloader" | "recovery" | "fastboot" | "fastbootd")
            {
                eprintln!("{}", i18n::tr("reboot_unknown", &[mode]));
                eprintln!("{}", i18n::t("reboot_valid_targets"));
            }
            // 进入 fastbootd(fastboot/fastbootd 目标)前：先按官方 fastboot 行为查询
            // is-userspace；若已在 fastbootd 则直接完成，不再发送重启命令。
            if matches!(mode, "fastboot" | "fastbootd") {
                if is_already_fastbootd(fb) {
                    let start_cmd = Instant::now();
                    println!("OKAY [{:6.3}s]", start_cmd.elapsed().as_secs_f64());
                    println!(
                        "Finished. Total time: {:.3}s",
                        start_total.elapsed().as_secs_f64()
                    );
                    return Ok(());
                }
                hint_reboot_to_fastboot(fb);
            }
            send_no_resp(fb, &reboot_cmd(mode), start_total)?;
            // 重启到 bootloader / fastboot / fastbootd 后，设备会重新以 fastboot 模式枚举，
            // 等待其重新出现（与原生 fastboot 的 "< waiting for any device >" 一致）。
            if matches!(mode, "bootloader" | "fastboot" | "fastbootd") {
                wait_for_fastboot_return(serial, mode, Some(orig));
            }
        }
        // 带连字符的 reboot-* 是 reboot <mode> 的等价别名，统一经 reboot_cmd 生成，
        // 保证两种写法发送到设备的字节完全一致（之前 reboot-recovery 误发成
        // "reboot-recovery" 而非 "reboot:recovery"，与 reboot recovery 不一致）。
        "reboot-bootloader" => {
            // send_no_resp 内部已 fb.close() 释放旧设备 USB 句柄：原生 fastboot 发完 reboot
            // 会立即关闭 transport，设备据此干净地完成模式切换并重枚举（如 fastbootd 下 PID
            // 由 0E8D:201C 变 18D1:4EE0）。若保持句柄打开，同一物理 USB 口被旧接口占用，
            // 设备无法重枚举成新 PID，导致重连失败。
            send_no_resp(fb, &reboot_cmd("bootloader"), start_total)?;
            wait_for_fastboot_return(serial, "bootloader", None);
        }
        "reboot-recovery" => send_no_resp(fb, &reboot_cmd("recovery"), start_total)?,
        "reboot-fastboot" => {
            let orig = (fb.vid, fb.pid);
            // 官方 fastboot 行为：先查 is-userspace，若已在 fastbootd 则无需重启。
            if is_already_fastbootd(fb) {
                let start_cmd = Instant::now();
                println!("OKAY [{:6.3}s]", start_cmd.elapsed().as_secs_f64());
                println!(
                    "Finished. Total time: {:.3}s",
                    start_total.elapsed().as_secs_f64()
                );
                return Ok(());
            }
            hint_reboot_to_fastboot(fb);
            send_no_resp(fb, &reboot_cmd("fastboot"), start_total)?;
            // send_no_resp 内部已 fb.close() 释放旧句柄，否则设备无法重枚举为 fastbootd
            wait_for_fastboot_return(serial, "fastboot", Some(orig));
        }
        "continue" => send_no_resp(fb, "continue", start_total)?,
        "powerdown" => send_no_resp(fb, "powerdown", start_total)?,
        "set-active" | "set_active" => {
            let slot_name = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["set-active", i18n::t("n_slot")])
                )
            })?;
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
            // oem 是意图类命令：设备返回 FAIL（如 "already unlocked"）也是"回答了"，不当作崩溃
            run_command(fb, &format!("oem {cmd}"), start, start_total, false)?;
        }
        // fastbootd 模式专属命令（bootloader 模式不实现）：在 super 动态分区内
        // 增删逻辑分区。设备若处于 bootloader 模式，会返回 FAIL（如 "Unknown command"），
        // 这里用 hard_fail=true 如实上报并以退出码 1 结束，不谎报成功。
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
        // fastbootd 模式专属命令（同 delete-logical-partition）：调整 super 内逻辑分区大小。
        // size 支持十进制或 0x 十六进制（parse_size 解析）。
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
        // fastbootd 模式专属命令：创建 super 内逻辑分区。size 对齐 erase-block-size。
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
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
        // 下载内核（+可选 ramdisk）到设备 buffer 并启动，不刷写分区。
        "boot" => {
            let kernel = rest.first().ok_or_else(|| {
                anyhow!(
                    "{}",
                    i18n::tr("missing_arg", &["boot", i18n::t("n_kernel")])
                )
            })?;
            // 官方顺序：KERNEL [RAMDISK [SECOND]]
            let ramdisk = rest.get(1).map(|s| s.as_str());
            let second = rest.get(2).map(|s| s.as_str());
            if let Some(c) = &opts.cmdline {
                eprintln!("{}", i18n::tr("cmdline_hint", &[c]));
            }
            if let Some(b) = &opts.base {
                eprintln!("{}", i18n::tr("base_hint", &[b]));
            }
            let kdata = fs::read(kernel)
                .map_err(|e| anyhow!("{}", i18n::tr("read_kernel_failed", &[&e.to_string()])))?;
            let rdata = ramdisk
                .map(|p| {
                    fs::read(p).map_err(|e| {
                        anyhow!("{}", i18n::tr("read_ramdisk_failed", &[&e.to_string()]))
                    })
                })
                .transpose()?;
            let sdata = second
                .map(|p| {
                    fs::read(p)
                        .map_err(|e| anyhow!("{}", i18n::tr("read_file_failed", &[&e.to_string()])))
                })
                .transpose()?;
            let start = Instant::now();
            match fb.boot(&kdata, rdata.as_deref(), sdata.as_deref()) {
                Ok(()) => {
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
        // 把数据下载到设备 buffer（不 flash、不 boot）。`append` 与 `stage` 等价：
        // 两者从主机视角都是「下载数据到设备 buffer」，区别仅在于设备是否覆盖/追加，
        // 由设备端实现决定（AOSP fastboot 把 append 当作 stage 的同义命令）。
        "stage" | "append" => {
            let file = rest
                .first()
                .ok_or_else(|| anyhow!("{}", i18n::tr("missing_arg", &[sub, i18n::t("n_file")])))?;
            let data = fs::read(file)
                .map_err(|e| anyhow!("{}", i18n::tr("read_file_failed", &[&e.to_string()])))?;
            let start = Instant::now();
            match fb.download(&data, None) {
                Ok(()) => {
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
        // 读取设备 stage buffer 到本地文件（与 `stage` 反向：把已上传到设备 buffer 的
        // 数据读回本地）。fastbootd 常用它回读刚刚 stage 的内容以校验。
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
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
        // 擦除用户数据（等价于 `-w` 标志）：format userdata + erase metadata/md_udc/cache。
        // 也可 `wipe <partition>` 仅擦除/格式化指定分区（best-effort）。
        "wipe" => match rest.first() {
            Some(partition) => {
                let target = resolve_partition(fb, partition, slot);
                let start = Instant::now();
                let p = Progress::spinner(&i18n::tr("erasing", &[&target]));
                match fb.format_partition(&target, None, None) {
                    Ok(()) => {
                        p.finish();
                        println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
                        println!(
                            "Finished. Total time: {:.3}s",
                            start_total.elapsed().as_secs_f64()
                        );
                    }
                    Err(e) => {
                        p.finish();
                        eprintln!("FAILED (remote: '{e}')");
                        process::exit(1);
                    }
                }
            }
            None => do_wipe(fb, start_total)?,
        },
        // 读取分区内容到文件（upload/fetch 别名）。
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
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
        // wait-for-*：设备出现/状态等待已在 run() 的 connect 之前完成（无限等待）。
        // 此处设备已连接，直接确认。
        "wait-for-device"
        | "wait-for-bootloader"
        | "wait-for-fastboot"
        | "wait-for-fastbootd"
        | "wait-for-recovery" => {
            let start = Instant::now();
            println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
            println!(
                "Finished. Total time: {:.3}s",
                start_total.elapsed().as_secs_f64()
            );
        }
        // wait-for-disconnect 已在 run() 中单独处理（等设备消失后返回），此处不可达。
        "wait-for-disconnect" => {}
        // flashall：扫描镜像目录（-p 指定 / $ANDROID_PRODUCT_OUT / 当前目录），按官方顺序
        // 刷写全部镜像，结束后可选 reboot。
        "flashall" => {
            do_flashall(fb, slot, start_total, &opts)?;
            if !opts.skip_reboot {
                let _ = fb.send_only("reboot");
            }
        }
        // update-super <super.img>：下载 super 镜像并刷写 super 分区（fastbootd 编排用）。
        // wipe-super [SUPER_EMPTY]：清空 super 动态分区（fastbootd）。
        // 可选 super_empty.img 先下载到设备 buffer，再发送 wipe-super。
        "wipe-super" => {
            if let Some(img) = rest.first() {
                let data = fs::read(img)
                    .map_err(|e| anyhow!("{}", i18n::tr("read_super_failed", &[&e.to_string()])))?;
                fb.download(&data, None)?;
            }
            let start = Instant::now();
            match fb.run_cmd_check("wipe-super") {
                Ok(()) => {
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
        // update ZIP：从 update.zip 刷整包。
        // - 传统整包：按 zip 内 *.img 文件名映射分区逐个刷写；
        // - A/B 整包：zip 内为 payload.bin，逐分区全量提取后刷写。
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
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
        // gsi 子命令（fastbootd）：
        //   gsi wipe                      清空设备 GSI 安装状态（发送 gsi:wipe）
        //   gsi flash [<partition>] <img> 下载 GSI 镜像并发送 gsi:flash[:partition]
        //   gsi <img>                     旧写法兼容：下载并发送 gsi（= gsi flash 无分区）
        "gsi" => {
            let start = Instant::now();
            match rest.first().map(|s| s.as_str()) {
                Some("disable") => match fb.run_cmd_check("gsi:disable") {
                    Ok(()) => {
                        println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
                        println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
                            println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
                            println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
        // snapshot-update <cancel|merge>：管理 snapshot 更新（fastbootd）。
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
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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
        // signature <file>：下载 256 字节签名并发送 signature 命令（vbmeta 签名用）。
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
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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

/// 执行一条会返回响应的命令，按原生 fastboot 格式输出；
/// 返回 Okay/Fail。
///
/// `hard_fail` 控制设备返回 FAIL 时的行为：
/// - `true`（erase/flash/format/set-active/flashing/逻辑分区等写入类命令）：
///   打印 "FAILED ..." 与 "fastboot: error: Command failed" 并以退出码 1 结束。
/// - `false`（getvar/oem 等查询/意图类命令）：设备只是"回答了"而非传输错误，
///   仅打印 "FAILED ..." 让用户看到设备原话，正常退出（不当作崩溃）。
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
            eprintln!("FAILED (remote: '{r}')");
            if hard_fail {
                eprintln!("fastboot: error: Command failed");
                process::exit(1);
            }
            return Ok(CmdOutcome::Fail(Some(r.clone())));
        }
    }
    println!("OKAY [{:6.3}s]", start_cmd.elapsed().as_secs_f64());
    println!(
        "Finished. Total time: {:.3}s",
        start_total.elapsed().as_secs_f64()
    );
    Ok(CmdOutcome::Okay)
}

/// 发送会让设备离线的命令（reboot/continue/powerdown），不等待响应，
/// 直接输出 OKAY + Finished。发送后立即主动断开 USB 连接，让设备干净地完成
/// 模式切换 / 重新枚举（对齐原生 fastboot：reboot 后会关闭 USB transport，
/// 否则设备无法进入 fastbootd 而回退到普通启动）。
fn send_no_resp(fb: &mut FastbootClient, dev_cmd: &str, start_total: Instant) -> Result<()> {
    let start_cmd = Instant::now();
    fb.send_only(dev_cmd)?;
    println!("OKAY [{:6.3}s]", start_cmd.elapsed().as_secs_f64());
    println!(
        "Finished. Total time: {:.3}s",
        start_total.elapsed().as_secs_f64()
    );
    fb.close();
    Ok(())
}

/// 查询设备是否已在 userspace fastbootd 模式（is-userspace:yes）。
/// 设备不支持该变量或查询失败时返回 false（按 bootloader 模式处理）。
fn is_already_fastbootd(fb: &mut FastbootClient) -> bool {
    match fb.get_var("is-userspace") {
        Ok(v) => v.to_ascii_lowercase().contains("yes"),
        Err(_) => false,
    }
}

/// 在 bootloader 模式下发送 `reboot-fastboot` 前给出调试提示：设备将切换为 userspace fastbootd
/// (18D1:4EE0) 并重新枚举，工具随后轮询等待其出现。
/// 若设备实际进了 Android（未切换），则改用 `adb reboot fastboot` 进入 fastbootd。
fn hint_reboot_to_fastboot(fb: &mut FastbootClient) {
    // 提示仅调试模式输出：非调试时不向 stderr 打印任何提示。
    if !usb::is_debug() {
        return;
    }
    if is_already_fastbootd(fb) {
        return; // 已在 fastbootd 模式，reboot-fastboot 会原地重启 fastbootd
    }
    // 已在 bootloader：发送 reboot-fastboot 后设备应切换为 fastbootd(18D1:4EE0) 并重新枚举，
    // 工具随后轮询等待其重新出现。
    eprintln!("{}", i18n::t("fastbootd_hint"));
}

/// 重启到 bootloader / fastboot / fastbootd 后，轮询枚举等待设备重新以 Fastboot 模式出现，
/// 与原生 fastboot 的 "< waiting for any device >" 行为一致：设备先断开（重启中）再重新枚举。
/// 等待是**无限**的——用户按 Ctrl-C 中断；这与原生 fastboot 的等待语义一致，也避免
/// 在慢速重启 / 大镜像设备启动时误判超时。
///
/// 就绪判定（兼容两种切换形态）：
/// - `changed`：出现了**不同于原设备**的 fastboot 候选（如 bootloader 0E8D:201C ->
///   fastbootd 18D1:4EE0），这是 PID 变化的强信号，立即判定就绪。
/// - `saw_absent`：设备曾断开后再重连（兼容 PID 不变化的情况，例如已在 fastbootd 内再次
///   `reboot fastboot` 重启，PID 仍是 18D1:4EE0）。
/// - 兜底：bootloader 目标已等待超过 8 秒（兼容个别重启后 USB 不主动断开的设备）。
///
/// `orig`：发送 reboot 前连接到的设备 (VID,PID)；bootloader 目标传 None（设备以相同
/// VID/PID 重枚举，改用完整枚举 + serial 精确匹配，见下方分支）。
fn wait_for_fastboot_return(serial: &Option<String>, target: &str, orig: Option<(u16, u16)>) {
    let is_fb_target = matches!(target, "fastboot" | "fastbootd");
    eprintln!("{}", i18n::t("wait_device"));
    let start = Instant::now();
    let mut saw_absent = false;
    // 设备重连为「与原设备相同的 VID/PID」（如 bootloader 0E8D:201C 重启后仍是 bootloader），
    // 说明已 reboot 但**没有**切换成 fastbootd(18D1:4EE0)。用于区分「重枚举未发生」与「进了 fastbootd」。
    let mut came_back_as_orig = false;
    let mut hint_printed = false;
    loop {
        // present_any：是否有任意 fastboot 候选出现；changed：是否出现"不同于原设备"的候选。
        let (present_any, changed) = if is_fb_target {
            // fastbootd 目标：轻量候选枚举（不打开设备），避免轮询滞后错过重枚举窗口。
            let cands = FastbootClient::enumerate_candidates();
            let present_any = !cands.is_empty();
            let changed =
                orig.is_some_and(|(ov, op)| cands.iter().any(|(v, p)| !(*v == ov && *p == op)));
            (present_any, changed)
        } else {
            // bootloader 目标：设备以相同 VID/PID 重枚举，用完整枚举 + serial 精确匹配
            // （轻量候选无 serial，无法区分"残留"与"重枚举后重新出现"）。
            let present = match FastbootClient::enumerate() {
                Ok(devs) => match serial {
                    Some(s) => devs
                        .iter()
                        .any(|d| d.serial_number.as_deref() == Some(s.as_str())),
                    None => !devs.is_empty(),
                },
                Err(_) => false,
            };
            (present, false)
        };
        if present_any {
            if changed {
                // fastboot 目标：出现"不同 PID"的 fastboot 候选（bootloader 0E8D:201C ->
                // fastbootd 18D1:4EE0），是模式切换的强信号，立即判定就绪。绝不依赖
                // saw_absent/8s 兜底，避免设备重启进 Android 系统(ADB 接口 VID 同为 Google 18D1)
                // 被误判为已就绪。
                eprintln!("{}", i18n::t("device_ready"));
                return;
            }
            // 出现了设备但 PID 与原设备一致（设备已重连却仍是 bootloader / 未切到 fastbootd）。
            // 仅在确实经历过「断开→重连」后才记录，排除初始残留状态。
            if is_fb_target && saw_absent {
                came_back_as_orig = true;
            }
            // bootloader 目标：设备以相同 VID/PID 重枚举，需先见过断开（排除残留 bootloader）
            // 或已等待较久（兼容重启后 USB 不主动断开的设备）。
            if !is_fb_target && (saw_absent || start.elapsed() > std::time::Duration::from_secs(8))
            {
                eprintln!("{}", i18n::t("device_ready"));
                return;
            }
        } else {
            saw_absent = true;
        }
        // fastboot 目标：设备重启后未切换成 fastbootd（仍是原 bootloader PID）。提示一次后
        // 继续无限等待——用户可在设备真正进入 fastbootd 或重连时自动识别并继续。
        if is_fb_target && came_back_as_orig && !hint_printed {
            hint_printed = true;
            eprintln!("{}", i18n::t("fastbootd_fail"));
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

/// 刷写分区：下载镜像 -> 刷写到分区，输出 OKAY + Finished。
/// 设备拒绝（分区只读 / image 不匹配 / 空间不足等）时按原生 fastboot 格式报错并以退出码 1 结束。
fn flash_partition(
    fb: &mut FastbootClient,
    partition: &str,
    image: &PathBuf,
    start_total: Instant,
) -> Result<()> {
    let data = fs::read(image)?;
    flash_data(fb, partition, &data, start_total)
}

/// 把已在内存中的镜像刷到分区（`flash:raw` / `update` 复用）。
fn flash_data(
    fb: &mut FastbootClient,
    partition: &str,
    data: &[u8],
    start_total: Instant,
) -> Result<()> {
    // 总字节数：sparse 镜像用展开后的原始大小，原始镜像用文件长度；进度条据此显示百分比/速度。
    let total = compute_flash_total(data);
    let p = Progress::new(&i18n::tr("flashing_progress", &[partition]), total);
    let start_cmd = Instant::now();
    // 超大 sparse 分片时输出官方风格 "Sending sparse N/M (KB)" / "Writing '<part>'"
    let mut piece_cb = |stage: usb::PieceStage, idx: usize, n: usize, data: usize| match stage {
        usb::PieceStage::Sending => {
            println!(
                "Sending sparse '{partition}' {idx}/{n} ({} KB)",
                data / 1024
            );
        }
        usb::PieceStage::Written => {
            println!("Writing '{partition}' OKAY [{:7.3}s]", data as f64 / 1000.0);
        }
    };
    match fb.flash(partition, data, Some(p.counter()), Some(&mut piece_cb)) {
        Ok(()) => {
            p.finish();
            println!("OKAY [{:6.3}s]", start_cmd.elapsed().as_secs_f64());
            println!(
                "Finished. Total time: {:.3}s",
                start_total.elapsed().as_secs_f64()
            );
            Ok(())
        }
        Err(e) => {
            p.finish();
            eprintln!("FAILED (remote: '{e}')");
            eprintln!("fastboot: error: Command failed");
            process::exit(1);
        }
    }
}

/// 计算刷写总字节数，用于进度条：
/// - sparse 镜像 → 各 chunk 展开后的原始字节数之和（Raw 取数据长度，Fill/DontCare 取展开字节数）。
/// - 原始镜像 → 文件长度。
fn compute_flash_total(image_data: &[u8]) -> u64 {
    match crate::fstoolkit::image::sparse::SparseImage::parse(image_data) {
        Ok(img) => img.expanded_size(),
        Err(_) => image_data.len() as u64,
    }
}

/// `flashall`：扫描镜像目录（`-p` 指定 → `$ANDROID_PRODUCT_OUT` → 当前目录），
/// 按官方 fastboot 的刷写顺序（boot 关键分区 → OS 分区）刷写存在的镜像，
/// 并执行 android-info.txt 的 product 检查、`--disable-verity/--disable-verification` 的
/// vbmeta flags 修改、`-w` 的数据擦除。
fn do_flashall(
    fb: &mut FastbootClient,
    slot: &Option<String>,
    start_total: Instant,
    opts: &DispatchOpts<'_>,
) -> Result<()> {
    // 1) 确定镜像目录
    let dir = if let Some(p) = opts.product {
        p.clone()
    } else if let Ok(out) = std::env::var("ANDROID_PRODUCT_OUT") {
        out
    } else {
        ".".to_string()
    };
    let dir = std::path::Path::new(&dir);
    if !dir.is_dir() {
        bail!("{}", i18n::tr("img_dir_missing", &[&format!("{dir:?}")]));
    }

    // 2) android-info.txt 检查（简化：require product=... 匹配；文件缺失则跳过）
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

    // 3) 官方刷写顺序（CollectTasksFromImageList）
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

    // --slot 未给时查一次 current-slot，作为 A/B 分区/镜像的默认槽（避免每个分区重复 getvar）
    let eff_slot: Option<String> = slot.clone().filter(|s| !s.is_empty()).or_else(|| {
        fb.get_var("current-slot")
            .ok()
            .map(|s| s.trim().trim_start_matches('_').to_string())
            .filter(|s| !s.is_empty())
    });

    // 3a) 先刷 boot 关键分区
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

    // 3a.5) 同步 super 分区（官方 UpdateSuperTask）：镜像目录存在 super.img / super_empty.img 时刷写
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
                println!("OKAY [{:6.3}s]", start_cmd.elapsed().as_secs_f64());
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

    // 3b) 刷 OS 分区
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

    // 4) -w：擦除用户数据
    if opts.wipe {
        do_wipe(fb, start_total)?;
    }

    println!("--------------------------------------------");
    Ok(())
}

/// 刷写单个分区镜像（flashall 用），带进度条与 sparse 分片输出（官方风格），失败即退出码 1。
fn flash_image(
    fb: &mut FastbootClient,
    partition: &str,
    data: &[u8],
    start_total: Instant,
) -> Result<()> {
    let total = compute_flash_total(data);
    let p = Progress::new(&i18n::tr("flashing_progress", &[partition]), total);
    let start_cmd = Instant::now();
    let mut piece_cb = |stage: usb::PieceStage, idx: usize, n: usize, d: usize| match stage {
        usb::PieceStage::Sending => {
            println!("Sending sparse '{partition}' {idx}/{n} ({} KB)", d / 1024);
        }
        usb::PieceStage::Written => {
            println!("Writing '{partition}' OKAY [{:7.3}s]", d as f64 / 1000.0);
        }
    };
    match fb.flash(partition, data, Some(p.counter()), Some(&mut piece_cb)) {
        Ok(()) => {
            p.finish();
            println!("OKAY [{:6.3}s]", start_cmd.elapsed().as_secs_f64());
            println!(
                "Finished. Total time: {:.3}s",
                start_total.elapsed().as_secs_f64()
            );
            Ok(())
        }
        Err(e) => {
            p.finish();
            eprintln!("FAILED (remote: '{e}')");
            process::exit(1);
        }
    }
}

/// 解析镜像路径：优先 `<slot> 后缀`（如 boot_a.img），否则裸名（boot.img）。
/// 返回 (分区名, 存在的镜像路径 Option)。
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
    // 无槽位或槽位文件不存在 → 裸名
    let p = dir.join(format!("{name}.img"));
    if p.is_file() {
        (name.to_string(), Some(p))
    } else {
        (name.to_string(), None)
    }
}

/// 应用 --disable-verity / --disable-verification：修改 vbmeta 镜像的 flags 字段。
///
/// AVB vbmeta 头中 flags 为**大端** 32 位，位于镜像起始偏移 **120**（字节 120..124）。
/// 字段布局（见 AOSP `external/avb/libavb/avb_vbmeta_image.h`）：
///   magic[4]@0 + required_libavb_version_major(u32)@4 + _minor(u32)@8
///   + authentication_data_block_size(u64)@12 + auxiliary_data_block_size(u64)@20
///   + algorithm_type(u32)@28 + 各 u64 偏移字段@32..112 + rollback_index(u64)@112
///   + **flags(u32)@120** + reserved0[4]@124 + release_string@128 ...
///
/// bit0 = HASHTREE_DISABLED（disable verity），bit1 = VERIFICATION_DISABLED（disable verification）。
fn maybe_rewrite_vbmeta(mut data: Vec<u8>, opts: &DispatchOpts<'_>) -> Vec<u8> {
    if !opts.disable_verity && !opts.disable_verification {
        return data;
    }
    // 仅当是 AVB vbmeta 镜像（magic "AVB0"）才改写；vbmeta 头固定 256 字节，至少需含 flags 字段（124 字节）。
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

/// 擦除用户数据分区，等价原生 fastboot 的 -w：
/// format userdata + erase metadata + erase md_udc + erase cache。
/// 任一步 FAIL 则整体退出码 1，但**不会中途硬终止**——各步独立处理，最后汇总。
/// 分区不存在（如本机 MTK 无 cache 分区）时与原生一致：提示并跳过，不计入致命失败。
fn do_wipe(fb: &mut FastbootClient, start_total: Instant) -> Result<()> {
    let mut failed = false;

    // 1) format userdata（生成最小 ext4 镜像并刷写）；失败仅标记，不终止，继续后续擦除。
    let start = Instant::now();
    match fb.format_partition("userdata", None, None) {
        Ok(()) => {
            println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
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

    // 2) erase metadata / md_udc / cache（擦除类但由 -w 自行汇总失败，不当场退出）
    for p in ["metadata", "md_udc", "cache"] {
        let start = Instant::now();
        let sp = Progress::spinner(&i18n::tr("erasing", &[p]));
        match run_command(fb, &format!("erase:{p}"), start, start_total, false)? {
            CmdOutcome::Okay => {}
            // 分区不存在（如本机 MTK 设备无 cache 分区）时，与原生 fastboot 一致：
            // 提示但不计入致命失败（官方会打印 "partition not found" 后继续）。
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
        sp.finish();
    }

    if failed {
        // 与原生 -w 行为对齐：因某步失败而返回非零退出码，但不在此处打印额外 error 文案。
        process::exit(1);
    }
    Ok(())
}

/// 将槽位后缀合并进分区名（如 slot=_a, partition=boot -> boot_a）。
/// 把槽位后缀安全追加到分区名（对齐 AOSP `--slot` 语义，参考 Gong-Mi `SlotSelection::partition_name`）。
///
/// 规则：
/// - 仅给**基础 token**（`:` 之前的部分）追加 `_<slot>`，`:modifier`（如 `vendor_boot:default`）
///   原样保留在末尾（AOSP 的 `vendor_boot:default` 不会被破坏）；
/// - 基础 token 已带该槽位后缀（如已传 `system_b` 再补 `b`）不重复追加；
/// - `slot` 空或 `None` 时原样返回。
fn apply_slot(partition: &str, slot: &Option<String>) -> String {
    match slot {
        Some(s) if !s.is_empty() => {
            let s = s.trim_start_matches('_');
            // 拆分基础 token 与 :modifier，仅对基础 token 加槽位后缀
            let (base, modifier) = match partition.split_once(':') {
                Some((b, m)) => (b, Some(m)),
                None => (partition, None),
            };
            // 基础 token 已带该槽位则不重复追加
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

/// 解析 flash/erase/format 的目标分区名：`--slot` 显式给出时用之；否则若分区是 A/B 槽分区
/// （设备 `has-slot:<part>` 为 yes），自动补 `current-slot`（如 fastbootd 下 `system` →
/// `system_b`，与官方 `do_for_partitions` 行为一致）。
fn resolve_partition(fb: &mut FastbootClient, partition: &str, slot: &Option<String>) -> String {
    if slot.as_ref().is_some_and(|s| !s.is_empty()) {
        return apply_slot(partition, slot);
    }
    // 分区名已带槽位（system_b / system_a，或带 :modifier 的 vendor_boot:default_b）则原样返回。
    // 仅看基础 token（`:` 之前），避免把 `vendor_boot:default` 误判。
    {
        let base = partition
            .split_once(':')
            .map(|(b, _)| b)
            .unwrap_or(partition);
        if base.ends_with("_a") || base.ends_with("_b") {
            return partition.to_string();
        }
    }
    // 未显式给槽位：查 has-slot，若为 A/B 分区则补 current-slot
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

/// 将 reboot 模式映射为设备命令。
/// 注意：本机 MediaTek LK bootloader 按 `reboot-<mode>`（连字符）解析 reboot 子命令，
/// 与 boardswarm/wuxign 两个 Rust 实现一致；AOSP 官方主机端对 recovery 用 `reboot:recovery`
/// （冒号），但本机 LK 不识别该形式（实测 `reboot recovery` 无反应），故统一用连字符。
/// - bootloader -> "reboot-bootloader"（已验证可用）
/// - recovery   -> "reboot-recovery"（冒号形式本机无效，改连字符）
/// - fastboot   -> "reboot-fastboot"（官方抓包确认）
///
/// 普通重启（无参）仍用 AOSP 的 "reboot:"（冒号，空目标）。
fn reboot_cmd(mode: &str) -> String {
    match mode {
        "" => "reboot:".to_string(),
        "bootloader" => "reboot-bootloader".to_string(),
        "recovery" => "reboot-recovery".to_string(),
        "fastboot" | "fastbootd" => "reboot-fastboot".to_string(),
        other => format!("reboot-{other}"),
    }
}

/// 解析分区大小字符串（支持十六进制 0x… 或十进制）。
fn parse_size(s: &str) -> Result<u64> {
    let s = s.trim();
    let v = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
    } else {
        s.parse::<u64>()
    };
    v.map_err(|_| anyhow!("{}", i18n::tr("size_not_number", &[s])))
}

/// 列出已连接设备，格式与原生 fastboot 一致：<serial>\t<state>。
fn list_devices(long: bool) -> Result<()> {
    let mut devices = FastbootClient::enumerate()?;
    // 设备枚举可能瞬时为空（刚插拔/重启中），重试几次以平滑抖动
    for _ in 0..2 {
        if !devices.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
        devices = FastbootClient::enumerate()?;
    }
    if devices.is_empty() {
        eprintln!("{}", i18n::t("no_device"));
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

/// 等待 Fastboot 设备在线（无限等待，Ctrl-C 中断），用于 `wait-for-*` 命令。
/// 与原生 fastboot 的 `< waiting for any device >` 一致：设备已出现则立即返回。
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

/// 等待设备从 USB 断开（无限等待，Ctrl-C 中断），用于 `wait-for-disconnect`。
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

/// 连接 Fastboot 设备，支持按序列号筛选（Windows / WinUSB 后端）。
/// 设备枚举/接口可能在重启或插拔瞬间暂时不可见，故整体重试数次以平滑抖动。
fn connect_fastboot(serial: &Option<String>) -> Result<FastbootClient> {
    let mut last_err = i18n::t("no_device_hint").to_string();
    for attempt in 0..4 {
        match try_connect_once(serial) {
            Ok(c) => return Ok(c),
            Err(e) => {
                last_err = e.to_string();
                // 多设备问题（需 -s 指定）重试无解，立即结束避免重复打印设备列表
                if last_err == i18n::t("multiple_devices") {
                    break;
                }
                if attempt + 1 < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
        }
    }
    bail!("{last_err}")
}

/// 单次连接尝试：枚举 -> 按序列号筛选 -> 打开接口。
fn try_connect_once(serial: &Option<String>) -> Result<FastbootClient> {
    // 网络设备（官方 `-s tcp:HOST[:PORT]` / `udp:`）不走 USB 枚举。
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

// ==================== 官方选项/命令辅助 ====================

/// 解析大小：十进制或 0x 十六进制，支持 K/M/G 后缀（官方 -S/--page-size/--dtb-offset 语义）。
fn parse_size_arg(s: &str) -> Result<u64> {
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

/// 解析 `--os-version A[.B[.C]]` 为 boot header 的 os_version 字段（a<<14 | b<<7 | c）。
fn parse_os_version_field(v: Option<&str>) -> Result<u32> {
    let Some(v) = v else { return Ok(0) };
    let mut parts = v.split('.');
    let a: u32 = parts
        .next()
        .unwrap_or("0")
        .parse()
        .map_err(|_| anyhow!("非法 --os-version: {v}"))?;
    let b: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    let c: u32 = parts.next().unwrap_or("0").parse().unwrap_or(0);
    Ok(((a & 0x7f) << 14) | ((b & 0x7f) << 7) | (c & 0x7f))
}

/// 解析 `--os-patch-level YYYY-MM-DD` 为 ((year-2000)<<4)|month。
fn parse_os_patch_level(v: Option<&str>) -> Result<u32> {
    let Some(v) = v else { return Ok(0) };
    let mut parts = v.split('-');
    let y: u32 = parts
        .next()
        .unwrap_or("2000")
        .parse()
        .map_err(|_| anyhow!("非法 --os-patch-level: {v}"))?;
    let m: u32 = parts.next().unwrap_or("1").parse().unwrap_or(1);
    Ok((((y.saturating_sub(2000)) & 0x7f) << 4) | (m & 0xf))
}

/// 按官方 mkbootimg 语义构建 boot 镜像（供 `flash:raw`）。
fn build_boot_image(
    opts: &DispatchOpts<'_>,
    kernel: &[u8],
    ramdisk: &[u8],
    second: &[u8],
) -> Result<Vec<u8>> {
    use crate::fstoolkit::image::bootimg::{self, BootHeader, Part, Version};

    let version = match opts.header_version.as_deref() {
        Some(v) => {
            let n = parse_size_arg(v)?;
            Version::from_u32(n as u32)
                .map_err(|e| anyhow!("不支持的 --header-version: {v} ({e})"))?
        }
        None => Version::V0,
    };
    let page_size = match opts.page_size.as_deref() {
        Some(v) => parse_size_arg(v)? as u32,
        None => 2048,
    };
    let base = match opts.base.as_deref() {
        Some(v) => parse_size_arg(v)?,
        None => 0x1000_0000,
    };
    let off = |v: &Option<String>, d: u64| -> Result<u64> {
        match v.as_deref() {
            Some(s) => parse_size_arg(s),
            None => Ok(d),
        }
    };
    let kernel_offset = off(opts.kernel_offset, 0x0000_8000)?;
    let ramdisk_offset = off(opts.ramdisk_offset, 0x0100_0000)?;
    let tags_offset = off(opts.tags_offset, 0x0000_0100)?;
    let dtb_offset = off(opts.dtb_offset, 0x0110_0000)?;
    // AOSP mkbootimg 的 second 默认偏移为 0x00f00000（无独立命令行选项）。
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
        .map_err(|e| anyhow!("构建 boot 镜像失败: {e}"))
}

/// `update ZIP`：从整包 zip 刷写。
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
    let zip = ZipArchive::open(&mut mem).map_err(|e| anyhow!("解析 update.zip 失败: {e}"))?;

    // android-info.txt：打印 product/version，便于用户确认包与设备匹配（不强制阻断）。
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

    // A/B 整包：payload.bin → 逐分区全量提取后刷写。
    if zip.find("payload.bin").is_some() {
        let pb = zip
            .read(&mut mem, "payload.bin", true)
            .map_err(|e| anyhow!("读取 payload.bin 失败: {e}"))?;
        let mut pmem = MemImage::new(&pb);
        let payload = crate::fstoolkit::image::payload::Payload::parse(&mut pmem)
            .map_err(|e| anyhow!("解析 payload 失败: {e}"))?;
        let names: Vec<String> = payload
            .manifest
            .partitions
            .iter()
            .map(|p| p.name.clone())
            .collect();
        for name in names {
            let data = payload
                .extract(&mut pmem, &name)
                .map_err(|e| anyhow!("提取分区 {name} 失败: {e}"))?;
            eprintln!(
                "{}",
                i18n::tr(
                    "update_payload_flash",
                    &[name.as_str(), &data.len().to_string()]
                )
            );
            let target = resolve_partition(fb, &name, slot);
            flash_data(fb, &target, &data, start_total)?;
        }
        if !opts.skip_reboot {
            let _ = fb.send_only("reboot");
        }
        return Ok(());
    }

    // 传统整包：按 *.img 文件名映射分区。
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
            .map_err(|e| anyhow!("读取 {name} 失败: {e}"))?;
        let target = resolve_partition(fb, stem, slot);
        flash_data(fb, &target, &data, start_total)?;
        flashed += 1;
    }
    if flashed == 0 {
        bail!("update.zip 内未找到可刷写的 *.img 或 payload.bin");
    }
    if !opts.skip_reboot {
        let _ = fb.send_only("reboot");
    }
    Ok(())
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
            product: &None,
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
        assert_eq!(parse_size_arg("4096").unwrap(), 4096);
        assert_eq!(parse_size_arg("100M").unwrap(), 100 * 1024 * 1024);
        assert_eq!(parse_size_arg("8K").unwrap(), 8192);
        assert_eq!(parse_size_arg("1G").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_size_arg("0x10000000").unwrap(), 0x1000_0000);
        assert!(parse_size_arg("abc").is_err());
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
