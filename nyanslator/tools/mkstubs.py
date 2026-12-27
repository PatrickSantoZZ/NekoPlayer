"""Link stubs of the Android libraries libnyanslator.so links against.

    python mkstubs.py build <out dir>     stubs from sysroot/symbols.txt
    python mkstubs.py dump <dir> > ...    symbols.txt from real libraries

The bridge links against bionic's libc.so, libdl.so, libm.so and liblog.so;
NekoLauncher (launcher/) also against libandroid.so, libEGL.so,
libGLESv2.so, libGLESv3.so and libnativewindow.so.
Linking needs only their exported names and symbol versions, not their code,
so `build` makes empty stand-ins from `sysroot/symbols.txt` (the same idea as
the Android NDK's stub libraries): functions are a bare `ret`, data symbols
zero-filled objects of the real size, each under its real version (LIBC,
LIBC_N, ...). At run time Android's own libraries are used. `build` also
makes libunwind.a from sysroot/unwind_stub.c.

`dump` lists what a folder of real libraries exports (pulled from the guest,
see the README), to refresh symbols.txt for a newer Android.

Needs LLVM's clang, llvm-ar and llvm-nm (on PATH or in C:\\Program Files\\LLVM\\bin).
"""
import os
import shutil
import subprocess
import sys

LIBS = ["libc.so", "libdl.so", "libm.so", "liblog.so",
        "libandroid.so", "libEGL.so", "libGLESv2.so", "libGLESv3.so", "libnativewindow.so"]
HERE = os.path.dirname(os.path.abspath(__file__))
SYSROOT = os.path.join(HERE, "..", "sysroot")


def tool(name):
    found = shutil.which(name)
    if found:
        return found
    candidate = os.path.join(r"C:\Program Files\LLVM\bin", name + ".exe")
    if os.path.exists(candidate):
        return candidate
    sys.exit(f"{name} not found (install LLVM)")


def dump(folder):
    nm = tool("llvm-nm")
    print("# Exported symbols of the Android libraries libnyanslator.so links against")
    print("# (tools/mkstubs.py dump): library, version, nm type, name, size.")
    for lib in LIBS:
        out = subprocess.run([nm, "-D", "--defined-only", "-S", os.path.join(folder, lib)],
                             check=True, capture_output=True, text=True).stdout
        for line in sorted(out.splitlines(), key=lambda l: l.split()[-1]):
            parts = line.split()
            if len(parts) == 4:
                _, size, kind, sym = parts
            else:
                _, kind, sym = parts
                size = "0"
            if "@@" in sym:
                name, version = sym.split("@@")
            elif "@" in sym:
                continue  # hidden older versions are not linked against
            else:
                name, version = sym, "-"  # a library without symbol versions
            print(f"{lib} {version} {kind} {name} {int(size, 16)}")


def build(out):
    os.makedirs(out, exist_ok=True)
    clang, ar = tool("clang"), tool("llvm-ar")
    symbols = {lib: [] for lib in LIBS}
    with open(os.path.join(SYSROOT, "symbols.txt"), encoding="utf-8") as f:
        for line in f:
            if line.startswith("#") or not line.strip():
                continue
            lib, version, kind, name, size = line.split()
            symbols[lib].append((version, kind, name, int(size)))
    for lib, syms in symbols.items():
        asm = []
        versions = {}
        for version, kind, name, size in syms:
            if version != "-":
                versions.setdefault(version, []).append(name)
            if kind in "TtWwi":
                asm += [".text", f".globl {name}", f".type {name},@function", f"{name}:", "ret"]
            else:
                section = ".bss" if kind in "Bb" else ".data"
                asm += [section, ".balign 16", f".globl {name}", f".type {name},@object",
                        f".size {name}, {max(size, 1)}", f"{name}:", f".zero {max(size, 1)}"]
        base = os.path.join(out, lib[:-3])
        with open(base + ".s", "w", newline="\n") as f:
            f.write("\n".join(asm) + "\n")
        args = [clang, "--target=x86_64-linux-android", "-shared", "-nostdlib", "-fuse-ld=lld",
                f"-Wl,-soname,{lib}", "-o", os.path.join(out, lib), base + ".s"]
        if versions:
            with open(base + ".map", "w", newline="\n") as f:
                for version, names in versions.items():
                    f.write(f"{version} {{ global: " + " ".join(n + ";" for n in names) + " };\n")
            args.append(f"-Wl,--version-script,{base}.map")
        subprocess.run(args, check=True)
        os.remove(base + ".s")
        if versions:
            os.remove(base + ".map")
    obj = os.path.join(out, "unwind_stub.o")
    subprocess.run([clang, "--target=x86_64-linux-android", "-O2", "-fPIC", "-c",
                    os.path.join(SYSROOT, "unwind_stub.c"), "-o", obj], check=True)
    lib = os.path.join(out, "libunwind.a")
    if os.path.exists(lib):
        os.remove(lib)
    subprocess.run([ar, "rcs", lib, obj], check=True)
    os.remove(obj)
    print(f"{out}: stubs of {', '.join(LIBS)} ({sum(map(len, symbols.values()))} symbols) and libunwind.a")


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "build":
        build(sys.argv[2])
    elif len(sys.argv) == 3 and sys.argv[1] == "dump":
        dump(sys.argv[2])
    else:
        sys.exit(__doc__)
