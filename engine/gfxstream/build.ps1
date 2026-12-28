# Builds gfxstream's host backend (the Android graphics bridge crosvm loads)
# from Google's source at a fixed commit with NekoPlayer's patches
# (patches\, each says why): the standalone build,
# without the Android Emulator's agents, metrics and protobuf, with the C
# runtime built in, so it needs no other DLL than Windows' own.
#
# It uses the ANGLE shader translator (libshadertranslator.dll, loaded at run
# time, built by engine\shadertranslator\build.ps1) to turn Android's GLSL ES
# shaders into desktop GLSL; its interface header comes from Google's ANGLE
# fork for the emulator (include\).
#
# Needs: Git, Python 3, LLVM (clang-cl), Ninja and Visual Studio 2022 with
# "Desktop development with C++" (its CMake is used).
#
#   .\engine\gfxstream\build.ps1                 # into .\dist\data\engine\crosvm
#   .\engine\gfxstream\build.ps1 -Dist D:\NekoPlayer
param(
    # NekoPlayer's portable folder (the one with data\).
    [string]$Dist = (Join-Path $PSScriptRoot "..\..\dist"),
    # Where gfxstream's source and build go (not part of the repository).
    [string]$WorkDir = (Join-Path $PSScriptRoot "..\..\target\gfxstream")
)
$ErrorActionPreference = "Stop"
$Dist = [IO.Path]::GetFullPath($Dist)
$WorkDir = [IO.Path]::GetFullPath($WorkDir)
$Commit = ((Get-Content (Join-Path $PSScriptRoot "UPSTREAM")) -match "^commit=")[0].Split("=")[1].Trim()

function Step($text) { Write-Host "==> $text" -ForegroundColor Cyan }
function Run($exe) {
    & $exe @args
    if ($LASTEXITCODE -ne 0) { throw "$exe $args failed ($LASTEXITCODE)" }
}

# --- tools ------------------------------------------------------------------------
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { throw "Visual Studio not found (vswhere.exe missing)" }
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$vcvars = Join-Path $vs "VC\Auxiliary\Build\vcvars64.bat"
$cmake = Join-Path $vs "Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe"
if (-not (Test-Path $cmake)) { $cmake = (Get-Command cmake -ErrorAction Stop).Source }
# clang-cl: the newest of Visual Studio's own and LLVM's (Visual Studio's C++
# library refuses a clang older than the one it was made with).
$clang = @((Join-Path $vs "VC\Tools\Llvm\x64\bin\clang-cl.exe"), (Join-Path $env:ProgramFiles "LLVM\bin\clang-cl.exe")) |
    Where-Object { Test-Path $_ } |
    Sort-Object { [version]((((& $_ --version) | Select-Object -First 1) -replace '^.*version (\d+\.\d+\.\d+).*$', '$1')) } -Descending |
    Select-Object -First 1
if (-not $clang) { throw "clang-cl not found (LLVM, or Visual Studio's C++ Clang tools)" }
Write-Host "    $(((& $clang --version) | Select-Object -First 1)) ($clang)"
if (-not (Get-Command ninja -ErrorAction SilentlyContinue)) { throw "ninja not found in PATH" }

# --- source at the pinned commit ----------------------------------------------------
$src = Join-Path $WorkDir "src"
if (-not (Test-Path (Join-Path $src ".git"))) {
    Step "gfxstream source"
    Run git init $src
    Run git -C $src remote add origin https://github.com/google/gfxstream.git
}
Run git -C $src fetch --depth 1 origin $Commit
Run git -C $src checkout --force FETCH_HEAD
Step "NekoPlayer's patches"
foreach ($patch in Get-ChildItem (Join-Path $PSScriptRoot "patches\*.patch") | Sort-Object Name) {
    Write-Host "    $($patch.Name)"
    Run git -C $src apply --whitespace=nowarn $patch.FullName
}

# --- build --------------------------------------------------------------------------
Step "build"
$out = Join-Path $WorkDir "out"
# A fresh configuration each time: cached flags from an older run would stay.
Remove-Item (Join-Path $out "CMakeCache.txt") -ErrorAction SilentlyContinue
$include = (Join-Path $PSScriptRoot "include").Replace('\', '/')
$configure = @(
    "-S", $src, "-B", $out, "-G", "Ninja",
    "-DCMAKE_BUILD_TYPE=Release",
    "-DCMAKE_C_COMPILER=$($clang.Replace('\', '/'))",
    "-DCMAKE_CXX_COMPILER=$($clang.Replace('\', '/'))",
    # The C runtime built in (/MT). gfxstream calls project() before its
    # minimum CMake version, so CMAKE_MSVC_RUNTIME_LIBRARY has no effect there
    # and the release flags are given whole.
    "-DCMAKE_C_FLAGS_RELEASE=/MT /O2 /Ob2 /DNDEBUG",
    "-DCMAKE_CXX_FLAGS_RELEASE=/MT /O2 /Ob2 /DNDEBUG",
    "-DUSE_ANGLE_SHADER_PARSER=ON"
) -join '" "'
# The header's folder through INCLUDE (CMAKE_CXX_FLAGS would replace CMake's defaults).
$cmd = "call `"$vcvars`" >nul && set `"INCLUDE=%INCLUDE%;$include`" && `"$cmake`" `"$configure`" && `"$cmake`" --build `"$out`" --target gfxstream_backend"
cmd /c $cmd
if ($LASTEXITCODE -ne 0) { throw "gfxstream build failed ($LASTEXITCODE)" }

# --- install ------------------------------------------------------------------------
Step "install"
# crosvm imports it by the name the emulator gave it; next to crosvm.exe it is
# found before any other copy.
$dest = Join-Path $Dist "data\engine\crosvm"
New-Item -ItemType Directory -Force $dest | Out-Null
Copy-Item (Join-Path $out "gfxstream_backend.dll") (Join-Path $dest "libgfxstream_backend.dll") -Force
# gfxstream's license and those of the third-party code built into the DLL
# (headers with code: GLM, the RenderDoc API, Khronos' OpenGL and Vulkan, libdrm).
$licenses = Join-Path $Dist "licenses\gfxstream"
if (Test-Path $licenses) { Remove-Item -Recurse -Force $licenses }
New-Item -ItemType Directory -Force $licenses | Out-Null
Copy-Item (Join-Path $src "LICENSE") (Join-Path $licenses "gfxstream.txt")
foreach ($dir in "glm", "renderdoc", "opengl", "vulkan", "drm") {
    Copy-Item (Join-Path $src "third_party\$dir\LICENSE") (Join-Path $licenses "$dir.txt")
}
Write-Host "gfxstream installed into $dest, licenses in $licenses"
