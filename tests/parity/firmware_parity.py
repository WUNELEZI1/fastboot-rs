#!/usr/bin/env python3
"""Real-firmware parity: compare official fastboot and fastboot-rs byte-for-byte against the same U-Boot (QEMU, TCP fastboot)."""
import argparse
import os
import re
import subprocess
import sys
import time

ADB_FB = os.environ.get("FASTBOOT_BIN", "/opt/android-sdk/platform-tools/fastboot")
OURS = "/tmp/fbrs"
TARGET = "tcp:127.0.0.1:15554"

GETVARS = ["version", "product", "serialno", "max-download-size", "board",
           "bootloader-base", "locked", "is-logical:system", "variant"]
CMDS = [
    ["getvar", "version"],
    ["getvar", "product"],
    ["getvar", "serialno"],
    ["getvar", "max-download-size"],
    ["getvar", "board"],
    ["getvar", "locked"],
    ["reboot-bootloader"],
]


def norm(out: str) -> str:
    # Normalize timing fields
    out = re.sub(r"Total time: [\d.]+s", "Total time: Xs", out)
    out = re.sub(r"OKAY \[\s*[\d.]+s\]", "OKAY [Xs]", out)
    return out.rstrip()


def run(cmd, timeout=30):
    try:
        p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                           timeout=timeout)
        return p.returncode, p.stdout.decode("utf-8", "replace")
    except subprocess.TimeoutExpired as ex:
        return 124, (ex.stdout or b"").decode("utf-8", "replace") + "\n<TIMEOUT>"


def main():
    ref = [ADB_FB, "-s", TARGET]
    ours = [OURS, "-s", TARGET]
    fails = []
    for c in CMDS:
        rc1, o1 = run(ref + c)
        rc2, o2 = run(ours + c)
        n1, n2 = norm(o1), norm(o2)
        ok = n1 == n2 and rc1 == rc2
        print(f"[{'OK ' if ok else 'DIFF'}] {' '.join(c)}  rc={rc1}/{rc2}")
        if not ok:
            print(f"  official: {n1!r}")
            print(f"  ours: {n2!r}")
            fails.append(" ".join(c))
    print(f"\nResult: {len(CMDS)-len(fails)}/{len(CMDS)} identical")
    return 1 if fails else 0


if __name__ == "__main__":
    sys.exit(main())
