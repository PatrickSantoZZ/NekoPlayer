#!/usr/bin/env bash
# Linux: builds ANGLE's shader translator (libshadertranslator.so, which
# gfxstream loads to turn Android's GLSL ES shaders into desktop GLSL) from the
# ANGLE fork in UPSTREAM with this folder's CMakeLists.txt, as build.ps1 does
# on Windows.
#
# Needs: git, python3, clang, cmake, ninja.
#
#   engine/shadertranslator/build.sh                  # into ./dist/data/engine/crosvm
#   engine/shadertranslator/build.sh /path/NekoPlayer [work folder]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
dist="$(realpath -m "${1:-$here/../../dist}")"
work="$(realpath -m "${2:-$here/../../target/shadertranslator-linux}")"
repository="$(grep '^repository=' "$here/UPSTREAM" | cut -d= -f2- | tr -d '\r')"
commit="$(grep '^commit=' "$here/UPSTREAM" | cut -d= -f2 | tr -d '\r')"
step() { printf '==> %s\n' "$1"; }

src="$work/src"
if [ ! -d "$src/.git" ]; then
    step "ANGLE source"
    git init -q "$src"
    git -C "$src" remote add origin "$repository"
fi
git -C "$src" fetch -q --depth 1 origin "$commit"
git -C "$src" checkout -q --force FETCH_HEAD

step "build"
out="$work/out"
mkdir -p "$out"
python3 -I "$here/gni_sources.py" "$src" "$out/sources.cmake"
rm -f "$out/CMakeCache.txt"
cmake -S "$here" -B "$out" -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ \
    -DANGLE="$src" -DSOURCES="$out/sources.cmake"
cmake --build "$out"

step "install"
dest="$dist/data/engine/crosvm"
mkdir -p "$dest"
cp "$out/libshadertranslator.so" "$dest/"
strip --strip-unneeded "$dest/libshadertranslator.so"
licenses="$dist/licenses/shadertranslator"
rm -rf "$licenses" && mkdir -p "$licenses"
cp "$src/LICENSE" "$licenses/ANGLE.txt"
cp "$src/src/common/third_party/xxhash/LICENSE" "$licenses/xxhash.txt"
cp "$src/src/common/third_party/smhasher/LICENSE" "$licenses/smhasher.txt"
echo "shader translator installed into $dest, licenses in $licenses"
