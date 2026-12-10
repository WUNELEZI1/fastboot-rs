# fastboot 真实固件对照测试（2026-12-06）

## 1. 为什么标准模拟器不行

先尝试用 Android 11 模拟器（`adb reboot bootloader`）作为 fastboot 设备：

```
fastboot devices        # 空
adb devices -l          # emulator-5554 offline
```

标准 Android 模拟器**不暴露 fastboot 通道**——bootloader 模式只是画面，没有
USB fastboot 接口，也没有 TCP fastboot 监听。所以无法直接用它测 fastboot。

二进制里只有一个 `fastboot.forceColdBoot` 快照属性，没有 fastboot 协议实现。

## 2. 方案：QEMU + 真实 U-Boot 固件

既然要“直接跑一个固件”，改用 **QEMU 跑真实 U-Boot 固件**，而不是模拟 fastboot 服务端。

| 项 | 值 |
| --- | --- |
| 固件 | U-Boot 2027.01-rc3（源码编译，qemu-x86_64_defconfig + fastboot TCP） |
| 编译选项 | `CONFIG_CMD_FASTBOOT` `CONFIG_TCP_FUNCTION_FASTBOOT` `CONFIG_PROT_TCP` `CONFIG_E1000` `CONFIG_NET_LEGACY` |
| 下载缓冲 | `CONFIG_FASTBOOT_BUF_ADDR=0x10000000` `CONFIG_FASTBOOT_BUF_SIZE=0x08000000`（128 MiB） |
| 运行 | `qemu-system-x86_64 -bios u-boot.rom -m 256 -nographic -netdev user,hostfwd=tcp::15554-:5554 -device e1000` |
| 进入模式 | U-Boot shell 执行 `fastboot tcp`（需先 `setenv ipaddr/netmask/serverip`） |
| 对照 | 官方 `fastboot -s tcp:127.0.0.1:15554` vs `fastboot-rs -s tcp:127.0.0.1:15554` |

关键发现：U-Boot 的 TCP fastboot **不发 AOSP 的 FB01 初始化握手**，但官方 fastboot
仍可直接通信；fastboot-rs 的 TCP 实现也兼容。

## 3. 对照结果

脚本：`tests/parity/firmware_parity.py`（归一化时间字段后逐字节比对）。

| 命令 | 官方 | fastboot-rs | 一致 |
| --- | --- | --- | --- |
| `getvar version` | `version: 0.4` | 同 | ✓ |
| `getvar product` | `product: qemu-x86` | 同 | ✓ |
| `getvar serialno` | `FAILED (remote: 'Value not set')` | 同 | ✓ |
| `getvar max-download-size` | `0x08000000` | 同 | ✓ |
| `getvar board` | `FAILED (Variable not implemented)` | 同 | ✓ |
| `getvar locked` | `FAILED (Variable not implemented)` | 同 | ✓ |
| `reboot-bootloader` | `FAILED (Cannot set reboot flag)` + error | `OKAY` 后退出 | ✗（见下） |

**6/7 一致**。

## 4. 发现并修复的真实缺陷（commit `9b397fd`）

### 4.1 getvar 不打印返回值

原 `run_command` 只渲染 `Info` / `Text` / `Fail`，把携带 getvar 值的
`ResponseLine::Okay(data)` 直接忽略，导致 `getvar version` 只输出 `OKAY` 而不输出
`version: 0.4`——这在真实设备上会**完全拿不到变量值**。

- 修复：getvar 分支单独渲染 `Okay(d)` 为 `<name>: <value>`，不打印多余的 OKAY 行。
- FAIL 路径对齐官方：标签左对齐到 50 字符 + 空格 + `FAILED (remote: '...')`，
  使 `FAILED` 落在第 52 列（逐字节验证一致）。

这个 bug 之前的假服务端 parity 测试没发现，因为假服务端用 `INFO` 而非 OKAY data
返回变量值；**真实固件才暴露出来**——这正是做真实固件测试的价值。

### 4.2 reboot 行为（已对齐 AOSP，2026-12-10）

早期实现为了规避真机 reboot 后连接断开，采用「只发送、不等待响应」的策略，导致 U-Boot 的
`FAILED (Cannot set reboot flag)` 被吞掉。现已改为与 AOSP `RawCommand` 一致：

- 先打印步骤标签（`Rebooting` / `Rebooting into bootloader` 等），再等待响应；
- `OKAY` → 打印 `OKAY [ x.xxxs]` 与 `Finished. Total time: ...`；
- 设备回 `FAILED (...)` → 原样打印并附加 `fastboot: error: Command failed`，退出码 1；
- 传输在响应前断开（如 U-Boot 的 `reboot` 直接断链）→ 打印
  `FAILED (failed to read message length: connection closed)` 并退出 1，与官方逐字节一致。

复测结果：`reboot-bootloader` 由「不一致」变为**逐字节一致**，固件对照由 6/7 提升到 **7/7**。

## 5. 复现方式

```bash
# 1. 编译带 fastboot TCP 的 U-Boot（见 /tmp/fw/u-boot/configs/qemu-x86_64_fastboot_defconfig）
cd /tmp/fw/u-boot && make -s qemu-x86_64_fastboot_defconfig && make -s -j4

# 2. 启动固件并进入 fastboot tcp（ipaddr/netmask/serverip 需设置）
cd /tmp/fw && python3 drive_uboot.py      # 常驻，hostfwd 15554 -> guest 5554

# 3. 对照
cd /workspace/fastboot-rs
python3 tests/parity/firmware_parity.py
```

## 6. 扩展对照（2026-12-07）

在同一真实固件上扩大 getvar 覆盖，逐字节对照（归一化耗时字段）：

| 命令 | 官方 | fastboot-rs | 一致 |
| --- | --- | --- | --- |
| `getvar version` | `version: 0.4` | 同 | ✓ |
| `getvar product` | `product: qemu-x86` | 同 | ✓ |
| `getvar max-download-size` | `0x08000000` | 同 | ✓ |
| `getvar serialno` | `FAILED (remote: 'Value not set')` | 同 | ✓ |
| `getvar board` | `FAILED (Variable not implemented)` | 同 | ✓ |
| `getvar locked` | 同左 | 同 | ✓ |
| `getvar unlocked` | 同左 | 同 | ✓ |
| `getvar secure` | 同左 | 同 | ✓ |
| `getvar is-logical:system` | 同左 | 同 | ✓ |

**9/9 一致**，成功值与 FAIL 路径的对齐（含 52 列定位）在多次重跑后稳定。

其他命令的观察：

- `oem run` / `oem <未知>`：两端都返回 `FAILED (remote: 'unrecognized command')`，一致。
- `getvar all`：U-Boot 返回非标准的 `MORE` 状态码。**官方 fastboot 同样报
  `FAILED (Device sent unknown status code: MORE)`**——这不是 fastboot-rs 的缺口，
  而是该 U-Boot 的 `getvar all` 实现不合 AOSP 规范。
  **2026-12-07 修复文案差异**：未知状态码现在按 AOSP 语义当作"本地协议错误"，
  渲染为 `FAILED (Device sent unknown status code: MORE)`（无 `remote:` 包装），
  与官方逐字节一致；设备真实 FAIL 仍渲染 `FAILED (remote: '...')`。`fail_text()`
  单测锁定两种包装规则。
- `flash <分区>`：官方走 `fetch super` 探测分区；fastboot-rs 走标准 `download` + `flash`。
  该固件无块设备后端，`flash` 会使 U-Boot 复位（连接被重置），属固件环境限制，
  非协议实现差异。数据下载阶段的字节级正确性由既有假服务端 parity 测试覆盖。
- 连接失败文案：官方 `Failed to connect to ...: Connection refused`，ours 为中文
  `连接 ... 失败`；仅 i18n 差异，退出码一致。

## 7. 结论

- 标准 Android 模拟器无法测 fastboot；**QEMU + 真实 U-Boot 固件**是可行的真实固件路径。
- 真实固件测试发现了一个假服务端测不出的 getvar 渲染 bug，已修复并对齐（9/9 稳定）。
- 本次扩展未发现新的功能缺陷；剩余差异均为固件限制或 i18n 文案，不影响协议正确性。
- 若需更完整的刷写测试（flash/erase/boot 的真实分区写入），需给 U-Boot 配 MMC/nand
  模拟块设备；当前固件的无盘环境无法承载真实刷写。
