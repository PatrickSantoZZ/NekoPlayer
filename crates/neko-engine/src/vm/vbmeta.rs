//! Android Verified Boot: the vbmeta digest Android checks at boot.
//!
//! Android only mounts its system partitions if `androidboot.vbmeta.digest`
//! matches the image: SHA-256 over the vbmeta block in the `vbmeta` partition
//! and every block it chains to (here: the one at the end of the logical
//! `system` partition inside `super`). Google's emulator computes the same.
//! Reporting the device as unlocked would skip the check, but games may refuse
//! unlocked devices, so the digest is computed instead.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use sha2::{Digest, Sha256};

const SECTOR: u64 = 512;
/// Offset of the logical-partition metadata inside `super`: reserved 4 KiB,
/// then two 4 KiB copies of the geometry.
const LP_METADATA_OFFSET: u64 = 4096 + 2 * 4096;
const LP_METADATA_MAGIC: u32 = 0x414c_5030;
const AVB_MAGIC: &[u8; 4] = b"AVB0";
const AVB_FOOTER_MAGIC: &[u8; 4] = b"AVBf";
const AVB_FOOTER_SIZE: u64 = 64;
/// Descriptor tag of a chained partition.
const CHAIN_PARTITION_TAG: u64 = 4;

pub struct VbmetaDigest {
    /// Lower-case hex.
    pub digest: String,
    /// Bytes hashed.
    pub size: usize,
}

/// Digest of `system.img` (a GPT disk with `vbmeta` and `super`).
pub fn digest(system_img: &Path) -> io::Result<VbmetaDigest> {
    let mut file = File::open(system_img)?;
    let partitions = gpt_partitions(&mut file)?;
    let find = |name: &str| {
        partitions
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, first)| *first * SECTOR)
            .ok_or_else(|| invalid(format!("no {name} partition")))
    };
    let main = read_vbmeta(&mut file, find("vbmeta")?)?;
    let super_start = find("super")?;
    let mut hashed = main.clone();
    for name in chained_partitions(&main)? {
        let (start, size) = logical_partition(&mut file, super_start, &name)?;
        let footer = read_at(&mut file, start + size - AVB_FOOTER_SIZE, AVB_FOOTER_SIZE as usize)?;
        if &footer[..4] != AVB_FOOTER_MAGIC {
            return Err(invalid(format!("{name} has no vbmeta footer")));
        }
        let vbmeta_offset = be_u64(&footer, 20);
        hashed.extend(read_vbmeta(&mut file, start + vbmeta_offset)?);
    }
    let digest = Sha256::digest(&hashed).iter().map(|b| format!("{b:02x}")).collect();
    Ok(VbmetaDigest { digest, size: hashed.len() })
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn read_at(file: &mut File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0; len];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn be_u64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

fn be_u32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

fn le_u64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

fn le_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
}

/// GPT partitions: name and first sector.
pub(super) fn gpt_partitions(file: &mut File) -> io::Result<Vec<(String, u64)>> {
    let header = read_at(file, SECTOR, 92)?;
    if &header[..8] != b"EFI PART" {
        return Err(invalid("system image has no GPT".into()));
    }
    let entries_lba = le_u64(&header, 72);
    let count = le_u32(&header, 80) as usize;
    let entry_size = le_u32(&header, 84) as usize;
    let table = read_at(file, entries_lba * SECTOR, count * entry_size)?;
    Ok(table
        .chunks_exact(entry_size)
        .filter(|e| e[..16].iter().any(|&b| b != 0))
        .map(|e| {
            let name: Vec<u16> = e[56..128].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            (String::from_utf16_lossy(&name).trim_end_matches('\0').to_owned(), le_u64(e, 32))
        })
        .collect())
}

/// A whole vbmeta block (header, authentication and auxiliary data).
fn read_vbmeta(file: &mut File, offset: u64) -> io::Result<Vec<u8>> {
    let header = read_at(file, offset, 256)?;
    if &header[..4] != AVB_MAGIC {
        return Err(invalid("vbmeta block not found".into()));
    }
    let size = 256 + be_u64(&header, 12) + be_u64(&header, 20);
    read_at(file, offset, size as usize)
}

/// Partitions whose vbmeta `vbmeta` chains to.
fn chained_partitions(vbmeta: &[u8]) -> io::Result<Vec<String>> {
    let aux = 256 + be_u64(vbmeta, 12) as usize;
    let start = aux + be_u64(vbmeta, 96) as usize;
    let end = start + be_u64(vbmeta, 104) as usize;
    let descriptors = vbmeta.get(start..end).ok_or_else(|| invalid("vbmeta descriptors cut off".into()))?;
    let mut names = Vec::new();
    let mut at = 0;
    while at + 16 <= descriptors.len() {
        let tag = be_u64(descriptors, at);
        let len = be_u64(descriptors, at + 8) as usize;
        let body = descriptors.get(at + 16..at + 16 + len).ok_or_else(|| invalid("vbmeta descriptor cut off".into()))?;
        if tag == CHAIN_PARTITION_TAG {
            let name_len = be_u32(body, 4) as usize;
            let name = body.get(76..76 + name_len).ok_or_else(|| invalid("chain descriptor cut off".into()))?;
            names.push(String::from_utf8_lossy(name).into_owned());
        }
        at += 16 + len;
    }
    Ok(names)
}

/// Byte offset in the file and size of logical partition `name` inside `super`.
pub(super) fn logical_partition(file: &mut File, super_start: u64, name: &str) -> io::Result<(u64, u64)> {
    let metadata = super_start + LP_METADATA_OFFSET;
    let header = read_at(file, metadata, 128)?;
    if le_u32(&header, 0) != LP_METADATA_MAGIC {
        return Err(invalid("super has no partition metadata".into()));
    }
    let header_size = u64::from(le_u32(&header, 8));
    let tables = read_at(file, metadata + header_size, le_u32(&header, 44) as usize)?;
    let table = |at: usize| (le_u32(&header, at) as usize, le_u32(&header, at + 4) as usize, le_u32(&header, at + 8) as usize);
    let (part_off, part_count, part_size) = table(80);
    let (ext_off, _, ext_size) = table(92);
    for i in 0..part_count {
        let entry = &tables[part_off + i * part_size..part_off + (i + 1) * part_size];
        if entry[..36].split(|&b| b == 0).next() != Some(name.as_bytes()) {
            continue;
        }
        let (first, count) = (le_u32(entry, 40) as usize, le_u32(entry, 44) as usize);
        // Google's images place each partition in one piece.
        if count != 1 {
            return Err(invalid(format!("{name} is split into {count} pieces")));
        }
        let extent = &tables[ext_off + first * ext_size..ext_off + (first + 1) * ext_size];
        let sectors = le_u64(extent, 0);
        let target = le_u64(extent, 12);
        return Ok((super_start + target * SECTOR, sectors * SECTOR));
    }
    Err(invalid(format!("no {name} partition in super")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks against the value Google's emulator passes for this image; runs
    /// only where NekoPlayer's Android 17 image is installed.
    #[test]
    #[ignore]
    fn matches_the_emulator_for_android_17() {
        let image = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../dist/data/engine/sdk/system-images/android-37.0/google_apis/x86_64/system.img");
        let d = digest(&image).expect("image readable");
        assert_eq!(d.size, 6848);
        assert_eq!(d.digest, "b486c947d336ef3fcf9dd40bb66aa55c11e4f3a512918e5df104b5d805430ffd");
    }

    #[test]
    fn finds_chained_partition_names() {
        // Minimal vbmeta: no auth data, aux block with one chain descriptor for "system".
        let mut chain = vec![0u8; 76];
        chain[4..8].copy_from_slice(&6u32.to_be_bytes());
        chain.extend_from_slice(b"system");
        chain.resize(chain.len().div_ceil(8) * 8, 0);
        let mut descriptor = Vec::new();
        descriptor.extend_from_slice(&CHAIN_PARTITION_TAG.to_be_bytes());
        descriptor.extend_from_slice(&(chain.len() as u64).to_be_bytes());
        descriptor.extend_from_slice(&chain);
        let mut vbmeta = vec![0u8; 256];
        vbmeta[..4].copy_from_slice(AVB_MAGIC);
        vbmeta[20..28].copy_from_slice(&(descriptor.len() as u64).to_be_bytes());
        vbmeta[104..112].copy_from_slice(&(descriptor.len() as u64).to_be_bytes());
        vbmeta.extend_from_slice(&descriptor);
        assert_eq!(chained_partitions(&vbmeta).unwrap(), vec!["system".to_owned()]);
    }
}
