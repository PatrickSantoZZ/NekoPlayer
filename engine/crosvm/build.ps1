# Builds NekoPlayer's Android engine: Google's crosvm at a fixed commit, plus
# NekoPlayer's patches (engine\crosvm\patches), with gfxstream graphics.
#
# Needs: Git, Rust (rustup; installs the Rust version in $Toolchain) and Visual
# Studio Build Tools with "Desktop development with C++". Downloads crosvm's source (about 100 MB) and
# protoc (about 3 MB) the first time. Google's gfxstream renderer DLL is not
# needed to build: crosvm links against its exported names
# (gfxstream_backend.def); at run time it comes with the Android Emulator.
#
#   .\engine\crosvm\build.ps1                 # into .\dist\data\engine\crosvm
#   .\engine\crosvm\build.ps1 -Dist D:\NekoPlayer
param(
    # NekoPlayer's portable folder (the one with data\).
    [string]$Dist = (Join-Path $PSScriptRoot "..\..\dist"),
    # Where crosvm's source and build go (not part of the repository).
    [string]$WorkDir = (Join-Path $PSScriptRoot "..\..\target\crosvm"),
    # crosvm's git repository (a local clone works too).
    [string]$Source = "https://chromium.googlesource.com/crosvm/crosvm"
)
$ErrorActionPreference = "Stop"
$Dist = [IO.Path]::GetFullPath($Dist)
$WorkDir = [IO.Path]::GetFullPath($WorkDir)
$Commit = ((Get-Content (Join-Path $PSScriptRoot "UPSTREAM")) -match "^commit=")[0].Split("=")[1].Trim()
# The Rust version crosvm is built with. Rust 1.100 moved build scripts' output
# folders one level deeper, and crosvm's prebuilts helper (r8Brain for audio)
# then no longer finds its `deps` folder.
$Toolchain = "1.99.1"
# r8brain-free-src (MIT), the audio resampler crosvm loads as r8Brain.dll. crosvm's
# build downloads a DEBUG build of it that needs Visual Studio's debug runtime
# (ucrtbased.dll, VCRUNTIME140D.dll), which only developer PCs have; so it is
# built here from source as a release DLL with the C runtime built in.
$R8brainSource = "https://github.com/avaneev/r8brain-free-src.git"
$R8brainCommit = "5792291ad66b04e87fd61a3d92606214632c6cfc"
$Features = "android-sparse,audio,balloon,gpu,net,slirp,stats,vulkan_display,pvclock,whpx,gfxstream,gfxstream_display,wifi"

function Step($text) { Write-Host "==> $text" -ForegroundColor Cyan }
function Run($exe) {
    & $exe @args
    if ($LASTEXITCODE -ne 0) { throw "$exe $args failed ($LASTEXITCODE)" }
}

# --- tools -------------------------------------------------------------------
foreach ($tool in "git", "cargo", "rustup") {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { throw "$tool not found in PATH" }
}
if (-not ((rustup toolchain list) -match "^$([regex]::Escape($Toolchain))")) { Run rustup toolchain install $Toolchain --profile minimal }
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { throw "Visual Studio Build Tools not found (vswhere.exe missing)" }
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
$msvcBin = Get-ChildItem "$vs\VC\Tools\MSVC\*\bin\Hostx64\x64" -Directory | Sort-Object Name | Select-Object -Last 1
if (-not $msvcBin) { throw "MSVC x64 tools not found in $vs" }
$libExe = Join-Path $msvcBin.FullName "lib.exe"
$vcvars = Join-Path $vs "VC\Auxiliary\Build\vcvars64.bat"
if (-not (Test-Path $vcvars)) { throw "vcvars64.bat not found in $vs" }

New-Item -ItemType Directory -Force $WorkDir | Out-Null

# --- crosvm source at the pinned commit, patched -----------------------------
$src = Join-Path $WorkDir "src"
if (-not (Test-Path (Join-Path $src ".git"))) {
    Step "Fetching crosvm $Commit"
    New-Item -ItemType Directory -Force $src | Out-Null
    Run git -C $src init --quiet
    Run git -C $src remote add origin $Source
    Run git -C $src fetch --quiet --depth 1 origin $Commit
    Run git -C $src checkout --quiet --detach FETCH_HEAD
    Run git -C $src submodule update --init --depth 1 --quiet
}
$head = (git -C $src rev-parse HEAD).Trim()
if ($head -ne $Commit) { throw "$src is at $head, expected $Commit (delete $WorkDir to fetch again)" }

Step "Applying NekoPlayer's patches"
Run git -C $src checkout --quiet -- .
# Files the patches add (left from the last build) would make them fail.
Run git -C $src clean --quiet --force -d
foreach ($patch in Get-ChildItem (Join-Path $PSScriptRoot "patches\*.patch") | Sort-Object Name) {
    Write-Host "    $($patch.Name)"
    Run git -C $src apply --whitespace=nowarn $patch.FullName
}

# --- protoc (crosvm's build needs it) ----------------------------------------
if (-not $env:PROTOC) {
    $protoc = Join-Path $WorkDir "protoc\bin\protoc.exe"
    if (-not (Test-Path $protoc)) {
        Step "Downloading protoc 21.12"
        $zip = Join-Path $WorkDir "protoc.zip"
        Invoke-WebRequest "https://github.com/protocolbuffers/protobuf/releases/download/v21.12/protoc-21.12-win64.zip" -OutFile $zip
        Expand-Archive $zip (Join-Path $WorkDir "protoc") -Force
        Remove-Item $zip
    }
    $env:PROTOC = $protoc
}

# --- import library for Google's gfxstream DLL --------------------------------
Step "Making the import library for libgfxstream_backend.dll"
$gfx = Join-Path $WorkDir "gfxstream"
New-Item -ItemType Directory -Force $gfx | Out-Null
$def = Join-Path $PSScriptRoot "gfxstream_backend.def"
Run $libExe /nologo "/def:$def" /machine:x64 "/out:$(Join-Path $gfx 'gfxstream_backend.lib')" | Out-Null

# --- build --------------------------------------------------------------------
Step "Building crosvm (first build: several minutes)"
$env:RUSTUP_TOOLCHAIN = $Toolchain
$env:GFXSTREAM_PATH = $gfx
Push-Location $src
try {
    Run cargo build --release --features $Features
} finally {
    Pop-Location
}

# --- r8Brain.dll from source (release, no runtime DLLs needed) ---------------
$r8b = Join-Path $WorkDir "r8brain"
if (-not (Test-Path (Join-Path $r8b ".git"))) {
    Step "Fetching r8brain-free-src $R8brainCommit"
    New-Item -ItemType Directory -Force $r8b | Out-Null
    Run git -C $r8b init --quiet
    Run git -C $r8b remote add origin $R8brainSource
    Run git -C $r8b fetch --quiet --depth 1 origin $R8brainCommit
    Run git -C $r8b checkout --quiet --detach FETCH_HEAD
}
Step "Building r8Brain.dll (release)"
$r8bOut = Join-Path $WorkDir "r8brain-build"
New-Item -ItemType Directory -Force $r8bOut | Out-Null
cmd /c "`"$vcvars`" >nul && cd /d `"$r8bOut`" && cl /nologo /O2 /MT /EHsc /LD /I`"$r8b`" `"$r8b\DLL\r8bsrc.cpp`" /Fe:r8Brain.dll /link /NOLOGO"
if ($LASTEXITCODE -ne 0) { throw "building r8Brain.dll failed ($LASTEXITCODE)" }

# --- install into NekoPlayer's engine folder ---------------------------------
$out = Join-Path $Dist "data\engine\crosvm"
New-Item -ItemType Directory -Force $out | Out-Null
foreach ($file in "crosvm.exe", "libslirp-0.dll") {
    Copy-Item (Join-Path $src "target\release\$file") $out -Force
}
Copy-Item (Join-Path $r8bOut "r8Brain.dll") $out -Force
Copy-Item (Join-Path $r8b "LICENSE") (Join-Path $WorkDir "r8brain-LICENSE.txt") -Force
Step "Done: $out"
