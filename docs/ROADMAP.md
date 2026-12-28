# NekoPlayer roadmap

## Phase 0 – Engine test ✅

Tested Google's Android Emulator (WHPX on Windows) with Azur Lane as a
reference game. Each run measured map 14-4, 60 FPS in-game, with 4 cores and
4 GB RAM.

| Setup | Port | Battle (avg FPS) |
|---|---|---|
| Android 14 (Google ARM translation) | ~60 | ~30 |
| Android 16 (Google ARM translation) | 61.8 | 46.6 |
| Android 17 (Google ARM translation) | 61.8 | 44.8 |
| BlueStacks 5 (Android 9, licensed Intel libhoudini) | 61.1 | 56.2 |

All measurements since then, with method and versions: [benchmarks](BENCHMARKS.md).

What we learned:

- Google's x86_64 system images include ARM translation (`arm64-v8a` only)
  from **Android 14** onwards. Older images cannot run ARM games.
- Upgrading an instance to a newer Android version keeps its apps and data.
  This was tested for 14 → 16 and 14 → 17.
- Intel libhoudini from ChromeOS images refuses to run outside Chromebooks
  ("for Google Chromebook Only", commercial license). NekoPlayer does not use
  it and does not try to bypass that check.

## Phase 1 – NekoPlayer runs Android in its own window ✅

1. **Embedding.** The emulator's window becomes a frameless child window of
   the player's screen area: it renders straight on the GPU, with no frame copy.
2. **`neko-engine` crate.**
   - Generates the instance configuration (replaces the Phase 0 scripts).
   - Starts and stops the emulator and reports boot status.
   - Controls: back, home, recent apps, GPS, screenshot, APK install, files
     and in-app (Android) volume go through NekoPlayer's own ADB server
     (port 5038), because the emulator console no longer delivers keys to
     Android. Shake uses the emulator console. Rotation moves to the own
     engine (Phase 4).
3. **Player.**
   - Shows the emulator in the screen area and follows moves and resizes.
   - Boot screen: the kitty rotates ("Kitty is rotating...") until Android is
     ready.
4. **Instance layout.** Each instance lives in `data\instances\<id>\`, so
   NekoPlayer starts it directly.

**Next: Phase 4.** The own engine comes before Phases 2 and 3, so that
settings and controls are built once, on the engine that stays.

## Phase 2 – Tuning and gaming features

- Graphics renderer: OpenGL · DirectX · Vulkan
- ASTC textures: off · software · hardware
- CPU cores, RAM, FPS limit, VSync, resolution, DPI
- Android version: **Android 17 only** (decided 2026-12-27). Nyanslator's
  bridge links against Android 17's libraries and its boot disk follows
  Android 17's layout, every further version would multiply the testing, and
  older versions were not faster. The instance keeps its API level as a
  setting, so an older version can still be added if a popular game provably
  runs only there.
- Audio buffer: low · normal · high (the own engine keeps 80 ms of audio in
  the Windows buffer today, which rides out short hiccups of Android's audio)
- Key mapping, gamepad, shortcuts (none set by default): next, see "0.1.7"
- Several instances: see "Multi-instance" below
- **Storage** ✅ (2026-12-13): `/data` is a sparse disk that reserves nothing:
  new instances get a 512 GB limit but take only what Android stores (a fresh
  instance about 2.5 GB). Space freed in Android goes back to Windows: NekoPlayer
  asks Android for a trim 2 minutes after the start and then every 10 minutes
  (`sm fstrim`, no root); since 0.1.3 crosvm keeps the freed ranges and gives
  them back when Android shuts down (from 1 GB on), because giving space back
  makes Windows drop its whole cache of the disk file. The limit of an existing instance cannot grow:
  Android encrypts the whole file system, so Windows cannot resize it, and
  Android has no root to do it itself.
- **Preinstalled apps** ✅: Google's apps a gaming instance does not need
  (Gmail, YouTube, Maps, Phone, Messages, ...) are switched off once on an
  instance's first start, not removed; Play services, keyboard, Files and
  Chrome stay on. Android's own settings switch any of them on again.
- **Play Store** ✅ (2026-12-12): NekoPlayer runs Google's image with Google
  Play (no root; decided: no root variant). crosvm plays the emulator's Wi-Fi
  access point, Android's language is set with `cmd locale`, so nothing needs
  root.
- **All-in-one download for players:** a release zip with NekoPlayer, crosvm
  (built from Google's open source with NekoPlayer's patches) and the open
  libraries it needs, plus their licenses. On the first start a setup
  assistant shows Google's Android SDK license, and only after the user
  accepts it downloads Google's parts straight from Google (platform tools,
  the Android image with Google Play),
  with sizes shown before. Nothing licensed is shipped by NekoPlayer.
  Setup assistant ✅ (2026-12-13): SHA-1 checked, cancel and resume, only
  93 MB of the 1 GB emulator package unpacked, makes NekoPlayer's ADB key.
  Since 0.1.6 the graphics are NekoPlayer's own builds and the emulator
  package is no longer downloaded (2.25 GB instead of 2.7 GB).
- **Android updates** (paused, decided 2026-12-28): Google's emulator images get no OTA updates; security
  patches come with new image revisions (Android 17 is at r08, patch level
  2026-08-05). NekoPlayer checks Google's catalog, shows "Android update
  available (size)", downloads the new image and swaps it; the instance's
  data and games stay (same path as the 14 → 17 upgrade tested in Phase 0).
- **NekoPlayer updates** ✅ (0.1.6): a "Check for updates" button in Settings → About.
  Only that button contacts GitHub: no automatic check at start, no background
  check, no nagging. It reads the latest release on GitHub, shows the new
  version, its notes and download size, and only after the user confirms it
  downloads the release zip, checks it, and replaces NekoPlayer's own files
  (NekoPlayer.exe, data\engine\crosvm) after closing Android cleanly; the
  instances, settings and Google's parts stay untouched. The zip is checked
  against the SHA-256 GitHub keeps for it; files Windows keeps open are
  renamed out of the way and deleted on the next start, and NekoPlayer starts
  again by itself.
- **Discord bridge** ✅ (setting, off by default): Discord shows "NekoPlayer"
  and the game in the foreground, through NekoPlayer's own Discord app.
  Modded games show only "Modded · N Mods", never mod names.
- **Speed** (numbers in [benchmarks](BENCHMARKS.md)):
  - Boot read-ahead ✅ (0.1.3): the parts of the disks Android reads while
    booting are recorded once and read ahead in one sorted sweep at every
    start. Cold start after a PC restart 101 s → 27–29 s; Wi-Fi is connected
    right after the boot.
  - Disk read cache ✅ (0.1.3): Windows drops its cache of a sparse disk file on
    every write, so crosvm keeps its own read cache (1/16 of the PC's memory,
    at most 4 GB), sends larger disk requests and no longer empties the cache
    on discards. Far fewer "app isn't responding" stalls; games are no longer
    killed while they start.
  - App read-ahead ✅ (0.1.3): what a game reads in the first two minutes after
    its start is recorded the first time and read ahead the next times, and
    after a boot for the game played last. Azur Lane start 74–88 s → 48 s.
    When it is finished before the game starts, the start takes 20 s instead
    of 48 s, but on a hard disk it only runs fast while Android itself reads
    nothing: next to Android's own reads it crawls (2–4 MB/s), however it is
    split or timed (see benchmarks). Open idea: read the game's first part into
    Windows' cache before Android starts, and let crosvm copy it into its own
    cache before Android's first write empties Windows' cache.
  - Priority ✅ (0.1.3): Android runs above normal, also on the graphics card,
    and Windows no longer throttles it while another game is in front.

## Phase 3 – Own Android setup

- **NekoLauncher** ✅ (0.1.6): NekoPlayer's own home screen, Rust and egui in
  a NativeActivity: app grid with Android's icons, folders, search, recent
  apps, Android's wallpaper, the kitty as logo and app icon. NekoPlayer
  builds and signs the APK on the PC and makes it the home screen after
  each boot; Google's Pixel Launcher stays as a setting.
- One image: Google Play, no root (decided 2026-12-12).
- Import from BlueStacks (☰ menu): APK with split APKs, OBB and Android/data,
  straight from BlueStacks into the instance, nothing stored in between ✅
- Custom themes; pure dark by default.

## Phase 4 – Own backend

- crosvm (Rust) and gfxstream running inside the NekoPlayer process, so the
  Android screen is rendered natively.
- Steps: 1. crosvm builds and boots Linux ✅ · 2. Google's Android image boots
  on crosvm ✅ · 3. GPU through gfxstream ✅ · 4. touch and keyboard through
  virtio-input ✅ · 5. embedded in the player window ✅ · 6. host agent for
  sensors, GPS and buttons ✅, private line to Android's adbd for volume,
  APKs, files and clean shutdown ✅, network (own Wi-Fi access point, no
  root) ✅, sound ✅, optional ADB switch (127.0.0.1:5555, off by default) ✅,
  Google Play image ✅ · 7. ~~Android 14 / 16 offered as experimental~~ (dropped:
  Android 17 only, see Phase 2) · 8. the
  user's instance moved over ✅ (2026-12-13: own engine is the default; the
  Phase 1 emulator instance and the Google APIs image are deleted).
- Controls go through virtual devices and the own agent, like BlueStacks; ADB
  stays only as an optional switch for modding.
- Portrait apps: for now Android shows them upright in the middle of the
  landscape screen ✅. The rotate button switches all of Android to portrait
  (`wm size`), upright in the middle with bars at the sides ✅. It uses only
  the middle part of the 1280×720 picture, so it is less sharp. A sharp
  portrait window like BlueStacks needs the picture turned on the Windows
  side, see "0.1.7".

Quick start through snapshots is not planned: too much work for what it saves.

## 0.1.7 (next)

✅ 2026-12-28, all three built and tested (crosvm patches 0021–0024, gfxstream
patch 0002): presets of freely placed buttons and joysticks in the control
manager (sidebar), shared as JSON; Xbox controllers as Android's gamepad or on
touch spots, with rumble for Android's vibrations; the rotate button turns
Android and the window (sharp portrait); sync in the instance manager.

- **Key mapping and gamepad:** keys and gamepad buttons on spots of the
  screen (tap, hold, swipe, a stick for movement), a layout per game, none set
  by default.
- **Sharp portrait window:** the picture turned on the Windows side, so
  portrait apps get a window of their own shape at full sharpness (possible
  now that NekoPlayer builds gfxstream itself).
- **Mirror input to all instances** ("sync", e.g. for rerolls): step 5 of
  multi-instance.
- **Linux** ✅ 2026-12-28 (in WSL Arch): crosvm on KVM, the picture through
  gfxstream into an X11 window inside the player's (XWayland on Wayland),
  sound through PulseAudio/PipeWire, and everything above, several instances
  and sync too (crosvm patches 0025–0028, gfxstream patch 0003, `build.sh`
  next to every `build.ps1`, a `linux` job in the release workflow). Open: a
  test on a real desktop (Intel, CachyOS), native Wayland later.

## Open on Windows (after 0.1.5)

- "System isn't responding" while booting, on PCs with many old crash reports
  ✅ (0.1.6): NekoPlayer lets Android replace large crash reports with small
  ones after the boot, so the next boot is fast again.
- "Failed to complete startup" reports after every boot ✅ (0.1.6): the game
  played last is read ahead in the background now, only while Android does not
  read from the disk itself.
- Nyanslator on Intel processors (only tested on AMD so far).

## Multi-instance ✅ (0.1.6)

✅ 2026-12-27: steps 1 to 4 below (the name is changed in an instance's
settings). Open: step 5, mirroring input.

Several Androids at the same time, each in its own window, for players who
keep many games open (BlueStacks has this too). The engine is already built
per instance: each one has its own folder (`data\instances\<id>\`) with its
own disks, the Android image is attached read-only and can be shared, pipe
names, serial number and logs carry the instance id, and every instance is its
own crosvm process.

Steps: 1. `NekoPlayer.exe --instance <id>`: one NekoPlayer process and window
per instance (a crash ends only that one) · 2. instance manager: new, clone
(copies the data disk with the installed games), rename, delete, start · 3. no
collisions: an ADB port per instance (5555, 5557, ...), Nyanslator's shared
boot files not rebuilt while another instance uses them, read-ahead per
instance · 4. resources: show how much RAM and how many cores are left, smaller
profiles (e.g. 2 GB / 2 cores for idle games) · 5. later: mirror input to all
instances ("sync", e.g. for rerolls).

All instances share the processor and the disk; on a hard disk, two instances
booting at the same time slow each other down.

## Own gfxstream build (after multi-instance, 0.1.6) ✅

✅ 2026-12-28: gfxstream (`engine/gfxstream`, with a patch that brought the
DirectX renderer back to full speed) and its ANGLE shader translator
(`engine/shadertranslator`) are built from Google's sources and ship in the
zip; the setup assistant no longer downloads the 456 MB emulator package.
14-4: OpenGL 54.9, DirectX 55.1, Vulkan 55.3 fps, as with Google's DLL.
Still open from the list below: the picture turned on the Windows side.

gfxstream (the Android
graphics bridge, Apache-2.0) came as a finished DLL from a pinned
build of Google's Android Emulator (37.3.10), and the setup assistant
downloaded the whole 456 MB package for it. Building it ourselves from Google's
open sources and shipping it in the zip, on Windows too, would:

- end the dependence on that pinned package (if Google removes it from its
  server, the setup fails for new users; until then CI should check that it is
  still there);
- together with NekoPlayer's own ANGLE, make the graphics download from Google
  unnecessary (first-start download about 2.25 GB instead of 2.7 GB);
- give Linux the same graphics code from the same source;
- turn the picture on the Windows side, so portrait apps get a sharp portrait
  window (tested 2026-12-13: Android's display driver in the image ignores size
  changes of the main screen, and unplugging the main screen crashes Android's
  SurfaceFlinger, so Android cannot do it alone).

It no longer promises speed: all three renderers run 14-4 equally fast, and
the render thread is far from its limit.

Shipped for Windows first; Phase 5 then uses the same build on Linux.

## Phase 5 – Linux (CachyOS and other distributions)

The core already fits Linux: crosvm is a Linux program at heart (KVM, X11 and
Wayland windows), Nyanslator runs inside Android and does not care about the
host, gfxstream comes in Google's Linux emulator package too, and the player's
interface (egui) is cross-platform. What is Windows-only today:

- NekoPlayer's crosvm patches: display, audio, vsock, battery, disk cache,
  mouse (Linux needs counterparts only where crosvm lacks them, e.g. audio
  through PipeWire, mouse wheel and Back button).
- The player's Windows parts: embedding the Android window, priority and
  booster, clipboard, the pipes of the ADB switch, the disk read-ahead and
  held handles built around Windows' file cache.
- The setup assistant: Google's Linux packages instead of the Windows zips;
  `mke2fs` comes with the system.
- The DirectX renderer (Windows only); OpenGL and Vulkan go to Mesa or the
  graphics driver directly.

Steps: 1. crosvm boots NekoPlayer's Android on KVM, with Nyanslator's disk and
gfxstream, in crosvm's own window (developed in WSL2 with KVM, then tested on
real CachyOS with an Intel CPU) · 2. the player on Linux: embedded window,
audio, clipboard, ADB switch · 3. setup assistant with Google's Linux
packages, with NekoPlayer's own gfxstream build · 4. Linux build in the release
workflow, packaged (e.g. AppImage).

macOS is a bigger step: crosvm does not run there, so the engine would need
Apple's Hypervisor or Virtualization framework. On Apple Silicon Android's
ARM64 image would run natively, without any translation.

## Long-term research

- **Own ARM translation: done in 0.1.5 (Nyanslator,** see `nyanslator/` and the
  [benchmarks](BENCHMARKS.md): 14-4 at 55.7 FPS, BlueStacks 56.2). The notes
  from before, kept for the history: Azur Lane and most games ship ARM64 code only, so
  they run through Google's ARM translation (`libndk_translation`). In battle
  this is the main gap to BlueStacks, which uses Intel's licensed libhoudini
  (map 14-4: NekoPlayer 42–46 FPS, BlueStacks 56.2; host-side levers such as
  own cores per vCPU or a finer timer did not change it, see
  [benchmarks](BENCHMARKS.md)). Writing our own translator is allowed; copying
  or taking apart libhoudini is not. A full translator faster than Google's or
  Intel's is a multi-year effort. A narrower idea: translate one game library
  (Unity's `libil2cpp.so`, where the game logic lives) ahead of time into x86-64,
  like Apple's Rosetta 2, locally on the player's PC and again after each game
  update. It could be loaded without root and without touching the verified
  system image: NekoPlayer builds Android's boot ramdisk itself and could put
  its library over Google's file there early in the boot. Still months of work.
  Using third-party copies of libhoudini (e.g. extracted from Chromebook or
  Google Play Games images) is not an option: unlicensed, and the newer ones
  only run after patching Intel's code.

## Not planned

- Workarounds for anti-cheat or Play Integrity checks.
- Shipping or bypassing proprietary components such as libhoudini or GApps.
