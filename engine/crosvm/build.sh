#!/usr/bin/env bash
# Linux: builds crosvm from Google's source at the commit in UPSTREAM with
# NekoPlayer's patches (patches/), as build.ps1 does on Windows. It links
# against gfxstream (libgfxstream_backend.so), so engine/gfxstream/build.sh
# runs first, into the same folder.
#
# Needs: git, rustup, clang, pkg-config, protoc and the development files of
# X11 (with Xext), libslirp and libcap.
#
#   engine/crosvm/build.sh                  # into ./dist/data/engine/crosvm
#   engine/crosvm/build.sh /path/NekoPlayer [work folder]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
dist="$(realpath -m "${1:-$here/../../dist}")"
work="$(realpath -m "${2:-$here/../../target/crosvm-linux}")"
commit="$(grep '^commit=' "$here/UPSTREAM" | cut -d= -f2 | tr -d '\r')"
toolchain=1.99.1
features=android-sparse,audio,balloon,gpu,net,slirp,gfxstream,x,wifi
step() { printf '==> %s\n' "$1"; }

dest="$dist/data/engine/crosvm"
if [ ! -f "$dest/libgfxstream_backend.so" ]; then
    echo "libgfxstream_backend.so missing in $dest: run engine/gfxstream/build.sh first" >&2
    exit 1
fi
rustup toolchain list | grep -q "^$toolchain" || rustup toolchain install "$toolchain" --profile minimal

src="$work/src"
if [ ! -d "$src/.git" ]; then
    step "Fetching crosvm $commit"
    git init -q "$src"
    git -C "$src" remote add origin https://chromium.googlesource.com/crosvm/crosvm
    git -C "$src" fetch -q --depth 1 origin "$commit"
    git -C "$src" checkout -q --detach FETCH_HEAD
    git -C "$src" submodule update -q --init --depth 1
fi
head="$(git -C "$src" rev-parse HEAD)"
if [ "$head" != "$commit" ]; then
    echo "$src is at $head, expected $commit (delete $work to fetch again)" >&2
    exit 1
fi

step "Applying NekoPlayer's patches"
git -C "$src" checkout -q -- .
# Files the patches add (left from the last build) would make them fail.
git -C "$src" clean -q -fd -e target
for patch in "$here"/patches/*.patch; do
    echo "    $(basename "$patch")"
    git -C "$src" apply --whitespace=nowarn "$patch"
done

step "Building crosvm (first build: several minutes)"
(
    cd "$src"
    export GFXSTREAM_PATH="$dest"
    cargo "+$toolchain" build --release --features "$features"
)

step "install"
cp "$src/target/release/crosvm" "$dest/"
mkdir -p "$dist/licenses"
cp "$src/LICENSE" "$dist/licenses/crosvm.txt"
echo "Done: $dest"
