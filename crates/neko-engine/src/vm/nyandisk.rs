//! Nyanslator's boot files, built on the user's PC from Google's Android image.
//!
//! NekoPlayer ships only its own `libnyanslator.so` (in `data\engine\nyanslator`).
//! Everything that comes from Google's image is taken from the image the user
//! downloaded, so nothing of Google's is in NekoPlayer's download, and the files
//! always match the installed image:
//!
//! - `nyanslator.img`: a GPT disk with two uncompressed erofs partitions with
//!   SELinux labels.
//!   - `nyan_lib64`, mounted on `/system_ext/lib64`: copies of the image's own
//!     `/system_ext/lib64` files plus `libnyanslator.so`. A plain mount: every
//!     access is checked against the caller only.
//!   - `nyanslator`, mounted on `/oem`: `system_dlkm_etc/build.prop` for an
//!     overlay over `/system_dlkm/etc` (read by init only). It imports the
//!     original, mounted again at `/oem/orig_system_dlkm`, and sets
//!     `ro.dalvik.vm.native.bridge`. An overlay checks lower files with the
//!     rights of whoever mounted it (first-stage init, the kernel domain), so it
//!     is only used where init alone reads.
//! - `initrd.cpio`: the image's first-stage fstab with the lines that mount the
//!   two partitions, as a cpio archive appended to Google's ramdisk (later
//!   archives replace earlier files).
//!
//! Both are rebuilt whenever the image or `libnyanslator.so` changes
//! (`nyanslator.stamp`). `nyanslator/tools/mkdisk.py` and `mkcpio.py` are the
//! developer tools these were first made with.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use super::vbmeta;

/// NekoPlayer's own translator library, shipped in the engine's Nyanslator folder.
pub const LIBRARY: &str = "libnyanslator.so";
const STAMP: &str = "nyanslator.stamp";
/// Bump when the files built here change, so existing installs rebuild them.
const FORMAT: u32 = 1;

const FSTAB: &str = "first_stage_ramdisk/fstab.ranchu";
const FSTAB_LINES: &str = "\
# NekoPlayer: Nyanslator as the native bridge (appended to Google's fstab).
# nyan_lib64 replaces /system_ext/lib64 with copies of its libraries plus
# libnyanslator.so. On /oem: an overlay layer for /system_dlkm/etc whose
# build.prop imports the original (mounted again below) and sets
# ro.dalvik.vm.native.bridge. Google's signed partitions stay as they are.
/dev/block/pci/pci0000:00/0000:00:11.0/by-name/nyan_lib64 /system_ext/lib64 erofs ro wait,first_stage_mount
/dev/block/pci/pci0000:00/0000:00:11.0/by-name/nyanslator /oem erofs ro wait,first_stage_mount
system_dlkm /oem/orig_system_dlkm erofs ro wait,logical,first_stage_mount
overlay /system_dlkm/etc overlay ro,lowerdir=/oem/system_dlkm_etc:/system_dlkm/etc first_stage_mount
";
const BUILD_PROP: &[u8] = b"# NekoPlayer: Nyanslator as Android's native bridge.\n\
import /oem/orig_system_dlkm/etc/build.prop\n\
ro.dalvik.vm.native.bridge=libnyanslator.so\n";
const SYSTEM_FILE: &[u8] = b"u:object_r:system_file:s0\0";
const SYSTEM_LIB_FILE: &[u8] = b"u:object_r:system_lib_file:s0\0";

/// Builds `initrd.cpio` and `nyanslator.img` in `dir` (which holds
/// `libnyanslator.so`) from the Android image in `image`, unless the ones there
/// were already built from the same image and library.
pub fn prepare(dir: &Path, image: &Path) -> io::Result<()> {
    let library = dir.join(LIBRARY);
    let stamp = format!(
        "format {FORMAT}\nsystem.img {}\nramdisk.img {}\n{LIBRARY} {}\n",
        file_id(&image.join("system.img"))?,
        file_id(&image.join("ramdisk.img"))?,
        file_id(&library)?
    );
    let built = dir.join("initrd.cpio").is_file() && dir.join("nyanslator.img").is_file();
    if built && fs::read_to_string(dir.join(STAMP)).is_ok_and(|s| s == stamp) {
        return Ok(());
    }

    let fstab = image_fstab(&image.join("ramdisk.img"))?;
    let libs = system_ext_lib64(&image.join("system.img"))?;
    let initrd = initrd_cpio(&fstab);
    let disk = nyanslator_disk(libs, fs::read(&library)?);

    // Written next to the old files and renamed over them: a half-written file
    // never reaches a boot.
    for (name, bytes) in [("initrd.cpio", &initrd), ("nyanslator.img", &disk)] {
        let part = dir.join(format!("{name}.part"));
        fs::write(&part, bytes)?;
        fs::rename(&part, dir.join(name))?;
    }
    fs::write(dir.join(STAMP), stamp)
}

/// Size and modification time: enough to notice a new image or library.
fn file_id(path: &Path) -> io::Result<String> {
    let meta = fs::metadata(path).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    let modified = meta.modified()?.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    Ok(format!("{} {modified}", meta.len()))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

// ---------------------------------------------------------------------------
// The image's first-stage fstab and the initrd archive.

/// `first_stage_ramdisk/fstab.ranchu` from Google's ramdisk (LZ4 legacy
/// compressed newc cpio; the last copy wins, as in the kernel).
fn image_fstab(ramdisk: &Path) -> io::Result<String> {
    let cpio = lz4_legacy(&fs::read(ramdisk)?)?;
    let mut fstab = None;
    let mut at = 0;
    while at + 110 <= cpio.len() {
        let head = &cpio[at..at + 110];
        if &head[..6] != b"070701" && &head[..6] != b"070702" {
            // Padding between concatenated archives.
            at += 4;
            continue;
        }
        let field = |i: usize| {
            std::str::from_utf8(&head[6 + 8 * i..14 + 8 * i]).ok().and_then(|s| u32::from_str_radix(s, 16).ok())
        };
        let (Some(size), Some(name_size)) = (field(6), field(11)) else {
            return Err(invalid("ramdisk: broken cpio header"));
        };
        let name_end = at + 110 + name_size as usize;
        let data = name_end.next_multiple_of(4);
        let end = data + size as usize;
        if end > cpio.len() || name_size == 0 {
            return Err(invalid("ramdisk: cpio entry cut off"));
        }
        let name = &cpio[at + 110..name_end - 1];
        if name == FSTAB.as_bytes() {
            fstab = Some(String::from_utf8_lossy(&cpio[data..end]).into_owned());
        }
        at = end.next_multiple_of(4);
    }
    fstab.ok_or_else(|| invalid(format!("ramdisk has no {FSTAB}")))
}

/// The archive appended to Google's ramdisk: its fstab plus Nyanslator's lines.
/// Google's ramdisk is LZ4 "legacy" compressed, a format without an end
/// marker: the kernel reads every following byte as more LZ4 data. So the
/// archive is wrapped in an LZ4 legacy frame of its own (stored as literals),
/// which the kernel takes as a continuation of the stream.
fn initrd_cpio(fstab: &str) -> Vec<u8> {
    let mut text = fstab.to_owned();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(FSTAB_LINES);
    let mut archive = Vec::new();
    cpio_entry(&mut archive, "first_stage_ramdisk", 0o040755, b"", 900001);
    cpio_entry(&mut archive, FSTAB, 0o100644, text.as_bytes(), 900002);
    cpio_entry(&mut archive, "TRAILER!!!", 0, b"", 0);
    archive.resize(archive.len().next_multiple_of(512), 0);
    lz4_legacy_literals(&archive)
}

fn cpio_entry(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8], ino: u32) {
    let name_size = name.len() + 1;
    let fields = [ino, mode, 0, 0, 1, 0, data.len() as u32, 0, 0, 0, 0, name_size as u32, 0];
    out.extend_from_slice(b"070701");
    for v in fields {
        out.extend_from_slice(format!("{v:08x}").as_bytes());
    }
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.resize(out.len().next_multiple_of(4), 0);
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

// ---------------------------------------------------------------------------
// LZ4.

const LZ4_LEGACY_MAGIC: u32 = 0x184C_2102;
/// Largest block of the legacy format, uncompressed.
const LZ4_LEGACY_BLOCK: usize = 8 << 20;

/// Unpacks LZ4 legacy frames (one after another, as the kernel reads them).
fn lz4_legacy(data: &[u8]) -> io::Result<Vec<u8>> {
    if data.len() < 4 || le32(data, 0) != LZ4_LEGACY_MAGIC {
        return Err(invalid("ramdisk is not LZ4 legacy compressed"));
    }
    let mut out = Vec::new();
    let mut at = 4;
    while at + 4 <= data.len() {
        let size = le32(data, at) as usize;
        at += 4;
        if size == LZ4_LEGACY_MAGIC as usize {
            continue;
        }
        if size == 0 {
            break;
        }
        let block = data.get(at..at + size).ok_or_else(|| invalid("LZ4 block cut off"))?;
        out.extend(lz4_block(block, LZ4_LEGACY_BLOCK)?);
        at += size;
    }
    Ok(out)
}

/// Decodes one LZ4 block, stopping after `limit` bytes of output.
fn lz4_block(src: &[u8], limit: usize) -> io::Result<Vec<u8>> {
    let cut = || invalid("LZ4 data cut off");
    let mut out = Vec::with_capacity(limit.min(src.len() * 4));
    let mut i = 0;
    let length = |i: &mut usize, mut n: usize| -> io::Result<usize> {
        if n == 15 {
            loop {
                let b = *src.get(*i).ok_or_else(cut)?;
                *i += 1;
                n += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        Ok(n)
    };
    while out.len() < limit {
        let token = *src.get(i).ok_or_else(cut)?;
        i += 1;
        let literals = length(&mut i, (token >> 4) as usize)?;
        let lit = src.get(i..i + literals).ok_or_else(cut)?;
        let room = limit - out.len();
        out.extend_from_slice(&lit[..literals.min(room)]);
        i += literals;
        if i == src.len() || out.len() >= limit {
            break;
        }
        let offset = le16(src.get(i..i + 2).ok_or_else(cut)?, 0) as usize;
        i += 2;
        if offset == 0 || offset > out.len() {
            return Err(invalid("LZ4 match outside the data"));
        }
        let len = length(&mut i, (token & 15) as usize)? + 4;
        let start = out.len() - offset;
        for k in 0..len.min(limit - out.len()) {
            out.push(out[start + k]);
        }
    }
    Ok(out)
}

/// An LZ4 legacy frame holding `data` as one block of literals.
fn lz4_legacy_literals(data: &[u8]) -> Vec<u8> {
    let mut block = Vec::with_capacity(data.len() + data.len() / 255 + 2);
    if data.len() < 15 {
        block.push((data.len() as u8) << 4);
    } else {
        block.push(0xf0);
        let rest = data.len() - 15;
        block.extend(std::iter::repeat_n(0xff, rest / 255));
        block.push((rest % 255) as u8);
    }
    block.extend_from_slice(data);
    let mut frame = LZ4_LEGACY_MAGIC.to_le_bytes().to_vec();
    frame.extend_from_slice(&(block.len() as u32).to_le_bytes());
    frame.extend(block);
    frame
}

// ---------------------------------------------------------------------------
// Reading Google's erofs partitions.

/// The regular files in `/system_ext/lib64` of Google's image: name and content.
fn system_ext_lib64(system_img: &Path) -> io::Result<Vec<(String, Vec<u8>)>> {
    let mut file = File::open(system_img)?;
    let partitions = vbmeta::gpt_partitions(&mut file)?;
    let super_start = partitions
        .iter()
        .find(|(name, _)| name == "super")
        .map(|(_, first)| first * 512)
        .ok_or_else(|| invalid("system image has no super partition"))?;
    let (start, _) = vbmeta::logical_partition(&mut file, super_start, "system_ext")?;
    let mut fs = ErofsReader::open(file, start)?;
    let lib64 = fs.lookup(&["lib64"])?;
    let mut libs = Vec::new();
    for (name, nid, kind) in fs.dir(lib64)? {
        if name == "." || name == ".." {
            continue;
        }
        if kind != 1 {
            return Err(invalid(format!("/system_ext/lib64/{name} is not a regular file")));
        }
        let inode = fs.inode(nid)?;
        libs.push((name, fs.data(&inode)?));
    }
    Ok(libs)
}

struct ErofsReader {
    file: File,
    /// Byte offset of the filesystem in the file.
    base: u64,
    block_bits: u32,
    meta: u64,
    root: u64,
    zero_padding: bool,
}

struct Inode {
    /// Byte offset of the inode inside the filesystem.
    at: u64,
    layout: u16,
    size: u64,
    raw: u32,
    /// Inode plus its inline xattrs, in bytes.
    header: u64,
}

const EROFS_MAGIC: u32 = 0xE0F5_E1E2;
/// Features this reader knows: LZ4 zero padding, compression configs / big
/// pclusters. Anything else (tail packing, fragments, chunks, devices) is refused.
const EROFS_KNOWN_INCOMPAT: u32 = 0x1 | 0x2;

const LAYOUT_FLAT_PLAIN: u16 = 0;
const LAYOUT_COMPRESSED_FULL: u16 = 1;
const LAYOUT_FLAT_INLINE: u16 = 2;
const LAYOUT_COMPRESSED_COMPACT: u16 = 3;

const LCLUSTER_PLAIN: u8 = 0;
const LCLUSTER_HEAD1: u8 = 1;
const LCLUSTER_NONHEAD: u8 = 2;
/// Set in a NONHEAD lcluster's delta[0]: it holds the pcluster's block count.
const D0_CBLKCNT: u32 = 1 << 11;

const ADVISE_COMPACTED_2B: u16 = 0x1;
const ADVISE_BIG_PCLUSTER_1: u16 = 0x2;
const ADVISE_BIG_PCLUSTER_2: u16 = 0x4;
const ADVISE_INTERLACED_PCLUSTER: u16 = 0x10;
const ADVISE_UNSUPPORTED: u16 = 0x8 | 0x20;

/// One lcluster index, decoded.
struct Lcluster {
    kind: u8,
    clusterofs: u32,
    /// First block of the pcluster (HEAD and PLAIN lclusters).
    pblk: u32,
    /// Block count of the pcluster, for a NONHEAD lcluster that holds it.
    blocks: Option<u32>,
}

impl ErofsReader {
    fn open(mut file: File, base: u64) -> io::Result<Self> {
        file.seek(SeekFrom::Start(base + 1024))?;
        let mut sb = [0u8; 128];
        file.read_exact(&mut sb)?;
        if le32(&sb, 0) != EROFS_MAGIC {
            return Err(invalid("system_ext is not erofs"));
        }
        let incompat = le32(&sb, 80);
        if incompat & !EROFS_KNOWN_INCOMPAT != 0 {
            return Err(invalid(format!("system_ext uses erofs features {incompat:#x}")));
        }
        let algorithms = le16(&sb, 84);
        if incompat & 0x2 != 0 && algorithms & !1 != 0 {
            return Err(invalid(format!("system_ext uses compression algorithms {algorithms:#x}")));
        }
        Ok(Self {
            file,
            base,
            block_bits: u32::from(sb[12]),
            meta: u64::from(le32(&sb, 40)),
            root: u64::from(le16(&sb, 14)),
            zero_padding: incompat & 0x1 != 0,
        })
    }

    fn block(&self) -> u64 {
        1 << self.block_bits
    }

    fn read(&mut self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        self.file.seek(SeekFrom::Start(self.base + at))?;
        let mut buf = vec![0; len];
        self.file.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn inode(&mut self, nid: u64) -> io::Result<Inode> {
        let at = self.meta * self.block() + nid * 32;
        let b = self.read(at, 64)?;
        let format = le16(&b, 0);
        let xattr_count = u64::from(le16(&b, 2));
        let extended = format & 1 != 0;
        let (size, isize) = match extended {
            true => (le64(&b, 8), 64),
            false => (u64::from(le32(&b, 8)), 32),
        };
        let xattrs = if xattr_count == 0 { 0 } else { 12 + (xattr_count - 1) * 4 };
        Ok(Inode { at, layout: (format >> 1) & 7, size, raw: le32(&b, 16), header: isize + xattrs })
    }

    fn data(&mut self, inode: &Inode) -> io::Result<Vec<u8>> {
        let block = self.block();
        let size = inode.size as usize;
        match inode.layout {
            LAYOUT_FLAT_PLAIN => self.read(u64::from(inode.raw) * block, size),
            LAYOUT_FLAT_INLINE => {
                let full = inode.size / block * block;
                let mut data = self.read(u64::from(inode.raw) * block, full as usize)?;
                data.extend(self.read(inode.at + inode.header, (inode.size - full) as usize)?);
                Ok(data)
            }
            LAYOUT_COMPRESSED_FULL | LAYOUT_COMPRESSED_COMPACT => self.compressed(inode),
            other => Err(invalid(format!("erofs data layout {other}"))),
        }
    }

    fn lookup(&mut self, path: &[&str]) -> io::Result<u64> {
        let mut nid = self.root;
        for part in path {
            nid = self
                .dir(nid)?
                .into_iter()
                .find(|(name, _, _)| name == part)
                .map(|(_, nid, _)| nid)
                .ok_or_else(|| invalid(format!("system_ext has no {}", path.join("/"))))?;
        }
        Ok(nid)
    }

    /// Entries of a directory: name, nid, file type (1 file, 2 directory, 7 link).
    fn dir(&mut self, nid: u64) -> io::Result<Vec<(String, u64, u8)>> {
        let inode = self.inode(nid)?;
        let data = self.data(&inode)?;
        let mut entries = Vec::new();
        for block in data.chunks(self.block() as usize) {
            if block.len() < 12 {
                return Err(invalid("erofs directory block cut off"));
            }
            let count = le16(block, 8) as usize / 12;
            for i in 0..count {
                let at = i * 12;
                let name_start = le16(block, at + 8) as usize;
                let name_end = if i + 1 < count { le16(block, at + 20) as usize } else { block.len() };
                let name = block.get(name_start..name_end).ok_or_else(|| invalid("erofs directory entry cut off"))?;
                let name = name.split(|&b| b == 0).next().unwrap_or_default();
                entries.push((String::from_utf8_lossy(name).into_owned(), le64(block, at), block[at + 10]));
            }
        }
        Ok(entries)
    }

    /// A compressed file: its lclusters say where each compressed piece
    /// (pcluster) starts; each one unpacks to the file bytes up to the next.
    fn compressed(&mut self, inode: &Inode) -> io::Result<Vec<u8>> {
        let block = self.block();
        let map = (inode.at + inode.header).next_multiple_of(8);
        let header = self.read(map, 8)?;
        let advise = le16(&header, 4);
        let algorithms = header[6];
        let cluster_bits = 12 + u32::from(header[7] & 7);
        if advise & ADVISE_UNSUPPORTED != 0 || cluster_bits < self.block_bits {
            return Err(invalid(format!("erofs compression options {advise:#x}")));
        }
        let lcluster = 1u64 << cluster_bits;
        let count = inode.size.div_ceil(lcluster);
        let mut lclusters = Vec::with_capacity(count as usize);
        for lcn in 0..count {
            lclusters.push(match inode.layout {
                LAYOUT_COMPRESSED_FULL => self.full_lcluster(map, lcn)?,
                _ => self.compact_lcluster(map, lcn, count, advise, cluster_bits)?,
            });
        }

        let mut out = Vec::with_capacity(inode.size as usize);
        let heads: Vec<u64> = (0..count).filter(|&lcn| lclusters[lcn as usize].kind != LCLUSTER_NONHEAD).collect();
        for (k, &lcn) in heads.iter().enumerate() {
            let head = &lclusters[lcn as usize];
            let start = lcn * lcluster + u64::from(head.clusterofs);
            let end = heads.get(k + 1).map_or(inode.size, |&next| next * lcluster + u64::from(lclusters[next as usize].clusterofs));
            if start != out.len() as u64 || end < start {
                return Err(invalid("erofs extents out of order"));
            }
            let big = match head.kind {
                LCLUSTER_HEAD1 => advise & ADVISE_BIG_PCLUSTER_1 != 0,
                _ => advise & ADVISE_BIG_PCLUSTER_2 != 0,
            };
            let next = lclusters.get(lcn as usize + 1);
            let blocks = match next {
                Some(next) if big && next.kind == LCLUSTER_NONHEAD => {
                    next.blocks.ok_or_else(|| invalid("erofs big pcluster without its size"))?
                }
                _ => 1,
            };
            let raw = self.read(u64::from(head.pblk) * block, (u64::from(blocks) * block) as usize)?;
            let len = (end - start) as usize;
            if head.kind == LCLUSTER_PLAIN {
                // Stored as is; "interlaced" pieces start at the extent's offset in the block.
                let shift = if advise & ADVISE_INTERLACED_PCLUSTER != 0 { (start % block) as usize } else { 0 };
                if len > raw.len() {
                    return Err(invalid("erofs plain extent larger than its blocks"));
                }
                out.extend((0..len).map(|i| raw[(shift + i) % raw.len()]));
                continue;
            }
            let algorithm = if head.kind == LCLUSTER_HEAD1 { algorithms & 15 } else { algorithms >> 4 };
            if algorithm != 0 {
                return Err(invalid(format!("erofs compression algorithm {algorithm}")));
            }
            // With zero padding the LZ4 data sits at the end of the pcluster.
            let skip = if self.zero_padding { raw.iter().take(block as usize).take_while(|&&b| b == 0).count() } else { 0 };
            let piece = lz4_block(&raw[skip..], len)?;
            if piece.len() != len {
                return Err(invalid("erofs pcluster unpacked too short"));
            }
            out.extend(piece);
        }
        Ok(out)
    }

    /// Full (8-byte) lcluster index.
    fn full_lcluster(&mut self, map: u64, lcn: u64) -> io::Result<Lcluster> {
        let b = self.read(map + 16 + lcn * 8, 8)?;
        let kind = (le16(&b, 0) & 3) as u8;
        if kind == LCLUSTER_NONHEAD {
            let d0 = u32::from(le16(&b, 4));
            let blocks = (d0 & D0_CBLKCNT != 0).then_some(d0 & !D0_CBLKCNT);
            return Ok(Lcluster { kind, clusterofs: 0, pblk: 0, blocks });
        }
        Ok(Lcluster { kind, clusterofs: u32::from(le16(&b, 2)), pblk: le32(&b, 4), blocks: None })
    }

    /// Compacted lcluster index (packs of 2 x 4 bytes or 16 x 2 bytes), decoded
    /// as Linux does (fs/erofs/zmap.c).
    fn compact_lcluster(&mut self, map: u64, lcn: u64, count: u64, advise: u16, cluster_bits: u32) -> io::Result<Lcluster> {
        let ebase = map + 8;
        let initial_4b = ((32 - ebase % 32) / 4) & 7;
        let compacted_2b =
            if advise & ADVISE_COMPACTED_2B != 0 && initial_4b < count { (count - initial_4b) / 16 * 16 } else { 0 };
        let (pos, shift) = if lcn < initial_4b {
            (ebase + lcn * 4, 2)
        } else if lcn - initial_4b < compacted_2b {
            (ebase + initial_4b * 4 + (lcn - initial_4b) * 2, 1)
        } else {
            (ebase + initial_4b * 4 + compacted_2b * 2 + (lcn - initial_4b - compacted_2b) * 4, 2)
        };
        let vcnt: u64 = match shift {
            2 if cluster_bits <= 14 => 2,
            1 if cluster_bits <= 12 => 16,
            _ => return Err(invalid("erofs compacted index not supported")),
        };
        let pack_size = vcnt << shift;
        let pack_start = pos / pack_size * pack_size;
        let pack = self.read(pack_start, pack_size as usize)?;
        let lobits = cluster_bits.max(12);
        let encodebits = ((pack_size - 4) * 8 / vcnt) as u32;
        let decode = |i: i64| {
            let bit = encodebits * i as u32;
            let at = (bit / 8) as usize;
            let mut word = [0u8; 4];
            let avail = pack.len().saturating_sub(at).min(4);
            word[..avail].copy_from_slice(&pack[at..at + avail]);
            let v = u32::from_le_bytes(word) >> (bit & 7);
            (v & ((1 << lobits) - 1), ((v >> lobits) & 3) as u8)
        };
        let mut i = ((pos - pack_start) >> shift) as i64;
        let (lo, kind) = decode(i);
        if kind == LCLUSTER_NONHEAD {
            let blocks = (lo & D0_CBLKCNT != 0).then_some(lo & !D0_CBLKCNT);
            return Ok(Lcluster { kind, clusterofs: 0, pblk: 0, blocks });
        }
        // The pack stores one block address; count the pclusters before this one.
        let big = advise & ADVISE_BIG_PCLUSTER_1 != 0;
        let mut blocks = 0u32;
        if !big {
            blocks = 1;
            while i > 0 {
                i -= 1;
                let (lo, kind) = decode(i);
                if kind == LCLUSTER_NONHEAD {
                    i -= i64::from(lo);
                }
                if i >= 0 {
                    blocks += 1;
                }
            }
        } else {
            while i > 0 {
                i -= 1;
                let (lo, kind) = decode(i);
                if kind == LCLUSTER_NONHEAD {
                    if lo & D0_CBLKCNT != 0 {
                        i -= 1;
                        blocks += lo & !D0_CBLKCNT;
                        continue;
                    }
                    if lo <= 1 {
                        return Err(invalid("erofs compacted index broken"));
                    }
                    i -= i64::from(lo) - 2;
                    continue;
                }
                blocks += 1;
            }
        }
        let base = le32(&pack, pack.len() - 4);
        Ok(Lcluster { kind, clusterofs: lo, pblk: base + blocks, blocks: None })
    }
}

// ---------------------------------------------------------------------------
// Writing Nyanslator's disk.

/// The GPT disk with the `nyanslator` and `nyan_lib64` partitions.
fn nyanslator_disk(mut libs: Vec<(String, Vec<u8>)>, library: Vec<u8>) -> Vec<u8> {
    libs.sort_by(|a, b| a.0.cmp(&b.0));
    let mut lib_files: Vec<Node> =
        libs.into_iter().map(|(name, data)| Node::file(name.as_bytes(), SYSTEM_LIB_FILE, data)).collect();
    lib_files.push(Node::file(LIBRARY.as_bytes(), SYSTEM_LIB_FILE, library));
    let lib64 = Node::dir(b"", SYSTEM_LIB_FILE, lib_files);
    let main = Node::dir(
        b"",
        SYSTEM_FILE,
        vec![
            Node::dir(b"system_dlkm_etc", SYSTEM_FILE, vec![Node::file(b"build.prop", SYSTEM_FILE, BUILD_PROP.to_vec())]),
            Node::dir(b"orig_system_dlkm", SYSTEM_FILE, Vec::new()),
        ],
    );
    gpt_disk(&[("nyanslator", erofs(main, b"nyanslator")), ("nyan_lib64", erofs(lib64, b"nyan_lib64"))])
}

const BLOCK: usize = 4096;
const S_IFDIR: u16 = 0o040000;

struct Node {
    name: Vec<u8>,
    mode: u16,
    label: &'static [u8],
    data: Vec<u8>,
    children: Vec<Node>,
}

impl Node {
    fn file(name: &[u8], label: &'static [u8], data: Vec<u8>) -> Self {
        Node { name: name.to_vec(), mode: 0o100644, label, data, children: Vec::new() }
    }

    fn dir(name: &[u8], label: &'static [u8], children: Vec<Node>) -> Self {
        Node { name: name.to_vec(), mode: 0o040755, label, data: Vec::new(), children }
    }

    fn is_dir(&self) -> bool {
        self.mode & 0o170000 == S_IFDIR
    }
}

/// The inline xattr area of an inode (header and one `security.selinux`
/// entry) and its size in the inode's 4-byte units.
fn xattr_body(label: &[u8]) -> (Vec<u8>, u16) {
    let mut body = vec![0u8; 12]; // h_name_filter, h_shared_count, reserved
    body.extend_from_slice(&[7, 6]); // name length, prefix 6 = "security."
    body.extend_from_slice(&(label.len() as u16).to_le_bytes());
    body.extend_from_slice(b"selinux");
    body.extend_from_slice(label);
    body.resize(body.len().next_multiple_of(4), 0);
    let count = ((body.len() - 12) / 4 + 1) as u16;
    (body, count)
}

/// An uncompressed erofs image: superblock, inodes (with SELinux labels) from
/// block 1, then each file's and directory's data in whole blocks.
fn erofs(root: Node, volume: &[u8]) -> Vec<u8> {
    // Depth first, root first; each node's parent index.
    let mut order: Vec<(&Node, usize)> = Vec::new();
    fn walk<'a>(node: &'a Node, parent: usize, order: &mut Vec<(&'a Node, usize)>) {
        let me = order.len();
        order.push((node, parent));
        for child in &node.children {
            walk(child, me, order);
        }
    }
    walk(&root, 0, &mut order);

    let xattrs: Vec<(Vec<u8>, u16)> = order.iter().map(|(n, _)| xattr_body(n.label)).collect();
    let mut nids = Vec::with_capacity(order.len());
    let mut meta_len = 0;
    for (body, _) in &xattrs {
        nids.push((meta_len / 32) as u64);
        meta_len += (32 + body.len()).next_multiple_of(32);
    }
    let meta_blocks = meta_len.div_ceil(BLOCK);
    let index_of = |node: &Node| order.iter().position(|(n, _)| std::ptr::eq(*n, node)).expect("node listed");

    let datas: Vec<Vec<u8>> = order
        .iter()
        .enumerate()
        .map(|(i, (node, parent))| {
            if !node.is_dir() {
                return node.data.clone();
            }
            let mut entries: Vec<(&[u8], u64, u8)> = vec![(b".", nids[i], 2), (b"..", nids[*parent], 2)];
            for child in &node.children {
                entries.push((&child.name, nids[index_of(child)], if child.is_dir() { 2 } else { 1 }));
            }
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let mut head = Vec::new();
            let mut names = Vec::new();
            let base = 12 * entries.len();
            for (name, nid, kind) in entries {
                head.extend_from_slice(&nid.to_le_bytes());
                head.extend_from_slice(&((base + names.len()) as u16).to_le_bytes());
                head.extend_from_slice(&[kind, 0]);
                names.extend_from_slice(name);
            }
            head.extend(names);
            assert!(head.len() <= BLOCK, "directory larger than one block");
            head
        })
        .collect();

    let mut meta = vec![0u8; meta_blocks * BLOCK];
    let mut next_block = 1 + meta_blocks as u32;
    let mut data_area = Vec::new();
    for (i, ((node, _), data)) in order.iter().zip(&datas).enumerate() {
        let nlink = if node.is_dir() { 2 + node.children.iter().filter(|c| c.is_dir()).count() as u16 } else { 1 };
        let at = nids[i] as usize * 32;
        let inode = &mut meta[at..at + 32];
        inode[2..4].copy_from_slice(&xattrs[i].1.to_le_bytes());
        inode[4..6].copy_from_slice(&node.mode.to_le_bytes());
        inode[6..8].copy_from_slice(&nlink.to_le_bytes());
        inode[8..12].copy_from_slice(&(data.len() as u32).to_le_bytes());
        inode[16..20].copy_from_slice(&next_block.to_le_bytes());
        inode[20..24].copy_from_slice(&(i as u32 + 1).to_le_bytes());
        meta[at + 32..at + 32 + xattrs[i].0.len()].copy_from_slice(&xattrs[i].0);
        data_area.extend_from_slice(data);
        data_area.resize(data_area.len().next_multiple_of(BLOCK), 0);
        next_block += data.len().div_ceil(BLOCK) as u32;
    }

    let mut image = vec![0u8; BLOCK];
    let sb = &mut image[1024..1024 + 128];
    sb[0..4].copy_from_slice(&EROFS_MAGIC.to_le_bytes());
    sb[12] = 12; // 4 KiB blocks
    sb[14..16].copy_from_slice(&(nids[0] as u16).to_le_bytes());
    sb[16..24].copy_from_slice(&(order.len() as u64).to_le_bytes());
    sb[36..40].copy_from_slice(&next_block.to_le_bytes());
    sb[40..44].copy_from_slice(&1u32.to_le_bytes()); // inodes from block 1
    sb[48..64].copy_from_slice(&guid(&[volume, &data_area].concat()));
    sb[64..64 + volume.len()].copy_from_slice(volume);
    image.extend(meta);
    image.extend(data_area);
    debug_assert_eq!(image.len(), next_block as usize * BLOCK);
    image
}

/// A GUID derived from content, so the same files give the same disk.
fn guid(seed: &[u8]) -> [u8; 16] {
    let hash = Sha256::digest(seed);
    let mut g: [u8; 16] = hash[..16].try_into().expect("16 bytes");
    g[7] = (g[7] & 0x0f) | 0x40; // version 4 (stored little endian)
    g[8] = (g[8] & 0x3f) | 0x80;
    g
}

/// A GPT disk: each partition starts on a 1 MiB boundary.
fn gpt_disk(parts: &[(&str, Vec<u8>)]) -> Vec<u8> {
    const SECTOR: usize = 512;
    // Linux filesystem data, 0FC63DAF-8483-4772-8E79-3D69D8477DE4, as stored.
    const LINUX_FS: [u8; 16] = [0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4];
    let mut layout = Vec::new();
    let mut lba = 2048;
    for (name, fs) in parts {
        let sectors = fs.len().div_ceil(SECTOR);
        layout.push((*name, fs, lba, lba + sectors - 1));
        lba = (lba + sectors).next_multiple_of(2048);
    }
    let total = lba + 33 + 2048;
    let mut entries = vec![0u8; 128 * 128];
    for (i, (name, fs, first, last)) in layout.iter().enumerate() {
        let e = &mut entries[i * 128..(i + 1) * 128];
        e[0..16].copy_from_slice(&LINUX_FS);
        e[16..32].copy_from_slice(&guid(&[name.as_bytes(), &fs[..]].concat()));
        e[32..40].copy_from_slice(&(*first as u64).to_le_bytes());
        e[40..48].copy_from_slice(&(*last as u64).to_le_bytes());
        for (k, unit) in name.encode_utf16().enumerate() {
            e[56 + 2 * k..58 + 2 * k].copy_from_slice(&unit.to_le_bytes());
        }
    }
    let entries_crc = crc32(&entries);
    let disk_guid = guid(&entries);
    let header = |current: usize, backup: usize, entries_lba: usize| {
        let mut h = vec![0u8; SECTOR];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x10000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&(current as u64).to_le_bytes());
        h[32..40].copy_from_slice(&(backup as u64).to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&((total - 34) as u64).to_le_bytes());
        h[56..72].copy_from_slice(&disk_guid);
        h[72..80].copy_from_slice(&(entries_lba as u64).to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        h[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        let crc = crc32(&h[..92]);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        h
    };
    let mut disk = vec![0u8; total * SECTOR];
    // Protective MBR.
    disk[446..454].copy_from_slice(&[0, 0, 2, 0, 0xee, 0xff, 0xff, 0xff]);
    disk[454..458].copy_from_slice(&1u32.to_le_bytes());
    disk[458..462].copy_from_slice(&((total - 1).min(0xffff_ffff) as u32).to_le_bytes());
    disk[510..512].copy_from_slice(&[0x55, 0xaa]);
    disk[SECTOR..2 * SECTOR].copy_from_slice(&header(1, total - 1, 2));
    disk[2 * SECTOR..34 * SECTOR].copy_from_slice(&entries);
    for (_, fs, first, _) in &layout {
        disk[first * SECTOR..first * SECTOR + fs.len()].copy_from_slice(fs);
    }
    disk[(total - 33) * SECTOR..(total - 1) * SECTOR].copy_from_slice(&entries);
    disk[(total - 1) * SECTOR..].copy_from_slice(&header(total - 1, 1, total - 33));
    disk
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_zlib() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn lz4_round_trip_through_literals_and_matches() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let frame = lz4_legacy_literals(&data);
        assert_eq!(lz4_legacy(&frame).unwrap(), data);
        // token 0x1f: 1 literal 'a', match offset 1 length 15+4 -> 20 x 'a', then "b".
        let block = [0x1f, b'a', 1, 0, 0, 0x10, b'b'];
        assert_eq!(lz4_block(&block, 100).unwrap(), [vec![b'a'; 20], vec![b'b']].concat());
        assert_eq!(lz4_block(&block, 5).unwrap(), vec![b'a'; 5]);
    }

    /// Reads back what [`erofs`] writes, through the reader used on Google's image.
    #[test]
    fn writes_erofs_the_reader_understands() {
        let big: Vec<u8> = (0..10_000u32).map(|i| (i * 7) as u8).collect();
        let root = Node::dir(
            b"",
            SYSTEM_FILE,
            vec![Node::dir(b"lib64", SYSTEM_LIB_FILE, vec![Node::file(b"b.so", SYSTEM_LIB_FILE, big.clone()), Node::file(b"a.so", SYSTEM_LIB_FILE, b"hi".to_vec())])],
        );
        let image = erofs(root, b"test");
        let path = std::env::temp_dir().join(format!("neko-erofs-{}.img", std::process::id()));
        fs::write(&path, &image).unwrap();
        let mut fs = ErofsReader::open(File::open(&path).unwrap(), 0).unwrap();
        let lib64 = fs.lookup(&["lib64"]).unwrap();
        let mut names: Vec<_> = fs.dir(lib64).unwrap().into_iter().map(|(n, nid, kind)| (n, nid, kind)).collect();
        names.sort();
        assert_eq!(names.iter().map(|n| n.0.as_str()).collect::<Vec<_>>(), [".", "..", "a.so", "b.so"]);
        let b = fs.inode(names[3].1).unwrap();
        assert_eq!(fs.data(&b).unwrap(), big);
        drop(fs);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn disk_has_both_partitions() {
        let disk = nyanslator_disk(vec![("libx.so".into(), vec![1; 100])], vec![2; 50]);
        let path = std::env::temp_dir().join(format!("neko-nyandisk-{}.img", std::process::id()));
        fs::write(&path, &disk).unwrap();
        let mut file = File::open(&path).unwrap();
        let parts = vbmeta::gpt_partitions(&mut file).unwrap();
        assert_eq!(parts.iter().map(|p| p.0.as_str()).collect::<Vec<_>>(), ["nyanslator", "nyan_lib64"]);
        let mut fs = ErofsReader::open(file, parts[1].1 * 512).unwrap();
        let root = fs.root;
        let files: Vec<_> = fs.dir(root).unwrap().into_iter().map(|e| e.0).collect();
        assert_eq!(files, [".", "..", "libnyanslator.so", "libx.so"]);
        drop(fs);
        let _ = fs::remove_file(&path);
    }

    /// Against NekoPlayer's installed Android 17 image and the developer copy
    /// of its `/system_ext/lib64` (pulled from a running Android).
    #[test]
    #[ignore]
    fn reads_googles_image() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let image = root.join("dist/data/engine/sdk/system-images/android-37.0/google_apis_playstore/x86_64");
        let libs = system_ext_lib64(&image.join("system.img")).unwrap();
        let pulled = root.join("nyanslator/boot/orig_system_ext_lib64");
        assert_eq!(libs.len(), fs::read_dir(&pulled).unwrap().count());
        for (name, data) in &libs {
            assert_eq!(data, &fs::read(pulled.join(name)).unwrap(), "{name}");
        }
        let fstab = image_fstab(&image.join("ramdisk.img")).unwrap();
        let mut ours = fstab.clone();
        ours.push_str(FSTAB_LINES);
        assert_eq!(ours, fs::read_to_string(root.join("nyanslator/tools/fstab.ranchu.full")).unwrap());
    }
}
