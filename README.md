# fastboot-rs

> 一个用 **纯 Rust** 编写的 Windows 平台 Fastboot 协议命令行工具 —— **单文件、零外部 DLL、体积约 234 KB**。

`fastboot-rs` 旨在替代 Android 平台工具包里的 `fastboot.exe`：不依赖任何第三方动态库（USB 传输直接使用系统自带的 WinUSB / `androidusb.sys`），仅依赖 `anyhow` 与 `windows-sys`，发布产物是一个可直接拷贝运行的 `.exe`。

## 特性

- **Windows 专用，仅 64 位**：通过 `.cargo/config.toml` 锁定 `x86_64-pc-windows-msvc`。
- **单文件零 DLL**：USB 后端完全基于系统驱动实现，运行时不需要 `libusb`、`AdbWinApi.dll` 等任何外部文件。
- **极简依赖**：编译期仅生成对系统 DLL（`setupapi.dll` / `winusb.dll` / `kernel32.dll` 等）的导入表，无静态链接负担。
- **自实现文件系统与镜像处理**：纯 Rust 生成最小 ext4 / f2fs 镜像（用于 `format`），以及 Android sparse 镜像解析（用于 `flash`），无需 `mke2fs` / `make_f2fs`。
- **协议输出与原生 fastboot 对齐**：`(bootloader) ...`、`OKAY [  X.XXXs]`、`FAILED (remote: '...')`、`Finished. Total time: X.XXXs` 等格式一致。

## 构建

需要 Rust 工具链（建议 1.80 及以上）。仓库已锁定目标三元组，直接：

```bash
cargo build --release
```

产物位于：

```
target/x86_64-pc-windows-msvc/release/fastboot-rs.exe   # 约 234 KB，单文件
```

> 注意：从 `target/` 目录内直接运行 `exe` 可能被 Windows Defender 拦截（`Permission denied`）。建议将其复制到任意其它目录（例如桌面或 `C:\tools\`）后再运行。

## 用法

```bash
fastboot-rs [全局选项] <命令> [参数]
```

### 全局选项

| 选项 | 说明 |
| --- | --- |
| `-s, --serial <serial>` | 指定目标设备序列号 |
| `--slot <slot>` | 指定 A/B 槽位（如 `_a` / `_b`） |
| `-v, --debug` | 向 stderr 输出诊断信息（不影响 stdout 的协议输出） |
| `-w, --wipe` | wipe 后刷入：`format userdata` + `erase metadata` / `md_udc` / `cache` |
| `-h, --help` | 显示帮助 |
| `-V, --version` | 显示版本 |

### 命令集

| 命令 | 说明 |
| --- | --- |
| `devices [-l]` | 列出 Fastboot 设备（含序列号） |
| `getvar <name>` | 读取设备变量（如 `version`、`product`、`max-download-size`） |
| `flash <part> <img>` | 刷写分区，自动识别 sparse 镜像 |
| `erase <part>` | 擦除分区 |
| `format <part> [type]` | 格式化分区，`type` 支持 `ext4` / `ext3` / `ext2` / `f2fs` |
| `reboot [mode]` | 重启；`mode` 可为 `bootloader` / `recovery` / `fastboot` |
| `reboot-bootloader` | 重启到 Bootloader（传统别名） |
| `continue` | 退出 Fastboot，继续正常启动 |
| `powerdown` | 关机 |
| `set-active <slot>` | 设置活动槽位 |
| `flashing <action>` | `unlock` / `lock` / `unlock_critical` / `lock_critical` / `get_unlock_ability` |
| `oem <cmd>` | 执行 OEM 命令 |
| `delete-logical-partition <part>` | 删除动态逻辑分区 |
| `resize-logical-partition <part> <size>` | 调整逻辑分区大小（`size` 支持 `0x` 十六进制） |
| `version` / `help` | 版本 / 帮助 |

## 架构简述

| 模块 | 职责 |
| --- | --- |
| `src/winusb.rs` | 纯同步 Windows USB 后端：SetupAPI 设备枚举 + WinUSB / `androidusb.sys` 端点发现与传输 |
| `src/main.rs` | 手写 CLI 解析器与命令分发（不依赖 `clap`），与原生 fastboot 输出格式对齐 |
| `src/ext4.rs` / `src/f2fs.rs` | 纯 Rust 生成最小 ext4 / f2fs 镜像，供 `format` 使用 |
| `src/sparse.rs` | Android sparse 镜像解析，供 `flash` 使用 |

整个工程为 **纯同步、无异步运行时**（fastboot 协议严格顺序请求/响应），公共方法均为 `&mut self`，无 `Arc<Mutex>` 开销。

## 注意事项 / 已知限制

- 仅支持 **Windows**；目标设备需处于 Fastboot 模式。
- 锁定的 bootloader 对部分 `getvar`（如 `serialno`、`all`）会返回 `FAIL "Command not allowed"`——这是设备行为，工具已做**软失败**处理（仅打印 `FAILED`，退出码 0，不当作崩溃）。
- 离线命令（`reboot` / `continue` / `powerdown`）发送后设备会主动断开，属正常；工具会尽力读取一次 `OKAY` 确认提交。
- 当前**未实现**压缩镜像（`.gz` / `.br` / `.lz4`）刷写；sparse 镜像已支持。

## 真机验证 / 故障排查

以下以测试设备（联发科 `k69v1_64_k419`，bootloader `0E8D:201C`、fastbootd `18D1:4EE0`）的实测行为为例，供排查参考；不同厂商/设备的模式切换与 PID 可能不同。

### `reboot fastboot` 进入 userspace fastbootd

原生 `fastboot` 用 libusb 走 `DIGCF_ALLCLASSES` 全接口枚举，因此能识别重枚举后的 fastbootd（`18D1:4EE0`）；本工具对齐了这一行为，枚举为双路（`ANDROID_USB_CLASS_ID` + 全接口），按 `(VID,PID,序列号)` 去重。

验证步骤：

```bash
# 1. 先在 bootloader 模式确认设备
cargo run -- devices
#    期望看到 0E8D:201C 及其序列号

# 2. 切换到 fastbootd
cargo run -- --debug reboot fastboot
#    期望：OKAY -> "< waiting for any device >" -> 设备已就绪
#    （USB 重枚举约需 20 秒，请耐心等待）

# 3. 确认已进入 fastbootd
cargo run -- devices
#    期望看到 18D1:4EE0（is-userspace:yes）
```

### 若 `reboot fastboot` 超时（`（超时：设备未以 Fastboot 模式重新出现）`）

工具会在末尾打印 `[诊断]` 候选 VID/PID，据此区分两类问题：

- **诊断列表里有 `18D1:4EE0`（或本设备的 fastbootd PID）但没判就绪** → 是就绪判定逻辑问题，请把完整输出反馈。
- **诊断列表里没有任何 fastbootd PID** → 重枚举根本没发生，与工具无关（多为设备/USB 瞬态或驱动问题）。建议：
  - 在 Android 系统内执行 `adb reboot fastboot` 直接进入 fastbootd；
  - 或用官方 `fastboot reboot fastboot` 确认设备本身支持该切换，再回来测 `devices`。

### 构建与运行环境

- 需要 **Visual Studio 构建工具（含 MSVC 链接器）** 才能产出 `.exe`；仅类型检查可用 `cargo check`（无需链接器）。
- 从 `target/` 目录内直接运行可能被 Windows Defender 拦截（`Permission denied`），请复制到其它目录（如桌面或 `C:\tools\`）后再运行。

## License

见 [LICENSE](LICENSE)。
