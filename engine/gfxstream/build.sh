#!/usr/bin/env bash
# Linux: builds gfxstream's host backend (libgfxstream_backend.so, the
# Android graphics bridge crosvm loads) from Google's source at the commit in
# UPSTREAM with NekoPlayer's patches (patches/), as build.ps1 does on Windows.
# It uses the ANGLE shader translator (libshadertranslator.so, loaded at run
# time, built by engine/shadertranslator/build.sh); its interface header comes
# from include/.
#
# Needs: git, clang, cmake, ninja, pkg-config and the development files of
# EGL/GLES, Vulkan, X11, libdrm.
#
#   engine/gfxstream/build.sh                  # into ./dist/data/engine/crosvm
#   engine/gfxstream/build.sh /path/NekoPlayer [work folder]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
dist="$(realpath -m "${1:-$here/../../dist}")"
work="$(realpath -m "${2:-$here/../../target/gfxstream-linux}")"
commit="$(grep '^commit=' "$here/UPSTREAM" | cut -d= -f2 | tr -d '\r')"
step() { printf '==> %s\n' "$1"; }

src="$work/src"
if [ ! -d "$src/.git" ]; then
    step "gfxstream source"
    git init -q "$src"
    git -C "$src" remote add origin https://github.com/google/gfxstream.git
fi
git -C "$src" fetch -q --depth 1 origin "$commit"
git -C "$src" checkout -q --force FETCH_HEAD
git -C "$src" clean -q -fd
step "NekoPlayer's patches"
for patch in "$here"/patches/*.patch; do
    echo "    $(basename "$patch")"
    git -C "$src" apply --whitespace=nowarn "$patch"
done

step "build"
out="$work/out"
# A fresh configuration each time: cached flags from an older run would stay.
rm -f "$out/CMakeCache.txt"
cmake -S "$src" -B "$out" -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ \
    -DCMAKE_CXX_FLAGS="-I$here/include" \
    -DUSE_ANGLE_SHADER_PARSER=ON
cmake --build "$out" --target gfxstream_backend

step "install"
dest="$dist/data/engine/crosvm"
mkdir -p "$dest"
cp "$out/libgfxstream_backend.so" "$dest/libgfxstream_backend.so"
# Without the debug information (most of its size); the exported functions stay.
strip --strip-unneeded "$dest/libgfxstream_backend.so"
licenses="$dist/licenses/gfxstream"
rm -rf "$licenses" && mkdir -p "$licenses"
cp "$src/LICENSE" "$licenses/gfxstream.txt"
for dir in glm renderdoc opengl vulkan drm; do
    cp "$src/third_party/$dir/LICENSE" "$licenses/$dir.txt"
done
echo "gfxstream installed into $dest, licenses in $licenses"
