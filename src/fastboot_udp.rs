//! Fastboot over UDP (official `-s udp:HOST[:PORT]`).
//!
//! Port of the AOSP `fastboot/udp.cpp` transport:
//!
//! - Header (4 bytes): `[id, flags, sequence_hi, sequence_lo]`
//! - Packet payload follows the header; `flags & 1` means "more packets follow".
//! - Handshake: `ID_DEVICE_QUERY` -> reply carries the next sequence number; then
//!   `ID_INITIALIZATION` carrying `[version, host_max_packet]` -> reply carries
//!   `[target_version, target_max_packet]`.
//! - Commands and responses are `ID_FASTBOOT` packets. A Read is an empty send
//!   that asks the device for data; a Write expects only empty acknowledgements.
//!
//! Retransmission: 500 ms response timeout, up to 120 attempts (matching AOSP's
//! `kMaxTransmissionAttempts = 60 * 1000 / 500`).

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use crate::error::{Error, Result};

/// Default port: official fastboot uses 5554 for `udp:host` (same default as TCP).
const DEFAULT_UDP_PORT: u16 = 5554;
/// Protocol version (`udp::kProtocolVersion`).
const PROTOCOL_VERSION: u16 = 1;
/// Host maximum packet size (`udp::kHostMaxPacketSize`).
const HOST_MAX_PACKET_SIZE: u16 = 8192;
/// Minimum packet size accepted from a device.
const MIN_PACKET_SIZE: u16 = 512;
const HEADER_SIZE: usize = 4;
const RESPONSE_TIMEOUT_MS: u64 = 500;
const MAX_CONNECT_ATTEMPTS: u32 = 4;
const MAX_TRANSMISSION_ATTEMPTS: u32 = 120;

const ID_ERROR: u8 = 0x00;
const ID_DEVICE_QUERY: u8 = 0x01;
const ID_INITIALIZATION: u8 = 0x02;
const ID_FASTBOOT: u8 = 0x03;

const FLAG_NONE: u8 = 0x00;
const FLAG_CONTINUATION: u8 = 0x01;

/// Parse `udp:host[:port]` into (host, port).
pub fn parse_udp_spec(spec: &str) -> Result<(String, u16)> {
    let rest = spec.strip_prefix("udp:").ok_or_else(|| {
        Error::msg(format!(
            "invalid network device spec: {spec} (expected udp:HOST[:PORT])"
        ))
    })?;
    if rest.is_empty() {
        return Err(Error::msg("missing host after \"udp:\""));
    }
    if let Some(stripped) = rest.strip_prefix('[') {
        if let Some((host, tail)) = stripped.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .map(|p| p.parse::<u16>())
                .transpose()
                .map_err(|_| Error::msg(format!("invalid port: {spec}")))?;
            return Ok((host.to_string(), port.unwrap_or(DEFAULT_UDP_PORT)));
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
        None => Ok((rest.to_string(), DEFAULT_UDP_PORT)),
    }
}

/// One 4-byte UDP fastboot header.
#[derive(Clone, Copy)]
struct Header {
    id: u8,
    flags: u8,
    sequence: u16,
}

impl Header {
    const fn new(id: u8, flags: u8, sequence: u16) -> Self {
        Self {
            id,
            flags,
            sequence,
        }
    }

    fn to_bytes(self) -> [u8; HEADER_SIZE] {
        let seq = self.sequence.to_be_bytes();
        [self.id, self.flags, seq[0], seq[1]]
    }

    /// Same sequence, response id equal to ours or an error response.
    fn matches(self, response: &[u8]) -> bool {
        response.len() >= HEADER_SIZE
            && response[2] == (self.sequence >> 8) as u8
            && response[3] == (self.sequence & 0xff) as u8
            && (response[0] == self.id || response[0] == ID_ERROR)
    }
}

/// UDP fastboot transport.
pub struct UdpFastboot {
    socket: UdpSocket,
    sequence: u16,
    max_data_length: usize,
    rx_packet: Vec<u8>,
}

impl UdpFastboot {
    /// Connect and perform the UDP initialisation handshake.
    pub fn connect(host: &str, port: u16) -> Result<Self> {
        let addr: SocketAddr = (host, port)
            .to_socket_addrs()
            .map_err(|e| Error::msg(format!("failed to resolve address {host}:{port}: {e}")))?
            .next()
            .ok_or_else(|| Error::msg(format!("cannot resolve address {host}:{port}")))?;
        let bind = if addr.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let socket = UdpSocket::bind(bind)
            .map_err(|e| Error::msg(format!("failed to bind UDP socket: {e}")))?;
        socket
            .connect(addr)
            .map_err(|e| Error::msg(format!("failed to connect UDP socket: {e}")))?;
        socket
            .set_read_timeout(Some(Duration::from_millis(RESPONSE_TIMEOUT_MS)))
            .map_err(|e| Error::msg(format!("failed to set UDP timeout: {e}")))?;

        let mut me = Self {
            socket,
            sequence: 0,
            max_data_length: (MIN_PACKET_SIZE as usize) - HEADER_SIZE,
            rx_packet: vec![0u8; MIN_PACKET_SIZE as usize],
        };
        me.initialize()?;
        Ok(me)
    }

    fn initialize(&mut self) -> Result<()> {
        self.sequence = 0;
        self.rx_packet.resize(MIN_PACKET_SIZE as usize, 0);
        let (rx, _) = self.send_data(ID_DEVICE_QUERY, &[], 4, MAX_CONNECT_ATTEMPTS)?;
        if rx.len() < 2 {
            return Err(Error::msg("invalid query response from target"));
        }
        self.sequence = u16::from_be_bytes([rx[0], rx[1]]);

        let init = [
            (PROTOCOL_VERSION >> 8) as u8,
            PROTOCOL_VERSION as u8,
            (HOST_MAX_PACKET_SIZE >> 8) as u8,
            HOST_MAX_PACKET_SIZE as u8,
        ];
        let (rx, _) = self.send_data(ID_INITIALIZATION, &init, 4, MAX_TRANSMISSION_ATTEMPTS)?;
        if rx.len() < 4 {
            return Err(Error::msg("invalid initialization response from target"));
        }
        let version = u16::from_be_bytes([rx[0], rx[1]]);
        if version < PROTOCOL_VERSION {
            return Err(Error::msg(format!(
                "target reported invalid protocol version {version}"
            )));
        }
        let packet_size = u16::from_be_bytes([rx[2], rx[3]]);
        if packet_size < MIN_PACKET_SIZE {
            return Err(Error::msg(format!(
                "target reported invalid packet size {packet_size}"
            )));
        }
        let packet_size = packet_size.min(HOST_MAX_PACKET_SIZE) as usize;
        self.max_data_length = packet_size - HEADER_SIZE;
        self.rx_packet.resize(packet_size, 0);
        Ok(())
    }

    /// Send a fastboot packet stream; returns received data (up to `rx_length`) and the total
    /// response data size reported by the device (used to detect overflow).
    fn send_data(
        &mut self,
        id: u8,
        tx_data: &[u8],
        rx_length: usize,
        attempts: u32,
    ) -> Result<(Vec<u8>, usize)> {
        let mut header;
        let mut rx_data = Vec::new();
        let mut rx_remaining = rx_length;
        let mut total_data_bytes = 0usize;
        let mut offset = 0usize;
        let mut remaining = tx_data.len();
        let mut first = true;

        while first || remaining > 0 {
            first = false;
            let packet_data_length = remaining.min(self.max_data_length);
            let flags = if remaining > self.max_data_length {
                FLAG_CONTINUATION
            } else {
                FLAG_NONE
            };
            header = Header::new(id, flags, self.sequence);
            let chunk = &tx_data[offset..offset + packet_data_length];
            let bytes = self.send_single_packet(
                &mut header,
                chunk,
                &mut rx_data,
                &mut rx_remaining,
                attempts,
            )?;
            total_data_bytes += bytes;
            offset += packet_data_length;
            remaining -= packet_data_length;
        }
        Ok((rx_data, total_data_bytes))
    }

    fn send_single_packet(
        &mut self,
        header: &mut Header,
        tx_data: &[u8],
        rx_data: &mut Vec<u8>,
        rx_remaining: &mut usize,
        attempts: u32,
    ) -> Result<usize> {
        let mut attempts_left = attempts;
        let mut total_data_bytes = 0usize;
        let mut error_text = String::new();
        let mut current_tx: &[u8] = tx_data;

        while attempts_left > 0 {
            self.send_one(header, current_tx)?;

            let mut response_len: Option<usize> = None;
            while response_len.is_none() {
                match self.socket.recv(&mut self.rx_packet) {
                    Ok(n) if n >= HEADER_SIZE => {
                        if header.matches(&self.rx_packet[..n]) {
                            response_len = Some(n);
                        }
                    }
                    Ok(_) => return Err(Error::msg("protocol error: incomplete header")),
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        break;
                    }
                    Err(e) => return Err(Error::msg(format!("UDP receive failed: {e}"))),
                }
            }

            let Some(n) = response_len else {
                attempts_left -= 1;
                if attempts_left == 0 {
                    return Err(Error::msg("no response from target"));
                }
                continue;
            };

            self.sequence = self.sequence.wrapping_add(1);
            let response_id = self.rx_packet[0];
            let response_flags = self.rx_packet[1];
            let payload = &self.rx_packet[HEADER_SIZE..n];
            if response_id == ID_ERROR {
                error_text.push_str(&String::from_utf8_lossy(payload));
            } else {
                total_data_bytes += payload.len();
                let take = payload.len().min(*rx_remaining);
                if take > 0 {
                    rx_data.extend_from_slice(&payload[..take]);
                    *rx_remaining -= take;
                }
            }

            if response_flags & FLAG_CONTINUATION != 0 {
                attempts_left = attempts;
                header.id = response_id;
                header.flags = FLAG_NONE;
                header.sequence = self.sequence;
                current_tx = &[];
                continue;
            }
            break;
        }

        if attempts_left == 0 {
            return Err(Error::msg("no response from target"));
        }
        if !error_text.is_empty() && self.rx_packet[0] == ID_ERROR {
            return Err(Error::msg(format!("target reported error: {error_text}")));
        }
        Ok(total_data_bytes)
    }

    fn send_one(&self, header: &Header, data: &[u8]) -> Result<()> {
        let bytes = header.to_bytes();
        let mut packet = Vec::with_capacity(HEADER_SIZE + data.len());
        packet.extend_from_slice(&bytes);
        packet.extend_from_slice(data);
        self.socket
            .send(&packet)
            .map_err(|e| Error::msg(format!("UDP send failed: {e}")))?;
        Ok(())
    }

    /// Send a command or response stream (fastboot `Write`).
    pub fn send(&mut self, data: &[u8]) -> Result<()> {
        crate::trace!("-> {} bytes (udp)", data.len());
        let (_, total) = self.send_data(ID_FASTBOOT, data, 0, MAX_TRANSMISSION_ATTEMPTS)?;
        if total > 0 {
            return Err(Error::msg("target sent fastboot data out-of-turn"));
        }
        Ok(())
    }

    /// Read the next fastboot response (fastboot `Read`).
    pub fn read_response(&mut self) -> Result<Vec<u8>> {
        // The response stream can span multiple UDP packets (continuation flag),
        // so allow up to the caller's 1 MiB fastboot buffer.
        const READ_LIMIT: usize = 1 << 20;
        let (data, total) =
            self.send_data(ID_FASTBOOT, &[], READ_LIMIT, MAX_TRANSMISSION_ATTEMPTS)?;
        if total > READ_LIMIT {
            return Err(Error::msg(
                "receive overflow, target sent too much fastboot data",
            ));
        }
        crate::trace!("<- {} bytes (udp)", data.len());
        Ok(data)
    }

    pub fn close(&mut self) {
        // Dropping/re-binding is not needed; the socket closes with the struct.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn spawn_fake_udp(next_seq: u16, packet_size: u16) -> (SocketAddr, thread::JoinHandle<()>) {
        let srv = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = srv.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut buf = [0u8; 8192];
            // Query: header seq 0, payload carries the next expected sequence.
            let (n, peer) = srv.recv_from(&mut buf).unwrap();
            assert_eq!(n, HEADER_SIZE);
            assert_eq!(&buf[..4], &[ID_DEVICE_QUERY, 0, 0, 0]);
            let mut out = vec![ID_DEVICE_QUERY, 0, 0, 0];
            out.extend_from_slice(&next_seq.to_be_bytes());
            srv.send_to(&out, peer).unwrap();

            // Init: reply echoes the request sequence and carries version + max packet.
            let (n, peer) = srv.recv_from(&mut buf).unwrap();
            assert_eq!(buf[0], ID_INITIALIZATION);
            assert!(n >= HEADER_SIZE);
            let seq = [buf[2], buf[3]];
            let mut init_reply = vec![ID_INITIALIZATION, 0, seq[0], seq[1]];
            init_reply.extend_from_slice(&PROTOCOL_VERSION.to_be_bytes());
            init_reply.extend_from_slice(&packet_size.to_be_bytes());
            srv.send_to(&init_reply, peer).unwrap();

            // A write receives an empty acknowledgement with the same sequence.
            let (n, peer) = srv.recv_from(&mut buf).unwrap();
            assert_eq!(buf[0], ID_FASTBOOT);
            assert!(n >= HEADER_SIZE);
            let seq = [buf[2], buf[3]];
            let ack = vec![ID_FASTBOOT, 0, seq[0], seq[1]];
            srv.send_to(&ack, peer).unwrap();

            // A read sends an empty request; answer with an OKAY payload.
            let (n, peer) = srv.recv_from(&mut buf).unwrap();
            assert_eq!(n, HEADER_SIZE);
            assert_eq!(buf[0], ID_FASTBOOT);
            let seq = [buf[2], buf[3]];
            let mut reply = vec![ID_FASTBOOT, 0, seq[0], seq[1]];
            reply.extend_from_slice(b"OKAY\0");
            srv.send_to(&reply, peer).unwrap();
        });
        (addr, handle)
    }

    #[test]
    fn parses_default_and_explicit_ports() {
        assert_eq!(
            parse_udp_spec("udp:192.168.0.9").unwrap(),
            ("192.168.0.9".into(), 5554)
        );
        assert_eq!(
            parse_udp_spec("udp:host:1234").unwrap(),
            ("host".into(), 1234)
        );
        assert_eq!(
            parse_udp_spec("udp:[::1]:9999").unwrap(),
            ("::1".into(), 9999)
        );
        assert!(parse_udp_spec("tcp:host").is_err());
    }

    #[test]
    fn handshake_and_command_roundtrip() {
        let (addr, handle) = spawn_fake_udp(0x1234, 2048);
        let mut udp = UdpFastboot::connect(&addr.ip().to_string(), addr.port()).unwrap();
        assert_eq!(udp.sequence, 0x1235);
        assert_eq!(udp.max_data_length, 2048 - HEADER_SIZE);
        udp.send(b"getvar:product").unwrap();
        let resp = udp.read_response().unwrap();
        assert_eq!(resp, b"OKAY\0");
        handle.join().unwrap();
    }
}
