//! Android boot configuration ("bootconfig"), appended to the ramdisk.
//!
//! Android reads its `androidboot.*` settings from a block at the end of the
//! initrd: the text, its size and checksum, then the `#BOOTCONFIG\n` marker.
//! The kernel finds it there when started with the `bootconfig` parameter.

/// Settings for Google's x86_64 emulator images ("ranchu") on crosvm.
/// `vbmeta` is the image's verified-boot digest, see [`super::vbmeta`].
pub fn ranchu_params(serial: &str, logcat: &str, vbmeta: &super::vbmeta::VbmetaDigest) -> Vec<(String, String)> {
    let vbmeta_size = vbmeta.size.to_string();
    [
        ("androidboot.hardware", "ranchu"),
        // The disks crosvm attaches at fixed PCI slots: system and metadata.
        ("androidboot.boot_devices", "pci0000:00/0000:00:03.0 pci0000:00/0000:00:06.0"),
        // Graphics through virtio-gpu and gfxstream, buffers from minigbm.
        ("androidboot.hardware.gltransport", "virtio-gpu-asg"),
        ("androidboot.qemu.gltransport.name", "virtio-gpu-asg"),
        ("androidboot.qemu.gltransport.drawFlushInterval", "800"),
        ("androidboot.hardware.gralloc", "minigbm"),
        ("androidboot.hardware.vulkan", "ranchu"),
        ("androidboot.opengles.version", "196609"),
        ("androidboot.qemu.vsync", "60"),
        ("androidboot.qemu", "1"),
        ("androidboot.serialno", serial),
        ("androidboot.debug.sf.nobootanimation", "1"),
        ("androidboot.dalvik.vm.heapsize", "576m"),
        ("androidboot.veritymode", "enforcing"),
        ("androidboot.vbmeta.hash_alg", "sha256"),
        ("androidboot.vbmeta.size", &vbmeta_size),
        ("androidboot.vbmeta.digest", &vbmeta.digest),
        ("androidboot.logcat", logcat),
        // Network as Wi-Fi: Android puts a virtual Wi-Fi radio over the virtio
        // network card (like the emulator), so apps see a normal Wi-Fi connection.
        ("androidboot.qemu.virtiowifi", "1"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect()
}

/// The bootconfig block for `params`, ready to append to a ramdisk.
pub fn block(params: &[(String, String)]) -> Vec<u8> {
    let mut text: Vec<u8> = params
        .iter()
        .flat_map(|(key, value)| format!("{key}=\"{value}\"\n").into_bytes())
        .collect();
    text.push(0);
    while !text.len().is_multiple_of(4) {
        text.push(0);
    }
    let checksum = text.iter().fold(0u32, |sum, &b| sum.wrapping_add(u32::from(b)));
    let mut out = text.clone();
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(&checksum.to_le_bytes());
    out.extend_from_slice(b"#BOOTCONFIG\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_has_size_checksum_and_marker() {
        let params = vec![("androidboot.qemu".to_owned(), "1".to_owned())];
        let out = block(&params);
        assert!(out.ends_with(b"#BOOTCONFIG\n"));
        let trailer = out.len() - 12 - 8;
        let size = u32::from_le_bytes(out[trailer..trailer + 4].try_into().unwrap()) as usize;
        let checksum = u32::from_le_bytes(out[trailer + 4..trailer + 8].try_into().unwrap());
        assert_eq!(size, trailer);
        assert_eq!(size % 4, 0);
        assert!(out.starts_with(b"androidboot.qemu=\"1\"\n\0"));
        assert_eq!(checksum, out[..size].iter().map(|&b| u32::from(b)).sum::<u32>());
    }
}
