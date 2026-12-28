# Builds libshadertranslator.dll, the ANGLE shader translator gfxstream loads
# to turn Android's GLSL ES shaders into desktop GLSL (the OpenGL and DirectX
# renderers), from Google's ANGLE fork for the Android Emulator at a fixed
# commit (UPSTREAM). ANGLE builds with GN; CMakeLists.txt here builds the same
# library from ANGLE's own file lists (gni_sources.py reads them), with the C
# runtime built in, so it needs no other DLL than Windows' own.
#
# Needs: Git, Python 3, LLVM (clang-cl), Ninja and Visual Studio 2022 with
# "Desktop development with C++" (its CMake is used).
#
#   .\engine\shadertranslator\build.ps1                 # into .\dist\data\engine\crosvm
#   .\engine\shadertranslator\build.ps1 -Dist D:\NekoPlayer
param(
    # NekoPlayer's portable folder (the one with data\).
    [string]$Dist = (Join-Path $PSScriptRoot "..\..\dist"),
    # Where ANGLE's source and the build go (not part of the repository).
    [string]$WorkDir = (Join-Path $PSScriptRoot "..\..\target\shadertranslator")
)
$ErrorActionPreference = "Stop"
$Dist = [IO.Path]::GetFullPath($Dist)
$WorkDir = [IO.Path]::GetFullPath($WorkDir)
$upstream = Get-Content (Join-Path $PSScriptRoot "UPSTREAM")
$Repository = ($upstream -match "^repository=")[0].Split("=", 2)[1].Trim()
$Commit = ($upstream -match "^commit=")[0].Split("=")[1].Trim()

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
$python = (Get-Command python -ErrorAction Stop).Source

# --- source at the pinned commit (about 80 MB) ---------------------------------------
$src = Join-Path $WorkDir "src"
if (-not (Test-Path (Join-Path $src ".git"))) {
    Step "ANGLE source"
    Run git init $src
    Run git -C $src remote add origin $Repository
}
Run git -C $src fetch --depth 1 origin $Commit
Run git -C $src checkout --force FETCH_HEAD

# --- build --------------------------------------------------------------------------
Step "build"
$out = Join-Path $WorkDir "out"
New-Item -ItemType Directory -Force $out | Out-Null
$sources = Join-Path $out "sources.cmake"
Run $python -I (Join-Path $PSScriptRoot "gni_sources.py") $src $sources
# A fresh configuration each time: cached flags from an older run would stay.
Remove-Item (Join-Path $out "CMakeCache.txt") -ErrorAction SilentlyContinue
$configure = @(
    "-S", $PSScriptRoot, "-B", $out, "-G", "Ninja",
    "-DCMAKE_BUILD_TYPE=Release",
    "-DCMAKE_C_COMPILER=$($clang.Replace('\', '/'))",
    "-DCMAKE_CXX_COMPILER=$($clang.Replace('\', '/'))",
    "-DANGLE=$($src.Replace('\', '/'))",
    "-DSOURCES=$($sources.Replace('\', '/'))"
) -join '" "'
$cmd = "call `"$vcvars`" >nul && `"$cmake`" `"$configure`" && `"$cmake`" --build `"$out`""
cmd /c $cmd
if ($LASTEXITCODE -ne 0) { throw "shader translator build failed ($LASTEXITCODE)" }

# --- install ------------------------------------------------------------------------
Step "install"
# gfxstream opens it by name; next to crosvm.exe it is found before any other copy.
$dest = Join-Path $Dist "data\engine\crosvm"
New-Item -ItemType Directory -Force $dest | Out-Null
Copy-Item (Join-Path $out "libshadertranslator.dll") $dest -Force
# ANGLE's license (it covers the Chromium code in it too) and those of the two
# hash functions built in.
$licenses = Join-Path $Dist "licenses\shadertranslator"
if (Test-Path $licenses) { Remove-Item -Recurse -Force $licenses }
New-Item -ItemType Directory -Force $licenses | Out-Null
Copy-Item (Join-Path $src "LICENSE") (Join-Path $licenses "ANGLE.txt")
Copy-Item (Join-Path $src "src\common\third_party\xxhash\LICENSE") (Join-Path $licenses "xxhash.txt")
Copy-Item (Join-Path $src "src\common\third_party\smhasher\LICENSE") (Join-Path $licenses "smhasher.txt")
Write-Host "shader translator installed into $dest, licenses in $licenses"
