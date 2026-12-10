# Contributing to fastboot-rs

Thanks for your interest. This project values **behavioural parity with AOSP fastboot**, a
**zero-dependency** build, and a small binary, so contributions are reviewed against those goals.

## Ground rules

- **No new dependencies.** The dependency tree must stay empty; Win32 calls are declared by hand
  in `src/winapi.rs`.
- Behaviour changes must come with evidence: official fastboot output, a wire capture, or a
  parity test in `tests/parity/`.
- Keep `--help` output word-for-word identical to the official tool.

## Development setup

```bash
export RUSTUP_HOME=<workdir>/.rustup CARGO_HOME=<workdir>/.cargo
cargo +nightly fmt --all
cargo +nightly clippy --target x86_64-unknown-linux-gnu --all-targets --offline -- -D warnings
cargo +nightly test   --target x86_64-unknown-linux-gnu --offline
cargo +nightly build  --release --target x86_64-pc-windows-gnu --offline
```

On Linux, `src/usb_dev_stub.rs` provides a compile stub so pure-logic tests run in CI; device
operations return an explicit error there.

## Parity tests

```bash
python3 tests/parity/parity.py \
    --ref  /path/to/platform-tools/fastboot \
    --ours target/x86_64-pc-windows-gnu/release/fastboot-rs.exe \
    --wine wine
```

Device actions with side effects must match in order, content and count. Read-only queries are
informational.

## Pull requests

- Keep commits focused and explain *why*.
- Add or update tests for every behavioural change.
- Run the full gate above before pushing; CI runs the same commands.

## Code style

- English comments and user-facing strings.
- `cargo fmt` clean; no clippy warnings with `-D warnings`.
- Keep unsafe confined to `src/winapi.rs`.
