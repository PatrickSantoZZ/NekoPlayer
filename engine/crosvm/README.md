# NekoPlayer's Android engine: crosvm

NekoPlayer runs Android on [crosvm](https://chromium.googlesource.com/crosvm/crosvm),
Google's open-source virtual machine monitor written in Rust, with Google's
gfxstream renderer for the graphics. This folder holds everything needed to
build NekoPlayer's crosvm from Google's sources:

| File | What |
|---|---|
| `UPSTREAM` | crosvm's repository and the exact commit NekoPlayer builds on |
| `patches/` | NekoPlayer's changes, one topic per patch, each with a description |
| `build.ps1` | Fetches crosvm at that commit, applies the patches, builds, installs |

```powershell
.\engine\crosvm\build.ps1                    # installs into .\dist\data\engine\crosvm
.\engine\crosvm\build.ps1 -Dist D:\NekoPlayer
```

See [BUILDING.md](../../BUILDING.md#own-engine-crosvm) for the requirements.

## The patches

Most of them fix crosvm on Windows hosts, where upstream crosvm is used less
than on Linux; `0007` adds a device, `0008` helps NekoPlayer's boot readahead:

| Patch | Fixes / adds |
|---|---|
| `0001-windows-devices` | Disks honor `pci-address`; vhost-user network no longer crashes on queue start; virtio-input no longer spins on an always-signaled pipe handle |
| `0002-windows-display` | Display window sized and fitted without Google's (closed) window manager; follows resizes |
| `0003-android-keys` | Back / Home / app switcher and volume keys for Android |
| `0004-windows-vsock` | Host-initiated vsock connections; closed host pipes reset the guest side; host data no longer dropped when larger than a guest rx buffer; transfers no longer stall for good when the guest buffer runs full |
| `0005-windows-battery` | Goldfish battery on Windows (was skipped) |
| `0006-windows-audio` | Audio paced by the Windows audio engine (it ran at 2x speed with a growing delay); audio reserve against short guest hiccups |
| `0007-wifi` | New device: Wi-Fi (`--wifi`). The guest's simulated Wi-Fi radio (virtio mac80211_hwsim) gets the Android Emulator's open access point "AndroidWifi", with the internet behind it through libslirp. Needs no root in Android, so Play Store images get online too |
| `0008-disk-read-trace` | Boot readahead: records where the guest reads its disks (`CROSVM_DISK_TRACE`), so NekoPlayer can read those parts ahead of the next cold boot; locked writable disks allow other readers (a second writer is still refused) |
| `0009-windows-block-segments` | Disk requests may carry more than one memory segment on Windows (was 1, so the guest sent every 4 KiB page as its own request; reading files was limited to ~10 MB/s even from the host's file cache) |
| `0010-windows-deferred-discard` | Guest discards no longer empty Windows' cache of the whole data disk (NTFS drops the cache of the entire file on every punched hole, so apps stalled on the hard disk and Android reported them as not responding): discards are kept, writes cut their ranges out, the rest is punched when the disk closes; write-zeroes writes real zeroes |
| `0011-disk-chunk-cache` | Read cache of large chunks for writable disks (`CROSVM_DISK_CACHE_MB`, NekoPlayer sets 1/16 of the PC's memory, at most 4 GiB): Windows drops its whole cache of a sparse file on every write, so crosvm keeps read chunks (256 KiB) itself; a missing chunk is one disk read instead of up to 64 single-page requests. Only reads are cached; changes drop the chunks they touch |
| `0012-disk-prefetch` | Prefetch requests from NekoPlayer (`CROSVM_DISK_CONTROL`): a disk reads the listed parts (what an app read when it started before) into its chunk cache, sorted, in runs of up to 4 MiB; the read trace stops at 256 MB |
| `0013-mouse-wheel-and-back` | Mouse wheel (and tilt wheel) scrolls in touchscreen mode: a second finger is moved at an even pace with easing, so Android's scroll prediction does not overshoot; right button and the back side button send Back; side buttons are told apart correctly |
| `0014-clean-shutdown` | Shutdown no longer ends in a forced kill (exit 0xe000007c): disks flush before punching their deferred discards, punch only whole 64 KiB units, largest first, within 2 s; the generic metrics process is killed at once instead of after a 3 s wait |
| `0015-windows-audio-silence` | Silence is not sent to Windows: after a second of silence from Android (volume 0, a paused or idle stream) crosvm releases its Windows audio stream, so Windows' audio engine no longer mixes and resamples it (with a 192 kHz output and a demanding game beside it, that made every program's sound crack); the first sound brings the stream back |
| `0016-disk-chunk-cache-shared-fetch` | A read of a chunk that is being fetched waits for that fetch instead of reading the chunk again: the guest's read-ahead sends both halves of a chunk at once, so every byte was read twice from the disk (measured 180 MB asked, 358 MB read; now x1.01, parallel reads 23 → 33 MB/s) |
| `0017-disk-prefetch-one-handle` | The prefetch opens the image once and keeps it open: Windows drops its whole file cache of a sparse file whenever a second handle to it is closed, even one that only read, so a handle per prefetch request emptied the cache of the whole data disk |
| `0018-windows-audio-mute` | Emulator-wide mute: while the file named by `CROSVM_AUDIO_MUTE_FILE` exists, playback is silence (and the Windows stream is released after a second). Android cannot silence everything itself: its alarm stream keeps a volume of at least 1 and ignores mute |
| `0019-disk-prefetch-guest-first` | Background prefetch lets the guest go first (`<image>.prefetch-idle`): each run waits until the guest has not read from the disk for 500 ms, and a prefetch for an app starting now ends it. Used for the game played last, right after a boot, when Android starts several apps that must each be up within 15 s |
| `0020-windows-no-scanout-export` | No resource export for each displayed frame: the Windows display imports none, so the export was always thrown away (gfxstream marks an exported buffer as shared; the copy that caused is fixed in gfxstream itself, see [engine/gfxstream](../gfxstream/README.md)) |
| `0021-keymap` | Key mapping: the controls of NekoPlayer's preset for the game in front (`CROSVM_KEYMAP_FILE`, read again when it changes) put fingers on the touchscreen: taps while a key or gamepad button is held, joysticks pulled by four keys or followed by a gamepad stick. Mapped keys do not reach Android. The fingers share the one touchscreen with the mouse (slots 2 to 10; Android 14 and later cancel touches from a second touch device), and BTN_TOUCH stays on while any finger is down |
| `0022-gamepad` | A gamepad for Android (`CROSVM_GAMEPAD`): reports like an Xbox One S controller on USB, so Android's key layout for it applies; read from XInput every 8 ms while the player is in front. When the key mapping uses the gamepad, it plays touches instead |
| `0023-display-rotation` | The picture turned in the window (`CROSVM_DISPLAY_ROTATION_FILE`, through gfxstream's patch 0002): Android turned to portrait fills a portrait window with every pixel; the mouse is turned back the same way |
| `0024-input-mirror` | Input mirroring to other instances (`CROSVM_MIRROR_FILE`, the other display windows): keys, mouse, wheel and the gamepad also go to them, positions scaled to their size; receiving instances never pass it on |

Fixes that are bugs in crosvm itself are candidates to send upstream; each one
accepted there makes this folder smaller.

## Updating crosvm

1. Change `commit=` in `UPSTREAM`.
2. Delete `target\crosvm` and run `build.ps1`; fix patches that no longer apply.
3. Test Android in NekoPlayer before committing.
