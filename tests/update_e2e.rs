#![cfg(windows)]
//! End-to-end tests for the AOSP-aligned `update` flow over the TCP transport.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

static NEXT_ID: AtomicU32 = AtomicU32::new(0);

#[derive(Clone)]
struct DeviceConfig {
    vars: HashMap<String, String>,
}

impl DeviceConfig {
    fn default_device() -> Self {
        let mut vars = HashMap::new();
        for (k, v) in [
            ("product", "test_device"),
            ("version-bootloader", "boot-1"),
            ("version-baseband", "base-1"),
            ("serialno", "TESTSERIAL001"),
            ("slot-count", "2"),
            ("current-slot", "a"),
            ("snapshot-update-status", "none"),
            ("super-partition-name", "super"),
            ("is-userspace", "yes"),
            ("max-download-size", "0x800000"),
        ] {
            vars.insert(k.to_string(), v.to_string());
        }
        Self { vars }
    }

    fn set(mut self, key: &str, value: &str) -> Self {
        self.vars.insert(key.to_string(), value.to_string());
        self
    }
}

#[derive(Default)]
struct ServerLog {
    commands: Vec<String>,
    downloads: Vec<Vec<u8>>,
}

struct FakeBootloader {
    port: u16,
    log: Arc<Mutex<ServerLog>>,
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
    let _ = s.write_all(&(payload.len() as u64).to_be_bytes());
    let _ = s.write_all(payload);
}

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

fn answer(s: &mut TcpStream, payload: &[u8]) {
    send_frame(s, payload);
}

fn handle_connection(mut s: TcpStream, log: Arc<Mutex<ServerLog>>, cfg: DeviceConfig) {
    let _ = s.set_nodelay(true);
    let mut hello = [0u8; 4];
    if !read_exact_or_eof(&mut s, &mut hello) || &hello != b"FB01" {
        return;
    }
    if s.write_all(b"FB01").is_err() {
        return;
    }
    let mut pending: Option<(u64, Vec<u8>)> = None;
    while let Some(frame) = read_frame(&mut s) {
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
            if let Some(v) = cfg.vars.get(var) {
                answer(&mut s, format!("OKAY{v}\0").as_bytes());
            } else if var.starts_with("has-slot:") {
                answer(&mut s, b"OKAYyes\0");
            } else if var.starts_with("is-logical:") {
                answer(&mut s, b"OKAYno\0");
            } else if var.starts_with("partition-size:") {
                answer(&mut s, b"OKAY0x1000000\0");
            } else {
                answer(&mut s, b"FAILunknown variable\0");
            }
        } else if let Some(size_hex) = cmd.strip_prefix("download:") {
            let size = u64::from_str_radix(size_hex, 16).unwrap_or(0);
            answer(&mut s, b"DATA00800000\0");
            pending = Some((size, Vec::new()));
        } else {
            answer(&mut s, b"OKAY\0");
        }
    }
}

impl FakeBootloader {
    fn start(cfg: DeviceConfig) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake bootloader");
        let port = listener.local_addr().unwrap().port();
        let log = Arc::new(Mutex::new(ServerLog::default()));
        let log_bg = log.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let log = log_bg.clone();
                let cfg = cfg.clone();
                thread::spawn(move || handle_connection(stream, log, cfg));
            }
        });
        Self { port, log }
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

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_fastboot-rs")
}

fn run_in(dir: Option<&PathBuf>, args: &[&str]) -> Output {
    let mut cmd = Command::new(binary());
    cmd.args(args).stdin(std::process::Stdio::null());
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    cmd.output().expect("run fastboot-rs")
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Build a stored-only ZIP archive (enough for update tests).
fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let len = data.len() as u32;
        let nlen = name.len() as u16;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method stored
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0u16.to_le_bytes()); // date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // made by
        central.extend_from_slice(&20u16.to_le_bytes()); // needed
        central.extend_from_slice(&0u16.to_le_bytes()); // flags
        central.extend_from_slice(&0u16.to_le_bytes()); // method
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&nlen.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    let count = entries.len() as u16;
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

fn temp_path(name: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("fastboot-update-{}-{id}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn update_aligns_with_aosp_tasks_and_super_update() {
    let server = FakeBootloader::start(
        DeviceConfig::default_device().set("snapshot-update-status", "merging"),
    );
    let boot = vec![0x11u8; 2048];
    let system = vec![0x22u8; 4096];
    let super_empty = vec![0x33u8; 512];
    let zip = make_zip(&[
        ("android-info.txt", b"require product=test_device\n"),
        ("boot.img", &boot),
        ("system.img", &system),
        ("super_empty.img", &super_empty),
    ]);
    let path = temp_path("update.zip");
    fs::write(&path, &zip).unwrap();

    let out = run_in(
        None,
        &["-s", &server.spec(), "update", path.to_str().unwrap()],
    );
    let out_text = text(&out);
    assert!(out.status.success(), "update failed: {out_text}");

    let cmds = server.commands();
    let action_cmds: Vec<&String> = cmds
        .iter()
        .filter(|c| {
            c.starts_with("set_active:")
                || c.starts_with("snapshot-update")
                || c.starts_with("download:")
                || c.starts_with("flash:")
                || c.starts_with("update-super")
                || c.as_str() == "reboot"
        })
        .collect();
    let expected = vec![
        "set_active:a".to_string(),
        "snapshot-update:cancel".to_string(),
        "download:00000800".to_string(),
        "flash:boot_a".to_string(),
        "download:00000200".to_string(),
        "update-super:super".to_string(),
        "download:00001000".to_string(),
        "flash:system_a".to_string(),
        "reboot".to_string(),
    ];
    assert_eq!(
        action_cmds.into_iter().cloned().collect::<Vec<_>>(),
        expected,
        "unexpected action sequence: {cmds:?}"
    );
    let downloads = server.downloads();
    assert_eq!(
        downloads.len(),
        3,
        "expected boot, super_empty and system downloads"
    );
    assert_eq!(downloads[0], boot);
    assert_eq!(downloads[1], super_empty);
    assert_eq!(downloads[2], system);
    let _ = fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn update_requires_android_info_and_checks_product() {
    let server = FakeBootloader::start(DeviceConfig::default_device());
    let zip = make_zip(&[
        ("android-info.txt", b"require product=other_device\n"),
        ("boot.img", &[0x11u8; 2048]),
    ]);
    let path = temp_path("bad.zip");
    fs::write(&path, &zip).unwrap();
    let out = run_in(
        None,
        &["-s", &server.spec(), "update", path.to_str().unwrap()],
    );
    let out_text = text(&out);
    assert_eq!(out.status.code(), Some(1), "expected failure: {out_text}");
    assert!(out_text.contains("requirements not met"), "{out_text}");
    let cmds = server.commands();
    assert!(
        !cmds
            .iter()
            .any(|c| c.starts_with("download:") || c.starts_with("flash:")),
        "must not flash when requirements fail: {cmds:?}"
    );

    // Missing android-info.txt is fatal.
    let zip = make_zip(&[("boot.img", &[0x11u8; 2048])]);
    let path2 = temp_path("noinfo.zip");
    fs::write(&path2, &zip).unwrap();
    let out = run_in(
        None,
        &["-s", &server.spec(), "update", path2.to_str().unwrap()],
    );
    let out_text = text(&out);
    assert_eq!(out.status.code(), Some(1), "{out_text}");
    assert!(out_text.contains("android-info.txt"), "{out_text}");
}

#[test]
fn update_defaults_to_update_zip_and_skips_snapshot_when_none() {
    let server = FakeBootloader::start(DeviceConfig::default_device());
    let zip = make_zip(&[
        ("android-info.txt", b"require product=test_device\n"),
        ("boot.img", &[0x44u8; 1024]),
    ]);
    let zip_path = temp_path("update.zip");
    fs::write(&zip_path, &zip).unwrap();
    let dir = zip_path.parent().unwrap().to_path_buf();
    let out = run_in(Some(&dir), &["-s", &server.spec(), "update"]);
    let out_text = text(&out);
    assert!(
        out.status.success(),
        "default update.zip failed: {out_text}"
    );
    let cmds = server.commands();
    assert!(
        !cmds.iter().any(|c| c.starts_with("snapshot-update")),
        "snapshot-update must not run when status is none: {cmds:?}"
    );
    assert!(cmds.iter().any(|c| c == "flash:boot_a"), "{cmds:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn flashall_from_product_out_uses_super_update_and_slot() {
    let server = FakeBootloader::start(DeviceConfig::default_device());
    let dir = temp_path("flashdir");
    let dir = dir.parent().unwrap().join("product");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("android-info.txt"),
        b"require product=test_device\n",
    )
    .unwrap();
    fs::write(dir.join("boot.img"), vec![0x55u8; 2048]).unwrap();
    fs::write(dir.join("system.img"), vec![0x66u8; 4096]).unwrap();
    fs::write(dir.join("super_empty.img"), vec![0x77u8; 512]).unwrap();

    let out = Command::new(binary())
        .args(["-s", &server.spec(), "flashall", "--skip-reboot"])
        .env("ANDROID_PRODUCT_OUT", &dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run flashall");
    let text = text(&out);
    assert!(out.status.success(), "flashall failed: {text}");
    let cmds = server.commands();
    let actions: Vec<&String> = cmds
        .iter()
        .filter(|c| {
            c.starts_with("set_active:")
                || c.starts_with("download:")
                || c.starts_with("flash:")
                || c.starts_with("update-super")
        })
        .collect();
    let expected = vec![
        "set_active:a".to_string(),
        "download:00000800".to_string(),
        "flash:boot_a".to_string(),
        "download:00000200".to_string(),
        "update-super:super".to_string(),
        "download:00001000".to_string(),
        "flash:system_a".to_string(),
    ];
    assert_eq!(
        actions.into_iter().cloned().collect::<Vec<_>>(),
        expected,
        "unexpected flashall actions: {cmds:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}
