# fastboot-rs

**纯 Rust 实现的 Windows / Linux / macOS fastboot —— Windows 原生 WinUSB、Linux/macOS 使用 nusb，单文件。**

[![CI](https://github.com/WUNELEZI1/fastboot-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/WUNELEZI1/fastboot-rs/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-nightly-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-Windows%20x86%20%7C%20x64%20%C2%B7%20Linux%20%C2%B7%20macOS-blue.svg)](#环境要求)
[![License](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)
[![Dependencies](https://img.shields.io/badge/dependencies-fs_toolkit%20%2B%20nusb-blue.svg)](#依赖)
[![Tests](https://img.shields.io/badge/tests-22%20passing-success.svg)](#测试)

**语言：** [English](README.md) · 简体中文 · [Русский](README.ru.md)

---

## 为什么选择 fastboot-rs

官方 `fastboot` 以 platform-tools 二进制形式分发。`fastboot-rs` 是可直接替换的实现，
**命令、选项、帮助文本和输出格式与官方逐字一致**——包括第 51 列对齐和
`FAILED (remote: '...')` 文案——同时：

- **单文件**：约 **458 KB**（官方 android-tools-fastboot 34.0.4 约 494 KB）。
- **Windows 无第三方 registry crate，全平台可离线**：Win32 调用在 `src/winapi.rs` 中手写声明
  （`extern "system"`）；文件系统/镜像编解码来自同级的共享
  [fs_toolkit-rs](https://github.com/WUNELEZI1/fs_toolkit-rs)；Linux/macOS 另用 vendored 的
  `nusb`。准备好 `../fs_toolkit-rs` 与 `vendor/` 后即可完全离线构建。
- **薄刷写层**：Win32 FFI、CLI 解析、错误层、fastboot 协议、slot/镜像编排、boot 镜像组装、
  TCP/UDP 传输都在本仓库内。

## 命令

与官方 `fastboot --help` 对齐：

```
flashing:      update ZIP | flashall | flash PARTITION [FILENAME]
basics:        devices [-l] | getvar NAME | reboot [bootloader]
locking:       flashing lock|unlock|lock_critical|unlock_critical|get_unlock_ability
advanced:      erase | format[:FS_TYPE[:SIZE]] | set_active | oem | gsi wipe|disable
               wipe-super | create/delete/resize-logical-partition | snapshot-update
               fetch PARTITION OUT_FILE
boot image:    boot KERNEL [RAMDISK [SECOND]] | flash:raw PARTITION KERNEL [...]
Android Things: stage IN_FILE | get_staged OUT_FILE
```

选项：`-w` / `-s SERIAL` / `-s tcp:HOST[:PORT]` / `-S SIZE[K|M|G]` / `--force` /
`--slot all|other` / `--set-active[=SLOT]` / `--skip-secondary` / `--skip-reboot` /
`--disable-verity` / `--disable-verification` / `--fs-options` / `--unbuffered` /
`--verbose,-v` / `--version` / `--help`，以及 boot 镜像相关：
`--dtb / --cmdline / --base / --kernel-offset / --ramdisk-offset / --tags-offset /
--dtb-offset / --page-size / --header-version / --os-version / --os-patch-level`。

`--help` 输出与官方**逐字相同**（已用 `diff` 验证）。

## 行为对齐

| 场景 | 行为 |
| --- | --- |
| 无设备时执行设备命令 | 打印 `< waiting for any device >` 并持续等待（Ctrl-C 中断） |
| `devices` 无设备 | 静默，退出码 0 |
| 刷写输出 | `Sending 'boot' (4096 KB)` → 第 51 列 `OKAY [  0.123s]` → `Writing 'boot'` → `Finished. Total time: 0.579s` |
| 失败输出 | `FAILED (remote: '...')` + `fastboot: error: Command failed` |
| 未知状态码 | `FAILED (Device sent unknown status code: MORE)`（无 `remote:` 包装） |
| `boot` | 主机侧按 mkbootimg 语义打包后发送 `boot:<size>:0:0` |
| `reboot` / `reboot-*` / `continue` | 打印步骤标签并等待响应，`FAILED` 或连接断开时退出码 1（AOSP `RawCommand`） |
| `update ZIP` | 对齐 AOSP：`android-info.txt` 需求检查、激活槽位、取消快照合并、固定镜像顺序、`super_empty.img` → `update-super`（fastbootd）；缺省使用 `update.zip` |
| `format[:FS[:SIZE]]` | 设备端 format；不支持时回退为自研最小 ext4/f2fs 镜像 |
| `-s tcp:HOST[:PORT]` / `-s udp:HOST[:PORT]` | TCP 交换裸 `FB01` 初始化消息；UDP 实现 AOSP 的查询/初始化/重传协议 |

## 快速开始

```bat
fastboot-rs.exe devices
fastboot-rs.exe flash boot boot.img
fastboot-rs.exe -s tcp:127.0.0.1:5554 getvar product
fastboot-rs.exe --slot all flash system system.img
```

## 架构

| 模块 | 职责 |
| --- | --- |
| `src/main.rs` | 程序入口、手写 CLI 解析与顶层路由 |
| `src/commands.rs` | 各子命令分派及高层流程（`flashall`、`update`、`-w`） |
| `src/flash.rs` | 刷写原语、slot/分区解析、`parse_size`、vbmeta 标志位修补 |
| `src/device.rs` | 设备枚举与连接（USB、`tcp:`/`udp:` 规格） |
| `src/boot_image.rs` | `flash:raw` 的 boot 镜像组装与 OS 版本/补丁字段编码 |
| `src/ui.rs` | 与 AOSP 一致的输出辅助（第 51 列状态、`FAILED` 格式） |
| `src/winapi.rs` | 自写 Win32 FFI（SetupAPI / WinUSB / kernel32），含编译期布局断言 |
| `src/usb/` | Windows WinUSB / `androidusb.sys` 后端与 Linux/macOS `nusb` 后端（FF/42/03 接口识别） |
| `src/fastboot_tcp.rs` | Fastboot over TCP：裸 `FB01` 握手 + 8 字节大端长度帧 |
| `fs-toolkit` 依赖 | 同级共享 [fs_toolkit-rs](https://github.com/WUNELEZI1/fs_toolkit-rs)：sparse、bootimg、最小 ext4/f2fs、zip/deflate、AVB、`android-info.txt` |

## 构建

```bash
export RUSTUP_HOME=<workdir>/.rustup CARGO_HOME=<workdir>/.cargo

# Windows 正式发布（MSVC，无需 MinGW 工具链）
cargo +nightly build --release --target x86_64-pc-windows-msvc
cargo +nightly build --release --target i686-pc-windows-msvc

# Linux / macOS 正式发布（nusb USB 后端）
cargo +nightly build --release

# GNU 目标，仅用于在 Linux 下通过 wine 跑测试
cargo +nightly build --release --target x86_64-pc-windows-gnu   # 64 位
cargo +nightly build --release --target i686-pc-windows-gnu     # 32 位
```

产物只导入系统 DLL：`kernel32`、`setupapi`、`winusb`、`cfgmgr32`、`ws2_32`。

### 依赖

`fs-toolkit` 来自同级 `../fs_toolkit-rs`。Windows 无其他第三方 crate；Linux/macOS 另用
`nusb` 及其 vendored 传递依赖（无需 C 库），离线构建时全部就绪。

### release 配置

```toml
[profile.release]
opt-level = "s"     # 458 KB；"z" 为 437 KB，"-3" 约 601 KB
lto = "fat"
codegen-units = 1
panic = "abort"
strip = "symbols"
```

## 测试

```bash
cargo +nightly fmt --all -- --check
cargo +nightly clippy --target x86_64-pc-windows-gnu --all-targets --offline -- -D warnings
cargo +nightly test   --target x86_64-unknown-linux-gnu --offline   # 22 个用例（单测 + TCP/update/UDP e2e）
```

`tests/parity/` 以官方二进制为基准，使用严格实现官方长度帧的最小 fastboot 服务端：

```bash
python3 tests/parity/parity.py \
    --ref  /path/to/platform-tools/fastboot \
    --ours target/x86_64-pc-windows-gnu/release/fastboot-rs.exe \
    --wine wine
```

它要求 CLI 文本逐字相同，并要求**有副作用的设备动作**（`download`、`flash`、`erase`、
`boot`、`set_active`、`reboot`、逻辑分区等）在顺序、内容和次数上一致。
当前结果：**22/22 通过**，其中 2 项标记 `XFAIL`（预期差异见下）。

真实固件测试使用 QEMU + U-Boot（TCP fastboot）；在该固件上 9 个 `getvar` 变量输出逐字节一致。

CI（`.github/workflows/ci.yml`）包含：Linux 格式/静态检查/单测（`check`）、Windows 原生测试
（`windows-test`，含 `tests/tcp_e2e.rs`——用进程内假 bootloader 驱动真实 `tcp:` 传输）、
Windows x64/x86 构建，以及 U-Boot e2e 任务（`u-boot-e2e`）：`scripts/uboot-e2e.py` 在 QEMU
`virt` 下启动启用 `TCP_FUNCTION_FASTBOOT` 的 U-Boot，再用 Wine 运行
`fastboot-rs.exe -s tcp:127.0.0.1:<port>` 校验 `getvar` 与 `continue`。tag 触发的发布仍由
`release.yml` 负责，只做构建与发布。

## 环境要求

- Windows 10/11（x86/x64）、Linux 或 macOS。
- Windows：fastboot 接口需绑定 WinUSB（原生高速通道），无外部 DLL 依赖。
- Linux：需要 `/dev/bus/usb` 权限（例如 udev 规则 `SUBSYSTEM=="usb", MODE="0660", GROUP="plugdev"`）；macOS 无需额外 USB 权限。
- 处于 fastboot 模式的设备，或 TCP/UDP fastboot 端点（`-s tcp:HOST[:PORT]` / `-s udp:HOST[:PORT]`）。

## 已知边界

- `format` 写本地生成的最小文件系统前缀；官方调用 platform-tools 的 `mke2fs` /
  `make_f2fs`。设备侧动作等价（download + flash），但 download 尺寸不同（`XFAIL`）。
- `--slot all` / `--slot other` 不重复查询 `slot-count` / `has-slot`，动作序列与官方一致。

## 许可证

MIT —— 见 [LICENSE](LICENSE)。
