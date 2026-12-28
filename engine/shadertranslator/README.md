# The ANGLE shader translator for gfxstream

With the OpenGL and DirectX renderers, gfxstream turns Android's shaders
(GLSL ES) into the PC's desktop GLSL with ANGLE's shader translator, which it
loads as `libshadertranslator.dll`. NekoPlayer builds it from Google's ANGLE
fork for the Android Emulator (BSD), the source of the copy in Google's
emulator package:

| File | What |
|---|---|
| `UPSTREAM` | The fork's repository, branch and the exact commit NekoPlayer builds |
| `gni_sources.py` | Reads ANGLE's file lists from its GN build files (`src/compiler.gni`, `src/libGLESv2.gni`), as GN would for Windows |
| `CMakeLists.txt` | Builds the library from those lists, as ANGLE's `shared_library("shadertranslator")`: ESSL and desktop GLSL output only, like Google's copy (no SPIR-V, HLSL or Metal) |
| `build.ps1` | Fetches the fork at that commit, builds, installs |

```powershell
.\engine\shadertranslator\build.ps1                    # installs into .\dist\data\engine\crosvm
.\engine\shadertranslator\build.ps1 -Dist D:\NekoPlayer
```

ANGLE itself builds with GN and Chromium's build tools; the CMake build here
needs neither. The DLL has the C runtime built in and goes next to
`crosvm.exe`, where gfxstream finds it first; NekoPlayer copies it into the
DirectX renderer's crosvm folder too. The license texts go into
`licenses\shadertranslator` (ANGLE, xxhash, smhasher).

Checked against Google's copy (emulator 37.3.10): the same nine functions,
and for test shaders (OpenGL ES 2.0, 3.0 and 3.1 with compute, storage
buffers, images and atomic counters, and a broken one) the same translated
code, error messages, names and variables. Only the whitespace differs: this
build indents the code it writes, as the fork's source does today.

Needs Git, Python 3, LLVM (clang-cl), Ninja and Visual Studio 2022 with
"Desktop development with C++".
