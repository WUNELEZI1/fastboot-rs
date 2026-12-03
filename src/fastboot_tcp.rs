//! Fastboot over TCP（对应官方 `-s tcp:HOST[:PORT]`）。
//!
//! 与 USB 后端共用同一套协议层，区别只在传输分帧：
//!
//! - 连接建立后先交换 4 字节裸消息 `FB01`（**不带**长度前缀）；
//! - 之后**每条消息**（命令、数据、响应）都是 `[u64 大端长度][payload]`，双向一致。
//!
//! 这与 AOSP `fastboot/tcp.cpp` 的 `TcpTransport::Write/Read` 一致：命令不带 NUL
//! 终止符，长度由帧头给出；payload 内部的响应文本（`OKAY...`）仍按协议保留结尾 NUL。
//! UDP 见 [`unsupported_udp`]。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::error::{Error, Result};

/// 默认端口：官方 fastboot 对 `tcp:host` 缺省使用 5554（emulator 控制台端口 + 1）。
const DEFAULT_TCP_PORT: u16 = 5554;
/// 单帧上限，防御异常实现导致巨量分配。
const MAX_FRAME: usize = 1 << 30;
/// 单次 socket 读超时；超时后重试，直到累计超过 [`MAX_IDLE_ROUNDS`]。
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// 空转重试轮数（约 120 秒），与 USB 路径的重试耐心保持一致。
const MAX_IDLE_ROUNDS: u32 = 60;

/// 解析 `tcp:host[:port]`，返回 (host, port)。
pub fn parse_tcp_spec(spec: &str) -> Result<(String, u16)> {
    let rest = spec
        .strip_prefix("tcp:")
        .ok_or_else(|| Error::msg(format!("非法网络设备描述: {spec}（应为 tcp:HOST[:PORT]）")))?;
    if rest.is_empty() {
        return Err(Error::msg("tcp: 后缺少主机名"));
    }
    // IPv6 形如 tcp:[::1]:5555
    if let Some(stripped) = rest.strip_prefix('[') {
        if let Some((host, tail)) = stripped.split_once(']') {
            let port = tail
                .strip_prefix(':')
                .map(|p| p.parse::<u16>())
                .transpose()
                .map_err(|_| Error::msg(format!("端口非法: {spec}")))?;
            return Ok((host.to_string(), port.unwrap_or(DEFAULT_TCP_PORT)));
        }
        return Err(Error::msg(format!("IPv6 地址缺少右括号: {spec}")));
    }
    match rest.rsplit_once(':') {
        Some((host, port)) => {
            let port = port
                .parse::<u16>()
                .map_err(|_| Error::msg(format!("端口非法: {spec}")))?;
            Ok((host.to_string(), port))
        }
        None => Ok((rest.to_string(), DEFAULT_TCP_PORT)),
    }
}

/// UDP 目前未实现：明确报错，避免静默失败。
pub fn unsupported_udp(spec: &str) -> Error {
    Error::msg(format!(
        "暂不支持 UDP 传输（{spec}）；请使用 tcp:HOST[:PORT] 或 USB"
    ))
}

/// TCP 传输：所有消息均为长度帧（仅 `FB01` 握手是裸 4 字节）。
pub struct TcpFastboot {
    stream: TcpStream,
}

impl TcpFastboot {
    pub fn connect(host: &str, port: u16) -> Result<Self> {
        let addr = (host, port)
            .to_socket_addrs()
            .map_err(|e| Error::msg(format!("解析地址失败 {host}:{port}: {e}")))?
            .next()
            .ok_or_else(|| Error::msg(format!("无法解析地址 {host}:{port}")))?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
            .map_err(|e| Error::msg(format!("连接 {host}:{port} 失败: {e}")))?;
        stream
            .set_read_timeout(Some(READ_TIMEOUT))
            .map_err(|e| Error::msg(format!("设置读超时失败: {e}")))?;
        stream
            .set_nodelay(true)
            .map_err(|_| Error::msg("设置 TCP_NODELAY 失败"))?;

        let mut me = Self { stream };
        // 初始化消息是 4 字节裸 payload，不带长度前缀（AOSP tcp.cpp 行为）。
        me.stream
            .write_all(b"FB01")
            .map_err(|e| Error::msg(format!("发送 TCP 初始化消息失败: {e}")))?;
        me.stream
            .flush()
            .map_err(|e| Error::msg(format!("TCP flush 失败: {e}")))?;
        let mut hello = [0u8; 4];
        me.read_exact_retry(&mut hello)
            .map_err(|e| Error::msg(format!("读取 TCP 初始化响应失败: {e}")))?;
        if &hello != b"FB01" {
            return Err(Error::msg(
                "Unrecognized initialization message. Target may not support TCP fastboot",
            ));
        }
        Ok(me)
    }

    /// 发送一条消息（命令或数据），统一加 8 字节大端长度前缀。
    pub fn send(&mut self, data: &[u8]) -> Result<()> {
        self.send_frame(data)
    }

    fn send_frame(&mut self, data: &[u8]) -> Result<()> {
        let len = (data.len() as u64).to_be_bytes();
        self.stream
            .write_all(&len)
            .and_then(|_| self.stream.write_all(data))
            .and_then(|_| self.stream.flush())
            .map_err(|e| Error::msg(format!("TCP 写入失败: {e}")))
    }

    /// 读取一条完整响应帧（payload 原样返回，可能带结尾 NUL）。
    pub fn read_response(&mut self) -> Result<Vec<u8>> {
        let mut len_buf = [0u8; 8];
        self.read_exact_retry(&mut len_buf)?;
        let len = u64::from_be_bytes(len_buf);
        // 必须在 u64 域比较：32 位下 `len as usize` 会把 >4 GiB 截断成小值，
        // 从而绕过检查并造成长度错位。
        if len > MAX_FRAME as u64 {
            return Err(Error::msg(format!(
                "响应帧长度异常（{len} 字节），可能不是 fastboot 服务端"
            )));
        }
        let mut payload = vec![0u8; len as usize];
        self.read_exact_retry(&mut payload)?;
        Ok(payload)
    }

    /// `read_exact` + 空闲超时重试：设备在慢速链路/擦除后可能短时间内无数据。
    fn read_exact_retry(&mut self, buf: &mut [u8]) -> Result<()> {
        let mut got = 0usize;
        let mut idle = 0u32;
        while got < buf.len() {
            match self.stream.read(&mut buf[got..]) {
                Ok(0) => {
                    return Err(Error::msg(if got == 0 {
                        "TCP 连接被对端关闭"
                    } else {
                        "TCP 连接在帧中途被关闭"
                    }));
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
                        return Err(Error::msg("TCP 读取超时（设备无响应）"));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(Error::msg(format!("TCP 读取失败: {e}"))),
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

    // ---- 测试用最小服务端：与 AOSP 一致的长度帧 ----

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

            // 0) FB01：裸 4 字节，不带长度前缀
            let mut hello = [0u8; 4];
            sock.read_exact(&mut hello).unwrap();
            assert_eq!(&hello, b"FB01");
            sock.write_all(b"FB01").unwrap();

            // 1) 命令必须带 8 字节大端长度
            let cmd = read_frame(&mut sock);
            assert_eq!(cmd, b"getvar:version");
            write_frame(&mut sock, b"OKAY0.4\0");

            // 2) download 命令 + 数据帧 + OKAY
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

    /// 帧头字节序必须是**大端**（与官方一致）；小端会被对端解析成天文数字长度。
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
            // 20 字节命令 → 00 00 00 00 00 00 00 14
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
            // 声称 4 GiB
            sock.write_all(&(4u64 * 1024 * 1024 * 1024).to_be_bytes())
                .unwrap();
        });

        let mut c = TcpFastboot::connect("127.0.0.1", port).unwrap();
        let err = c.read_response().unwrap_err().to_string();
        assert!(err.contains("长度异常"), "unexpected: {err}");
        server.join().unwrap();
    }
}
