# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project adheres to
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- `--debug` protocol traces with coloured diagnostics.

### Changed
- Internal modules split by responsibility; CLI output is unchanged.

### Fixed
- `reboot`, `reboot-*` and `continue` wait for the device response, report failures and exit
  non-zero; `reboot-bootloader` matches official fastboot output.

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
