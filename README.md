# fastboot-rs

> 一个用 **纯 Rust** 编写的跨平台 Fastboot 协议命令行工具 —— Windows 单文件零 DLL（约 234 KB），Linux/macOS 基于 vendored libusb 静态链接（运行时同样零外部库）。

`fastboot-rs` 旨在替代 Android 平台工具包里的 `fastboot`。USB 后端按平台选择：Windows 直接使用系统自带的 WinUSB / `androidusb.sys`（零 DLL）；Linux/macOS 使用静态编译的 libusb（`rusb` vendored），运行时同样不需要外部动态库。错误层与 CLI 解析均为自实现，镜像处理能力来自零第三方依赖的 `fs-toolkit`。

## 特性

- **跨平台**：Windows（x86_64 / i686，WinUSB/androidusb.sys）与 Linux/macOS（rusb + 静态 libusb）共用同一套 Fastboot 协议层。
- **单文件零外部库**：Windows 只导入系统 DLL；Linux/macOS 的 libusb 以 vendored 方式静态链接，运行时无需 `libusb.so`/`AdbWinApi.dll` 等外部文件。
- **极简依赖**：除平台 USB 绑定外，仅依赖零第三方依赖的 `fs-toolkit`（离线镜像）与 `rusb`（非 Windows USB）。
- **自实现文件系统与镜像处理**：纯 Rust 生成最小 ext4 / f2fs 镜像（用于 `format`），以及 Android sparse 镜像解析（用于 `flash`），无需 `mke2fs` / `make_f2fs`。
- **离线镜像工具（`image` 命令族）**：刷机前可在主机侧探测/遍历 ext4/f2fs/erofs、展开 sparse、解析 boot/super/gpt/payload 镜像；该命令族跨平台可用（Linux/macOS 亦可），无需连接设备。底层复用零依赖的 `fs-toolkit`。
- **协议输出与原生 fastboot 对齐**：`(bootloader) ...`、`OKAY [  X.XXXs]`、`FAILED (remote: '...')`、`Finished. Total time: X.XXXs` 等格式一致。

## 构建

需要 Rust 工具链（建议 nightly / edition 2024）。仓库默认目标为 Windows x86_64：

```bash
cargo build --release
# 32 位 Windows
cargo build --release --target i686-pc-windows-msvc
# Linux / macOS
cargo build --release --target x86_64-unknown-linux-gnu
cargo build --release --target aarch64-apple-darwin
```

产物位于 `target/<target>/release/fastboot-rs[.exe]`。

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
| `flash <part> [img]` | 刷写分区，自动识别 sparse 镜像；省略 `img` 时回退为 `<img_dir>/<part>.img` |
| `erase <part>` | 擦除分区 |
| `format <part> [type]` | 格式化分区，`type` 支持 `ext4` / `ext3` / `ext2` / `f2fs` |
| `boot <kernel> [ramdisk]` | 下载内核（及可选 ramdisk）到设备并启动（不刷写） |
| `stage <file>` / `append <file>` | 下载数据到设备 buffer |
| `get_staged <out>` | 从设备 buffer 读回数据保存到文件 |
| `upload <part> <out>` / `fetch` | 读取分区内容保存到文件 |
| `reboot [mode]` | 重启；`mode` 可为 `bootloader` / `recovery` / `fastboot` |
| `reboot-bootloader` | 重启到 Bootloader（传统别名） |
| `continue` | 退出 Fastboot，继续正常启动 |
| `powerdown` | 关机 |
| `set-active <slot>` | 设置活动槽位 |
| `flashing <action>` | `unlock` / `lock` / `unlock_critical` / `lock_critical` / `get_unlock_ability` |
| `oem <cmd>` | 执行 OEM 命令（含 `oem device-info`） |
| `create-logical-partition <part> <size>` | 创建动态逻辑分区 |
| `delete-logical-partition <part>` | 删除动态逻辑分区 |
| `resize-logical-partition <part> <size>` | 调整逻辑分区大小（`size` 支持 `0x` 十六进制） |
| `update-super [super.img]` | 下载并刷写 super 镜像（含 `-w` 擦除） |
| `gsi <wipe\|flash\|img>` | GSI 安装（fastbootd） |
| `snapshot-update <merge\|cancel>` | 快照更新合并 / 取消 |
| `signature <part> <file>` | 写入分区签名 |
| `wait-for-device` 等 | `wait-for-device/bootloader/fastboot/fastbootd/recovery/disconnect` |
| `flashall` | 刷写整包镜像目录（`--img-dir`） |
| `version` / `help` | 版本 / 帮助 |

### 离线镜像工具（`image` 命令族）

无需连接设备，可跨平台运行。详见 `fastboot-rs image --help`。

| 命令 | 说明 |
| --- | --- |
| `image detect <file>` | 探测镜像类型（ext4 / f2fs / erofs / sparse） |
| `image info <file>` | 镜像概览：类型、大小、文件系统条目统计；sparse 显示 chunk/CRC 信息 |
| `image list <file> [path]` | 列出文件系统目录内容 |
| `image read <file> <path> [-o <out>]` | 读取文件内容（默认输出到 stdout） |
| `image extract <file> [-d <dir>]` | 全量提取文件系统到目录（含路径穿越防护） |
| `image sparse-info <file>` | sparse 镜像 chunk 统计与 CRC 校验 |
| `image sparse-unpack <file> -o <out>` | 将 sparse 展开为原始线性镜像 |
| `image boot-info <file>` | boot / recovery 镜像头部信息（v0–v4） |
| `image boot-unpack <file> [-d <dir>]` | 解包 boot 镜像 |
| `image super-info <file>` | super 动态分区逻辑表 |
| `image gpt-dump <file>` | 列出 GPT 分区表 |
| `image payload-info <file>` | OTA payload.bin 清单概览 |
| `image payload-list <file>` | 列出 payload 内分区 |
| `image payload-extract <file> -p <part> -o <out>` | 提取 payload 内分区镜像（支持 OTA zip） |

## 架构简述

| 模块 | 职责 |
| --- | --- |
| `src/usb/mod.rs` | USB 后端模块根：平台分发、共享常量、调试开关 |
| `src/usb/enumerate.rs` | （Windows）SetupAPI 设备枚举与序列号读取（hub 描述符 → 设备树 → 协议层三级回退） |
| `src/usb/libusb_backend.rs` | （Linux/macOS）libusb 设备枚举、bulk 读写、ZLP、内核驱动剥离 |
| `src/usb/transport.rs` | 跨平台 Fastboot 协议与刷写；底层原语按平台走 WinUSB 或 libusb |
| `src/usb/macros.rs` | `debug!` 调试输出宏 |
| `src/main.rs` | 手写 CLI 解析器与命令分发（不依赖 `clap`），与原生 fastboot 输出格式对齐 |
| `src/ext4.rs` / `src/f2fs.rs` | 纯 Rust 生成最小 ext4 / f2fs 镜像，供 `format` 使用 |
| `src/sparse.rs` | Android sparse 镜像解析，供 `flash` 使用 |
| `src/imagetool.rs` | 离线镜像工具族：基于 `fs-toolkit` 的探测/遍历/sparse 展开/boot/super/gpt/payload 解析 |
| `src/usb/transport.rs::windows_connect` | （Windows）WinUSB/androidusb.sys 连接实现（三条打开回退链） |

设备通信部分为 **纯同步、无异步运行时**（fastboot 协议严格顺序请求/响应），公共方法均为 `&mut self`，无 `Arc<Mutex>` 开销。

### 开发与验证

工具链使用 nightly（edition 2024）。USB 后端按平台条件编译，因此在 Linux/macOS 上也能跑完整的格式检查与测试：

```bash
# 跨平台逻辑与单测（Linux 示例）
cargo +nightly fmt --all -- --check
cargo +nightly clippy --target x86_64-unknown-linux-gnu --all-targets -- -D warnings
cargo +nightly test --target x86_64-unknown-linux-gnu
# 核心交付平台（Windows）编译检查
cargo +nightly check --target x86_64-pc-windows-msvc
```

## Linux / macOS 权限配置

### Linux udev 规则

普通用户默认无权访问 USB 设备。安装规则后重新插拔设备即可（无需 root）：

```bash
# /etc/udev/rules.d/51-android.rules
SUBSYSTEM=="usb", ATTR{idVendor}=="18d1", MODE="0666", GROUP="plugdev"  # Google / fastbootd
SUBSYSTEM=="usb", ATTR{idVendor}=="0e8d", MODE="0666", GROUP="plugdev"  # MediaTek
SUBSYSTEM=="usb", ATTR{idVendor}=="05c6", MODE="0666", GROUP="plugdev"  # Qualcomm
# 按需追加你设备的 VID；也可用通配覆盖全部：
# SUBSYSTEM=="usb", MODE="0666"

sudo udevadm control --reload-rules && sudo udevadm trigger
```

验证：`fastboot-rs devices` 应列出设备序列号。若报 `初始化 libusb 失败`，先确认 libusb 可用并检查权限。

### macOS

无需额外驱动或 udev 规则，直接运行即可。若设备被其他工具占用（如官方 fastboot/ADB），先断开其连接。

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
