# Pushes nyan-run and the self-test (ARM64 and native x86-64) into the running
# NekoPlayer instance, checks that Nyanslator's output matches Google's
# translator byte for byte, and times native x86, Google and Nyanslator.
#   tests\guest-bench.ps1 [-Runs 3]
param([int]$Runs = 3)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$env:ADB_VENDOR_KEYS = 'D:\NekoPlayer\dist\data\engine\home\adbkey'
$adb = (Get-ChildItem D:\NekoPlayer\dist -Recurse -Filter adb.exe | Select-Object -First 1).FullName
$dev = 'emulator-5554'
& $adb start-server 2>$null
& $adb -s $dev wait-for-device
& $adb -s $dev shell 'mkdir -p /data/local/tmp/nyan' | Out-Null
& $adb -s $dev push "$root\target\x86_64-unknown-linux-musl\release\nyan-run" "$root\tests\arm64\selftest" "$root\tests\arm64\selftest-x86" /data/local/tmp/nyan/ | Out-Null
$cmd = 'cd /data/local/tmp/nyan && chmod 755 nyan-run selftest selftest-x86 && ./selftest > ref.txt && NYAN_STATS=1 ./nyan-run ./selftest > nyan.txt; cmp ref.txt nyan.txt && echo "output: identical to Google"'
$cmd += "; for i in `$(seq $Runs); do echo -n 'native x86: '; ./selftest-x86 bench; echo -n 'google:     '; ./selftest bench; echo -n 'nyanslator: '; ./nyan-run ./selftest bench; done"
& $adb -s $dev shell $cmd
