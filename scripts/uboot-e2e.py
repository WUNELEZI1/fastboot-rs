#!/usr/bin/env python3
"""Boot a real U-Boot under QEMU and drive it with fastboot-rs over TCP.

U-Boot's ``fastboot tcp`` transport (``CONFIG_TCP_FUNCTION_FASTBOOT``,
``net/fastboot_tcp.c``) speaks the same AOSP TCP framing that fastboot-rs
implements in ``src/fastboot_tcp.rs``: a bare ``FB01`` handshake followed by
big-endian u64 length-prefixed messages. Booting U-Boot on QEMU's ``virt``
machine therefore gives CI an end-to-end test against a real bootloader with
no hardware attached.

The test only issues commands U-Boot's single-response TCP server supports
(``getvar`` single variables and ``continue``): U-Boot currently does not
implement the download data phase or multi-response ``getvar:all`` over TCP.

Usage:
    python3 scripts/uboot-e2e.py --u-boot /path/u-boot.bin \
        --exe target/x86_64-pc-windows-gnu/debug/fastboot-rs.exe --wine wine
"""
import argparse
import os
import queue
import re
import shutil
import socket
import subprocess
import sys
import threading
import time


class UBootSession:
    """QEMU + U-Boot serial console helper (stdlib only)."""

    def __init__(self, qemu, u_boot, host_port, guest_port=5554):
        self.proc = subprocess.Popen(
            [
                qemu,
                "-M",
                "virt",
                "-m",
                "256M",
                "-nographic",
                "-bios",
                u_boot,
                "-netdev",
                f"user,id=n0,hostfwd=tcp:127.0.0.1:{host_port}-:{guest_port}",
                "-device",
                "virtio-net-device,netdev=n0",
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        self.chunks = []
        self.q = queue.Queue()
        self.reader = threading.Thread(target=self._pump, daemon=True)
        self.reader.start()

    def _pump(self):
        try:
            while True:
                data = os.read(self.proc.stdout.fileno(), 4096)
                if not data:
                    break
                self.chunks.append(data)
                self.q.put(data)
        except OSError:
            pass

    def log(self):
        return b"".join(self.chunks).decode("utf-8", "replace")

    def expect(self, needle, timeout):
        needle = needle.encode() if isinstance(needle, str) else needle
        buf = b""
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                buf += self.q.get(timeout=0.2)
                if needle in buf:
                    return buf
            except queue.Empty:
                if self.proc.poll() is not None:
                    break
        raise RuntimeError(
            f"timed out waiting for {needle!r}\n--- serial tail ---\n{self.log()[-1500:]}"
        )

    def send(self, line, prompt=b"=> ", timeout=10):
        self.proc.stdin.write(line.encode() + b"\n")
        self.proc.stdin.flush()
        return self.expect(prompt, timeout)

    def close(self):
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=3)


def wait_port(host, port, timeout=10.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with socket.create_connection((host, port), timeout=0.5):
                return
        except OSError:
            time.sleep(0.2)
    raise RuntimeError(f"127.0.0.1:{port} did not start listening")


def run_fastboot(prefix, exe, port, args, timeout=20):
    cmd = [*prefix, exe, "-s", f"tcp:127.0.0.1:{port}", *args]
    env = os.environ.copy()
    env.setdefault("WINEDEBUG", "-all")
    last = None
    # The first connection right after `fastboot tcp` can race the listener.
    for _ in range(10):
        p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout, env=env)
        combined = (p.stdout or "") + (p.stderr or "")
        if p.returncode == 0:
            return p
        last = p
        if "connect" not in combined.lower():
            break
        time.sleep(0.3)
    assert last is not None
    raise RuntimeError(f"fastboot command failed: {cmd}\nstdout:\n{last.stdout}\nstderr:\n{last.stderr}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--u-boot", required=True, help="path to a QEMU ARM u-boot.bin")
    ap.add_argument("--exe", required=True, help="path to fastboot-rs.exe")
    ap.add_argument("--wine", default="", help="wine wrapper (auto-detect when empty)")
    ap.add_argument("--qemu", default="qemu-system-arm")
    ap.add_argument("--port", type=int, default=15554, help="host-side forwarded port")
    args = ap.parse_args()

    wine = args.wine
    if not wine:
        wine = (
            shutil.which("wine")
            or shutil.which("wine64")
            or (os.path.exists("/usr/lib/wine/wine64") and "/usr/lib/wine/wine64")
            or ""
        )
        if not wine:
            sys.exit("wine not found (install the wine package or pass --wine)")
    prefix = [wine]

    vm = UBootSession(args.qemu, args.u_boot, args.port)
    try:
        vm.expect("=> ", 40)
        for line in [
            "setenv ethaddr 02:00:00:00:00:01",
            "setenv ipaddr 10.0.2.15",
            "setenv netmask 255.255.255.0",
            "setenv gatewayip 10.0.2.2",
            # U-Boot lets fastboot.<name> environment variables override getvar.
            "setenv fastboot.product uboot-fastboot-test",
        ]:
            vm.send(line)
        # `fastboot tcp` blocks in the fastboot server loop (no prompt returns).
        vm.proc.stdin.write(b"fastboot tcp\n")
        vm.proc.stdin.flush()
        vm.expect("Listening for fastboot command", 10)
        wait_port("127.0.0.1", args.port, 10)

        p = run_fastboot(prefix, args.exe, args.port, ["getvar", "product"])
        assert "product: uboot-fastboot-test" in p.stdout, p.stdout
        print("[uboot] getvar product  ->", p.stdout.splitlines()[0])

        p = run_fastboot(prefix, args.exe, args.port, ["getvar", "version"])
        m = re.search(r"^version: .+", p.stdout, re.M)
        assert m, p.stdout
        print("[uboot] getvar version  ->", m.group(0))

        p = run_fastboot(prefix, args.exe, args.port, ["getvar", "max-download-size"])
        m = re.search(r"^max-download-size: 0x[0-9a-fA-F]+", p.stdout, re.M)
        assert m, p.stdout
        print("[uboot] max-download-size ->", m.group(0))

        p = run_fastboot(prefix, args.exe, args.port, ["continue"])
        assert "Resuming boot" in p.stdout and "OKAY" in p.stdout, p.stdout
        print("[uboot] continue         -> OKAY")

        print("U-Boot fastboot TCP e2e passed")
    finally:
        vm.close()


if __name__ == "__main__":
    main()
