# NekoPlayer benchmarks

Every measurement we take goes here: what was measured, how, on which
version, and what came out. Results that did not help are kept too, so
nobody has to try the same thing again.

## How we measure

- **Test PC:** AMD Ryzen 7 5800X (8 cores / 16 threads), NVIDIA RTX 5060 Ti,
  64 GB RAM, Windows 11. NekoPlayer and its instance on a SATA hard disk
  (Toshiba DT01ACA100), on purpose: BlueStacks ran on the same disk.
- **Reference game:** Azur Lane, map 14-4, 60 FPS set in the game.
- **Battle FPS:** 6 minutes of normal play, frames counted by Android's
  SurfaceFlinger once per second (`examples/adbd_record`, the same numbers as
  the performance overlay; the overlay itself is off). Loading screens and
  transitions are part of every recording, so they pull all averages down a
  little in the same way.
- **Boot:** from crosvm's start until Android reports "boot completed"
  (`vm\last-boot.txt`, `examples/boot_time`). "Cold" means Windows' file cache
  was emptied first, as after a PC restart.
- **Game start:** from Azur Lane's process start until Unity's first status
  line in Android's log (`SystemInfo CPU = ...`), measured with
  `examples/startup_probe`.

## Battle FPS, map 14-4

| Date | Setup | Avg | Median | Worst 10 % | Worst 5 % |
|---|---|---|---|---|---|
| 2026-12-11 | Google's Android Emulator, Android 14 | ~30 | | | |
| 2026-12-11 | Google's Android Emulator, Android 16 | 46.6 | | | |
| 2026-12-11 | Google's Android Emulator, Android 17 | 44.8 | | | |
| 2026-12-12 | **BlueStacks 5** (Android 9, licensed Intel libhoudini) | **56.2** | | | |
| 2026-12-13 | NekoPlayer own engine (crosvm), Android 17, OpenGL, 4 cores / 5 GB | 44.0 | 46 | | |
| 2026-12-13 | same, Vulkan (ANGLE) | 46.2 | 49 | | |
| 2026-12-22 | **NekoPlayer 0.1.3**, OpenGL, 4 cores / 5 GB | **42.6** | 42.1 | 30.1 | 25.4 |
| 2026-12-22 | 0.1.3 + own cores per vCPU + 0.5 ms timer (experiment, dropped) | 44.3 | 44.8 | 31.0 | 24.6 |
| 2026-12-25 | 0.1.3 + one fence timeline (Chrome fix) + mouse/shutdown patches | 44.2 | 45.0 | (19.0) | (11.2) |
| 2026-12-26 | same, ARM code through **Nyanslator** (own translator, native NEON paths) instead of Google's | 41.4 | 40.2 | (20.9) | (15.3) |
| 2026-12-26 | Nyanslator + memory fences (freeze fix), one translation cache per process, more native NEON | **46.5** | **48.0** | (22.0) | (14.3) |
| 2026-12-26 | same + native calls/returns, host calls straight from translated code | 46.0 | 47.3 | (22.9) | (17.5) |
| 2026-12-26 | same + GL shadow maps (vertex uploads without a round trip to the host) | **54.0** | **58.9** | (24.5) | (16.6) |
| 2026-12-26 | same + translated code quality (per-point write-backs, loop tail copies, fewer interpreter fallbacks) | **55.3** | **59.8** | (26.1) | (17.0) |
| 2026-12-26 | same + disk path fixes (Windows cache kept, no double reads), audio silence release | 54.5 | 59.0 | (26.0) | (16.7) |
| 2026-12-26 | same + native NEON the job workers used (FRECPE / FRSQRTE, vector shifts, BSL, FCVTZU, saturating FCVTZS) | **55.6** | **59.8** | (26.8) | (17.8) |
| 2026-12-26 | same, 7 global registers (experiment) | 55.4 | 59.6 | (27.7) | (19.1) |
| 2026-12-27 | Nyanslator "100 % native" (helperscan 27,519 -> 60 interpreter sites; interpreter 0.03 % at run time), inlining of small functions, cheaper barriers; UnityMain 66.4 %, job workers 4.7-5.5 % | **55.7** | **59.9** | (26.2) | (17.2) |
| 2026-12-27 | renderer comparison, back to back: **OpenGL** (default) | 55.7 | 59.8 | (28.7) | (20.0) |
| 2026-12-27 | same, **DirectX** (Mesa OpenGL on Direct3D 12, GLOn12) | 55.8 | 59.7 | (28.9) | (20.2) |
| 2026-12-27 | same, **Vulkan** (ANGLE 2.1.29975 on Vulkan) | 55.4 | 59.7 | (26.7) | (17.8) |

The 2026-12-25 and 2026-12-26 runs took 7 minutes and include the way from the
menu into the map, so their worst values are not comparable with the rows
above (only with each other). In the Nyanslator run `UnityMain` used 78.5 % of
a core (Google run: 77.8 %), the render thread 23.1 %, CRI audio 20.5 %.
In the later Nyanslator run (shared cache) `UnityMain` used 76.7 %, the render
thread 27.4 %, the three job workers 14.4 / 9.2 / 8.3 %.
With native calls and returns `UnityMain` used 69.8 % (p90 83.3 %) for the
same frame rate, the render thread 26.3 %.
Before the shadow maps the render thread (`UnityGfxDeviceW`) spent 60-68 % of
its wall-clock time in `glUnmapBuffer`: the emulator's GL driver waits for the
host's answer on every unmap (70-260 us), and Unity maps several hundred
vertex buffers a second (WRITE | INVALIDATE_RANGE | FLUSH_EXPLICIT |
UNSYNCHRONIZED through GL_COPY_WRITE_BUFFER). Nyanslator now serves those
mappings itself and uploads the flushed ranges with `glBufferSubData` (no
answer needed): render thread 19.8 %, host render thread 6.7 % (was 16 %),
`UnityMain` 77.8 % (p90 95 %) is the limit again.
With the better translated code `UnityMain` used 71.6 % (p90 88.7 %), the
render thread 18.9 %, the three job workers 10.2 / 9.4 / 8.6 %.
The disk path fixes do not change battle FPS (same within the run-to-run
spread). The dips below 30 FPS are the changes between map and battle: the
wall-clock profile shows `UnityMain` running translated code 62-75 % of the
time there and waiting for other threads the rest, with no disk waits.
With the job workers' NEON native (their interpreter share 7-20 % -> 3-7 %)
`UnityMain` used 67.6 %, the job workers 6.6-7.6 %. Seven global registers
(guest registers kept in host registers across regions) made the dips a bit
shallower but not the averages; the default stays 0.

The three renderers were recorded one after another on 2026-12-27, each after
a fresh start. They differ only within the run-to-run spread: seconds below
30 FPS were 19 (OpenGL), 17 (DirectX) and 22 (Vulkan), `UnityMain` used
66.7 / 65.1 / 67.5 %, the render thread 19.6 / 19.1 / 18.0 %. Graphics is not
the limit; ANGLE costs a little more CPU in the map changes, which shows in
Vulkan's dips. OpenGL stays the default: no extra files, only the graphics
driver.

One recording per row; runs of the same setup differ by about 2 FPS, because
no two battles play out the same. In battle Azur Lane's main thread is bound
by Google's ARM translation (`libndk_translation`), see the roadmap.

## Where the time goes in battle (2026-12-25)

Recorded with `research/tools/battle-probe` during the 7-minute run above:
CPU time per thread of the game in Android, per crosvm thread on Windows, and
FPS, every 2 s. In % of one core:

| Thread | Average | Busiest 10 % |
|---|---|---|
| Azur Lane `UnityMain` (game logic: il2cpp, Lua, Unity) | 77.8 | 87.7 |
| Azur Lane `UnityGfxDeviceW` (Unity's render thread) | 26.4 | 39.7 |
| Azur Lane `Job.Worker 0` | 12.1 | 17.6 |
| Windows: each of the 4 vCPUs | 35–44 | 67–79 |
| Windows: gfxstream's busiest render thread | 15.3 | 24.1 |

`UnityMain` stays at about 78 % no matter whether the game shows 35 or 60 FPS:
in heavy moments each frame simply costs it more (about 22 ms at 35 FPS, 12 ms
at 60). Graphics is far from its limit on both sides. The main thread, which
runs ARM code through the translation, is what sets the frame rate.

## Boot (Android 17, Azur Lane installed, hard disk)

| Date | Version | Cold | Warm |
|---|---|---|---|
| 2026-12-22 | before boot read-ahead | 101 s (ready with Wi-Fi: 104 s) | ~23 s |
| 2026-12-22 | 0.1.3 (boot read-ahead, Wi-Fi fix) | 27–29 s | 17–27 s (ready: +1 s) |

## Game start (Azur Lane, process start → Unity's first status line)

| Date | Setup | Time | Killed by Android |
|---|---|---|---|
| 2026-12-22 | before the disk fixes | 74–88 s | 3 of 6 starts ("failed to complete startup") |
| 2026-12-22 | disk read cache, larger requests, no cache-emptying discards | 60.6 s | no |
| 2026-12-22 | **0.1.3** (+ app read-ahead after the boot) | **47.7 s** | no |
| 2026-12-22 | app read-ahead already finished when the game starts (seen by chance) | 20.2 s | no |

## Tried and dropped

| Date | What | Result |
|---|---|---|
| 2026-12-13 | Real-time priority for the vCPUs (MMCSS) | 45.0 FPS vs 44.0 / 46.3: no gain on an idle PC |
| 2026-12-13 | gfxstream `GlDirectMem` | crashes crosvm once Azur Lane renders |
| 2026-12-13 | DirectX renderer (ANGLE on D3D11) | crosvm crashes ~20 s after the start |
| 2026-12-27 | DirectX renderer through own ANGLE build on D3D11 (fences, DirectComposition, one backend per thread) | still unusable: the D3D11 backend serves one GPU thread, Present deadlocks with crosvm's window thread; replaced by Mesa GLOn12 |
| 2026-12-22 | Prefetch thread in Windows' background mode | starved next to the guest: 3 MB/s, game start 92.7 s |
| 2026-12-22 | Own physical core per vCPU (`--cpu-affinity`) | no FPS gain within run-to-run spread, no effect on boot |
| 2026-12-22 | No power throttling for crosvm, 0.5 ms timer granted | boot 26 s → 55–61 s |
| 2026-12-22 | App read-ahead in time sections (0–20 s, 20–50 s, 50–120 s) and through gaps < 1 MB | game start 64.0 s (vs 47.7 s): the first section crawled at 3.5 MB/s while Android booted |
| 2026-12-22 | Same, but sent only after Android booted | game start 61.3 s: 1.9 MB/s, Android's own post-boot reads (Play services, Play Store) keep the hard disk busy |
