# Security Policy

## Supported versions

Only the latest commit on `main` is supported.

## Reporting a vulnerability

Please **do not** open a public issue for security problems. Report them privately via
GitHub Security Advisories ("Security" tab → "Report a vulnerability"), or by email to the
maintainer listed on the GitHub profile.

Include a description, impact, reproduction steps (device and Windows versions), and any
captured traffic with serial numbers redacted.

## Threat model notes

- fastboot unlocks bootloaders and writes partitions; only run it against devices you own.
- `flashing unlock` erases user data by design. There is no confirmation prompt (same as official).
- Images produced by the built-in `format` fallback are minimal filesystems, not hardened ones.
