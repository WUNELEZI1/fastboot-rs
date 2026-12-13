//! Fastboot over TCP (official `-s tcp:HOST[:PORT]`).
//!
//! Shares the protocol layer with the USB backend; only framing differs:
//!
//! - After connecting, exchange a bare 4-byte `FB01` (with **no** length prefix);
//! - Every later message (command, data, response) is `[u64 big-endian length][payload]` in both directions.
//!
//! This matches AOSP `fastboot/tcp.cpp` `TcpTransport::Write/Read`: commands carry no NUL
//! terminator (the header gives the length), while response text inside the payload (`OKAY...`) keeps its trailing NUL.
//! UDP is handled by [`unsupported_udp`].

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::error::{Error, Result};

/// Default port: official fastboot uses 5554 for `tcp:host` (emulator console port + 1).
const DEFAULT_TCP_PORT: u16 = 5554;
/// Per-frame cap, preventing huge allocations from a malformed peer.
const MAX_FRAME: usize = 1 << 30;
/// Single socket read timeout; retried until [`MAX_IDLE_ROUNDS`] elapse.
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// Idle retry rounds (~120 s), matching the USB path's patience.
const MAX_IDLE_ROUNDS: u32 = 60;

/// Parse `tcp:host[:port]` into (host, port).
pub fn parse_tcp_spec(spec: &str) -> Result<(String, u16)> {
    let rest = spec.strip_prefix("tcp:").ok_or_else(|| {
        Error::msg(format!(
            "invalid network device spec: {spec} (expected tcp:HOST[:PORT])"
        ))
    })?;
    if rest.is_empty() {
        return Err(Error::msg("missing host after \"tcp:\""));
    }
    // IPv6 looks like tcp:[::1]:5555
    if let Some(stripped) = rest.strip_prefix('[') {
        if let Some((host, tail)) = stripped.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .map(|p| p.parse::<u16>())
                .transpose()
                .map_err(|_| Error::msg(format!("invalid port: {spec}")))?;
            return Ok((host.to_string(), port.unwrap_or(DEFAULT_TCP_PORT)));
        }
        return Err(Error::msg(format!(
            "IPv6 address is missing the closing bracket: {spec}"
        )));
    }
    match rest.rsplit_once(':') {
        Some((host, port)) => {
            let port = port
                .parse::<u16>()
                .map_err(|_| Error::msg(format!("invalid port: {spec}")))?;
            Ok((host.to_string(), port))
        }
        None => Ok((rest.to_string(), DEFAULT_TCP_PORT)),
    }
}

/// UDP is not implemented: fail loudly instead of silently.
pub fn unsupported_udp(spec: &str) -> Error {
    Error::msg(format!(
        "UDP transport is not supported ({spec}); use tcp:HOST[:PORT] or USB instead"
    ))
}

/// TCP transport: all messages are length-framed (only the `FB01` handshake is a bare 4 bytes).
pub struct TcpFastboot {
    stream: TcpStream,
}

impl TcpFastboot {
    pub fn connect(host: &str, port: u16) -> Result<Self> {
        let addr = (host, port)
            .to_socket_addrs()
            .map_err(|e| Error::msg(format!("failed to resolve address {host}:{port}: {e}")))?
            .next()
            .ok_or_else(|| Error::msg(format!("cannot resolve address {host}:{port}")))?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .map_err(|e| Error::msg(format!("failed to connect to {host}:{port}: {e}")))?;
        stream
            .set_read_timeout(Some(READ_TIMEOUT))
            .map_err(|e| Error::msg(format!("failed to set read timeout: {e}")))?;
        stream
            .set_nodelay(true)
            .map_err(|_| Error::msg("failed to set TCP_NODELAY"))?;

        let mut me = Self { stream };
        // The init message is a bare 4-byte payload without a length prefix (AOSP tcp.cpp behaviour).
        me.stream
            .write_all(b"FB01")
            .map_err(|e| Error::msg(format!("failed to send TCP init message: {e}")))?;
        me.stream
            .flush()
            .map_err(|e| Error::msg(format!("failed to flush TCP stream: {e}")))?;
        let mut hello = [0u8; 4];
        me.read_exact_retry(&mut hello)
            .map_err(|e| Error::msg(format!("failed to read TCP init response: {e}")))?;
        if &hello != b"FB01" {
            return Err(Error::msg(
                "Unrecognized initialization message. Target may not support TCP fastboot",
            ));
        }
        Ok(me)
    }

    /// Send a message (command or data) with an 8-byte big-endian length prefix.
    pub fn send(&mut self, data: &[u8]) -> Result<()> {
        crate::trace!("-> {} bytes", data.len());
        self.send_frame(data)
    }

    fn send_frame(&mut self, data: &[u8]) -> Result<()> {
        let len = (data.len() as u64).to_be_bytes();
        self.stream
            .write_all(&len)
            .and_then(|_| self.stream.write_all(data))
            .and_then(|_| self.stream.flush())
            .map_err(|e| Error::msg(format!("TCP write failed: {e}")))
    }

    /// Read one complete response frame (payload verbatim, possibly with a trailing NUL).
    pub fn read_response(&mut self) -> Result<Vec<u8>> {
        let mut len_buf = [0u8; 8];
        self.read_exact_retry(&mut len_buf)
            .map_err(|e| Error::msg(format!("failed to read message length: {e}")))?;
        let len = u64::from_be_bytes(len_buf);
        // Compare in the u64 domain: on 32-bit targets `len as usize` truncates >4 GiB to a small value,
        // bypassing the check and desynchronising lengths.
        if len > MAX_FRAME as u64 {
            return Err(Error::msg(format!(
                "invalid response frame length ({len} bytes); not a fastboot server?"
            )));
        }
        let mut payload = vec![0u8; len as usize];
        self.read_exact_retry(&mut payload)
            .map_err(|e| Error::msg(format!("failed to read message body: {e}")))?;
        crate::trace!("<- {} bytes", payload.len());
        Ok(payload)
    }

    /// `read_exact` with idle-timeout retries: slow links or erases may pause data briefly.
    fn read_exact_retry(&mut self, buf: &mut [u8]) -> Result<()> {
        let mut got = 0usize;
        let mut idle = 0u32;
        while got < buf.len() {
            match self.stream.read(&mut buf[got..]) {
                Ok(0) => {
                    return Err(Error::msg("connection closed"));
                }
                Ok(n) => {
                    got += n;
                    idle = 0;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    idle += 1;
                    if idle > MAX_IDLE_ROUNDS {
                        return Err(Error::msg("timed out"));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(Error::msg(format!("TCP read failed: {e}"))),
            }
        }
        Ok(())
    }

    pub fn close(&mut self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn parse_specs() {
        assert_eq!(
            parse_tcp_spec("tcp:localhost:5555").unwrap(),
            ("localhost".into(), 5555)
        );
        assert_eq!(
            parse_tcp_spec("tcp:127.0.0.1").unwrap(),
            ("127.0.0.1".into(), 5554)
        );
        assert_eq!(
            parse_tcp_spec("tcp:[::1]:6000").unwrap(),
            ("::1".into(), 6000)
        );
        assert!(parse_tcp_spec("usb:1").is_err());
        assert!(unsupported_udp("udp:1.2.3.4:5").to_string().contains("UDP"));
    }

    // ---- minimal test server: AOSP-compatible length framing ----

    fn read_frame(sock: &mut TcpStream) -> Vec<u8> {
        let mut len = [0u8; 8];
        sock.read_exact(&mut len).unwrap();
        let n = u64::from_be_bytes(len) as usize;
        let mut buf = vec![0u8; n];
        sock.read_exact(&mut buf).unwrap();
        buf
    }

    fn write_frame(sock: &mut TcpStream, data: &[u8]) {
        sock.write_all(&(data.len() as u64).to_be_bytes()).unwrap();
        sock.write_all(data).unwrap();
    }

    #[test]
    fn frames_are_u64_be_length_prefixed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();

            // 0) FB01: bare 4 bytes, no length prefix
            let mut hello = [0u8; 4];
            sock.read_exact(&mut hello).unwrap();
            assert_eq!(&hello, b"FB01");
            sock.write_all(b"FB01").unwrap();

            // 1) commands must carry an 8-byte big-endian length
            let cmd = read_frame(&mut sock);
            assert_eq!(cmd, b"getvar:version");
            write_frame(&mut sock, b"OKAY0.4\0");

            // 2) download command + data frame + OKAY
            let cmd = read_frame(&mut sock);
            assert_eq!(cmd, b"download:00000010");
            write_frame(&mut sock, b"DATA0010\0");
            let payload = read_frame(&mut sock);
            assert_eq!(payload.len(), 16);
            assert_eq!(payload, vec![0xABu8; 16]);
            write_frame(&mut sock, b"OKAY\0");

            // 3) flash
            let cmd = read_frame(&mut sock);
            assert_eq!(cmd, b"flash:boot");
            write_frame(&mut sock, b"OKAY\0");
        });

        let mut c = TcpFastboot::connect("127.0.0.1", port).unwrap();
        c.send(b"getvar:version").unwrap();
        assert_eq!(c.read_response().unwrap(), b"OKAY0.4\0");

        c.send(b"download:00000010").unwrap();
        assert_eq!(c.read_response().unwrap(), b"DATA0010\0");
        c.send(&[0xABu8; 16]).unwrap();
        assert_eq!(c.read_response().unwrap(), b"OKAY\0");

        c.send(b"flash:boot").unwrap();
        assert_eq!(c.read_response().unwrap(), b"OKAY\0");
        server.join().unwrap();
    }

    /// The header byte order must be **big-endian** (as official); little-endian parses as an astronomical length.
    #[test]
    fn frame_header_is_big_endian() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut hello = [0u8; 4];
            sock.read_exact(&mut hello).unwrap();
            sock.write_all(b"FB01").unwrap();

            let mut raw = [0u8; 8];
            sock.read_exact(&mut raw).unwrap();
            // a 20-byte command -> 00 00 00 00 00 00 00 14
            assert_eq!(raw, [0, 0, 0, 0, 0, 0, 0, 20]);
            let mut body = vec![0u8; 20];
            sock.read_exact(&mut body).unwrap();
            assert_eq!(&body, b"getvar:has-slot:boot");
            write_frame(&mut sock, b"OKAYyes\0");
        });

        let mut c = TcpFastboot::connect("127.0.0.1", port).unwrap();
        c.send(b"getvar:has-slot:boot").unwrap();
        assert_eq!(c.read_response().unwrap(), b"OKAYyes\0");
        server.join().unwrap();
    }

    #[test]
    fn rejects_oversized_frame_header() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut hello = [0u8; 4];
            sock.read_exact(&mut hello).unwrap();
            sock.write_all(b"FB01").unwrap();
            // claims 4 GiB
            sock.write_all(&(4u64 * 1024 * 1024 * 1024).to_be_bytes())
                .unwrap();
        });

        let mut c = TcpFastboot::connect("127.0.0.1", port).unwrap();
        let err = c.read_response().unwrap_err().to_string();
        assert!(
            err.contains("invalid response frame length"),
            "unexpected: {err}"
        );
        server.join().unwrap();
    }
}
