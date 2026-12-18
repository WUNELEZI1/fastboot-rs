#![cfg(windows)]
//! End-to-end tests over the AOSP TCP fastboot transport (`-s tcp:HOST[:PORT]`).
//!
//! An in-process fake bootloader implements the `FB01` handshake and the
//! big-endian u64 length framing, then records the commands the real
//! `fastboot-rs.exe` sends. Running the binary as a child process exercises
//! CLI parsing, output formatting, exit codes and the TCP transport module end
//! to end on native Windows — no device or U-Boot image required.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

static NEXT_ID: AtomicU32 = AtomicU32::new(0);

#[derive(Default)]
struct ServerLog {
    commands: Vec<String>,
    downloads: Vec<Vec<u8>>,
}

#[derive(Clone, Copy)]
struct Faults {
    /// Reject every `download:` with `FAILImage too large`.
    reject_download: bool,
}

struct FakeBootloader {
    port: u16,
    log: Arc<Mutex<ServerLog>>,
}

impl FakeBootloader {
    fn start(faults: Faults) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake bootloader");
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(ServerLog::default()));
        let log_bg = log.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let log = log_bg.clone();
                thread::spawn(move || handle_connection(stream, log, faults));
            }
        });
        FakeBootloader { port, log }
    }

    fn spec(&self) -> String {
        format!("tcp:127.0.0.1:{}", self.port)
    }

    fn commands(&self) -> Vec<String> {
        self.log.lock().unwrap().commands.clone()
    }

    fn downloads(&self) -> Vec<Vec<u8>> {
        self.log.lock().unwrap().downloads.clone()
    }
}

fn read_exact_or_eof(s: &mut TcpStream, buf: &mut [u8]) -> bool {
    let mut got = 0;
    while got < buf.len() {
        match s.read(&mut buf[got..]) {
            Ok(0) | Err(_) => return false,
            Ok(n) => got += n,
        }
    }
    true
}

fn send_frame(s: &mut TcpStream, payload: &[u8]) {
    let len = (payload.len() as u64).to_be_bytes();
    let _ = s.write_all(&len);
    let _ = s.write_all(payload);
}

/// Read one u64-BE length-prefixed frame; `None` on EOF.
fn read_frame(s: &mut TcpStream) -> Option<Vec<u8>> {
    let mut len = [0u8; 8];
    if !read_exact_or_eof(s, &mut len) {
        return None;
    }
    let n = u64::from_be_bytes(len) as usize;
    let mut body = vec![0u8; n];
    if !read_exact_or_eof(s, &mut body) {
        return None;
    }
    Some(body)
}

/// Answer a single command (ASCII, NUL-terminated responses like a bootloader).
fn answer(s: &mut TcpStream, body: &[u8]) {
    send_frame(s, body);
}

fn handle_connection(mut s: TcpStream, log: Arc<Mutex<ServerLog>>, faults: Faults) {
    let _ = s.set_nodelay(true);
    // Handshake: a bare "FB01" in both directions, no length prefix.
    let mut hello = [0u8; 4];
    if !read_exact_or_eof(&mut s, &mut hello) || &hello != b"FB01" {
        return;
    }
    if s.write_all(b"FB01").is_err() {
        return;
    }

    let mut pending: Option<(u64, Vec<u8>)> = None;
    while let Some(frame) = read_frame(&mut s) {
        // Data phase: frames carry raw download bytes until the declared size.
        if let Some((total, mut buf)) = pending.take() {
            buf.extend_from_slice(&frame);
            if buf.len() as u64 >= total {
                log.lock().unwrap().downloads.push(buf);
                answer(&mut s, b"OKAY\0");
            } else {
                pending = Some((total, buf));
            }
            continue;
        }

        let cmd = String::from_utf8_lossy(&frame)
            .trim_end_matches('\0')
            .to_string();
        log.lock().unwrap().commands.push(cmd.clone());

        if let Some(var) = cmd.strip_prefix("getvar:") {
            match var {
                "all" => {
                    answer(&mut s, b"INFOproduct: fake-product\0");
                    answer(&mut s, b"INFOserialno: FAKE0001\0");
                    answer(&mut s, b"OKAY\0");
                }
                "product" => answer(&mut s, b"OKAYfake-product\0"),
                "max-download-size" => answer(&mut s, b"OKAY0x800000\0"),
                "has-slot:boot" | "has-slot:cache" => answer(&mut s, b"OKAYno\0"),
                "is-logical:boot" => answer(&mut s, b"FAILnot a logical partition\0"),
                "partition-size:boot" => answer(&mut s, b"OKAY0x1000000\0"),
                "partition-type:cache" => answer(&mut s, b"OKAYraw\0"),
                _ => answer(&mut s, b"FAILunknown variable\0"),
            }
        } else if let Some(size_hex) = cmd.strip_prefix("download:") {
            if faults.reject_download {
                answer(&mut s, b"FAILImage too large\0");
                continue;
            }
            let size = u64::from_str_radix(size_hex, 16).unwrap_or(0);
            // DATA + 8 hex digits: advertised per-packet limit (8 MiB).
            answer(&mut s, b"DATA00800000\0");
            pending = Some((size, Vec::new()));
        } else {
            // flash:/erase:/reboot*/continue/oem ... all acknowledge with OKAY.
            answer(&mut s, b"OKAY\0");
        }
    }
}

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_fastboot-rs")
}

fn run(args: &[&str]) -> Output {
    let mut cmd = Command::new(binary());
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run fastboot-rs")
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn temp_file(name: &str, bytes: &[u8]) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("fastboot-rs-{}-{id}-{name}", std::process::id()));
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn getvar_product_over_tcp() {
    let server = FakeBootloader::start(Faults {
        reject_download: false,
    });
    let out = run(&["-s", &server.spec(), "getvar", "product"]);
    let out_text = text(&out);
    assert!(out.status.success(), "getvar failed: {out_text}");
    assert!(
        out_text.contains("product: fake-product"),
        "unexpected output: {out_text}"
    );
    assert!(out_text.contains("Finished. Total time:"), "{out_text}");
    assert_eq!(server.commands(), vec!["getvar:product"]);
}

#[test]
fn getvar_all_prints_info_lines() {
    let server = FakeBootloader::start(Faults {
        reject_download: false,
    });
    let out = run(&["-s", &server.spec(), "getvar", "all"]);
    let out_text = text(&out);
    assert!(out.status.success(), "getvar all failed: {out_text}");
    assert!(
        out_text.contains("(bootloader) product: fake-product"),
        "{out_text}"
    );
    assert!(
        out_text.contains("(bootloader) serialno: FAKE0001"),
        "{out_text}"
    );
    assert_eq!(server.commands(), vec!["getvar:all"]);
}

#[test]
fn flash_sends_download_and_flash() {
    let server = FakeBootloader::start(Faults {
        reject_download: false,
    });
    let data: Vec<u8> = (0..4096usize).map(|i| (i % 251) as u8).collect();
    let image = temp_file("boot.img", &data);
    let out = run(&[
        "-s",
        &server.spec(),
        "flash",
        "boot",
        image.to_str().unwrap(),
    ]);
    let out_text = text(&out);
    assert!(out.status.success(), "flash failed: {out_text}");
    assert!(out_text.contains("Sending 'boot' (4 KB)"), "{out_text}");
    assert!(out_text.contains("Writing 'boot'"), "{out_text}");
    assert!(out_text.contains("OKAY"), "{out_text}");

    let commands = server.commands();
    for expected in [
        "getvar:has-slot:boot",
        "getvar:max-download-size",
        "getvar:is-logical:boot",
        "getvar:partition-size:boot",
        "download:00001000",
        "flash:boot",
    ] {
        assert!(
            commands.iter().any(|c| c == expected),
            "missing command {expected:?} in {commands:?}"
        );
    }
    let downloads = server.downloads();
    assert_eq!(downloads.len(), 1, "expected one download transfer");
    assert_eq!(downloads[0], data, "downloaded bytes differ from image");
    let _ = fs::remove_file(image);
}

#[test]
fn erase_and_reboot_bootloader() {
    let server = FakeBootloader::start(Faults {
        reject_download: false,
    });
    let out = run(&["-s", &server.spec(), "erase", "cache"]);
    let out_text = text(&out);
    assert!(out.status.success(), "erase failed: {out_text}");
    assert!(out_text.contains("Erasing 'cache'"), "{out_text}");
    assert!(out_text.contains("Finished. Total time:"), "{out_text}");

    let out = run(&["-s", &server.spec(), "reboot-bootloader"]);
    let out_text = text(&out);
    assert!(out.status.success(), "reboot failed: {out_text}");
    assert!(out_text.contains("Rebooting into bootloader"), "{out_text}");
    assert!(out_text.contains("OKAY"), "{out_text}");

    let commands = server.commands();
    assert!(commands.iter().any(|c| c == "erase:cache"), "{commands:?}");
    assert!(
        commands.iter().any(|c| c == "reboot-bootloader"),
        "{commands:?}"
    );
}

#[test]
fn flash_failure_exits_one_with_reason() {
    let server = FakeBootloader::start(Faults {
        reject_download: true,
    });
    let image = temp_file("too-big.img", &[0xAA; 4096]);
    let out = run(&[
        "-s",
        &server.spec(),
        "flash",
        "boot",
        image.to_str().unwrap(),
    ]);
    let out_text = text(&out);
    assert_eq!(out.status.code(), Some(1), "expected exit 1: {out_text}");
    assert!(
        out_text.contains("FAILED (remote: '") && out_text.contains("Image too large"),
        "missing remote reason: {out_text}"
    );
    assert!(
        out_text.contains("fastboot: error: Command failed"),
        "{out_text}"
    );
    assert!(
        !server.commands().iter().any(|c| c == "flash:boot"),
        "flash must not be sent after a failed download"
    );
    let _ = fs::remove_file(image);
}
