# Nyanslator

NekoPlayer's own ARM64 → x86-64 translator. Own design: no code from
libhoudini, Google's `libndk_translation` or Berberis.

## Layout

| Path | What |
|---|---|
| `crates/nyan-core` | Decoder (`decode.rs`), reference interpreter (`interp.rs`), translator (`jit.rs`) and its x86-64 assembler (`x64.rs`). No operating system code; tests run on Windows. |
| `crates/nyan-run` | Developer tool for the Android guest: runs a static ARM64 Linux program through Nyanslator (ELF loader, stack, ARM64 → x86-64 system calls). |
| `tests/arm64/selftest.c` | Freestanding ARM64 test program: checks plus a benchmark mode. |
| `crates/nyan-bridge` | `libnyanslator.so`, the Android native bridge: ARM library loader, calls between ARM and x86 code (thunks, trampolines, JNI), system-function wrappers, threads, signals, crash reports, profiler. |
| `tests/guest-bench.ps1` | Pushes both into the running instance, compares the output with Google's translator byte for byte and times both. |
| `tests/arm64/oracle.c`, `crates/nyan-core/examples/oracle_words.rs`, `tools/orun.sh`, `tools/ocmp.py` | Oracle test: every distinct instruction word of a game's libraries, run once each with fixed register contents, under two translators; outputs compared. |

## How the translator works

- **Regions:** from an entry point it follows direct jumps and conditional
  branches (not calls) and translates the whole area, e.g. a loop nest, as one
  unit. Jumps inside a region are plain x86 jumps.
- **Registers:** the 11 most used guest registers of a region (inner loops
  weighted higher) live in x86 registers; the rest stay in `Cpu`. They are
  written back only when the region is left.
- **Flags:** stay in x86 form. `B.cond` and `CSEL` use the x86 flags directly;
  across instructions that destroy them they are kept with `lahf`/`seto`;
  NZCV is only computed when someone can still read it (a look-ahead at the
  branch targets decides; calls and returns end flag lifetimes, as the ABI says).
- **Chaining:** regions jump directly to each other; returns and other indirect
  branches look their target up inline. The Rust dispatcher only runs for
  code not translated yet.
- **Fallback:** an instruction the translator does not handle runs in the
  interpreter for that one instruction, so coverage equals the interpreter's.

## Testing

```
cargo +1.99.1 test --release                     # unit tests + 3000 fuzz rounds
NYAN_FUZZ=100000,<seed> cargo +1.99.1 test --release fuzz   # longer fuzz run
cargo +1.99.1 build --release -p nyan-run --target x86_64-unknown-linux-musl
tests\guest-bench.ps1                            # in the running instance
```

The fuzzer runs random instruction sequences (arithmetic, flags, selects,
CCMP, division, bit fields, loads/stores of every size and addressing mode,
scalar FP, NEON arithmetic / by element / permutes / LD1-ST1, exclusives,
conditional forward branches) through the interpreter and the translator and
requires identical registers, flags and memory. `NYAN_FUZZ_BISECT=1` reports
the first instruction after which the two differ.

The interpreter itself is checked against Google's translator with the
oracle test (all distinct instruction words of Azur Lane's libraries).

Developer switches for `nyan-run`: `NYAN_INTERP=1` (interpreter only),
`NYAN_STATS=1`, `NYAN_TRACE_HELPER=1` (instructions that fall back to the
interpreter), `NYAN_DUMP=<dir>` (translated code per region, raw x86).

## Building the bridge and its boot files

Not in the repository (see `.gitignore`), made again like this:

1. `sysroot/x86_64/`: the Android guest's bionic libraries to link against:
   `libc.so`, `libdl.so`, `libm.so` from `/apex/com.android.runtime/lib64/bionic/`
   and `liblog.so` from `/system/lib64/` (adb pull), plus `libunwind.a` built
   from `sysroot/unwind_stub.c` with LLVM (`clang --target=x86_64-linux-android -c`,
   `llvm-ar rcs`). No NDK needed.
2. `cargo +1.99.1 build --release -p nyan-bridge --target x86_64-linux-android`,
   then `llvm-objcopy --strip-debug target/x86_64-linux-android/release/libnyanslator.so boot/libnyanslator.so`.
3. `boot/orig_system_ext_lib64/`: the guest's `/system_ext/lib64` libraries
   (adb pull), which the disk image mounts again beside the bridge.
4. `python tools/mkcpio.py boot/initrd.cpio tools/fstab.ranchu.full` (first-stage fstab) and
   `python tools/mkdisk.py boot/nyanslator.img boot/libnyanslator.so boot/orig_system_ext_lib64`.
5. Start NekoPlayer with `NEKO_NYANSLATOR_DIR=<this folder>\boot`.

Developer properties (set with adb before the app starts unless noted):
`debug.nyanslator.prof=1` (profile every 15 s in logcat),
`debug.nyanslator.watch=1` (thread positions every 5 s),
`debug.nyanslator.dump=<any new value>` (any time: thread states, translator
numbers, a 3 s profile), `debug.nyanslator.globals=<0-7>` (fixed global
registers), `debug.nyanslator.interp_atomics=1` (LDXR/STXR and BFI/BFXIL in
the interpreter).

## State (2026-12-25, evening)

Azur Lane runs to its title / login screen under Nyanslator (Unity, il2cpp,
LuaJIT with its JIT on). Not yet: a battle on a test account.

Correctness:
- Oracle test against Google's translator, all distinct words of Azur Lane's
  25 libraries: integer 340,407 and SIMD loads/stores 79,204 identical;
  integer loads/stores/atomics 254,954 (differences only where Google is
  wrong or the access is unaligned); FP/SIMD 119,698 (differences only where
  Google breaks the A64 rules: NaN payloads, unfused FRECPS/FRSQRTS,
  subnormals).
- Native NEON paths re-run through the oracle: bit-identical to the
  interpreter. FP vector results with a NaN in any lane are redone by the
  interpreter, so native FP NEON is exact in both NaN modes.

Native in the translator (besides the integer set and scalar FP): FADD /
FSUB / FMUL / FDIV / FMLA / FMLS vector and by element (FMA3, fused like
A64), integer vector add / sub / mul / compares, EXT, ZIP / UZP / TRN,
REV64, DUP / INS (element), LD1 / ST1 (1-4 registers), LDXR / STXR (monitor
in `Cpu`, `lock cmpxchg`), BFI / BFXIL, MRS TPIDR_EL0, IC IVAU (drops the
translations of the line). Everything else runs in the interpreter, one
instruction at a time. Translated code needs SSE4.1 and uses FMA3 when the
CPU has it.

Benchmarks in the emulator (ms; native x86 is the ceiling):

| | native x86-64 | Nyanslator | Google's translator (earlier) |
|---|---|---|---|
| integer self-test (`selftest bench`) | 296–304 | 424–432 | 520–556 |
| floating point (`fptest bench`) | 212–216 | 248–256 | 384–407 |

Profile of Azur Lane's start (bridge profiler, `setprop debug.nyanslator.prof 1`
before the app starts): `UnityMain` spends 60 % in translated code, 29 % in
x86 system functions (file reads, futex, EGL/GL), 4 % in the interpreter
(was 34 % before the native NEON paths), 3 % translating. About 8 % of all
samples are region entries loading cached registers.

## Next steps

1. **Fixed register assignment across regions.** Every region entry loads
   its cached registers from `Cpu` and every exit stores them; il2cpp code is
   call-heavy (a call and its return are two region changes). A fixed mapping
   of the hottest guest registers (sp, x0-x3, x19-x21, x29, x30 ...) to host
   registers in all regions removes most of that traffic. Touches load /
   write-back, helper calls, thunk exits, signal register maps.
2. **One translation cache per process.** Today every thread translates its
   own copy. Needs: translation under a lock with lock-free execution, table
   slots published entry-first, patchable jumps aligned so their rel32 is
   written atomically, an append-only region map for signal handlers, and
   IC IVAU patching a region's entry with one aligned 8-byte store.
3. **Translations on disk.** Per library, keyed by its file hash (bring your
   own files: built locally from the installed game, never shipped). Code
   must be relocatable: guest addresses relative to the library base, host
   addresses (helpers, lookup table) through relocation records.
4. **Ahead-of-time translation of `libil2cpp.so`** on the PC with whole
   functions (`.eh_frame` gives their bounds, `.rela.dyn` the pointer
   targets), better register allocation than a JIT can afford.
5. Remaining interpreter work from the profile: across-lanes (ADDV), vector
   shifts by register (USHL), SHL/USHR/SSHR immediate, conversions
   (FCVTZS/SCVTF vector), byte permutes (TBL), LDXP/STXP.
