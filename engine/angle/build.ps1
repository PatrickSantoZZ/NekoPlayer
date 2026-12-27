# Builds ANGLE (OpenGL ES on Vulkan) for NekoPlayer's Vulkan renderer: Google's
# ANGLE at a fixed commit, unchanged, with the settings in args.gn.
#
# Needs: Git, Python 3 and Visual Studio 2022 with "Desktop development with
# C++" and a Windows 11 SDK. Downloads depot_tools and ANGLE with its
# dependencies (several GB) the first time; the build takes a while.
#
#   .\engine\angle\build.ps1                 # into .\dist\data\engine\angle
#   .\engine\angle\build.ps1 -Dist D:\NekoPlayer
param(
    # NekoPlayer's portable folder (the one with data\).
    [string]$Dist = (Join-Path $PSScriptRoot "..\..\dist"),
    # Where depot_tools, ANGLE's source and the build go (not part of the repository).
    [string]$WorkDir = (Join-Path $PSScriptRoot "..\..\target\angle")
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

New-Item -ItemType Directory -Force $WorkDir | Out-Null
# The locally installed Visual Studio and SDK, not Google's internal toolchain.
$env:DEPOT_TOOLS_WIN_TOOLCHAIN = "0"
$env:GCLIENT_SUPPRESS_GIT_VERSION_WARNING = "1"

# --- depot_tools ----------------------------------------------------------------
$depot = Join-Path $WorkDir "depot_tools"
if (-not (Test-Path (Join-Path $depot ".git"))) {
    Step "depot_tools"
    Run git clone --depth 1 https://chromium.googlesource.com/chromium/tools/depot_tools.git $depot
}
$env:PATH = "$depot;$env:PATH"

# --- ANGLE at the pinned commit -------------------------------------------------
$src = Join-Path $WorkDir "angle"
if (-not (Test-Path (Join-Path $src ".git"))) {
    Step "ANGLE source"
    Run git init $src
    Run git -C $src remote add origin https://chromium.googlesource.com/angle/angle
}
Run git -C $src fetch --depth 1 origin $Commit
Run git -C $src checkout --force FETCH_HEAD
Push-Location $src
try {
    Step "dependencies (gclient sync)"
    Run python scripts\bootstrap.py
    # gsutil installs itself on first use; several sync hooks at once then race
    # for its lock file on Windows. Installed once up front, and a failed sync
    # (network) gets a second try.
    Run python (Join-Path $depot "gsutil.py") version
    & gclient sync --no-history --shallow --force -j 8
    if ($LASTEXITCODE -ne 0) { Run gclient sync --no-history --shallow --force -j 8 }

    # Chromium's build expects one exact Windows SDK. Builds with the newest SDK
    # installed here instead; only build settings change, not ANGLE's code.
    $kits = "${env:ProgramFiles(x86)}\Windows Kits\10\Include"
    $sdk = Get-ChildItem $kits -Directory | Where-Object { Test-Path "$($_.FullName)\um\windows.h" } |
        Sort-Object { [version]$_.Name } | Select-Object -Last 1
    if (-not $sdk) { throw "no Windows 10/11 SDK found in $kits" }
    Step "Windows SDK $($sdk.Name)"
    foreach ($file in "build\vs_toolchain.py", "build\toolchain\win\setup_toolchain.py") {
        $text = Get-Content $file -Raw
        $text = $text -replace "SDK_VERSION = '[0-9.]+'", "SDK_VERSION = '$($sdk.Name)'"
        Set-Content $file $text -NoNewline
    }
    # The Windows version Chromium targets, if this SDK does not know it yet:
    # the newest one it does know.
    $ddk = Get-Content "$($sdk.FullName)\shared\sdkddkver.h" -Raw
    $gn = "build\config\win\BUILD.gn"
    $text = Get-Content $gn -Raw
    if ($text -match '"NTDDI_VERSION=(NTDDI_\w+)"' -and $ddk -notmatch "#define $($Matches[1])\b") {
        $known = [regex]::Matches($ddk, '#define (NTDDI_WIN\w+)\s') | ForEach-Object { $_.Groups[1].Value }
        $newest = $known | Where-Object { $_ -notmatch "NTDDI_WIN10_|NTDDI_WINBLUE|NTDDI_WIN8|NTDDI_WIN7|NTDDI_WINTHRESHOLD" } | Select-Object -Last 1
        Write-Host "    $($Matches[1]) -> $newest"
        Set-Content $gn ($text -replace '"NTDDI_VERSION=NTDDI_\w+"', "`"NTDDI_VERSION=$newest`"") -NoNewline
    }

    Step "build"
    $out = "out\Neko"
    New-Item -ItemType Directory -Force $out | Out-Null
    Copy-Item (Join-Path $PSScriptRoot "args.gn") "$out\args.gn" -Force
    Run gn gen $out
    Run autoninja -C $out libEGL libGLESv2

    # --- install ------------------------------------------------------------------
    Step "install"
    $dest = Join-Path $Dist "data\engine\angle"
    New-Item -ItemType Directory -Force $dest | Out-Null
    foreach ($f in "libEGL.dll", "libGLESv2.dll", "vulkan-1.dll") { Copy-Item "$out\$f" $dest -Force }
    $date = git log -1 --format=%cd
    Set-Content (Join-Path $dest "VERSION.txt") "ANGLE $Commit ($date)"

    # Licenses: ANGLE's and those of the third-party code built into the DLLs.
    $licenses = Join-Path $Dist "licenses\angle"
    if (Test-Path $licenses) { Remove-Item -Recurse -Force $licenses }
    New-Item -ItemType Directory -Force $licenses | Out-Null
    Copy-Item LICENSE (Join-Path $licenses "ANGLE.txt")
    $dirs = @{}
    # Everything the two DLLs depend on (vulkan-1.dll is ANGLE's copy of the
    # Vulkan loader, one of them); generous rather than short.
    foreach ($target in "//:libEGL", "//:libGLESv2") {
        foreach ($label in & gn desc $out $target deps --all) {
            if ($label -match "^//third_party/([^/:]+)") { $dirs["third_party/$($Matches[1])"] = $true }
        }
    }
    foreach ($dir in $dirs.Keys | Sort-Object) {
        foreach ($where in $dir, "$dir/src") {
            $file = Get-ChildItem $where -File -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -match "^(LICENSE|LICENCE|COPYING|NOTICE)(\.(txt|md|rst))?$" } | Select-Object -First 1
            if ($file) {
                Copy-Item $file.FullName (Join-Path $licenses (($dir -replace "^third_party/", "") + ".txt"))
                break
            }
        }
    }
    Write-Host "ANGLE installed into $dest, licenses in $licenses"
} finally {
    Pop-Location
}
