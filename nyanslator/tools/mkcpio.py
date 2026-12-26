"""Writes a newc cpio archive with Nyanslator's first-stage fstab, to be
appended to Google's ramdisk (later archives replace earlier files).
    python mkcpio.py <out.cpio> <fstab file>

Google's ramdisk is LZ4 "legacy" compressed, a format without an end marker:
the kernel reads every following byte as more LZ4 data. So this archive is
wrapped in an LZ4 legacy frame of its own (stored as literals only), which
the kernel takes as a continuation of the stream."""
import struct
import sys


def lz4_legacy_literals(data):
    """An LZ4 legacy frame holding `data` as one block of literals."""
    n = len(data)
    if n < 15:
        block = bytes([n << 4]) + data
    else:
        rest = n - 15
        ext = b"\xff" * (rest // 255) + bytes([rest % 255])
        block = b"\xf0" + ext + data
    return struct.pack("<I", 0x184C2102) + struct.pack("<I", len(block)) + block

def entry(name, mode, data=b"", ino=1):
    name_b = name.encode() + b"\0"
    head = "070701" + "".join(f"{v:08x}" for v in (ino, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(name_b), 0))
    out = head.encode() + name_b
    out += b"\0" * (-len(out) % 4)
    out += data + b"\0" * (-len(data) % 4)
    return out

out = sys.argv[1]
fstab = open(sys.argv[2], "rb").read()
arch = entry("first_stage_ramdisk", 0o040755, ino=900001)
arch += entry("first_stage_ramdisk/fstab.ranchu", 0o100644, fstab, ino=900002)
arch += entry("TRAILER!!!", 0, ino=0)
arch += b"\0" * (-len(arch) % 512)
open(out, "wb").write(lz4_legacy_literals(arch))
print(out, len(arch), "bytes")
