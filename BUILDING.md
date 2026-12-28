# Building NekoPlayer

This guide shows how to build NekoPlayer from source and how to set up the
Android engine yourself.

**This repository contains only NekoPlayer's own code.** Third-party parts
with their own licenses are never shipped here. That covers the Android
Emulator, Android system images, ARM translation libraries and Google apps.
You download them yourself from their official sources, and you accept their
licenses yourself.

## Requirements

| What | Why |
|---|---|
| Windows 10/11, 64-bit | Only target platform for now |
| CPU virtualization on (AMD SVM / Intel VT-x, set in the BIOS/UEFI) | Android runs in a virtual machine |
| **Windows Hypervisor Platform** feature | Lets the emulator use the hypervisor ([see below](#enable-windows-hypervisor-platform)) |
| [Rust](https://rustup.rs) 1.95 or newer | Builds NekoPlayer |
| [Git](https://git-scm.com) | Clones the repository |
| about 6 GB free disk space, plus room for your games | Engine and Android image |

### Enable Windows Hypervisor Platform

You can turn it on in one of two ways:

- Start menu → "Turn Windows features on or off" → check **Windows Hypervisor Platform** → restart.
- Or in an administrator PowerShell, then restart:

  ```powershell
  Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform
  ```

## Build

```powershell
git clone https://github.com/PatrickSantoZZ/NekoPlayer.git
cd NekoPlayer
cargo build --release
cargo test --workspace
```

The program is `target\release\NekoPlayer.exe`.

### Portable folder

NekoPlayer is portable. It keeps **everything** in the folder that holds
`NekoPlayer.exe`. It never uses AppData, ProgramData or the registry. To
install it, put the exe into an empty folder outside `C:\Program Files`, for
example:

```
D:\NekoPlayer\
├─ NekoPlayer.exe
└─ data\                  created on first start
   ├─ settings.toml       launcher settings
   ├─ instances\          one folder per Android instance
   ├─ images\             Android system images
   ├─ engine\             crosvm, and Google's parts (setup assistant)
   ├─ vendor\             optional third-party files (downloaded by you)
   ├─ cache\              temporary downloads, safe to delete
   └─ logs\
```

You can move or copy the folder at any time. To uninstall, delete it.

### Development

`cargo run -p neko-player` uses `.\dist` as the portable folder, so test data
never ends up in `target\`. This is set in `.cargo/config.toml`. To use
another folder, set the `NEKOPLAYER_ROOT` environment variable.

## Google's parts (setup assistant)

On the first start NekoPlayer's setup assistant fetches what it needs from
Google, straight from `dl.google.com`, after you have read and accepted the
[Android SDK License Agreement](https://developer.android.com/studio/terms)
it shows:

| Part | Size | Why |
|---|---|---|
| Platform tools (newest stable) | 8 MB | `mke2fs` makes Android's data disk |
| Android 17 with Google Play (newest stable revision) | 2.2 GB download, 2.8 GB unpacked | The Android image. Images without ARM translation (`arm64-v8a`) are refused, because ARM-only games would not run |

- Each download is checked against the SHA-1 in Google's catalog, unpacked
  below `data\engine\sdk` and then deleted from `data\cache`.
- A cancelled download picks up where it stopped.
- The accepted license is noted in `data\engine\sdk\licenses`, as Google's
  own tools do.
- The assistant also makes NekoPlayer's ADB key (`data\engine\home\adbkey`).
- No Java or Android Studio is needed.

The same from the command line (for development):

```powershell
cargo run --release -p neko-engine --example setup_engine -- D:\NekoPlayer --accept-android-sdk-license
```

Without `--accept-android-sdk-license` it only shows the parts and the license.

### Google's Android Emulator (Phase 0/1, comparisons only)

`NEKO_ENGINE=emulator` starts Google's full Android Emulator instead of
NekoPlayer's own engine. It needs the whole emulator package, which the
Phase 0 script downloads:

```powershell
.\tools\phase0\setup-engine.ps1 -Root D:\NekoPlayer -AcceptAndroidSdkLicense
.\tools\phase0\start-instance.ps1 -Root D:\NekoPlayer
```

`-AcceptAndroidSdkLicense` means *you* accept Google's license; without it the
script downloads nothing.

## Own engine (crosvm)

NekoPlayer's own Android engine runs Google's x86_64 Android images on
[crosvm](https://chromium.googlesource.com/crosvm/crosvm) with gfxstream
graphics (see [ROADMAP.md](docs/ROADMAP.md), Phase 4). It is NekoPlayer's
default engine; `NEKO_ENGINE=emulator` still starts Google's Android Emulator
(Phase 1) for comparisons.

### Requirements

In addition to the requirements above:

| What | Why |
|---|---|
| Visual Studio Build Tools with **Desktop development with C++** | MSVC linker and `lib.exe` / `dumpbin.exe` |
| To run it: Google's parts from the setup assistant above, and gfxstream | crosvm uses `mke2fs` from the platform tools and the Android image, and NekoPlayer's own gfxstream build (`libgfxstream_backend.dll` and the shader translator, see below). Building needs none of them: crosvm links against gfxstream's exported names in `engine\crosvm\gfxstream_backend.def` |
| about 3 GB free disk space | crosvm's source and build |

### Build

```powershell
.\engine\crosvm\build.ps1 -Dist D:\NekoPlayer
```

The script fetches crosvm at the commit in `engine\crosvm\UPSTREAM` (about
100 MB, into `target\crosvm`), applies NekoPlayer's patches from
`engine\crosvm\patches`, installs the Rust version crosvm is built with (pinned
in the script, currently 1.99.1), downloads `protoc` (needed by crosvm's build), makes an
import library for Google's gfxstream DLL, builds crosvm and copies
`crosvm.exe`, `r8Brain.dll` and `libslirp-0.dll` to `data\engine\crosvm`.
See [engine/crosvm/README.md](engine/crosvm/README.md) for what the patches do.

### Logs

Release builds write only warnings, errors and crash logs to `data\logs`
(`crash-<UTC time>-….log`: crosvm's log when Android's engine ends with an
error, or what happened when NekoPlayer itself crashed). Debug builds, or any
build started with the environment variable `NEKO_DEBUG_LOGS=1`, also write
Android's kernel log and logcat, the host agent's log and the setup log.

### Release builds on GitHub

`.github/workflows/release.yml` builds NekoPlayer, crosvm, Nyanslator's
bridge (`libnyanslator.so`), gfxstream with its shader translator and ANGLE
on GitHub's Windows machines, adds Mesa's
OpenGL on Direct3D 12 (mesa-dist-win) and packs everything into
`NekoPlayer-<version>-windows-x64.zip` (with the license texts). Pushing a
version tag (`v0.1.0`, ...) creates a draft release with the zip and the notes
in `docs/releases/<tag>.md`; "Run workflow" on the Actions page builds the zip
without a release. ANGLE is rebuilt only when `engine/angle` changes, gfxstream
and the shader translator only when their folders change (cached).
Google's parts and Microsoft's `dxil.dll` are not in the zip: NekoPlayer's
setup assistant downloads them, after the user has accepted the license.

### Nyanslator's bridge

```powershell
python nyanslator\tools\mkstubs.py build nyanslator\sysroot\x86_64
cd nyanslator
cargo +1.99.1 build --release -p nyan-bridge --target x86_64-linux-android
```

It links against stubs of Android's libraries made from
`nyanslator/sysroot/symbols.txt` (names and versions only, like the NDK's).
Copy the stripped `libnyanslator.so` into `data\engine\nyanslator\`; NekoPlayer
builds the rest of Nyanslator's boot files from the installed Android image.

### gfxstream and its shader translator

```powershell
.\engine\shadertranslator\build.ps1 -Dist D:\NekoPlayer
.\engine\gfxstream\build.ps1 -Dist D:\NekoPlayer
```

Google's gfxstream at the commit in `engine/gfxstream/UPSTREAM` with
NekoPlayer's patches, and the ANGLE shader translator it loads for the OpenGL
and DirectX renderers, from Google's ANGLE fork for the emulator. Both go next
to `crosvm.exe`; NekoPlayer needs both to start Android (until 0.1.5 the
setup assistant took them from Google's 457 MB emulator package; it now
deletes that old `data\engine\sdk\emulator` folder). Needs Python, LLVM (clang-cl), Ninja and Visual Studio 2022.
See [engine/gfxstream/README.md](engine/gfxstream/README.md) and
[engine/shadertranslator/README.md](engine/shadertranslator/README.md).

### ANGLE (Vulkan renderer)

```powershell
.\engine\angle\build.ps1 -Dist D:\NekoPlayer
```

Google's ANGLE at the commit in `engine/angle/UPSTREAM`, unchanged, with
`engine/angle/args.gn` (Vulkan only). Needs Python and Visual Studio 2022 with
a Windows 11 SDK; downloads several GB the first time.

### Mesa (DirectX renderer)

`opengl32.dll` and `libgallium_wgl.dll` from mesa-dist-win's MSVC build
(version and checksums in `release.yml`) go into `data\engine\directx\`.
Direct3D 12 only accepts Mesa's shaders signed by Microsoft's `dxil.dll`,
which the setup assistant downloads from Microsoft when DirectX is chosen.

### Run

```powershell
.\dist\NekoPlayer.exe
```

## Linux

The same programs, built for Linux (x86-64, KVM). crosvm draws through
gfxstream into an X11 window inside NekoPlayer's (XWayland on Wayland
desktops) and plays through PulseAudio; the release workflow's `linux` job
does exactly this, on Ubuntu 24.04.

Needs: Rust (stable, and rustup for crosvm's pinned 1.99.1), clang, lld, llvm,
cmake, ninja, pkg-config, python3, protoc, git, and the development files of
X11 (with Xext, Xi, Xcursor, Xrandr, xkbcommon), libslirp, libcap, libdrm,
libepoxy, EGL/GLES/GL, Vulkan, Wayland and GBM (the package list is in
`.github/workflows/release.yml`).

```bash
cargo build --release
engine/shadertranslator/build.sh dist     # libshadertranslator.so
engine/gfxstream/build.sh dist            # libgfxstream_backend.so
engine/crosvm/build.sh dist               # crosvm, linked against gfxstream
cp target/release/NekoPlayer dist/
./dist/NekoPlayer
```

Nyanslator's bridge and NekoLauncher are built as on Windows (they are Android
code; `nyanslator/tools/mkstubs.py` needs clang and llvm-ar on PATH).
At run time NekoPlayer needs `/dev/kvm` and `/dev/vhost-vsock`, and
`libslirp` and `libpulse` from the system.

## What is not in this repository, and why

| Part | License owner | How you get it |
|---|---|---|
| Android Emulator, system images | Google (Android SDK License) | NekoPlayer's setup assistant downloads them from Google |
| ARM translation (`libndk_translation`, `libhoudini`) | Google / Intel, proprietary | Planned: optional download from the official source, after you agree |
| Google Play services / GApps | Google, proprietary | Planned: optional; microG as the open alternative |
| crosvm | Google (BSD-style) | `engine\crosvm\build.ps1` fetches the source; only NekoPlayer's patches are in this repository |
| gfxstream renderer (`libgfxstream_backend.dll`) | Google (Apache 2.0) | `engine\gfxstream\build.ps1` fetches the source; only NekoPlayer's patches are in this repository; the release zip has the built DLL and its licenses |
| ANGLE shader translator (`libshadertranslator.dll`) | Google (BSD-style) and others | `engine\shadertranslator\build.ps1` fetches the source of Google's ANGLE fork for the emulator; the release zip has the built DLL and its licenses |
| ANGLE (Vulkan renderer) | Google (BSD-style) and others | `engine\angle\build.ps1` fetches the source; the release zip has the built DLLs and their licenses |
| Mesa, OpenGL on Direct3D 12 (DirectX renderer) | Mesa (MIT) and others | From mesa-dist-win's release; the release zip has the DLLs and their licenses |
| DXIL validator (`dxil.dll`) | Microsoft, proprietary (redistributable on terms that would bind every user) | The setup assistant downloads it from Microsoft's DirectX Shader Compiler release, after you agree |

Do not open pull requests that add any of these files.
