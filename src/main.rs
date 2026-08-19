//! fastboot-rs — 纯 Rust 实现的 Fastboot 工具（无外部 DLL 依赖，Windows 专用）
//!
//! 设计取舍（对齐项目目标）：
//! - 仅 Windows 64 位：USB 后端用系统自带 WinUSB / androidusb.sys，零额外 DLL。
//! - 纯同步：Fastboot 协议是顺序请求/响应，无需异步运行时（移除 tokio）。
//! - 手写 CLI 解析：命令集固定，无需 clap，进一步缩减体积、保持可控。
//! - 自实现错误层（[`crate::error`]）替代 `anyhow`，零外部 crate 依赖。

/// 提前返回错误：`bail!("fmt", args...)`（自实现，替代 `anyhow::bail!`）。
///
/// 定义于 crate 根，故对整个 crate（含 `winusb.rs` 等子模块）可见，无需 `use`。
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
mod f2fs;
mod progress;
mod sparse;
mod winusb;

use std::fs;
use std::path::PathBuf;
use std::process;
use std::time::Instant;

use crate::error::Result;
use progress::Progress;
use winusb::{ResponseLine, WinUsbFastbootClient};

/// 设备命令分发使用的客户端类型（Windows WinUSB 后端）。
type FastbootClient = WinUsbFastbootClient;

/// 命令执行结果（供调用方决定是否以非零退出码结束）。
enum CmdOutcome {
    Okay,
    /// 设备返回 FAIL。携带设备侧错误消息（若有），供 `-w` 等场景判断是否「分区不存在」等可忽略错误。
    Fail(Option<String>),
}

const HELP: &str = r#"fastboot-rs 0.1.0
纯 Rust 实现的 Fastboot 工具（无外部 DLL 依赖，Windows 专用）

Usage: fastboot-rs [OPTIONS] <COMMAND>

Commands:
  devices                               列出已连接的 Fastboot 设备
  getvar <name>                         获取设备变量（getvar all 列出全部）
  flash <partition> <image>             刷写分区（支持 sparse 镜像）
  erase <partition>                     擦除分区
  format <partition> [<fs-type>]        格式化分区（生成最小 ext4/f2fs 镜像）
  boot <kernel> [<ramdisk>]             下载内核到设备 buffer 并启动（不刷写）
  stage <file>                          把文件下载到设备 buffer（不刷写/不启动）
  upload <partition> [<file>]           读取分区内容到本地文件（默认 <partition>.img）
  fetch <partition> [<file>]            upload 的别名
  reboot [<mode>]                       重启（mode: bootloader/recovery/fastboot/fastbootd）
  reboot-bootloader                     重启到 bootloader
  reboot-recovery                       重启到 recovery
  reboot-fastboot                       重启到 fastbootd（用户空间 fastboot）
  continue                              继续启动（退出 fastboot 模式）
  powerdown                             关机
  set_active <slot>                      设置活跃槽位
  flashing <action>                     解锁/锁定 bootloader
                                         action: unlock | lock | unlock_critical |
                                                lock_critical | get_unlock_ability
  oem <cmd>                             发送 OEM 命令
  create-logical-partition <part> <size> 创建动态分区（super 内逻辑分区，size 对齐
                                         erase-block-size）
  delete-logical-partition <partition>  删除动态分区（super 内逻辑分区）
  resize-logical-partition <partition> <size>
                                        调整动态分区大小（size 支持 0x 十六进制）
  wait-for-device                       等待 Fastboot 设备在线（无限等待）
  wait-for-bootloader                   等待设备进入 bootloader（无限等待）
  wait-for-fastboot / wait-for-fastbootd 等待设备进入 fastboot/fastbootd（无限等待）
  wait-for-recovery                     等待设备进入 recovery（无限等待）
  wait-for-disconnect                   等待设备从 USB 断开（无限等待）
  version                               显示版本
  help                                  显示本帮助

Options:
  -s, --serial <SERIAL>   指定设备序列号（多设备连接时必填）
      --slot <SLOT>       仅对指定槽位执行 flash/erase（如 _a 或 _b）
  -v, --debug             详细/调试输出（仅 stderr，不影响协议输出）
  -w, --wipe              擦除用户数据：format userdata + erase metadata +
                          erase md_udc + erase cache（可单独使用，或置于子命令前）
  -h, --help              显示帮助
  -V, --version           显示版本
"#;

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
    let raw: Vec<String> = std::env::args().skip(1).collect();

    // ---------- 解析全局选项 + 位置参数 ----------
    let mut serial: Option<String> = None;
    let mut slot: Option<String> = None;
    let mut debug = false;
    let mut wipe = false;
    let mut help = false;
    let mut version = false;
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
            serial = Some(raw.get(i + 1).cloned().unwrap_or_else(|| missing("-s/--serial", "序列号")));
            i += 2;
        } else if a == "--slot" {
            slot = Some(raw.get(i + 1).cloned().unwrap_or_else(|| missing("--slot", "槽位")));
            i += 2;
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

    if version {
        println!("fastboot-rs 0.1.0");
        return Ok(0);
    }
    if help {
        print!("{HELP}");
        return Ok(0);
    }

    if positionals.is_empty() {
        if wipe {
            let mut fb = connect_fastboot(&serial)?;
            do_wipe(&mut fb, Instant::now())?;
            return Ok(0);
        }
        print!("{HELP}");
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
            print!("{HELP}");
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
        "getvar" | "flash" | "erase" | "format" | "reboot" | "reboot-bootloader"
        | "reboot-recovery" | "reboot-fastboot" | "continue" | "powerdown" | "set-active" | "set_active"
        | "flashing" | "oem" | "delete-logical-partition" | "resize-logical-partition"
        | "create-logical-partition" | "boot" | "stage" | "upload" | "fetch"
        | "wait-for-device" | "wait-for-bootloader" | "wait-for-fastboot" | "wait-for-fastbootd"
        | "wait-for-recovery" | "wait-for-disconnect" => {}
        _ => {
            eprintln!("未知命令: {sub}");
            eprintln!("（使用 --help 查看可用命令）");
            return Ok(2);
        }
    }

    winusb::set_debug(debug);

    // wait-for-* 系列：设备可能尚未出现，先做状态等待（无限，Ctrl-C 中断），再走正常流程。
    // wait-for-disconnect 等设备消失后直接返回，无需连接。
    if sub == "wait-for-disconnect" {
        wait_for_disconnect();
        let start_total = Instant::now();
        let start = Instant::now();
        println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
        println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
        return Ok(0);
    }
    if matches!(
        sub.as_str(),
        "wait-for-device" | "wait-for-bootloader" | "wait-for-fastboot" | "wait-for-fastbootd" | "wait-for-recovery"
    ) {
        wait_for_device_online(&serial);
    }

    let mut fb = connect_fastboot(&serial)?;
    if wipe {
        do_wipe(&mut fb, Instant::now())?;
    }

    let start_total = Instant::now();
    dispatch(&mut fb, sub, rest, &slot, &serial, start_total)?;
    Ok(0)
}

/// 全局选项缺少参数时直接报错退出（无返回值）。
fn missing(flag: &str, what: &str) -> ! {
    eprintln!("Error: {flag} 缺少{what}参数");
    process::exit(2);
}

/// 分发所有需要连接设备的子命令。
fn dispatch(
    fb: &mut FastbootClient,
    sub: &str,
    rest: &[String],
    slot: &Option<String>,
    serial: &Option<String>,
    start_total: Instant,
) -> Result<()> {
    match sub {
        "getvar" => {
            let name = rest.first().ok_or_else(|| anyhow!("getvar 缺少变量名"))?;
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
            let partition = rest.first().ok_or_else(|| anyhow!("erase 缺少分区名"))?;
            let target = apply_slot(partition, slot);
            let start = Instant::now();
            let p = Progress::spinner(&format!("正在擦除 {target}"));
            run_command(fb, &format!("erase:{target}"), start, start_total, true)?;
            p.finish();
        }
        "flash" => {
            let partition = rest.first().ok_or_else(|| anyhow!("flash 缺少分区名"))?;
            let image = rest.get(1).ok_or_else(|| anyhow!("flash 缺少镜像路径"))?;
            let target = apply_slot(partition, slot);
            flash_partition(fb, &target, &PathBuf::from(image.as_str()), start_total)?;
        }
        "format" => {
            let partition = rest.first().ok_or_else(|| anyhow!("format 缺少分区名"))?;
            let target = apply_slot(partition, slot);
            let fs_type = rest.get(1).map(|s| s.as_str());
            let start = Instant::now();
            match fb.format_partition(&target, fs_type) {
                Ok(()) => {
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
                    println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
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
                eprintln!(
                    "警告: 未知重启目标 '{mode}'，设备将按普通重启处理（通常会进入系统）。"
                );
                eprintln!(
                    "      有效目标: bootloader / recovery / fastboot / fastbootd（或留空表示普通重启）。"
                );
            }
            // 进入 fastbootd(fastboot/fastbootd 目标)前：先按官方 fastboot 行为查询
            // is-userspace；若已在 fastbootd 则直接完成，不再发送重启命令。
            if matches!(mode, "fastboot" | "fastbootd") {
                if is_already_fastbootd(fb) {
                    let start_cmd = Instant::now();
                    println!("OKAY [{:6.3}s]", start_cmd.elapsed().as_secs_f64());
                    println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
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
                println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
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
            let slot_name = rest.first().ok_or_else(|| anyhow!("set-active 缺少槽位"))?;
            let start = Instant::now();
            run_command(fb, &format!("set_active:{slot_name}"), start, start_total, true)?;
        }
        "flashing" => {
            let action = rest.first().ok_or_else(|| anyhow!("flashing 缺少动作"))?;
            let dev_cmd = match action.as_str() {
                "unlock" => "flashing unlock",
                "lock" => "flashing lock",
                "unlock_critical" => "flashing unlock_critical",
                "lock_critical" => "flashing lock_critical",
                "get_unlock_ability" => "flashing get_unlock_ability",
                other => bail!(
                    "未知 flashing 动作: {other}（应为 unlock/lock/unlock_critical/lock_critical/get_unlock_ability）"
                ),
            };
            let start = Instant::now();
            run_command(fb, dev_cmd, start, start_total, true)?;
        }
        "oem" => {
            if rest.is_empty() {
                bail!("oem 缺少命令");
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
            let partition =
                rest.first().ok_or_else(|| anyhow!("delete-logical-partition 缺少分区名"))?;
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
            let partition =
                rest.first().ok_or_else(|| anyhow!("resize-logical-partition 缺少分区名"))?;
            let size_str =
                rest.get(1).ok_or_else(|| anyhow!("resize-logical-partition 缺少大小"))?;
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
            let partition =
                rest.first().ok_or_else(|| anyhow!("create-logical-partition 缺少分区名"))?;
            let size_str =
                rest.get(1).ok_or_else(|| anyhow!("create-logical-partition 缺少大小"))?;
            let size = parse_size(size_str)?;
            let target = apply_slot(partition, slot);
            let start = Instant::now();
            match fb.create_logical_partition(&target, size) {
                Ok(()) => {
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
                    println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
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
            let kernel = rest.first().ok_or_else(|| anyhow!("boot 缺少内核镜像路径"))?;
            let ramdisk = rest.get(1).map(|s| s.as_str());
            let kdata = fs::read(kernel).map_err(|e| anyhow!("读取内核镜像失败: {e}"))?;
            let start = Instant::now();
            match fb.boot(&kdata, ramdisk.map(|p| fs::read(p).map_err(|e| anyhow!("读取 ramdisk 失败: {e}"))).transpose()?.as_deref()) {
                Ok(()) => {
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
                    println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
                }
                Err(e) => {
                    eprintln!("FAILED (remote: '{e}')");
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        // 把数据下载到设备 buffer（不 flash、不 boot）。用于需要手动后续操作的场景。
        "stage" => {
            let file = rest.first().ok_or_else(|| anyhow!("stage 缺少文件路径"))?;
            let data = fs::read(file).map_err(|e| anyhow!("读取文件失败: {e}"))?;
            let start = Instant::now();
            match fb.download(&data, None) {
                Ok(()) => {
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
                    println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
                }
                Err(e) => {
                    eprintln!("FAILED (remote: '{e}')");
                    eprintln!("fastboot: error: Command failed");
                    process::exit(1);
                }
            }
        }
        // 读取分区内容到文件（upload/fetch 别名）。
        "upload" | "fetch" => {
            let partition = rest.first().ok_or_else(|| anyhow!("{sub} 缺少分区名"))?;
            let target = apply_slot(partition, slot);
            let out_file = rest
                .get(1)
                .map(|s| PathBuf::from(s.as_str()))
                .unwrap_or_else(|| PathBuf::from(format!("{target}.img")));
            let start = Instant::now();
            match fb.upload(&target) {
                Ok(data) => {
                    if let Err(e) = fs::write(&out_file, &data) {
                        eprintln!("FAILED (本地写入 {out_file:?}: {e})");
                        process::exit(1);
                    }
                    println!("Uploaded {target} ({} bytes) to {out_file:?}",
                        data.len());
                    println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
                    println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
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
        "wait-for-device" | "wait-for-bootloader" | "wait-for-fastboot"
        | "wait-for-fastbootd" | "wait-for-recovery" => {
            let start = Instant::now();
            println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
            println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
        }
        // wait-for-disconnect 已在 run() 中单独处理（等设备消失后返回），此处不可达。
        "wait-for-disconnect" => {} 
        _ => {
            eprintln!("未知命令: {sub}");
            eprintln!("（使用 --help 查看可用命令）");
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
    println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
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
    println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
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
    if !winusb::is_debug() {
        return;
    }
    if is_already_fastbootd(fb) {
        return; // 已在 fastbootd 模式，reboot-fastboot 会原地重启 fastbootd
    }
    // 已在 bootloader：发送 reboot-fastboot 后设备应切换为 fastbootd(18D1:4EE0) 并重新枚举，
    // 工具随后轮询等待其重新出现。
    eprintln!("提示: 当前为 bootloader 模式(is-userspace:no)，即将发送 `reboot-fastboot`。");
    eprintln!("      设备应切换为 userspace fastbootd(18D1:4EE0) 并重新枚举，工具将等待其出现。");
    eprintln!("      若设备实际进了 Android 系统（未切换为 fastbootd），请改用");
    eprintln!("      `adb reboot fastboot`（在 Android 系统内执行）进入 fastbootd。");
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
    eprintln!("< waiting for any device >");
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
            let changed = orig.is_some_and(|(ov, op)| {
                cands.iter().any(|(v, p)| !(*v == ov && *p == op))
            });
            (present_any, changed)
        } else {
            // bootloader 目标：设备以相同 VID/PID 重枚举，用完整枚举 + serial 精确匹配
            // （轻量候选无 serial，无法区分"残留"与"重枚举后重新出现"）。
            let present = match FastbootClient::enumerate() {
                Ok(devs) => match serial {
                    Some(s) => devs.iter().any(|d| d.serial_number.as_deref() == Some(s.as_str())),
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
                eprintln!("设备已就绪");
                return;
            }
            // 出现了设备但 PID 与原设备一致（设备已重连却仍是 bootloader / 未切到 fastbootd）。
            // 仅在确实经历过「断开→重连」后才记录，排除初始残留状态。
            if is_fb_target && saw_absent {
                came_back_as_orig = true;
            }
            // bootloader 目标：设备以相同 VID/PID 重枚举，需先见过断开（排除残留 bootloader）
            // 或已等待较久（兼容重启后 USB 不主动断开的设备）。
            if !is_fb_target
                && (saw_absent || start.elapsed() > std::time::Duration::from_secs(8))
            {
                eprintln!("设备已就绪");
                return;
            }
        } else {
            saw_absent = true;
        }
        // fastboot 目标：设备重启后未切换成 fastbootd（仍是原 bootloader PID）。提示一次后
        // 继续无限等待——用户可在设备真正进入 fastbootd 或重连时自动识别并继续。
        if is_fb_target && came_back_as_orig && !hint_printed {
            hint_printed = true;
            eprintln!("设备已重启，但回到的是 bootloader(原 PID)，未进入 fastbootd(18D1:4EE0)。");
            eprintln!("本机 bootloader 不支持从 fastboot 协议直接切换至 userspace fastbootd；");
            eprintln!("若要进入 fastbootd，请先让设备进入 Android，再用 `adb reboot fastboot`。");
            eprintln!("（继续等待——若设备已进入 fastbootd 或已重连，将自动识别并继续。）");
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
    // 总字节数：sparse 镜像用展开后的原始大小，原始镜像用文件长度；进度条据此显示百分比/速度。
    let total = compute_flash_total(&data);
    let p = Progress::new(&format!("正在刷写 {partition}"), total);
    let start_cmd = Instant::now();
    match fb.flash(partition, &data, Some(p.counter())) {
        Ok(()) => {
            p.finish();
            println!("OKAY [{:6.3}s]", start_cmd.elapsed().as_secs_f64());
            println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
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
    match crate::sparse::SparseImage::parse(image_data) {
        Ok(img) => img.expanded_size(),
        Err(_) => image_data.len() as u64,
    }
}

/// 擦除用户数据分区，等价原生 fastboot 的 -w：
/// format userdata + erase metadata + erase md_udc + erase cache。
/// 任一步 FAIL 则整体退出码 1。
fn do_wipe(fb: &mut FastbootClient, start_total: Instant) -> Result<()> {
    let mut failed = false;

    // 1) format userdata（生成最小 ext4 镜像并刷写）
    let start = Instant::now();
    match fb.format_partition("userdata", None) {
        Ok(()) => {
            println!("OKAY [{:6.3}s]", start.elapsed().as_secs_f64());
            println!("Finished. Total time: {:.3}s", start_total.elapsed().as_secs_f64());
        }
        Err(e) => {
            eprintln!("FAILED (remote: '{e}')");
            eprintln!("fastboot: error: Command failed");
            failed = true;
        }
    }

    // 2) erase metadata / md_udc / cache（擦除类但由 -w 自行汇总失败，不当场退出）
    for p in ["metadata", "md_udc", "cache"] {
        let start = Instant::now();
        let sp = Progress::spinner(&format!("正在擦除 {p}"));
        match run_command(fb, &format!("erase:{p}"), start, start_total, false)? {
            CmdOutcome::Okay => {}
            // 分区不存在（如本机 MTK 设备无 cache 分区）时，与原生 fastboot 一致：
            // 提示但不计入致命失败（官方会打印 "partition not found" 后继续）。
            CmdOutcome::Fail(Some(msg))
                if msg.contains("doesn't exist")
                    || msg.contains("not found")
                    || msg.contains("Partition table") =>
            {
                eprintln!("警告: 分区 '{p}' 不存在，跳过（{msg}）");
            }
            CmdOutcome::Fail(_) => {
                failed = true;
            }
        }
        sp.finish();
    }

    if failed {
        process::exit(1);
    }
    Ok(())
}

/// 将槽位后缀合并进分区名（如 slot=_a, partition=boot -> boot_a）。
fn apply_slot(partition: &str, slot: &Option<String>) -> String {
    match slot {
        Some(s) if !s.is_empty() => {
            let s = s.trim_start_matches('_');
            if partition.ends_with("_a") || partition.ends_with("_b") {
                partition.to_string()
            } else {
                format!("{partition}_{s}")
            }
        }
        _ => partition.to_string(),
    }
}

/// 将 reboot 模式映射为设备命令。
/// 注意：本机 MediaTek LK bootloader 按 `reboot-<mode>`（连字符）解析 reboot 子命令，
/// 与 boardswarm/wuxign 两个 Rust 实现一致；AOSP 官方主机端对 recovery 用 `reboot:recovery`
/// （冒号），但本机 LK 不识别该形式（实测 `reboot recovery` 无反应），故统一用连字符。
/// - bootloader -> "reboot-bootloader"（已验证可用）
/// - recovery   -> "reboot-recovery"（冒号形式本机无效，改连字符）
/// - fastboot   -> "reboot-fastboot"（官方抓包确认）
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
    v.map_err(|_| anyhow!("分区大小必须是数字（字节，支持 0x 十六进制）: {s}"))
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
        eprintln!("未找到 Fastboot 设备");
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
    eprintln!("< waiting for any device >");
    loop {
        let present = match FastbootClient::enumerate() {
            Ok(devs) => match serial {
                Some(s) => devs.iter().any(|d| d.serial_number.as_deref() == Some(s.as_str())),
                None => !devs.is_empty(),
            },
            Err(_) => false,
        };
        if present {
            eprintln!("设备已就绪");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

/// 等待设备从 USB 断开（无限等待，Ctrl-C 中断），用于 `wait-for-disconnect`。
fn wait_for_disconnect() {
    eprintln!("< waiting for any device >");
    loop {
        let present = match FastbootClient::enumerate() {
            Ok(devs) => !devs.is_empty(),
            Err(_) => false,
        };
        if !present {
            eprintln!("设备已断开");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

/// 连接 Fastboot 设备，支持按序列号筛选（Windows / WinUSB 后端）。
/// 设备枚举/接口可能在重启或插拔瞬间暂时不可见，故整体重试数次以平滑抖动。
fn connect_fastboot(serial: &Option<String>) -> Result<FastbootClient> {
    let mut last_err = String::from("未找到 Fastboot 设备（请确认设备已通过 USB 连接并处于 Fastboot 模式）");
    for attempt in 0..4 {
        match try_connect_once(serial) {
            Ok(c) => return Ok(c),
            Err(e) => {
                last_err = e.to_string();
                // 多设备问题（需 -s 指定）重试无解，立即结束避免重复打印设备列表
                if last_err.contains("多个 Fastboot 设备") {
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
    let devices = FastbootClient::enumerate()?;

    let info = if let Some(serial) = serial {
        devices
            .into_iter()
            .find(|d| d.serial_number.as_deref() == Some(serial.as_str()))
            .ok_or_else(|| anyhow!("未找到序列号为 '{serial}' 的 Fastboot 设备"))?
    } else if devices.is_empty() {
        bail!("未找到 Fastboot 设备（请确认设备已通过 USB 连接并处于 Fastboot 模式）")
    } else if devices.len() > 1 {
        eprintln!("发现多个 Fastboot 设备:");
        for d in &devices {
            eprintln!("  {}", d.serial_number.clone().unwrap_or_default());
        }
        bail!("多个 Fastboot 设备，请使用 -s <序列号> 指定要连接的设备")
    } else {
        devices.into_iter().next().unwrap()
    };

    FastbootClient::connect(&info)
}
