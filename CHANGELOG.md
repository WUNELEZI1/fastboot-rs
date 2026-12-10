# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project adheres to
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Changed
- All source comments and diagnostics translated to English.
- README rewritten in English with Simplified Chinese and Russian translations; CI and
  contribution templates added.

### Fixed
- `getvar` prints OKAY payloads as `<name>: <value>` and aligns `FAILED` to column 52.
- Unknown status codes render as `FAILED (Device sent unknown status code: MORE)` without a
  `remote:` wrapper, byte-identical to official fastboot.

## [0.1.0] - 2026-12-06

### Added
- Initial public snapshot: CLI, USB (WinUSB/androidusb.sys) and TCP transports, sparse/bootimg/
  f2fs/ext4/zip processing, parity tests (22/22 with 2 XFAIL), 31 unit tests.
