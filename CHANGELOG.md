# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project adheres to
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Cross-platform USB: Windows keeps the native WinUSB/androidusb.sys backend (high-speed path);
  Linux and macOS use the pure-Rust `nusb` backend (usbfs/IOKit). TCP and UDP work identically
  on all three platforms.
- `--debug` protocol traces with coloured diagnostics.
- `udp:HOST[:PORT]` fastboot transport (AOSP query/initialization/retransmission protocol).
- AOSP-aligned `update` / `flashall` flows: `android-info.txt` requirement checks,
  slot activation, snapshot-merge cancellation, fixed image order and `super_empty.img`
  handling via `update-super:<name>[:wipe]` (userspace fastbootd) with automatic reconnect.

### Changed
- `update` defaults to `update.zip` when no filename is given, matching official fastboot.
- Internal modules split by responsibility; CLI output is unchanged.
- Vendored `nusb` (non-Windows only); Windows builds still use no third-party registry crates.
- Filesystem/image handling (sparse, bootimg, minimal ext4/f2fs, zip/deflate, AVB,
  `android-info.txt`) now comes from the shared `fs_toolkit-rs` sibling crate; the embedded
  toolkit copy and minimal ext4 module were removed.
- CI gained macOS tests and releases now publish Windows, Linux and macOS binaries.

### Fixed
- `snapshot-update` now sends `snapshot-update:<action>` (colon), matching AOSP.
- `reboot`, `reboot-*` and `continue` wait for the device response, report failures and exit
  non-zero; `reboot-bootloader` matches official fastboot output.
- `-w` no longer wipes twice before flashing.

## [0.1.2] - 2026-12-12

### Changed
- Added tcp transport end-to-end tests, a native Windows test job and a QEMU + U-Boot
  end-to-end job to CI.
- Refactored `main.rs` into focused modules without changing behaviour.
- `--help` output remains byte-identical to official fastboot.
- README available in English, Simplified Chinese and Russian.

### Fixed
- `cargo build` no longer requires a preconfigured target; Windows release builds pass the
  target explicitly.
- `getvar` and unknown status output formatting now match official fastboot.

## [0.1.0] - 2026-12-06

### Added
- Initial public snapshot: CLI, USB (WinUSB/androidusb.sys) and TCP transports, sparse/bootimg/
  f2fs/ext4/zip processing, parity tests and unit tests.
