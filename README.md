<p align="center">
  <img src="assets/branding/nekoplayer-512.png" alt="NekoPlayer kitty logo" width="128">
</p>

<h1 align="center">NekoPlayer</h1>

<p align="center">
  An open-source Android player for Windows and Linux, made for gacha games and other mobile games.<br>
  No ads, no telemetry, everything in one folder.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011%20%7C%20Linux-blue" alt="Windows 10 and 11, Linux">
  <img src="https://img.shields.io/badge/Android-17%20with%20Google%20Play-3ddc84" alt="Android 17 with Google Play">
  <a href="LICENSE.md"><img src="https://img.shields.io/badge/license-PolyForm%20Noncommercial-ff7abe" alt="PolyForm Noncommercial license"></a>
</p>

<p align="center">
  <img src="assets/screenshots/player.png" alt="NekoPlayer running Android 17 with Google Play" width="860">
</p>

> **Status:** NekoPlayer runs Android 17 with Google Play on its own engine and
> is used for real games every day (the reference game is Azur Lane), with key
> mapping, gamepads, several instances and sync. Linux is new in 0.1.7 and is
> still being tested on real desktops.

## What it does

- **Its own Android engine.** Android runs in a light virtual machine
  ([crosvm](https://chromium.googlesource.com/crosvm/crosvm) on the Windows
  Hypervisor Platform, or KVM on Linux) with GPU graphics through gfxstream, built by
  NekoPlayer from Google's source. No QEMU, no Qt window, no background
  services.
- **Its own ARM translator, Nyanslator.** Most games ship code for ARM phones
  only. Nyanslator translates it to your PC's processor as native code: Azur
  Lane's map 14-4 runs at an almost steady 60 FPS (55.7 on average, BlueStacks
  56.2 on the same PC, see the [benchmarks](docs/BENCHMARKS.md)). Google's
  translation is still there as a second choice.
- **OpenGL, DirectX or Vulkan.** OpenGL is the default; DirectX (Mesa's OpenGL
  on Direct3D 12) and Vulkan (ANGLE) are there for graphics drivers whose
  OpenGL makes trouble.
- **Android 17 with Google Play**, straight from Google. No root, nothing
  modified.
- **NekoLauncher, its own home screen:** your apps with search, the ones you
  played last, folders, and Android's wallpaper.
- **Key mapping and gamepads.** Place taps and joysticks for keys and gamepad
  buttons anywhere on the screen, a preset per game, shared as JSON files. An
  Xbox-style controller also works as Android's own gamepad, with rumble.
- **Several Androids at once.** Each instance runs in its own window with its
  own apps; new ones in a click, light ones for idle games, or a clone of one
  you already set up. **Sync** mirrors your input to all of them, e.g. for
  rerolls.
- **Setup on the first start.** NekoPlayer shows what it needs from Google and
  Google's license, then downloads it from Google (about 2.25 GB). Downloads are
  checked, and a cancelled download picks up where it stopped.
- **Move over from BlueStacks.** Pick your apps and NekoPlayer copies them
  over, with split APKs, OBB files and game data (`Android/data`).
- **Tools at hand:** back, home and recent apps; fullscreen; a volume slider
  and mute switch per Android sound stream;
  screenshots; install apps (`.apk`, and app bundles `.apkm`, `.xapk`,
  `.apks`) and copy files, also by drag and drop;
  clipboard in both directions; rotate to a sharp portrait window; shake; GPS location;
  a performance overlay (FPS, CPU, RAM).
- **Settings you know from other players:** CPU cores, RAM, priority,
  resolution, DPI, refresh rate, graphics renderer and ARM translation.
- **Updates in one click,** only when you ask: Settings → About → **Check
  for updates** shows what is new, downloads it, checks it and restarts.
- **Portable.** Everything lives in the NekoPlayer folder. Move it, copy it,
  or delete it to uninstall.
- **German and English.**

## Requirements

| What | Why |
|---|---|
| Windows 10 or 11, 64-bit, or Linux (x86-64, new in 0.1.7) | See below for what Linux needs |
| CPU virtualization on (AMD SVM / Intel VT-x, in the BIOS/UEFI) | Android runs in a virtual machine |
| Windows: **Windows Hypervisor Platform** turned on | See [how to turn it on](BUILDING.md#enable-windows-hypervisor-platform) |
| 8 GB RAM or more | Android gets 4 GB by default (you can change it) |
| About 4 GB free disk space, plus room for your games | Android and its data disk |
| Internet on the first start | Google's parts are downloaded from Google (and, for DirectX, Microsoft's DXIL validator from Microsoft) |

**Linux** (new and early: tested so far on Arch in WSL; reports from real
desktops are very welcome):

- KVM: `/dev/kvm` and `/dev/vhost-vsock` usable by you (on most distributions
  being in the `kvm` group, or nothing at all, is enough).
- An X11 desktop, or Wayland with XWayland (GNOME, KDE and most others have it):
  NekoPlayer shows Android through X11.
- Sound through PulseAudio or PipeWire (`pipewire-pulse`), the network through
  `libslirp`, both from your distribution; graphics through your OpenGL ES
  driver (Mesa or NVIDIA's).
- DirectX and BlueStacks import are Windows-only.

## Getting started

1. Download the latest zip from [Releases](https://github.com/PatrickSantoZZ/NekoPlayer/releases)
   (`windows-x64` or `linux-x64`).
2. Unpack it into an empty folder, for example `D:\NekoPlayer`
   (not into `C:\Program Files`), or `~/NekoPlayer` on Linux.
3. Start `NekoPlayer.exe` (Linux: `./NekoPlayer`).
4. Read Google's license in the setup assistant, agree, and click
   **Download**. Android starts by itself when it is done.
5. Sign in to Google Play and install your games, or move them over from
   BlueStacks (☰ menu → **Import from BlueStacks**).

## Good to know

- **Nyanslator is new.** It is tested mostly with Azur Lane and on AMD
  processors. If a game crashes or misbehaves with it, switch to Google's
  translation in the settings (Settings → Performance → ARM translation) and
  please report the game in an issue.
- **Key mapping and gamepads:** the control manager (sidebar) places taps
  and joysticks on the screen for keys and gamepad buttons, a preset per game,
  shared as JSON files. Without a preset, an Xbox-style controller is
  Android's gamepad, with rumble.
- **Portrait mode:** the rotate button turns Android and the window, sharp
  and portrait-shaped.
- **Games with strict anti-cheat or Play Integrity checks are not
  supported**, and NekoPlayer does not try to get around those checks.

What comes next is in the [roadmap](docs/ROADMAP.md); all speed measurements, with method and versions, are in the [benchmarks](docs/BENCHMARKS.md).

## Principles

- **Clean:** no ads, no telemetry, no background services, no bundled store.
- **Portable:** nothing outside the NekoPlayer folder, no registry entries.
- **Open source, legally clean:** this repository contains only NekoPlayer's
  own code. Licensed third-party parts (Android Emulator parts, system
  images, Google apps, Microsoft's DXIL validator) are downloaded by you,
  from the official source, under their own licenses.
- **Modding-friendly:** ADB can be turned on in the settings. It is off by
  default and only reachable from `127.0.0.1`.

## Languages

German and English. Translations are plain
[Fluent](https://projectfluent.org) files in `crates/neko-i18n/locales/`.
Adding a language means adding one file.

## Building from source

See [BUILDING.md](BUILDING.md). In short: Rust and Visual Studio Build Tools
build NekoPlayer and its engine; the setup assistant fetches Google's parts.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).

## Support

NekoPlayer is free and stays free. If you want to support it, you can buy
me a coffee on Ko-fi. This is completely voluntary; NekoPlayer has no paid
features.

[![Support NekoPlayer on Ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/nekonekowo)

## License

NekoPlayer is **source-available** under the
[PolyForm Noncommercial License 1.0.0](LICENSE.md).

- ✅ Use it, study it, change it, fork it and share it, for any
  noncommercial purpose.
- ❌ Selling it, or using it in a paid product or service, is not allowed.
  That includes paid downloads, subscriptions, and versions with ads.

See [NOTICE.md](NOTICE.md) for the copyright notice. The licenses of the
open-source parts inside the release are in its `licenses` folder.

## Name and logo

"NekoPlayer" and the NekoPlayer kitty logo identify this project. The
license above does not cover them. Forks must use a different name and logo,
and must not present themselves as the official NekoPlayer.
