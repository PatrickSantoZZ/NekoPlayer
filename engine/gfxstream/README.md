# NekoPlayer's graphics bridge: gfxstream

[gfxstream](https://github.com/google/gfxstream) is Google's graphics bridge
between Android and the PC: Android's OpenGL ES and Vulkan calls come through
crosvm and gfxstream runs them on the PC's OpenGL or Vulkan. NekoPlayer builds
it itself from Google's source (Apache 2.0) instead of taking the copy inside
Google's Android Emulator:

| File | What |
|---|---|
| `UPSTREAM` | gfxstream's repository and the exact commit NekoPlayer builds on |
| `patches/` | NekoPlayer's changes, one topic per patch, each with a description |
| `include/ShaderTranslator.h` | The interface of the ANGLE shader translator gfxstream loads, from Google's ANGLE fork for the emulator (BSD, unchanged; see [engine/shadertranslator](../shadertranslator/README.md)) |
| `build.ps1` | Fetches gfxstream at that commit, applies the patches, builds, installs |

```powershell
.\engine\gfxstream\build.ps1                    # installs into .\dist\data\engine\crosvm
.\engine\gfxstream\build.ps1 -Dist D:\NekoPlayer
```

It is gfxstream's standalone CMake build (without the Android Emulator's
agents, metrics and protobuf), with clang-cl and the C runtime built in, so
`libgfxstream_backend.dll` needs no other DLL than Windows' own. It goes next
to `crosvm.exe`, where Windows finds it first; NekoPlayer copies it into the
DirectX renderer's crosvm folder too. The license texts go into
`licenses\gfxstream` (gfxstream and the headers with code built in: GLM, the
RenderDoc API, Khronos' OpenGL and Vulkan, libdrm).

Needs Git, Python 3, LLVM (clang-cl), Ninja and Visual Studio 2022 with
"Desktop development with C++".

## The patches

| Patch | Fixes |
|---|---|
| `0001-export-is-not-cross-process-sharing` | The DirectX renderer at full speed again (14-4 in Azur Lane: 49.4 → 55.1 fps). Since upstream 8271ce4 an exported ColorBuffer counted as shared with another process, and gfxstream exports every blob ColorBuffer when it creates it; where OpenGL and Vulkan share no memory (Mesa's OpenGL on Direct3D 12) every GL use then copied the Vulkan contents back through the CPU, one host thread at 30-40 % |
| `0002-display-rotation` | An export to turn the shown picture (`gfxstream_backend_set_display_rotation`), kept across later window setups: crosvm shows Android turned to portrait upright in a portrait window, sharp (crosvm patch 0023) |

## Updating gfxstream

1. Change `commit=` in `UPSTREAM`.
2. Run `build.ps1`; fix patches that no longer apply.
3. Test all three renderers in NekoPlayer (a game, not only the home screen)
   before committing.
