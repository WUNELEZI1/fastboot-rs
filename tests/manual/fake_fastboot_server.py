#!/usr/bin/env python3
"""最小 fastboot 服务端（用于端到端验证，不参与 cargo test）。

用法: fake_fastboot_server.py <port> <expected-command-count>
协议要点：命令为不含 NUL 的 ASCII；响应以 NUL 结尾；download/boot 先回 DATA<hex>。
"""
import socket, sys, time

port = int(sys.argv[1]); expect = int(sys.argv[2])
srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", port)); srv.listen(1)
print(f"LISTEN {port}", flush=True)
conn, _ = srv.accept()
conn.settimeout(10)
# TCP fastboot 初始化握手
hello = conn.recv(4)
if hello == b"FB01":
    conn.sendall(b"FB01")
    print("HANDSHAKE FB01", flush=True)

def recv_cmd():
    data = conn.recv(4096)
    return data

def read_exact(n):
    got = 0
    while got < n:
        chunk = conn.recv(min(65536, n - got))
        if not chunk:
            raise RuntimeError("client closed during data")
        got += len(chunk)

i = 0
while expect <= 0 or i < expect:
    i += 1
    try:
        cmd = recv_cmd()
    except (socket.timeout, ConnectionResetError):
        break
    if not cmd:
        break
    text = cmd.decode("ascii", "replace").lstrip("\x00 ")
    print(f"CMD {text}", flush=True)
    if text.startswith("getvar:max-download-size"):
        conn.sendall(b"OKAY01000000\0")          # 16 MiB
    elif text.startswith("getvar:partition-size"):
        conn.sendall(b"OKAY02000000\0")          # 32 MiB
    elif text.startswith("getvar:partition-type"):
        conn.sendall(b"OKAYext4\0")
    elif text.startswith("getvar:current-slot"):
        conn.sendall(b"OKAYa\0")
    elif text.startswith("getvar:"):
        conn.sendall(b"OKAY0.4\0")
    elif text.startswith("download:"):
        n = int(text.split(":")[1], 16)
        conn.sendall(b"DATA01000000\0")
        read_exact(n)
        conn.sendall(b"OKAY\0")
    elif text.startswith("boot:"):
        parts = text.split(":")
        total = sum(int(x, 16) for x in parts[1:4])
        conn.sendall(b"DATA01000000\0")
        read_exact(total)
        conn.sendall(b"OKAY\0")
    elif text.startswith("flash:") or text.startswith("erase:") or text.startswith("format") \
         or text.startswith("reboot") or text.startswith("set_active") \
         or text.startswith("wipe-super") or text.startswith("gsi:"):
        conn.sendall(b"OKAY\0")
    else:
        conn.sendall(b"FAILunknown command in fake server\0")

print("DONE", flush=True)
conn.close(); srv.close()
