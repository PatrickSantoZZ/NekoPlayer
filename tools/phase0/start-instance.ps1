<#
.SYNOPSIS
  Phase 0: creates (if needed) and starts an Android instance with the
  emulator installed by setup-engine.ps1. Everything stays inside <Root>.

.DESCRIPTION
  The emulator's <name>.ini stores an absolute path, so it is rewritten on
  every start: moving the NekoPlayer folder keeps working.
#>
param(
    [string]$Root = (Join-Path $PSScriptRoot "..\..\dist"),
    [string]$Name = "phase0-a14",
    # API level as Google names it: 34, 35, 36, 37.0 ...
    [string]$Api = "34",
    [ValidateSet("host", "angle_indirect", "swiftshader_indirect")]
    [string]$Gpu = "host",
    [int]$Cores = 4,
    [int]$RamMB = 4096,
    [int]$Width = 1280,
    [int]$Height = 720,
    [int]$Dpi = 320,
    [switch]$ColdBoot,
    # Keeps changes to /system and /vendor in a per-instance overlay (needed for libhoudini).
    [switch]$WritableSystem
)
$ErrorActionPreference = "Stop"
$Root = [IO.Path]::GetFullPath($Root)
$data = Join-Path $Root "data"
$sdk = Join-Path $data "engine\sdk"
$home_ = Join-Path $data "engine\home"
$avdHome = Join-Path $data "instances"

# Same variables as neko_paths::Layout::engine_env()
$env:ANDROID_HOME = $sdk
$env:ANDROID_SDK_ROOT = $sdk
$env:ANDROID_USER_HOME = $home_
$env:ANDROID_EMULATOR_HOME = $home_
$env:ANDROID_AVD_HOME = $avdHome
# The emulator also writes crash reports and helper files to the system temp folder.
$tmp = Join-Path $data "engine\tmp"
$env:TEMP = $tmp
$env:TMP = $tmp
New-Item -ItemType Directory -Force $home_, $avdHome, $tmp | Out-Null

$avdDir = Join-Path $avdHome "$Name.avd"
New-Item -ItemType Directory -Force $avdDir | Out-Null
Set-Content (Join-Path $avdHome "$Name.ini") -Encoding ascii -Value @(
    "avd.ini.encoding=UTF-8",
    "path=$avdDir",
    "path.rel=$Name.avd",
    "target=android-$Api"
)

$config = [ordered]@{
    "AvdId"                      = $Name
    "avd.ini.displayname"        = "NekoPlayer $Name"
    "abi.type"                   = "x86_64"
    "hw.cpu.arch"                = "x86_64"
    "hw.cpu.ncore"               = $Cores
    "hw.ramSize"                 = $RamMB
    "vm.heapSize"                = 512
    "image.sysdir.1"             = "system-images\android-$Api\google_apis\x86_64\"
    "tag.id"                     = "google_apis"
    "tag.display"                = "Google APIs"
    "target"                     = "android-$Api"
    "hw.lcd.width"               = $Width
    "hw.lcd.height"              = $Height
    "hw.lcd.density"             = $Dpi
    "hw.initialOrientation"      = "landscape"
    "hw.gpu.enabled"             = "yes"
    "hw.gpu.mode"                = $Gpu
    "hw.keyboard"                = "yes"
    "hw.mainKeys"                = "no"
    "hw.accelerometer"           = "yes"
    "hw.gps"                     = "yes"
    "hw.audioInput"              = "no"
    "hw.camera.back"             = "none"
    "hw.camera.front"            = "none"
    "disk.dataPartition.size"    = "64G"
    "showDeviceFrame"            = "no"
    "PlayStore.enabled"          = "false"
    "fastboot.forceColdBoot"     = $(if ($ColdBoot) { "yes" } else { "no" })
}
$config.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" } |
    Set-Content (Join-Path $avdDir "config.ini") -Encoding ascii

$emulator = Join-Path $sdk "emulator\emulator.exe"
if (-not (Test-Path $emulator)) { throw "Emulator missing - run setup-engine.ps1 first." }

$args_ = @("-avd", $Name, "-gpu", $Gpu, "-no-boot-anim", "-netdelay", "none", "-netspeed", "full")
if ($ColdBoot) { $args_ += "-no-snapshot-load" }
if ($WritableSystem) { $args_ += "-writable-system" }
Write-Host "Starting $Name (API $Api, GPU $Gpu, $Cores cores, $RamMB MB, ${Width}x$Height @ $Dpi dpi)"
$log = Join-Path $data "logs\$Name-emulator.log"
New-Item -ItemType Directory -Force (Split-Path $log) | Out-Null
$p = Start-Process $emulator -ArgumentList $args_ -PassThru -RedirectStandardOutput $log -RedirectStandardError "$log.err"
"PID $($p.Id) - log: $log"
