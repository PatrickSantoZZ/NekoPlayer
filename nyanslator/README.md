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
3. Copy `boot/libnyanslator.so` into NekoPlayer's `data\engine\nyanslator\`.
   NekoPlayer builds `initrd.cpio` (the image's first-stage fstab plus
   Nyanslator's mounts) and `nyanslator.img` (the image's own
   `/system_ext/lib64` beside the bridge) there itself, from the installed
   Android image, whenever the image or the library changes
   (`crates/neko-engine/src/vm/nyandisk.rs`; errors in `logs\nyanslator.log`).
   That is how users get them too: nothing of Google's is shipped.

The Python tools `tools/mkcpio.py` and `tools/mkdisk.py` made the first
versions of these files (with `boot/orig_system_ext_lib64/` pulled by adb);
with `NEKO_NYANSLATOR_DIR=<this folder>\boot` NekoPlayer uses a folder of
ready files, and rebuilds them there too if it holds `libnyanslator.so`.

Developer properties (set with adb before the app starts unless noted):
`debug.nyanslator.prof=1` (profile every 15 s in logcat),
`debug.nyanslator.watch=1` (thread positions every 5 s),
`debug.nyanslator.dump=<any new value>` (any time: thread states, translator
numbers, a 3 s profile), `debug.nyanslator.globals=<0-7>` (fixed global
registers), `debug.nyanslator.interp_atomics=1` (LDXR/STXR and BFI/BFXIL in
the interpreter), `debug.nyanslator.shared=0` (a translation cache per thread
instead of one per process), `debug.nyanslator.inline_calls=0` (host calls
through the guest loop instead of straight from translated code),
`debug.nyanslator.native_calls=0` (BL / RET through the lookup table),
`debug.nyanslator.gl_shadow_maps=0` (buffer maps to the GL driver as they
are), `debug.nyanslator.wallprof=1` (wall-clock profile of the Unity threads:
which x86 function they are in, running or asleep, every 15 s),
`debug.nyanslator.glstats=1` (counts and times of the GL buffer calls and the
access flags of the maps), `debug.nyanslator.gltrace=1` (the first 80 of
those calls).

GL shadow maps (`gl.rs`): in the emulator's GL driver `glUnmapBuffer` waits
for the host's answer, 70-260 us per call, and Unity maps several hundred
vertex buffers a second (WRITE | INVALIDATE_RANGE | FLUSH_EXPLICIT |
UNSYNCHRONIZED, several at once through GL_COPY_WRITE_BUFFER). Write-only
maps that invalidate get a buffer of the bridge (64-byte aligned); flushed
ranges are noted and uploaded at the unmap with `glBufferSubData`, which needs
no answer. Mappings belong to buffer objects, so the bridge follows
glBindBuffer / glBindBufferBase / Range / glDeleteBuffers per thread;
GL_ELEMENT_ARRAY_BUFFER (vertex array state) stays with the driver. Azur
Lane's 14-4 went from 46.0 to 54.0 FPS (median 47.3 to 58.9).

Host calls (ARM code calling GL, libc, pthread ... through a thunk's
`svc #0x4e59`) run straight from translated code (`jit::set_inline_svc`):
registers into the Cpu, the call, registers back, on to the thunk's `ret`.
Azur Lane's main thread makes ~270,000 of them a second on the title screen;
before, each one left translated code and went through the dispatcher.

Calls and returns are native (`debug.nyanslator.native_calls=0` turns it
off): BL / BLR push the guest return address and make an x86 `call` (its
rel32 patched straight to the target's code); RET compares x30 with that
address and, if it matches, returns with `ret 8`, so the CPU's return
prediction works as in native code. Anything unusual (a changed return
address, longjmp, exceptions) takes the lookup table as before; the epilogue
restores rsp from `cpu.host_sp`, so calls left open cost nothing; past 64 KiB
of open calls they become plain jumps. `tests/arm64/callbench.c` measures it:
a helper called from 64 places runs 2.5–3x faster (46–52 ms against 116–165
ms; native x86 21 ms), calls from one place cost about a cycle more.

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

Native in the translator (2026-12-27): the integer set, scalar FP, loads,
stores and atomics (LDXR / STXR and LDXP / STXP with the monitor in `Cpu`,
`lock cmpxchg` / `cmpxchg16b`; LSE CAS / SWP / LDADD / LDCLR / LDEOR / LDSET /
LDSMAX ... as `lock cmpxchg`, `xchg`, `lock xadd` or a compare-and-swap
loop), and almost all of Advanced SIMD: FP arithmetic, FMA (FMA3, fused like
A64), by-element forms, pairwise ops, min / max (+0 above -0), compares,
estimates (A64's tables, bit-exact), conversions (saturating like A64), FRINT
(FRINTA too), FCVTL / FCVTN; integer arithmetic, widening and narrowing ops
(ADDL ... MLAL, ADDHN, SHRN, SQXTN / UQXTN / SQXTUN), saturating add / sub,
absolute differences, shifts by immediate (all lane sizes) and by register
(SSHL / USHL, AVX2), TBL, permutes, REV, CNT, RBIT, ADDV / ADDLV / MAXV /
MINV, PMULL (64-bit, pclmulqdq), LD1-LD4 / ST1-ST4 (with register
post-index), LD1R and single lanes. `examples/helperscan.rs` translates a
whole library offline and lists what is left to the interpreter: in Azur
Lane's ten largest libraries 27,519 instruction sites before this, 60 after
(mostly MRS of CPU ID registers at start-up, LD4 single lane, FCVTZS vector
with fraction bits, a few saturating shifts). In the lobby and menus the
interpreter gets about 0.03 % of all samples, all of it special lanes
(zero, infinity, NaN) of FRECPE / FRECPS and FMIN. Translated code needs
SSE4.1 and uses FMA3, AVX2, F16C and PCLMULQDQ when the CPU has them.

NaN results of vector add / sub / mul / div / sqrt follow x86's rules by
default, like the scalar ones and the interpreter (see `fp.rs`), so these
instructions have no check afterwards; with A64-exact NaNs on, a NaN in any
lane sends the instruction to the interpreter.

Inlining (2026-12-27, `debug.nyanslator.inline=0` turns it off): a BL to a
function of at most 24 instructions that returns with RET and has no
indirect branch is translated into the caller's region: x30 is set and the
code jumps on to the callee's blocks; the callee's RETs go to the
instruction after the BL when x30 still holds its address, else they return
normally. Registers stay in host registers across such calls (no write-back,
no reload). One call site per callee per region, no nested inlining. In
libil2cpp about 36,000 call sites qualify, most of them a clean-up helper in
nearly every method (5 instructions on its common path). Azur Lane's lobby,
3 + 3 runs: main thread 25.3 % against 25.8 % CPU, lower in every pair; the
top region-entry spot (a 12-instruction il2cpp function) went from 0.82 % to
0.08 % of all samples.

Barriers: DMB / DSB ISH (and SY) are `lock or dword [rsp], 0` instead of
`mfence` (as Linux does for smp_mb on x86-64); DMB ISHLD / ISHST need nothing
on x86; STLR is an `xchg` store (one instruction, the compilers' seq_cst
store). `debug.nyanslator.mfence=1` brings back the old code for comparisons.

Flags around x86 flag-destroying instructions (A64's non-S instructions
leave NZCV alone, x86's do not): when they came from CMP / CMN with an
immediate whose source is unchanged, the compare runs again before its user
(2 instructions) instead of lahf / seto / store and load / add / sahf.

Code quality (2026-12-26/27): registers the entry block writes before reading
them are not loaded at the region entry; write-backs store only registers
that may differ from the Cpu at that point (a data flow over the region's
blocks: none at the entry, the union over the ways in), so a call in a large
il2cpp function stores the 3 registers it changed instead of every register
the region writes (11 + 8 vector in one hot function); a block that reaches a
small block ending in B.cond with its flags still in x86 form gets a copy of
it (loops entered at their condition kept going through cpu.nzcv, about 15
instructions per iteration); LDAR / MOV from a register in the Cpu load
straight into the cached register. `examples/regiondump.rs` translates
regions of a library file offline to look at the x86 code. The profiler
counts region entry code (the loads before a region's first instruction)
separately ("region entries", with the regions it happens in): about 9 % of
Azur Lane's main thread in the lobby, spread over many small il2cpp
functions. Fixed global registers (`debug.nyanslator.globals`) cut that
(10 % -> 5 % with 7) and make `tests/arm64/callbench.c` about 20 % faster
since the native calls, but the lobby profile shows no clear gain overall
(saving them around helper and host calls costs about as much), so they stay
off until a battle says otherwise.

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

1. **Fixed register assignment across regions** (built, off by default).
   `debug.nyanslator.globals=<n>` keeps the n hottest guest registers in the
   same host registers in all regions. Azur Lane's title screen, three runs
   each: 4 globals 22.3 % UnityMain CPU vs 20.8 % without, so no measurable
   gain; 7 made the loop benchmarks slower (stores around helper calls).
2. **One translation cache per process** (built, on). All
   threads' translators share one cache of translated code (`jit::Cache`,
   1 GiB reserved); each thread keeps its own lookup table (`cpu.table`).
   Translation runs without the lock and is added under it (a thread that
   lost the race drops its copy); links are aligned rel32 fields written in
   one store; IC IVAU writes `jmp` over an aligned 8-byte NOP at the region's
   body, and other threads clear dropped regions from their tables at their
   next dispatch. Signal handlers keep small private caches. Developer
   switch `debug.nyanslator.shared=0` gives every thread its own cache again.
   Azur Lane's title screen, two runs each: UnityMain 22.4 % vs 22.8 %, whole
   process 30.1 % vs 31.6 %, RSS 1.63 vs 1.67 GB; 92 MiB of code in 245,000
   regions for all threads, worker threads translate almost nothing.
3. **Translations on disk.** Per library, keyed by its file hash (bring your
   own files: built locally from the installed game, never shipped). Code
   must be relocatable: guest addresses relative to the library base, host
   addresses (helpers, lookup table) through relocation records.
4. **Ahead-of-time translation of `libil2cpp.so`** on the PC with whole
   functions (`.eh_frame` gives their bounds, `.rela.dyn` the pointer
   targets), better register allocation than a JIT can afford.
5. **Check the GL shadow maps beyond Azur Lane.** Tested on 2026-12-26 with
   Azur Lane's lobby and a 14-4 battle only (no visual faults seen). Other
   games, other Azur Lane scenes (story, dorm, Live2D, events) and other map
   patterns (several targets, buffers shared between contexts, maps with
   READ or without INVALIDATE stay with the driver) still to be checked; if
   anything renders wrong, `debug.nyanslator.gl_shadow_maps=0` turns it off.
6. Remaining interpreter work from the profile (Azur Lane's main thread is
   at about 1 % interpreter now; job workers and the audio thread more):
   pairwise ops of 8/16-bit lanes, SSHL, SHL/USHR/SSHR immediate, the
   unsigned and double forms of the vector conversions, byte permutes (TBL),
   DUP from a general register of 32-bit lanes, LDXP/STXP.
