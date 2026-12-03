# fastboot-rs

> 一个用 **纯 Rust** 编写的 Windows 平台 Fastboot 协议命令行工具（32/64 位）—— **单文件、零外部 DLL**，除 Windows USB 系统绑定外全部自研。

`fastboot-rs` 旨在替代 Android 平台工具包里的 `fastboot.exe`。USB 传输直接使用系统自带的 WinUSB / `androidusb.sys`（零外部 DLL）。

**自研范围**：除「密码学」与「USB 读写」外，其余能力全部自行实现——CLI 解析、错误层、i18n、Android sparse 编解码、ext4/f2fs 镜像生成与解析、boot/super/gpt/payload 解析、压缩/归档算法等均在本仓库源码内（`src/fstoolkit/` 为源码吸收自 [fs_toolkit-rs](https://github.com/WUNELEZI1/fs_toolkit-rs) 的自研实现，MIT，同一作者）。

## 特性

- **仅 Windows（32/64 位）**：默认 `x86_64-pc-windows-msvc`，32 位用 `--target i686-pc-windows-msvc`。
- **单文件零 DLL**：USB 后端完全基于系统驱动，运行时不需要 `libusb`、`AdbWinApi.dll` 等任何外部文件。
- **零第三方运行时依赖**：唯一依赖是 Windows 系统 API 绑定 `windows-sys`（已 vendor 到仓库内，离线可构建）。
- **自实现文件系统与镜像处理**：纯 Rust 生成最小 ext4 / f2fs 镜像（用于 `format`），以及 Android sparse 镜像解析（用于 `flash`），无需 `mke2fs` / `make_f2fs`。
- **离线镜像工具（`image` 命令族）**：刷机前可在主机侧探测/遍历 ext4/f2fs/erofs、展开 sparse、解析 boot/super/gpt/payload 镜像，无需连接设备。实现全部在本仓库内（`src/fstoolkit/`）。
- **协议输出与原生 fastboot 对齐**：`(bootloader) ...`、`OKAY [  X.XXXs]`、`FAILED (remote: '...')`、`Finished. Total time: X.XXXs` 等格式一致。

## 构建

需要 Rust 工具链（建议 nightly / edition 2024）。仓库默认目标为 Windows x86_64：

```bash
cargo build --release
# 32 位 Windows
cargo build --release --target i686-pc-windows-msvc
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
| `-s, --serial <serial>` | 指定目标设备序列号；`tcp:HOST[:PORT]` 走网络设备 |
| `--slot <slot>` | A/B 槽位：`_a`/`_b`、`all`（两个槽位各执行一次）、`other`（非当前槽位） |
| `--force` | 接受官方语义的“可能不安全”操作（本实现无强制拦截，选项被接受） |
| `--skip-secondary` | flashall/update 不刷次槽位 |
| `--fs-options=<opt>` | 主机侧镜像创建的文件系统特性（本实现生成最小镜像，不应用） |
| `--unbuffered` | 不缓冲输出 |
| `--dtb <dtb>` | `flash:raw` 打包 boot v2 头时使用的 DTB |
| `--page-size <bytes>` | boot 镜像页大小（默认 2048） |
| `--header-version <v>` | boot 头版本 0/1/2/3/4 |
| `--os-version <a[.b[.c]]>` | boot 镜像 OS 版本 |
| `--os-patch-level <YYYY-MM-DD>` | boot 镜像安全补丁级别 |
| `--kernel-offset` / `--ramdisk-offset` / `--tags-offset` / `--dtb-offset` | 各段加载偏移（默认 0x8000 / 0x1000000 / 0x100 / 0x1100000） |
| `-c, --cmdline` / `-b, --base` | boot 镜像 cmdline / 基址（`flash:raw` 生效） |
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
| `format[:<fs>[:<size>]] <part>` | 格式化分区（官方内联语法）；`fs` 支持 ext4/ext3/ext2/f2fs/raw |
| `boot <kernel> [ramdisk [second]]` | 按 `boot:<k>:<r>:<s>` 协议下载并启动（不刷写） |
| `flash:raw <part> <kernel> [ramdisk [second]]` | 主机侧按 mkbootimg 语义打包 boot 镜像后刷写 |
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
| `gsi wipe\|disable` | 清空 / 禁用 GSI 安装（fastbootd）；另支持 `gsi flash <img>` |
| `update <update.zip>` | 整包刷写：传统 `*.img` 逐分区，或 A/B `payload.bin` 全量提取 |
| `wipe-super [super_empty.img]` | 清空 super 动态分区（fastbootd） |
| `snapshot-update <merge\|cancel>` | 快照更新合并 / 取消 |
| `signature <part> <file>` | 写入分区签名 |
| `wait-for-device` 等 | `wait-for-device/bootloader/fastboot/fastbootd/recovery/disconnect` |
| `flashall` | 刷写整包镜像目录（`--img-dir`） |
| `version` / `help` | 版本 / 帮助 |

### 离线镜像工具（`image` 命令族）

无需连接设备，纯本地处理。详见 `fastboot-rs image --help`。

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

## 与原版 fastboot 的功能对齐

以 Ubuntu `android-tools-fastboot 34.0.4` 的 `--help` 为基准逐项对齐：

| 官方能力 | 本工具 |
| --- | --- |
| `devices [-l]` / `getvar` / `reboot [bootloader]` | ✅ |
| `flash` / `flashall` / `update ZIP` | ✅（update 支持传统整包与 A/B payload） |
| `format[:FS[:SIZE]]` | ✅（内联语法 + 最小 ext4/f2fs 镜像） |
| `flash:raw`（mkbootimg 语义） | ✅（v0–v4 头、page-size、cmdline、base、各段 offset、os-version/patch） |
| `boot KERNEL [RAMDISK [SECOND]]` | ✅（`boot:<k>:<r>:<s>` 协议） |
| `erase` / `set_active` / `oem` | ✅ |
| `flashing lock/unlock/_critical/get_unlock_ability` | ✅ |
| `create/delete/resize-logical-partition` | ✅ |
| `wipe-super` / `snapshot-update` / `gsi wipe|disable` | ✅ |
| `fetch` / `stage` / `get_staged` | ✅ |
| `-s tcp:HOST[:PORT]` | ✅（网络设备；`udp:` 明确报不支持） |
| `-w` / `-s` / `-S` / `--slot all|other` / `--set-active` | ✅ |
| `--disable-verity` / `--disable-verification` / `--skip-reboot` | ✅（vbmeta AVB flags 重写） |
| `--force` / `--skip-secondary` / `--fs-options` / `--unbuffered` | ✅ 接受（见上表语义说明） |

## 架构简述

| 模块 | 职责 |
| --- | --- |
| `src/usb/mod.rs` | USB 后端模块根：平台分发、共享常量、调试开关 |
| `src/usb/enumerate.rs` | （Windows）SetupAPI 设备枚举与序列号读取（hub 描述符 → 设备树 → 协议层三级回退） |
| `src/usb/transport.rs` | Fastboot 协议与刷写（WinUSB + `androidusb.sys` 复合管道） |
| `src/usb/macros.rs` | `debug!` 调试输出宏 |
| `src/main.rs` | 手写 CLI 解析器与命令分发（不依赖 `clap`），与原生 fastboot 输出格式对齐 |
| `src/ext4.rs` / `src/f2fs.rs` | 纯 Rust 生成最小 ext4 / f2fs 镜像，供 `format` 使用 |
| `src/sparse.rs` | Android sparse 镜像解析，供 `flash` 使用 |
| `src/imagetool.rs` | 离线镜像工具族：探测/遍历/sparse 展开/boot/super/gpt/payload 解析 |
| `src/fstoolkit/` | 内嵌自研实现（源码吸收自 fs_toolkit-rs）：ext4/f2fs/erofs/sparse/gpt/super/boot/payload/压缩/归档/crypto |
| `src/usb_dev_stub.rs` | **仅开发期**：非 Windows 编译桩，让纯逻辑单测可在 CI 跑；非支持平台 |
| `src/usb/transport.rs::windows_connect` | （Windows）WinUSB/androidusb.sys 连接实现（三条打开回退链） |

设备通信部分为 **纯同步、无异步运行时**（fastboot 协议严格顺序请求/响应），公共方法均为 `&mut self`，无 `Arc<Mutex>` 开销。

### 开发与验证

工具链使用 nightly（edition 2024）。USB 部分仅 Windows 可用；纯逻辑单测可在任意开发机运行（非 Windows 走 `usb_dev_stub` 编译桩）：

```bash
# 交付目标：Windows 32/64 位
cargo +nightly check --target x86_64-pc-windows-msvc
cargo +nightly check --target i686-pc-windows-msvc
cargo +nightly build --release --target x86_64-pc-windows-msvc

# 纯逻辑质量门禁（开发机本地 / CI）
cargo +nightly fmt --all -- --check
cargo +nightly clippy --target x86_64-unknown-linux-gnu --all-targets -- -D warnings
cargo +nightly test  --target x86_64-unknown-linux-gnu
```

### 无 Windows 机器时：mingw 交叉编译 + wine 实测

工具链与 wine 均已固化在 `/workspace`（`$RUSTUP_HOME` / `$CARGO_HOME` / `$WINEPREFIX`）：

```bash
rustup target add x86_64-pc-windows-gnu --toolchain nightly
cargo +nightly build --release --target x86_64-pc-windows-gnu
WINEPREFIX=/workspace/.wine wine target/x86_64-pc-windows-gnu/release/fastboot-rs.exe --help

# 32 位：需要独立的 32 位 prefix
export WINEPREFIX=/workspace/.wine32 WINEARCH=win32
wine target/i686-pc-windows-gnu/release/fastboot-rs.exe --help
```

配合 `tests/manual/fake_fastboot_server.py` 可在无真机的情况下做**协议级端到端验证**
（getvar / download+flash / boot:k:r:s / flash:raw / update / format 内联 / --slot 等）：

```bash
python3 tests/manual/fake_fastboot_server.py 5599 0 &
wine target/x86_64-pc-windows-gnu/release/fastboot-rs.exe -s tcp:127.0.0.1:5599 getvar version
```

## 工具链与依赖固化（国内源 / 离线构建）

本仓库的开发环境全部固化在 `/workspace` 内，不依赖系统全局安装：

```bash
export RUSTUP_HOME=/workspace/.rustup    # Rust 工具链（nightly）
export CARGO_HOME=/workspace/.cargo      # cargo 缓存与国内源配置
```

- **国内源**：`$CARGO_HOME/config.toml` 已将 crates.io 替换为 `rsproxy.cn`（sparse 协议），备用 tuna / ustc 已注释保留。
- **依赖固化**：所有依赖已 `cargo vendor` 到项目内 `vendor/`，项目 `.cargo/config.toml` 指向 `vendored-sources`，
  因此**完全离线**也能构建（可加 `--offline` 验证）。

更新依赖的流程：

```bash
# 1) 暂时注释项目 .cargo/config.toml 里的 replace-with = "vendored-sources"
cargo update
cargo vendor vendor          # 走 $CARGO_HOME 配置的国内源
# 2) 恢复配置后验证
cargo check --offline --target x86_64-pc-windows-msvc
```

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
