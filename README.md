# fastboot-rs

用 **纯 Rust** 重写的 Windows fastboot（32/64 位）：**命令、选项、帮助文本与输出格式完全对齐 AOSP fastboot**，单文件、零外部 DLL、**零第三方 crate**，全部自研。

- 体积：约 **458 KB**（官方 android-tools-fastboot 34.0.4 约 494 KB）
- 依赖：**无**。Windows 系统调用由 `src/winapi.rs` 自行声明（`extern "system"`），
  仓库无 vendor 目录、无 crates.io 索引需求，`cargo build` 完全离线可用
- 自研：Win32 FFI 绑定、CLI 解析、错误层、sparse 编解码、ext4/f2fs 最小镜像、boot 镜像构建、zip/deflate、TCP 传输

## 命令集（与官方 `fastboot --help` 一致）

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

`--help` 输出与官方 **逐字一致**（`diff` 验证）。

## 与官方行为对齐的细节

| 场景 | 行为 |
| --- | --- |
| 无设备时执行设备命令 | 打印 `< waiting for any device >` 并持续等待（Ctrl-C 中断） |
| `devices` 无设备 | 静默、退出码 0 |
| 刷写输出 | `Sending 'boot' (4096 KB)` → 第 51 列 `OKAY [  0.123s]` → `Writing 'boot'` → `Finished. Total time: 0.579s` |
| 失败输出 | `FAILED (remote: '...')` + `fastboot: error: Command failed` |
| `boot` | 主机侧按 mkbootimg 语义打包 boot 镜像后 `boot:<size>:0:0` 下发 |
| `update ZIP` | 读 `android-info.txt` 校验 product，按 zip 内 `*.img` 逐分区刷写（与官方一致，**不支持** payload.bin） |
| `format[:FS[:SIZE]]` | 设备端 format；不支持时回退为自研最小 ext4/f2fs 镜像刷写 |
| `-s tcp:HOST[:PORT]` | 先交换 `FB01` 初始化消息，与官方 TCP fastboot 一致 |

## 构建

```bash
export RUSTUP_HOME=/workspace/.rustup CARGO_HOME=/workspace/.cargo   # 工具链已固化
cargo build --release                                  # 64 位（默认）
cargo build --release --target i686-pc-windows-msvc    # 32 位
```

产物只导入系统 DLL：`kernel32` / `setupapi` / `winusb` / `cfgmgr32` / `ws2_32` 等。

依赖树只有本包自身：

```console
$ cargo tree
fastboot-rs v0.1.0 (/workspace/fastboot-rs)
```

### release 配置（体积/性能折中）

```toml
[profile.release]
opt-level = "s"     # 458 KB；"z" 可到 437 KB，"-3" 约 601 KB
lto = "fat"
codegen-units = 1
panic = "abort"
strip = "symbols"
```

## 验证

```bash
cargo +nightly fmt --all -- --check
cargo +nightly clippy --target x86_64-pc-windows-msvc --all-targets -- -D warnings
cargo +nightly test  --target x86_64-unknown-linux-gnu     # 32 个用例
cargo +nightly check --target i686-pc-windows-msvc
```

无 Windows 机器时可用 mingw + wine 做真机前验证（工具链已固化在 `/workspace`）：

```bash
rustup target add x86_64-pc-windows-gnu --toolchain nightly
cargo build --release --target x86_64-pc-windows-gnu
WINEPREFIX=/workspace/.wine wine target/x86_64-pc-windows-gnu/release/fastboot-rs.exe --help

# 32 位需独立 prefix
export WINEPREFIX=/workspace/.wine32 WINEARCH=win32
```

`tests/parity/fake_fastboot_server.py` 提供一个最小 fastboot 服务端（严格实现官方长度帧），用于无真机时做协议级
端到端验证（`-s tcp:127.0.0.1:PORT`，支持 FB01 握手、download/DATA/OKAY、boot、flash 等）。

## 架构

| 模块 | 职责 |
| --- | --- |
| `src/main.rs` | CLI 解析与命令分发（手写，零依赖），官方输出格式 |
| `src/winapi.rs` | **自写 Win32 FFI 绑定**：SetupAPI / WinUSB / kernel32 的 24 个函数、结构体与常量；内含编译期布局断言（x86 `packed(1)`、x64 默认对齐，`cbSize` 分别 6/8） |
| `src/usb/` | WinUSB/androidusb.sys 枚举与传输（`FF/42/03` 接口识别） |
| `src/fastboot_tcp.rs` | Fastboot over TCP（FB01 裸握手 + 双向 8 字节大端长度帧） |
| `src/ext4.rs` | 自研最小 ext4 镜像生成（`format` 回退路径） |
| `src/fstoolkit/` | 源码吸收自 [fs_toolkit-rs](https://github.com/WUNELEZI1/fs_toolkit-rs)（MIT，同作者）：sparse、bootimg 构建、f2fs format、zip/deflate |
| `src/usb_dev_stub.rs` | **仅开发期**：非 Windows 编译桩，让纯逻辑单测可在 CI 运行 |

## 与官方 fastboot 的差分对照

`tests/parity/` 提供一套以官方二进制为基准的对照测试：

```bash
python3 tests/parity/parity.py \
    --ref  /usr/lib/android-sdk/platform-tools/fastboot \
    --ours target/x86_64-pc-windows-gnu/release/fastboot-rs.exe \
    --wine wine
```

它把同一个假设备（`fake_fastboot_server.py`，严格实现 FB01 握手 + 双向 8 字节大端长度帧）
分别服务官方与本工具，逐项比对：

- **CLI 文本**：`--help` 要求逐字相同；`--version` 结构相同；`devices` 无设备时同样静默。
- **设备动作**：`download` / `flash` / `erase` / `boot` / `set_active` / `reboot` /
  `wipe-super` / `gsi` / 逻辑分区操作等**有副作用的命令，顺序、内容、次数都必须一致**。
- **只读查询**：`getvar` 只作提示，不作为失败判据（官方自身就有冗余查询，例如
  `flash` 前会连查两次 `is-logical`）。

当前结果：**22/22 用例通过**，其中 2 项标记为 `XFAIL`（预期差异，见下）。

## 已知边界

- 仅 Windows；不支持 `udp:` 传输（明确报错）。
- `update` 简化实现：按 zip 内 `*.img` 逐分区刷写；官方会遍历全部分区并处理
  super / snapshot / 槽位切换，因此动作序列存在差异（对照测试标为 `XFAIL`）。
- `format` 用自研生成器写「最小文件系统前缀」，官方调用 platform-tools 自带的
  `mke2fs` / `make_f2fs` 生成完整镜像；两者设备侧动作等价（download + flash），
  但 download 尺寸不同（`XFAIL`）。
- `--slot all` / `--slot other` 不重复查询 `slot-count` / `has-slot`，动作序列与官方一致。

## License

MIT License. 见 `LICENSE`。
