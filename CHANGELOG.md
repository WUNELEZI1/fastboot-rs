# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project adheres to
[Semantic Versioning](https://semver.org/).

## [0.1.2] - 2026-12-12

### Changed
- Tests/CI: added `tests/tcp_e2e.rs` (real `tcp:` transport against an in-process fake
  bootloader), a native Windows test job, and a QEMU + U-Boot end-to-end job driven by
  `scripts/uboot-e2e.py`; `release.yml` remains packaging-only.
- `main.rs` split by responsibility with no behaviour change: `commands.rs` (subcommand dispatch
  and `flashall`/`update`/`-w`), `flash.rs` (flashing primitives and partition helpers),
  `device.rs` (discovery/connection), `boot_image.rs` (`flash:raw` header assembly) and `ui.rs`
  (AOSP output helpers). `i18n::t`/`tr` renamed to `i18n::text`/`text_args`. `--help` output is
  byte-identical.
- All source comments and diagnostics translated to English.
- README rewritten in English with Simplified Chinese and Russian translations; CI and
  contribution templates added.

### Fixed
- `cargo build` no longer fails on hosts without the MSVC target: the committed
  `[build] target` pin is gone, and Windows releases use an explicit `--target`.
- `reboot` / `reboot-*` / `continue` now wait for the response like AOSP `RawCommand`:
  print the step label, render `OKAY`/`FAILED` at column 51, and exit 1 on failure or
  a dropped transport. `reboot-bootloader` is byte-identical to official fastboot
  (firmware parity improved from 6/7 to 7/7).
- `getvar` prints OKAY payloads as `<name>: <value>` and aligns `FAILED` to column 52.
- Unknown status codes render as `FAILED (Device sent unknown status code: MORE)` without a
  `remote:` wrapper, byte-identical to official fastboot.

## [0.1.0] - 2026-12-06

### Added
- Initial public snapshot: CLI, USB (WinUSB/androidusb.sys) and TCP transports, sparse/bootimg/
  f2fs/ext4/zip processing, parity tests (22/22 with 2 XFAIL), 31 unit tests.
