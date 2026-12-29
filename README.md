# fastboot-rs

**A fastboot reimplementation in pure Rust for Windows, Linux and macOS — native WinUSB on Windows, nusb on Linux/macOS, single file.**

[![CI](https://github.com/WUNELEZI1/fastboot-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/WUNELEZI1/fastboot-rs/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-nightly-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-Windows%20x86%20%7C%20x64%20%C2%B7%20Linux%20%C2%B7%20macOS-blue.svg)](#requirements)
[![License](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)
[![Dependencies](https://img.shields.io/badge/dependencies-fs_toolkit%20%2B%20nusb-blue.svg)](#dependencies)
[![Tests](https://img.shields.io/badge/tests-22%20passing-success.svg)](#testing)

**Languages:** English · [简体中文](README.zh-CN.md) · [Русский](README.ru.md)

---

## Why fastboot-rs

Official `fastboot` ships as a platform-tools binary with its own runtime assumptions. `fastboot-rs`
is a drop-in replacement that matches its **commands, options, help text and output format
verbatim** — including column alignment and `FAILED (remote: '...')` wording — while being:

- **Single-file.** About **458 KB** (official android-tools-fastboot 34.0.4 is ~494 KB).
- **No third-party Windows registry crates; offline everywhere.** Win32 calls are declared by hand
  in `src/winapi.rs` (`extern "system"`). Filesystem/image codecs come from the shared sibling
  [fs_toolkit-rs](https://github.com/WUNELEZI1/fs_toolkit-rs) crate; Linux and macOS additionally
  use the vendored pure-Rust `nusb` crate for USB. With `../fs_toolkit-rs` and `vendor/` present,
  builds work fully offline on every platform.
- **Thin flashing layer.** Win32 FFI, CLI parser, error layer, fastboot protocol, slot/image
  orchestration, boot-image assembly and the TCP/UDP transports live here.

## Commands

Aligned with official `fastboot --help`:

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

Options: `-w` / `-s SERIAL` / `-s tcp:HOST[:PORT]` / `-S SIZE[K|M|G]` / `--force` /
`--slot all|other` / `--set-active[=SLOT]` / `--skip-secondary` / `--skip-reboot` /
`--disable-verity` / `--disable-verification` / `--fs-options` / `--unbuffered` /
`--verbose,-v` / `--version` / `--help`, plus boot-image options `--dtb / --cmdline / --base /
--kernel-offset / --ramdisk-offset / --tags-offset / --dtb-offset / --page-size /
--header-version / --os-version / --os-patch-level`.

`--help` output is word-for-word identical to the official tool (verified with `diff`).

## Behaviour parity

| Scenario | Behaviour |
| --- | --- |
| Device command with no device | Prints `< waiting for any device >` and waits (Ctrl-C aborts) |
| `devices` with no device | Silent, exit code 0 |
| Flash output | `Sending 'boot' (4096 KB)` → column 51 `OKAY [  0.123s]` → `Writing 'boot'` → `Finished. Total time: 0.579s` |
| Failure output | `FAILED (remote: '...')` + `fastboot: error: Command failed` |
| Unknown status code | `FAILED (Device sent unknown status code: MORE)` without a `remote:` wrapper |
| `boot` | Builds the boot image host-side with mkbootimg semantics, then sends `boot:<size>:0:0` |
| `reboot` / `reboot-*` / `continue` | Prints the step label, waits for the response, and exits 1 on `FAILED` or a dropped link (AOSP `RawCommand`) |
| `update ZIP` | AOSP-aligned flow: `android-info.txt` requirements, slot activation, snapshot cancel, fixed image order, `super_empty.img` → `update-super` (fastbootd), defaults to `update.zip` |
| `format[:FS[:SIZE]]` | Device-side format; falls back to a minimal self-built ext4/f2fs image |
| `-s tcp:HOST[:PORT]` / `-s udp:HOST[:PORT]` | TCP exchanges the bare `FB01` init message; UDP implements the AOSP query/init/retransmit protocol |

## Quick start

```bat
fastboot-rs.exe devices
fastboot-rs.exe flash boot boot.img
fastboot-rs.exe -s tcp:127.0.0.1:5554 getvar product
fastboot-rs.exe --slot all flash system system.img
```

## Architecture

| Module | Responsibility |
| --- | --- |
| `src/main.rs` | Entry point, hand-written CLI parsing and top-level routing |
| `src/commands.rs` | Per-subcommand dispatch and the high-level flows (`flashall`, `update`, `-w`) |
| `src/flash.rs` | Flashing primitives, slot/partition resolution, `parse_size`, vbmeta flag patching |
| `src/device.rs` | Device enumeration and connection (USB, `tcp:`/`udp:` specs) |
| `src/boot_image.rs` | Boot image assembly for `flash:raw` and OS version/patch encoders |
| `src/ui.rs` | AOSP-compatible output helpers (column-51 status, `FAILED` formatting) |
| `src/winapi.rs` | Self-declared Win32 FFI (SetupAPI / WinUSB / kernel32) with compile-time layout assertions |
| `src/usb/` | Windows WinUSB / `androidusb.sys` backend plus Linux/macOS `nusb` backend (FF/42/03 interface detection) |
| `src/fastboot_tcp.rs` | Fastboot over TCP: bare `FB01` handshake plus 8-byte big-endian length frames |
| `fs-toolkit` dependency | Shared sibling [fs_toolkit-rs](https://github.com/WUNELEZI1/fs_toolkit-rs): sparse, bootimg, minimal ext4/f2fs, zip/deflate, AVB, `android-info.txt` |

## Building

```bash
export RUSTUP_HOME=<workdir>/.rustup CARGO_HOME=<workdir>/.cargo

# Windows release targets (MSVC; no MinGW toolchain needed)
cargo +nightly build --release --target x86_64-pc-windows-msvc
cargo +nightly build --release --target i686-pc-windows-msvc

# Linux / macOS release (nusb USB backend)
cargo +nightly build --release

# GNU targets, only used to run the test suite under wine from Linux
cargo +nightly build --release --target x86_64-pc-windows-gnu   # 64-bit
cargo +nightly build --release --target i686-pc-windows-gnu     # 32-bit
```

The binary imports only system DLLs: `kernel32`, `setupapi`, `winusb`, `cfgmgr32`, `ws2_32`.

### Dependencies

`fs-toolkit` is consumed from the sibling `../fs_toolkit-rs` checkout. Windows has no other
third-party crates. Linux/macOS additionally use `nusb` plus its vendored transitive dependencies
(no C library required); those crates live in `vendor/` for offline builds.

### Release profile

```toml
[profile.release]
opt-level = "s"     # 458 KB; "z" gives 437 KB, "-3" about 601 KB
lto = "fat"
codegen-units = 1
panic = "abort"
strip = "symbols"
```

## Testing

```bash
cargo +nightly fmt --all -- --check
cargo +nightly clippy --target x86_64-pc-windows-gnu --all-targets --offline -- -D warnings
cargo +nightly test   --target x86_64-unknown-linux-gnu --offline   # 22 tests (unit + TCP/update/UDP e2e)
```

`tests/parity/` compares against the official binary using a minimal fastboot server that
implements the official length framing exactly:

```bash
python3 tests/parity/parity.py \
    --ref  /path/to/platform-tools/fastboot \
    --ours target/x86_64-pc-windows-gnu/release/fastboot-rs.exe \
    --wine wine
```

It checks CLI text word-for-word, and requires **side-effecting device actions** (`download`,
`flash`, `erase`, `boot`, `set_active`, `reboot`, logical partitions) to match in order, content
and count. Current result: **22/22 cases pass**, 2 marked `XFAIL` (expected differences below).

Real-firmware testing is done against a QEMU + U-Boot build with TCP fastboot; `getvar` output is
byte-identical across 9 variables on that firmware.

CI (`.github/workflows/ci.yml`) runs Linux lint/unit/e2e (`check`), native Windows tests
(`windows-test`), macOS tests (`macos-test`), Windows x64/x86 builds, and a U-Boot e2e job (`u-boot-e2e`):
`scripts/uboot-e2e.py` boots U-Boot (built with `TCP_FUNCTION_FASTBOOT`) under QEMU `virt`,
then runs the Wine-hosted `fastboot-rs.exe -s tcp:127.0.0.1:<port>` against it for `getvar`
and `continue`. Tagged releases are handled by `release.yml` and remain build-and-publish only.

## Requirements

- Windows 10/11 (x86/x64), Linux, or macOS.
- Windows: the fastboot interface must be bound to WinUSB (native high-speed backend); no external DLLs.
- Linux: access to `/dev/bus/usb` (e.g. udev rule `SUBSYSTEM=="usb", MODE="0660", GROUP="plugdev"`). macOS: no extra USB permissions.
- A device in fastboot mode, or a TCP/UDP fastboot endpoint (`-s tcp:HOST[:PORT]` / `-s udp:HOST[:PORT]`).

## Known boundaries

- `format` writes a minimal filesystem prefix generated locally; official calls `mke2fs` /
  `make_f2fs` from platform-tools. Device-side actions are equivalent (download + flash) but the
  download size differs (`XFAIL`).
- `--slot all` / `--slot other` do not re-query `slot-count` / `has-slot`; the action sequence
  matches official.

## License

MIT — see [LICENSE](LICENSE).
