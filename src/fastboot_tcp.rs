//! Fastboot over TCP（对应官方 `-s tcp:HOST[:PORT]`）。
//!
//! 与 USB 后端共用同一套协议层：字节流完全一致，区别只在传输与响应分帧。
//! 响应按 fastboot 规范以 NUL 结尾；读超时且已收到完整状态行时视为本次响应结束
//! （部分设备/实现不补 NUL）。UDP 见 [`unsupported_udp`]。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::error::{Error, Result};

/// 默认端口：官方 fastboot 对 `tcp:host` 缺省使用 5554（emulator 控制台端口 + 1）。
const DEFAULT_TCP_PORT: u16 = 5554;
/// 单次响应读取上限，防御异常实现导致无限累积。
const MAX_RESPONSE: usize = 1 << 20;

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

/// TCP 传输：持有连接与未消费的响应字节。
pub struct TcpFastboot {
    stream: TcpStream,
    /// 已从 socket 读出但尚未被上层消费的字节（可能包含多条响应）。
    pending: Vec<u8>,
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
            .set_read_timeout(Some(Duration::from_secs(2)))
            .map_err(|e| Error::msg(format!("设置读超时失败: {e}")))?;
        stream
            .set_nodelay(true)
            .map_err(|e| Error::msg(format!("设置 TCP_NODELAY 失败: {e}")))?;
        let mut me = Self {
            stream,
            pending: Vec::new(),
        };
        // 与官方一致：TCP/UDP fastboot 先交换 4 字节初始化消息 "FB01"。
        me.send(b"FB01")?;
        let mut hello = [0u8; 4];
        me.stream
            .read_exact(&mut hello)
            .map_err(|e| Error::msg(format!("读取 TCP 初始化响应失败: {e}")))?;
        if &hello != b"FB01" {
            return Err(Error::msg(
                "Unrecognized initialization message. Target may not support TCP fastboot",
            ));
        }
        Ok(me)
    }

    /// 发送一段协议字节（命令或数据）。
    pub fn send(&mut self, data: &[u8]) -> Result<()> {
        self.stream
            .write_all(data)
            .map_err(|e| Error::msg(format!("TCP 写入失败: {e}")))?;
        self.stream
            .flush()
            .map_err(|e| Error::msg(format!("TCP flush 失败: {e}")))?;
        Ok(())
    }

    /// 读取一条完整响应（含结尾 NUL，若有）。
    ///
    /// 分帧规则：
    /// - 已有 NUL → 取到 NUL（含）为止；
    /// - 读超时但已收到至少 4 字节状态 → 视为该条响应结束（兼容不补 NUL 的实现）；
    /// - 连接被对端关闭 → 已收到状态则返回，否则报错。
    pub fn read_response(&mut self) -> Result<Vec<u8>> {
        loop {
            if let Some(pos) = self.pending.iter().position(|&b| b == 0) {
                let resp: Vec<u8> = self.pending.drain(..=pos).collect();
                return Ok(resp);
            }
            if self.pending.len() > MAX_RESPONSE {
                return Err(Error::msg("响应过长，可能不是 fastboot 服务端"));
            }
            let mut tmp = [0u8; 4096];
            match self.stream.read(&mut tmp) {
                Ok(0) => {
                    if self.pending.len() >= 4 {
                        return Ok(std::mem::take(&mut self.pending));
                    }
                    return Err(Error::msg("TCP 连接被对端关闭"));
                }
                Ok(n) => self.pending.extend_from_slice(&tmp[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if self.pending.len() >= 4 {
                        return Ok(std::mem::take(&mut self.pending));
                    }
                }
                Err(e) => return Err(Error::msg(format!("TCP 读取失败: {e}"))),
            }
        }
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

    /// 起一个最小 fastboot 服务端，验证「命令 → 响应」与「下载 → OKAY」分帧。
    #[test]
    fn client_server_handshake_and_download() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            // 0) FB01 初始化握手
            let n = sock.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"FB01");
            sock.write_all(b"FB01").unwrap();
            // 1) getvar:version
            let n = sock.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"getvar:version");
            sock.write_all(b"OKAY0.4\0").unwrap();
            // 2) download:00000010 → DATA0010 → 16 字节 → OKAY
            let n = sock.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"download:00000010");
            sock.write_all(b"DATA0010\0").unwrap();
            let mut acc = 0usize;
            while acc < 16 {
                let n = sock.read(&mut buf).unwrap();
                acc += n;
            }
            sock.write_all(b"OKAY\0").unwrap();
            // 3) flash:boot → OKAY
            let n = sock.read(&mut buf).unwrap();
            assert_eq!(&buf[..n], b"flash:boot");
            sock.write_all(b"OKAY\0").unwrap();
        });

        let mut c = TcpFastboot::connect("127.0.0.1", port).unwrap();
        c.send(b"getvar:version").unwrap();
        let r = c.read_response().unwrap();
        assert_eq!(r, b"OKAY0.4\0");

        c.send(b"download:00000010").unwrap();
        let r = c.read_response().unwrap();
        assert_eq!(r, b"DATA0010\0");
        c.send(&[0xABu8; 16]).unwrap();
        let r = c.read_response().unwrap();
        assert_eq!(r, b"OKAY\0");

        c.send(b"flash:boot").unwrap();
        let r = c.read_response().unwrap();
        assert_eq!(r, b"OKAY\0");
        server.join().unwrap();
    }
}
