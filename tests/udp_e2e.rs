#![cfg(windows)]
//! End-to-end test for `-s udp:HOST[:PORT]` (AOSP UDP fastboot transport).

use std::net::UdpSocket;
use std::process::Command;
use std::thread;
use std::time::Duration;

#[test]
fn getvar_product_over_udp() {
    let srv = UdpSocket::bind(("127.0.0.1", 0)).expect("bind udp fake");
    let port = srv.local_addr().unwrap().port();
    srv.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

    let handle = thread::spawn(move || {
        let mut buf = [0u8; 8192];
        // DEVICE_QUERY: reply header seq matches request, payload = next sequence.
        let (n, peer) = srv.recv_from(&mut buf).unwrap();
        assert_eq!(n, 4);
        assert_eq!(buf[0], 0x01);
        let mut out = vec![0x01, 0, buf[2], buf[3]];
        out.extend_from_slice(&5u16.to_be_bytes());
        srv.send_to(&out, peer).unwrap();

        // INITIALIZATION: reply version=1, packet_size=8192.
        let (n, peer) = srv.recv_from(&mut buf).unwrap();
        assert!(n >= 8);
        assert_eq!(buf[0], 0x02);
        let seq = [buf[2], buf[3]];
        let mut out = vec![0x02, 0, seq[0], seq[1]];
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&8192u16.to_be_bytes());
        srv.send_to(&out, peer).unwrap();

        // Command write -> empty ACK.
        let (n, peer) = srv.recv_from(&mut buf).unwrap();
        assert_eq!(buf[0], 0x03);
        assert!(n > 4);
        assert_eq!(&buf[4..n], b"getvar:product");
        let ack = vec![0x03, 0, buf[2], buf[3]];
        srv.send_to(&ack, peer).unwrap();

        // Read request -> OKAY payload.
        let (n, peer) = srv.recv_from(&mut buf).unwrap();
        assert_eq!(n, 4);
        let mut reply = vec![0x03, 0, buf[2], buf[3]];
        reply.extend_from_slice(b"OKAYudp_device\0");
        srv.send_to(&reply, peer).unwrap();
    });

    let out = Command::new(env!("CARGO_BIN_EXE_fastboot-rs"))
        .args(["-s", &format!("udp:127.0.0.1:{port}"), "getvar", "product"])
        .output()
        .expect("run fastboot-rs");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "udp getvar failed: {text}");
    assert!(text.contains("product: udp_device"), "{text}");
    handle.join().unwrap();
}
