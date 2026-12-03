#!/usr/bin/env python3
"""最小 fastboot 设备模拟器（仅用于对照测试，不参与 cargo test）。

严格实现官方 TCP fastboot 的线格式（AOSP `fastboot/tcp.cpp`）：

    连接建立 → 双方交换 4 字节裸消息 "FB01"
    之后每条消息（命令 / 数据 / 响应）→ [u64 大端长度][payload]

命令 payload 为 ASCII，不带 NUL 终止符；响应 payload 为 `OKAY..`/`FAIL..`/`DATA..`
并保留协议要求的结尾 NUL。download/boot 之后的数据同样带长度帧头。

用法：
    fake_fastboot_server.py <port> [--log FILE] [--product NAME]

日志（stdout 或 --log 文件）：
    LISTEN <port>        已就绪
    HANDSHAKE FB01       收到初始化消息
    CMD <command>        收到的每条命令（按顺序，便于与官方逐条比对）
    DONE                 连接结束
"""

import socket
import struct
import sys

# getvar 精确键的应答（覆盖官方 fastboot 会查询的键）
GETVAR = {
    "version": "0.4",
    "product": "test_device",
    "variant": "test_variant",
    "serialno": "TESTSERIAL001",
    "secure": "no",
    "unlocked": "yes",
    "max-download-size": "01000000",  # 16 MiB
    "slot-count": "2",
    "current-slot": "a",
    "battery-voltage": "4000",
    "battery-soc-ok": "yes",
    "super-partition-name": "super",
    "snapshot-update-status": "none",
}
# 前缀匹配的分区属性
GETVAR_PREFIX = {
    "has-slot:": "yes",
    "is-logical:": "no",
    "partition-type:": "ext4",
    "partition-size:": "02000000",  # 32 MiB
}

# 这些命令只需回 OKAY
OK_ONLY = (
    "flash:",
    "erase:",
    "format",
    "set_active:",
    "reboot",
    "wipe-super",
    "gsi:",
    "snapshot-update",
    "create-logical-partition",
    "delete-logical-partition",
    "resize-logical-partition",
    "flashing:",
    "oem",
    "continue",
    "powerdown",
)


def reply_for(cmd: str) -> bytes:
    if cmd.startswith("getvar:"):
        key = cmd[len("getvar:"):]
        if key in GETVAR:
            return b"OKAY" + GETVAR[key].encode() + b"\0"
        for prefix, val in GETVAR_PREFIX.items():
            if key.startswith(prefix):
                return b"OKAY" + val.encode() + b"\0"
        return b"OKAY\0"
    if cmd.startswith(OK_ONLY):
        return b"OKAY\0"
    return b"FAILunknown command in fake server\0"


def main() -> int:
    port = int(sys.argv[1])
    log_path = sys.argv[sys.argv.index("--log") + 1] if "--log" in sys.argv else None
    if "--product" in sys.argv:
        GETVAR["product"] = sys.argv[sys.argv.index("--product") + 1]

    out = open(log_path, "w", buffering=1) if log_path else sys.stdout

    def log(line: str) -> None:
        out.write(line + "\n")

    srv = socket.socket()
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(1)
    srv.settimeout(20)
    log(f"LISTEN {port}")

    try:
        conn, _ = srv.accept()
    except socket.timeout:
        log("TIMEOUT waiting for client")
        return 1
    conn.settimeout(15)

    def recv_exact(n: int):
        buf = b""
        while len(buf) < n:
            try:
                chunk = conn.recv(n - len(buf))
            except (socket.timeout, ConnectionResetError):
                return None
            if not chunk:
                return None
            buf += chunk
        return buf

    def recv_frame():
        head = recv_exact(8)
        if head is None:
            return None
        (n,) = struct.unpack(">Q", head)
        if n > (1 << 30):
            log(f"ERROR frame too large: {n}")
            return None
        return recv_exact(n)

    def send_frame(payload: bytes) -> None:
        conn.sendall(struct.pack(">Q", len(payload)) + payload)

    # FB01：4 字节裸消息
    hello = recv_exact(4)
    if hello is None:
        log("EOF before handshake")
        return 1
    if hello == b"FB01":
        conn.sendall(b"FB01")
        log("HANDSHAKE FB01")
    else:
        log(f"ERROR bad handshake {hello!r}")
        return 1

    while True:
        cmd = recv_frame()
        if cmd is None:
            break
        text = cmd.decode("ascii", "replace")
        if not text:
            continue
        log(f"CMD {text}")

        if text.startswith("download:"):
            size = int(text.split(":", 1)[1], 16)
            send_frame(b"DATA01000000\0")
            payload = recv_frame()
            if payload is None or len(payload) != size:
                log(f"ERROR bad data len={None if payload is None else len(payload)} expect={size}")
                break
            send_frame(b"OKAY\0")
        elif text.startswith("boot:"):
            total = sum(int(x, 16) for x in text.split(":")[1:4])
            send_frame(b"DATA01000000\0")
            payload = recv_frame()
            if payload is None or len(payload) != total:
                log(f"ERROR bad data len={None if payload is None else len(payload)} expect={total}")
                break
            send_frame(b"OKAY\0")
        else:
            send_frame(reply_for(text))

    log("DONE")
    for s in (conn, srv):
        try:
            s.close()
        except OSError:
            pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
