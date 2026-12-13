<#
.SYNOPSIS
  Phase 0: downloads the Android Emulator and an Android system image from
  Google's official SDK repository into the portable NekoPlayer folder.

.DESCRIPTION
  No Java / sdkmanager needed: reads Google's repository manifests, downloads
  the archives, checks their SHA-1 and unpacks them below <Root>\data\engine\sdk.
  Nothing is written outside <Root>.

  The packages are covered by the Android Software Development Kit License
  Agreement (https://developer.android.com/studio/terms). You must accept it
  yourself with -AcceptAndroidSdkLicense.
#>
param(
    # NekoPlayer's folder: the script's own folder in a release (next to
    # NekoPlayer.exe), .\dist in the source tree.
    [string]$Root = $(if (Test-Path (Join-Path $PSScriptRoot "NekoPlayer.exe")) { $PSScriptRoot } else { Join-Path $PSScriptRoot "..\..\dist" }),
    # Android 14 (API 34) is the oldest Google image with ARM (arm64-v8a) translation.
    # API level as Google names it: 34, 35, 36, 37.0 ...
    [string]$Api = "34",
    # Google's image variant: with Play Store (default) or Google APIs only.
    [ValidateSet("google_apis_playstore", "google_apis")]
    [string]$Variant = "google_apis_playstore",
    # Only the system image; emulator and platform tools stay as they are.
    [switch]$ImageOnly,
    [switch]$AcceptAndroidSdkLicense,
    # Keep the downloaded zips in data\cache (default: deleted after unpacking).
    [switch]$KeepDownloads
)
$ErrorActionPreference = "Stop"
$Root = [IO.Path]::GetFullPath($Root)
$sdk = Join-Path $Root "data\engine\sdk"
$cache = Join-Path $Root "data\cache"
$base = "https://dl.google.com/android/repository"

if (-not $AcceptAndroidSdkLicense) {
    Write-Host "The emulator and system images are licensed under the Android SDK License Agreement:"
    Write-Host "  https://developer.android.com/studio/terms"
    Write-Host "Read it, then run again with -AcceptAndroidSdkLicense."
    exit 2
}

function Get-RemotePackage([string]$ManifestUrl, [string]$Path) {
    $xml = [xml](Invoke-WebRequest -UseBasicParsing $ManifestUrl).Content
    $pkg = $xml.DocumentElement.remotePackage |
        Where-Object { $_.path -eq $Path -and $_.channelRef.ref -eq "channel-0" } |
        Select-Object -First 1
    if (-not $pkg) { throw "Package $Path not found in $ManifestUrl" }
    $archive = $pkg.archives.archive |
        Where-Object { -not $_.'host-os' -or $_.'host-os' -eq "windows" } |
        Select-Object -First 1
    $rev = $pkg.revision
    [pscustomobject]@{
        Path     = $Path
        Revision = (@($rev.major, $rev.minor, $rev.micro) | Where-Object { $_ }) -join "."
        File     = $archive.complete.url
        Sha1     = $archive.complete.checksum.'#text'
        Size     = [int64]$archive.complete.size
        # Only listed in the newer *2-4.xml manifests, e.g. arm64-v8a for API 34+ images.
        TranslatedAbis = @($pkg.'type-details'.ChildNodes | Where-Object { $_.LocalName -like 'translated*' } | ForEach-Object { $_.InnerText.Trim() })
    }
}

function Install-Package($Package, [string]$UrlBase, [string]$ExtractTo, [string]$InstalledDir) {
    $marker = Join-Path $InstalledDir ".neko-revision"
    if ((Test-Path $marker) -and (Get-Content $marker) -eq $Package.Revision) {
        Write-Host "OK   $($Package.Path) $($Package.Revision) already installed"
        return
    }
    New-Item -ItemType Directory -Force $cache, $ExtractTo | Out-Null
    $zip = Join-Path $cache $Package.File
    $hashOk = (Test-Path $zip) -and ((Get-FileHash $zip -Algorithm SHA1).Hash -eq $Package.Sha1.ToUpper())
    if (-not $hashOk) {
        Write-Host ("GET  {0} {1} ({2:N0} MB)" -f $Package.Path, $Package.Revision, ($Package.Size / 1MB))
        curl.exe --fail --location --continue-at - --output $zip "$UrlBase/$($Package.File)"
        if ($LASTEXITCODE -ne 0) { throw "Download failed: $($Package.File)" }
        if ((Get-FileHash $zip -Algorithm SHA1).Hash -ne $Package.Sha1.ToUpper()) {
            Remove-Item $zip
            throw "SHA-1 mismatch for $($Package.File) - deleted, run again."
        }
    }
    Write-Host "SHA1 ok, unpacking $($Package.File)"
    if (Test-Path $InstalledDir) { Remove-Item $InstalledDir -Recurse -Force }
    # Windows' own tar (bsdtar) reads zip files; another tar.exe first on PATH
    # (e.g. Git's GNU tar) does not.
    & (Join-Path $env:SystemRoot "System32\tar.exe") -xf $zip -C $ExtractTo
    if ($LASTEXITCODE -ne 0) { throw "Unpacking failed: $zip" }
    Set-Content $marker $Package.Revision -Encoding ascii
    if (-not $KeepDownloads) { Remove-Item $zip }
    Write-Host "OK   $($Package.Path) $($Package.Revision)"
}

if (-not $ImageOnly) {
    $emulator = Get-RemotePackage "$base/repository2-3.xml" "emulator"
    Install-Package $emulator $base $sdk (Join-Path $sdk "emulator")

    # The emulator refuses to start without platform-tools; it also brings its own adb.
    $platformTools = Get-RemotePackage "$base/repository2-3.xml" "platform-tools"
    Install-Package $platformTools $base $sdk (Join-Path $sdk "platform-tools")
}

$imgPath = "system-images;android-$Api;$Variant;x86_64"
$image = Get-RemotePackage "$base/sys-img/$Variant/sys-img2-4.xml" $imgPath
if ($image.TranslatedAbis -notcontains 'arm64-v8a') {
    throw "$imgPath has no ARM translation - ARM games would not run. Use -Api 34 or newer."
}
Write-Host "ARM  $imgPath translates: $($image.TranslatedAbis -join ', ')"
$imgParent = Join-Path $sdk "system-images\android-$Api\$Variant"
Install-Package $image "$base/sys-img/$Variant" $imgParent (Join-Path $imgParent "x86_64")

if ($ImageOnly) { exit 0 }
Write-Host ""
Write-Host "Hypervisor check:"
& (Join-Path $sdk "emulator\emulator.exe") -accel-check
