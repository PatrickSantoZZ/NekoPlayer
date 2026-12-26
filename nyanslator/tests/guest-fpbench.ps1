# Floating-point check in the running NekoPlayer instance: the translator's
# results must equal the interpreter's (every single value), and the FP
# benchmark is timed for native x86, Google's translator and Nyanslator.
#   tests\guest-fpbench.ps1 [-Runs 3]
param([int]$Runs = 3)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$env:ADB_VENDOR_KEYS = 'D:\NekoPlayer\dist\data\engine\home\adbkey'
$adb = (Get-ChildItem D:\NekoPlayer\dist -Recurse -Filter adb.exe | Select-Object -First 1).FullName
$dev = 'emulator-5554'
& $adb start-server 2>$null
& $adb -s $dev wait-for-device
& $adb -s $dev push "$root\target\x86_64-unknown-linux-musl\release\nyan-run" "$root\tests\arm64\fptest" "$root\tests\arm64\fptest-x86" /data/local/tmp/nyan/ | Out-Null
$cmd = @'
cd /data/local/tmp/nyan && chmod 755 nyan-run fptest fptest-x86
NYAN_INTERP=1 ./nyan-run ./fptest trace > tint.txt
NYAN_STATS=1 ./nyan-run ./fptest trace > tjit.txt
cmp tint.txt tjit.txt && echo "fp values: translator identical to interpreter, $(grep -c ' = ' tjit.txt) values"
./fptest trace > tref.txt
cmp tref.txt tjit.txt && echo "fp values: identical to Google translator"
NYAN_EXACT_NAN=1 NYAN_INTERP=1 ./nyan-run ./fptest trace > texi.txt
NYAN_EXACT_NAN=1 ./nyan-run ./fptest trace > texj.txt
cmp texi.txt texj.txt && echo "fp values, A64-exact NaN mode: translator identical to interpreter"
'@
$cmd += "`nfor i in `$(seq $Runs); do echo -n 'native x86: '; ./fptest-x86 bench; echo -n 'google:     '; ./fptest bench; echo -n 'nyanslator: '; ./nyan-run ./fptest bench; done"
& $adb -s $dev shell ($cmd -replace "`r", '')
