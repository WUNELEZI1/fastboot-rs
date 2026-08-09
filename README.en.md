# fastboot-rs

> A **pure-Rust** Fastboot protocol command-line tool for Windows — **single-file, zero external DLLs, ~234 KB**.

`fastboot-rs` is a drop-in alternative to Android's platform-tools `fastboot.exe`. It depends on no third-party dynamic libraries (USB transfer uses the OS-bundled WinUSB / `androidusb.sys`), with only `anyhow` and `windows-sys` as dependencies. The release artifact is a single copy-and-run `.exe`.

## Features

- **Windows-only, 64-bit**: target triple `x86_64-pc-windows-msvc` is pinned in `.cargo/config.toml`.
- **Single file, zero DLLs**: the USB backend is built entirely on system drivers — no `libusb`, `AdbWinApi.dll`, or any other external file at runtime.
- **Minimal dependencies**: only an import table for system DLLs (`setupapi.dll` / `winusb.dll` / `kernel32.dll` …) is emitted at compile time.
- **Self-implemented filesystems & images**: minimal ext4 / f2fs images (for `format`) and Android sparse image parsing (for `flash`) are written in pure Rust — no `mke2fs` / `make_f2fs` required.
- **Protocol output matches upstream fastboot**: `(bootloader) ...`, `OKAY [  X.XXXs]`, `FAILED (remote: '...')`, `Finished. Total time: X.XXXs`, etc.

## Build

Requires the Rust toolchain (1.80+ recommended). The target triple is pinned, so simply:

```bash
cargo build --release
```

Output:

```
target/x86_64-pc-windows-msvc/release/fastboot-rs.exe   # ~234 KB, single file
```

> Note: running the `exe` directly from inside `target/` may be blocked by Windows Defender (`Permission denied`). Copy it to any other directory (e.g. desktop or `C:\tools\`) before running.

## Usage

```bash
fastboot-rs [global options] <command> [args]
```

### Global options

| Option | Description |
| --- | --- |
| `-s, --serial <serial>` | Target a device by serial number |
| `--slot <slot>` | Select A/B slot (e.g. `_a` / `_b`) |
| `-v, --debug` | Print diagnostics to stderr (does not affect stdout protocol output) |
| `-w, --wipe` | Wipe-then-flash: `format userdata` + `erase metadata` / `md_udc` / `cache` |
| `-h, --help` | Show help |
| `-V, --version` | Show version |

### Commands

| Command | Description |
| --- | --- |
| `devices [-l]` | List Fastboot devices (with serial number) |
| `getvar <name>` | Read a device variable (e.g. `version`, `product`, `max-download-size`) |
| `flash <part> <img>` | Flash a partition; sparse images are detected automatically |
| `erase <part>` | Erase a partition |
| `format <part> [type]` | Format a partition; `type` ∈ `ext4` / `ext3` / `ext2` / `f2fs` |
| `reboot [mode]` | Reboot; `mode` may be `bootloader` / `recovery` / `fastboot` |
| `reboot-bootloader` | Reboot to bootloader (traditional alias) |
| `continue` | Exit Fastboot and continue normal boot |
| `powerdown` | Power off |
| `set-active <slot>` | Set the active slot |
| `flashing <action>` | `unlock` / `lock` / `unlock_critical` / `lock_critical` / `get_unlock_ability` |
| `oem <cmd>` | Run an OEM command |
| `delete-logical-partition <part>` | Delete a dynamic logical partition |
| `resize-logical-partition <part> <size>` | Resize a logical partition (`size` accepts `0x` hex) |
| `version` / `help` | Version / help |

## Architecture

| Module | Responsibility |
| --- | --- |
| `src/winusb.rs` | Pure-synchronous Windows USB backend: SetupAPI device enumeration + WinUSB / `androidusb.sys` endpoint discovery and transfer |
| `src/main.rs` | Hand-written CLI parser and command dispatch (no `clap`), output format aligned with upstream fastboot |
| `src/ext4.rs` / `src/f2fs.rs` | Pure-Rust minimal ext4 / f2fs image generation for `format` |
| `src/sparse.rs` | Android sparse image parsing for `flash` |

The whole project is **fully synchronous with no async runtime** (the fastboot protocol is strictly sequential request/response); public methods take `&mut self` with no `Arc<Mutex>` overhead.

## Notes / Known limitations

- Windows only; the target device must be in Fastboot mode.
- A locked bootloader returns `FAIL "Command not allowed"` for some `getvar` (e.g. `serialno`, `all`) — this is device behavior; the tool **soft-fails** (prints `FAILED`, exits 0, does not treat it as a crash).
- Offline commands (`reboot` / `continue` / `powerdown`) cause the device to disconnect on purpose; the tool makes a best-effort read of one `OKAY` to confirm submission.
- Compressed images (`.gz` / `.br` / `.lz4`) are **not yet** supported; sparse images are.

## License

See [LICENSE](LICENSE).
