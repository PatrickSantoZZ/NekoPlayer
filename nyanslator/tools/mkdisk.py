"""Builds Nyanslator's boot disk for NekoPlayer (developer tool for the first
boot tests; NekoPlayer will build the same in Rust).

    python mkdisk.py <out.img> <libnyanslator.so> <dir with the original system_ext/lib64 files>

A GPT disk with two uncompressed erofs partitions with SELinux labels:

  nyan_lib64   mounted on /system_ext/lib64: the original libraries (copies)
               plus libnyanslator.so. A plain mount: every access is checked
               against the caller only.
  nyanslator   mounted on /oem: system_dlkm_etc/build.prop for an overlay over
               /system_dlkm/etc (read by init only): it imports the original,
               mounted again at /oem/orig_system_dlkm, and sets
               ro.dalvik.vm.native.bridge.

An overlay checks lower files with the rights of whoever mounted it (first-
stage init, the kernel domain), so it is only used where init alone reads.
"""
import struct
import sys
import uuid
import zlib

BLK = 4096

SYSTEM_FILE = b"u:object_r:system_file:s0\0"
SYSTEM_LIB_FILE = b"u:object_r:system_lib_file:s0\0"

BUILD_PROP = (
    b"# NekoPlayer: Nyanslator as Android's native bridge.\n"
    b"import /oem/orig_system_dlkm/etc/build.prop\n"
    b"ro.dalvik.vm.native.bridge=libnyanslator.so\n"
)


class Node:
    def __init__(self, name, mode, label, data=b"", children=None):
        self.name = name
        self.mode = mode
        self.label = label
        self.data = data
        self.children = children if children is not None else []
        self.nid = None
        self.blkaddr = None
        self.size = 0


def xattr_body(label):
    """erofs inline xattr area: header + one security.selinux entry."""
    name = b"selinux"
    entry = struct.pack("<BBH", len(name), 6, len(label)) + name + label  # 6 = security.
    entry += b"\0" * (-len(entry) % 4)
    body = struct.pack("<IB7x", 0, 0) + entry  # h_name_filter, h_shared_count
    icount = (len(body) - 12) // 4 + 1
    return body, icount


def dir_block(entries):
    """One directory block: dirents then names. entries: [(name, nid, type)]."""
    entries = sorted(entries, key=lambda e: e[0])
    head = b""
    names = b""
    base = 12 * len(entries)
    for name, nid, ftype in entries:
        head += struct.pack("<QHBx", nid, base + len(names), ftype)
        names += name
    return head + names


def build_erofs(root):
    # Flatten, assign nids: inodes in the metadata area starting at block 1.
    nodes = []

    def walk(n, parent):
        n.parent = parent
        nodes.append(n)
        for c in n.children:
            walk(c, n)

    walk(root, root)
    meta_blk = 1
    off = 0
    inode_bytes = {}
    for n in nodes:
        body, icount = xattr_body(n.label)
        n.xattr = body
        n.icount = icount
        size = 32 + len(body)
        size += -size % 32
        n.nid = off // 32
        off += size
    meta_blocks = (off + BLK - 1) // BLK
    data_blk = meta_blk + meta_blocks
    # Directory contents need the nids; build data now.
    for n in nodes:
        if n.mode & 0o170000 == 0o040000:
            ents = [(b".", n.nid, 2), (b"..", n.parent.nid, 2)]
            for c in n.children:
                ents.append((c.name, c.nid, 2 if c.mode & 0o170000 == 0o040000 else 1))
            n.data = dir_block(ents)
            assert len(n.data) <= BLK, "directory larger than one block"
    blocks = []
    cur = data_blk
    for n in nodes:
        n.size = len(n.data)
        n.blkaddr = cur
        nb = (len(n.data) + BLK - 1) // BLK
        blocks.append(n.data + b"\0" * (nb * BLK - len(n.data)))
        cur += nb
    total_blocks = cur
    meta = bytearray(meta_blocks * BLK)
    for i, n in enumerate(nodes):
        # erofs_inode_compact: format (v1, FLAT_PLAIN), xattr icount, mode,
        # nlink, size, reserved, raw_blkaddr, ino, uid, gid, reserved2
        nlink = 2 + sum(1 for c in n.children if c.mode & 0o170000 == 0o040000) if n.mode & 0o040000 else 1
        ino = struct.pack("<HHHHIIIIHHI", 0, n.icount, n.mode, nlink, n.size, 0, n.blkaddr, i + 1, 0, 0, 0)
        at = n.nid * 32
        meta[at:at + 32] = ino
        meta[at + 32:at + 32 + len(n.xattr)] = n.xattr
    sb = bytearray(128)
    struct.pack_into("<IIIBBHQQII", sb, 0,
                     0xE0F5E1E2,  # magic
                     0,           # checksum
                     0,           # feature_compat
                     12,          # blkszbits
                     0,           # sb_extslots
                     root.nid,    # root_nid
                     len(nodes),  # inos
                     0,           # build_time
                     0,           # build_time_nsec
                     total_blocks)
    struct.pack_into("<II", sb, 40, meta_blk, 0)  # meta_blkaddr, xattr_blkaddr
    sb[48:64] = uuid.uuid4().bytes
    sb[64:80] = b"nyanslator".ljust(16, b"\0")
    img = bytearray(BLK)
    img[1024:1024 + 128] = sb
    img += meta
    for b in blocks:
        img += b
    assert len(img) == total_blocks * BLK
    return bytes(img)


def gpt_disk(parts):
    """parts: [(name, filesystem bytes)], each starting at a 1 MiB boundary."""
    sector = 512
    layout = []
    lba = 2048
    for name, fs in parts:
        n = (len(fs) + sector - 1) // sector
        layout.append((name, fs, lba, lba + n - 1))
        lba = (lba + n + 2047) // 2048 * 2048
    total = lba + 33 + 2048
    entries = bytearray(128 * 128)
    ptype = uuid.UUID("0FC63DAF-8483-4772-8E79-3D69D8477DE4").bytes_le
    for i, (name, _, first, last) in enumerate(layout):
        struct.pack_into("<16s16sQQQ72s", entries, i * 128, ptype, uuid.uuid4().bytes_le, first, last, 0,
                         name.encode("utf-16-le").ljust(72, b"\0"))
    ecrc = zlib.crc32(entries)
    disk_guid = uuid.uuid4().bytes_le

    def header(cur, alt, entries_lba):
        h = bytearray(92)
        struct.pack_into("<8sIIIIQQQQ16sQIII", h, 0, b"EFI PART", 0x10000, 92, 0, 0,
                         cur, alt, 34, total - 34, disk_guid, entries_lba, 128, 128, ecrc)
        struct.pack_into("<I", h, 16, zlib.crc32(h))
        return bytes(h) + b"\0" * (sector - 92)

    mbr = bytearray(sector)
    struct.pack_into("<BBBBBBBBII", mbr, 446, 0, 0, 2, 0, 0xEE, 0xFF, 0xFF, 0xFF, 1, min(total - 1, 0xFFFFFFFF))
    mbr[510:512] = b"\x55\xaa"
    disk = bytearray(total * sector)
    disk[0:sector] = mbr
    disk[sector:2 * sector] = header(1, total - 1, 2)
    disk[2 * sector:34 * sector] = entries
    for _, fs, first, _ in layout:
        disk[first * sector:first * sector + len(fs)] = fs
    disk[(total - 33) * sector:(total - 1) * sector] = entries
    disk[(total - 1) * sector:] = header(total - 1, 1, total - 33)
    return bytes(disk)


def main():
    import os
    out, lib, orig = sys.argv[1], sys.argv[2], sys.argv[3]
    libs = [Node(f.encode(), 0o100644, SYSTEM_LIB_FILE, open(os.path.join(orig, f), "rb").read())
            for f in sorted(os.listdir(orig))]
    libs.append(Node(b"libnyanslator.so", 0o100644, SYSTEM_LIB_FILE, open(lib, "rb").read()))
    lib64 = Node(b"", 0o040755, SYSTEM_LIB_FILE, children=libs)
    main_fs = Node(b"", 0o040755, SYSTEM_FILE, children=[
        Node(b"system_dlkm_etc", 0o040755, SYSTEM_FILE, children=[
            Node(b"build.prop", 0o100644, SYSTEM_FILE, BUILD_PROP),
        ]),
        Node(b"orig_system_dlkm", 0o040755, SYSTEM_FILE),
    ])
    disk = gpt_disk([("nyanslator", build_erofs(main_fs)), ("nyan_lib64", build_erofs(lib64))])
    open(out, "wb").write(disk)
    print(f"{out}: {len(disk)} bytes, partitions nyanslator + nyan_lib64 ({len(libs)} libraries)")


if __name__ == "__main__":
    main()
