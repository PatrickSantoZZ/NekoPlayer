/*
 * Oracle test: runs single instruction words with fixed register contents
 * and prints a checksum of all registers after each, so two translators (or
 * a translator and real hardware) can be compared line by line.
 *
 *   oracle <words.bin> [first] [count] [mode: v verbose, m memory]
 *
 * Every word is written to fresh code memory followed by `ret` (never the
 * same address twice, so no translator sees changed code). x0..x28, v0..v31
 * and NZCV start from a pseudo-random state derived from the word's index,
 * with floating-point special values mixed in. With "verbose" every register
 * is printed instead of the checksum.
 *
 * Build: clang --target=aarch64-linux-gnu -O2 -static -nostdlib -ffreestanding
 *        -fno-stack-protector -fuse-ld=lld -o oracle oracle.c
 */

typedef unsigned long u64;
typedef long i64;
typedef unsigned int u32;
typedef unsigned char u8;

static i64 sys6(i64 n, i64 a, i64 b, i64 c, i64 d, i64 e, i64 f) {
    register i64 x8 __asm__("x8") = n;
    register i64 x0 __asm__("x0") = a;
    register i64 x1 __asm__("x1") = b;
    register i64 x2 __asm__("x2") = c;
    register i64 x3 __asm__("x3") = d;
    register i64 x4 __asm__("x4") = e;
    register i64 x5 __asm__("x5") = f;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5) : "memory");
    return x0;
}

void *memset(void *d, int c, unsigned long n) { u8 *p = d; while (n--) *p++ = (u8)c; return d; }
void *memcpy(void *d, const void *s, unsigned long n) { u8 *p = d; const u8 *q = s; while (n--) *p++ = *q++; return d; }

static unsigned long slen(const char *s) { unsigned long n = 0; while (s[n]) n++; return n; }
static char obuf[1 << 16];
static unsigned long olen;
static void flush(void) { sys6(64, 1, (i64)obuf, olen, 0, 0, 0); olen = 0; }
static void out(const char *s) { unsigned long n = slen(s); if (olen + n > sizeof obuf) flush(); memcpy(obuf + olen, s, n); olen += n; }
static void hex(u64 v, int digits) {
    char b[17];
    for (int i = 0; i < digits; i++) b[i] = "0123456789abcdef"[(v >> (4 * (digits - 1 - i))) & 15];
    b[digits] = 0;
    out(b);
}
static u64 parse(const char *s) { u64 v = 0; while (*s >= '0' && *s <= '9') v = v * 10 + (*s++ - '0'); return v; }

/* Register state: x0..x28, then v0..v31 (two words each), then nzcv. */
struct state { u64 x[29]; u64 v[64]; u64 nzcv; };

/* run(state*, code*): loads the state, calls code, stores the state. */
void run(struct state *s, void *code);
__asm__(
    ".global run\n"
    "run:\n"
    "  stp x29, x30, [sp, #-176]!\n"
    "  stp x19, x20, [sp, #16]\n"
    "  stp x21, x22, [sp, #32]\n"
    "  stp x23, x24, [sp, #48]\n"
    "  stp x25, x26, [sp, #64]\n"
    "  stp x27, x28, [sp, #80]\n"
    "  stp d8, d9, [sp, #96]\n"
    "  stp d10, d11, [sp, #112]\n"
    "  stp d12, d13, [sp, #128]\n"
    "  stp d14, d15, [sp, #144]\n"
    "  mov x29, x0\n"
    "  mov x30, x1\n"
    "  ldr x0, [x29, #744]\n"     /* nzcv */
    "  msr nzcv, x0\n"
    "  add x0, x29, #232\n"       /* v regs */
    "  ld1 {v0.2d, v1.2d, v2.2d, v3.2d}, [x0], #64\n"
    "  ld1 {v4.2d, v5.2d, v6.2d, v7.2d}, [x0], #64\n"
    "  ld1 {v8.2d, v9.2d, v10.2d, v11.2d}, [x0], #64\n"
    "  ld1 {v12.2d, v13.2d, v14.2d, v15.2d}, [x0], #64\n"
    "  ld1 {v16.2d, v17.2d, v18.2d, v19.2d}, [x0], #64\n"
    "  ld1 {v20.2d, v21.2d, v22.2d, v23.2d}, [x0], #64\n"
    "  ld1 {v24.2d, v25.2d, v26.2d, v27.2d}, [x0], #64\n"
    "  ld1 {v28.2d, v29.2d, v30.2d, v31.2d}, [x0], #64\n"
    "  ldp x0, x1, [x29, #0]\n"
    "  ldp x2, x3, [x29, #16]\n"
    "  ldp x4, x5, [x29, #32]\n"
    "  ldp x6, x7, [x29, #48]\n"
    "  ldp x8, x9, [x29, #64]\n"
    "  ldp x10, x11, [x29, #80]\n"
    "  ldp x12, x13, [x29, #96]\n"
    "  ldp x14, x15, [x29, #112]\n"
    "  ldp x16, x17, [x29, #128]\n"
    "  ldp x18, x19, [x29, #144]\n"
    "  ldp x20, x21, [x29, #160]\n"
    "  ldp x22, x23, [x29, #176]\n"
    "  ldp x24, x25, [x29, #192]\n"
    "  ldp x26, x27, [x29, #208]\n"
    "  ldr x28, [x29, #224]\n"
    "  blr x30\n"
    "  stp x0, x1, [x29, #0]\n"
    "  stp x2, x3, [x29, #16]\n"
    "  stp x4, x5, [x29, #32]\n"
    "  stp x6, x7, [x29, #48]\n"
    "  stp x8, x9, [x29, #64]\n"
    "  stp x10, x11, [x29, #80]\n"
    "  stp x12, x13, [x29, #96]\n"
    "  stp x14, x15, [x29, #112]\n"
    "  stp x16, x17, [x29, #128]\n"
    "  stp x18, x19, [x29, #144]\n"
    "  stp x20, x21, [x29, #160]\n"
    "  stp x22, x23, [x29, #176]\n"
    "  stp x24, x25, [x29, #192]\n"
    "  stp x26, x27, [x29, #208]\n"
    "  str x28, [x29, #224]\n"
    "  mrs x0, nzcv\n"
    "  str x0, [x29, #744]\n"
    "  add x0, x29, #232\n"
    "  st1 {v0.2d, v1.2d, v2.2d, v3.2d}, [x0], #64\n"
    "  st1 {v4.2d, v5.2d, v6.2d, v7.2d}, [x0], #64\n"
    "  st1 {v8.2d, v9.2d, v10.2d, v11.2d}, [x0], #64\n"
    "  st1 {v12.2d, v13.2d, v14.2d, v15.2d}, [x0], #64\n"
    "  st1 {v16.2d, v17.2d, v18.2d, v19.2d}, [x0], #64\n"
    "  st1 {v20.2d, v21.2d, v22.2d, v23.2d}, [x0], #64\n"
    "  st1 {v24.2d, v25.2d, v26.2d, v27.2d}, [x0], #64\n"
    "  st1 {v28.2d, v29.2d, v30.2d, v31.2d}, [x0], #64\n"
    "  ldp x19, x20, [sp, #16]\n"
    "  ldp x21, x22, [sp, #32]\n"
    "  ldp x23, x24, [sp, #48]\n"
    "  ldp x25, x26, [sp, #64]\n"
    "  ldp x27, x28, [sp, #80]\n"
    "  ldp d8, d9, [sp, #96]\n"
    "  ldp d10, d11, [sp, #112]\n"
    "  ldp d12, d13, [sp, #128]\n"
    "  ldp d14, d15, [sp, #144]\n"
    "  ldp x29, x30, [sp], #176\n"
    "  ret\n");

static u64 rng;
static u64 next(void) { rng ^= rng << 13; rng ^= rng >> 7; rng ^= rng << 17; return rng; }

static const u32 F32[] = { 0x00000000, 0x80000000, 0x3f800000, 0xbf800000, 0x40490fdb, 0x7f800000, 0xff800000,
                           0x7fc00000, 0x00000001, 0x4f000000, 0xcf000001, 0x3eaaaaab, 0x42f6e979, 0x7f7fffff };
static const u64 F64[] = { 0, 0x8000000000000000UL, 0x3ff0000000000000UL, 0xbff0000000000000UL, 0x400921fb54442d18UL,
                           0x7ff0000000000000UL, 0x7ff8000000000000UL, 0x41e0000000000000UL, 0xc3e0000000000001UL, 0x3fd5555555555555UL };

static u64 lanes32(void) {
    u64 a = (next() % 3 == 0) ? (u64)F32[next() % 14] : (u64)(u32)next();
    u64 b = (next() % 3 == 0) ? (u64)F32[next() % 14] : (u64)(u32)next();
    if (next() % 4 == 0) { a = 0x3f800000 + (next() & 0xfffff); b = 0x40000000 + (next() & 0xfffff); }
    return a | b << 32;
}

/* Memory mode: loads and stores work in this buffer. Its contents are a
 * fixed function of the position; after each word the changed words are
 * hashed and put back. */
#define MEMWORDS (160 * 1024 / 8)
static u64 mem[MEMWORDS] __attribute__((aligned(64)));
static u64 pattern(u64 i) { u64 v = (i + 1) * 0x9e3779b97f4a7c15UL; return v ^ v >> 29; }

static void setup(struct state *s, u64 index);
static void setup_mem(struct state *s, u64 index, u32 word) {
    setup(s, index);
    for (int i = 0; i < 29; i++)
        s->x[i] = (u64)mem + 32768 + (next() % 256) * 16 + (next() % 4 == 0 ? next() % 16 : 0);
    /* LDR/STR (register offset, integer or SIMD&FP): a small index. */
    if ((word & 0x3b200c00) == 0x38200800 && ((word >> 16) & 31) < 29)
        s->x[(word >> 16) & 31] = next() % 64 - (next() % 4 == 0 ? 32 : 0);
}

static void setup(struct state *s, u64 index) {
    rng = 0x9e3779b97f4a7c15UL ^ (index * 0x100000001b3UL);
    for (int k = 0; k < 4; k++) next();
    for (int i = 0; i < 29; i++) s->x[i] = (next() % 4 == 0) ? next() % 64 : next();
    for (int i = 0; i < 64; i++) {
        u64 kind = next() % 4;
        s->v[i] = kind == 0 ? lanes32() : kind == 1 ? F64[next() % 10] : kind == 2 ? (next() & 0x00ff00ff00ff00ffUL) : next();
    }
    s->nzcv = (next() % 16) << 28;
}

int cmain(i64 *sp) {
    int argc = (int)sp[0];
    char **argv = (char **)(sp + 1);
    if (argc < 2) { out("usage: oracle <words.bin> [first] [count] [mode: v verbose, m memory]\n"); flush(); return 2; }
    int fd = (int)sys6(56, -100, (i64)argv[1], 0, 0, 0, 0); /* openat */
    static u32 words[1 << 20];
    i64 got = 0, r;
    while ((r = sys6(63, fd, (i64)((u8 *)words + got), sizeof words - got, 0, 0, 0)) > 0) got += r; /* read */
    u64 n = (u64)got / 4;
    u64 first = argc > 2 ? parse(argv[2]) : 0;
    u64 count = argc > 3 ? parse(argv[3]) : n;
    const char *mode = argc > 4 ? argv[4] : "";
    int verbose = 0, memory = 0;
    for (const char *m = mode; *m; m++) { if (*m == 'v') verbose = 1; if (*m == 'm') memory = 1; }
    if (memory) for (u64 k = 0; k < MEMWORDS; k++) mem[k] = pattern(k);
    if (first + count > n) count = n - first;
    /* Code memory: 8 bytes per word, never reused. */
    u32 *code = (u32 *)sys6(222, 0, (i64)(count * 8 + 4096), 7, 0x22, -1, 0); /* mmap RWX */
    static struct state s;
    for (u64 i = 0; i < count; i++) {
        u64 idx = first + i;
        u32 *c = code + 2 * i;
        c[0] = words[idx];
        c[1] = 0xd65f03c0; /* ret */
        __asm__ volatile("dc cvau, %0\n dsb ish\n ic ivau, %0\n dsb ish\n isb" ::"r"(c) : "memory");
        if (memory) setup_mem(&s, idx, words[idx]); else setup(&s, idx);
        run(&s, c);
        u64 mh = 0xcbf29ce484222325UL;
        if (memory) {
            for (u64 k = 0; k < MEMWORDS; k++) {
                if (mem[k] != pattern(k)) {
                    mh ^= k; mh *= 0x100000001b3UL; mh ^= mem[k]; mh *= 0x100000001b3UL;
                    if (verbose) { out("  mem["); hex(k * 8, 6); out("]="); hex(mem[k], 16); out("\n"); }
                    mem[k] = pattern(k);
                }
            }
        }
        hex(idx, 6); out(" "); hex(words[idx], 8); out(" ");
        if (verbose) {
            for (int k = 0; k < 29; k++) { hex(s.x[k], 16); out(k % 4 == 3 ? "\n  " : " "); }
            out("\n  ");
            for (int k = 0; k < 32; k++) { hex(s.v[2 * k + 1], 16); hex(s.v[2 * k], 16); out(k % 2 == 1 ? "\n  " : " "); }
            hex(s.nzcv, 8);
        } else {
            u64 h = mh;
            const u64 *p = (const u64 *)&s;
            for (unsigned k = 0; k < sizeof s / 8; k++) { h ^= p[k]; h *= 0x100000001b3UL; }
            hex(h, 16);
        }
        out("\n");
        flush(); /* per word, so a crash loses nothing */
    }
    return 0;
}

__asm__(".global _start\n_start:\n  mov x0, sp\n  bl cmain\n  mov x8, #94\n  svc #0\n");
