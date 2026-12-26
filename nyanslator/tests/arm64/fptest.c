/*
 * Nyanslator floating-point test: a freestanding ARM64 Linux program.
 * Prints bit patterns of scalar float/double results, including the edge
 * cases where A64 and x86 differ (NaN propagation, default NaN, signed
 * zeros in min/max, saturating conversions). Its output under Nyanslator
 * must match Google's translator byte for byte.
 *
 *   fptest          the checks
 *   fptest bench    a float-heavy loop with its time in ms
 *
 * Build: clang --target=aarch64-linux-gnu -O2 -static -nostdlib -ffreestanding
 *        -fno-stack-protector -fno-math-errno -ffp-contract=off -fuse-ld=lld
 *        -o fptest fptest.c
 */

typedef unsigned long u64;
typedef long i64;
typedef unsigned int u32;
typedef int i32;
typedef unsigned char u8;

#if defined(__x86_64__)
static i64 sys3(i64 n, i64 a, i64 b, i64 c) {
    if (n == 64) n = 1;
    else if (n == 113) n = 228;
    i64 r;
    __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c) : "rcx", "r11", "memory");
    return r;
}
#else
static i64 sys3(i64 n, i64 a, i64 b, i64 c) {
    register i64 x8 __asm__("x8") = n;
    register i64 x0 __asm__("x0") = a;
    register i64 x1 __asm__("x1") = b;
    register i64 x2 __asm__("x2") = c;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory");
    return x0;
}
#endif

void *memset(void *d, int c, unsigned long n) { u8 *p = d; while (n--) *p++ = (u8)c; return d; }
void *memcpy(void *d, const void *s, unsigned long n) { u8 *p = d; const u8 *q = s; while (n--) *p++ = *q++; return d; }

static unsigned long slen(const char *s) { unsigned long n = 0; while (s[n]) n++; return n; }
static void out(const char *s) { sys3(64, 1, (i64)s, slen(s)); }
static void hex(u64 v, int digits) {
    char b[19] = "0x";
    for (int i = 0; i < digits; i++) b[2 + i] = "0123456789abcdef"[(v >> (4 * (digits - 1 - i))) & 15];
    b[2 + digits] = 0;
    out(b);
}
static void dec(i64 v) {
    char b[24]; int i = 23; b[i] = 0;
    int neg = v < 0; u64 u = neg ? -(u64)v : (u64)v;
    do { b[--i] = '0' + u % 10; u /= 10; } while (u);
    if (neg) b[--i] = '-';
    out(b + i);
}

static u32 fbits(float f) { union { float f; u32 u; } x = { .f = f }; return x.u; }
static u64 dbits(double d) { union { double d; u64 u; } x = { .d = d }; return x.u; }
static float fval(u32 u) { union { u32 u; float f; } x = { .u = u }; return x.f; }
static double dval(u64 u) { union { u64 u; double d; } x = { .u = u }; return x.d; }

/* Operands chosen to hit the edges: zeros, infinities, NaNs (quiet and
 * signalling, with payloads), denormals, huge and tiny values. */
static const u32 F[] = {
    0x00000000, 0x80000000, 0x3f800000, 0xbf800000, 0x40490fdb, 0x7f800000, 0xff800000,
    0x7fc00000, 0x7fc12345, 0xffc00001, 0x7f812345, 0x00000001, 0x807fffff, 0x7f7fffff,
    0x4f000000, 0xcf000001, 0x5f800000, 0x3eaaaaab, 0x42f6e979, 0xc2f6e979,
};
static const u64 D[] = {
    0x0000000000000000, 0x8000000000000000, 0x3ff0000000000000, 0xbff0000000000000,
    0x400921fb54442d18, 0x7ff0000000000000, 0xfff0000000000000, 0x7ff8000000000000,
    0x7ff8000012345678, 0xfff8000000000001, 0x7ff0000012345678, 0x0000000000000001,
    0x41e0000000000000, 0xc1e0000000200000, 0x43e0000000000000, 0xc3e0000000000001,
    0x3fd5555555555555, 0x405edd2f1a9fbe77, 0xc05edd2f1a9fbe77, 0x7fefffffffffffff,
};
#define NF (sizeof F / sizeof F[0])
#define ND (sizeof D / sizeof D[0])

static u64 acc;
static int trace;
static void mixl(const char *what, u64 v) {
    acc = (acc ^ v) * 0x100000001b3UL;
    if (trace) { out(what); out(" = "); hex(v, 16); out("\n"); }
}
#define mix(e) mixl(#e, (u64)(e))

/* volatile keeps the compiler from folding the operations away */
static volatile float vf[NF];
static volatile double vd[ND];

static void checks(int verbose) {
    acc = 0xcbf29ce484222325UL;
    for (unsigned i = 0; i < NF; i++) vf[i] = fval(F[i]);
    for (unsigned i = 0; i < ND; i++) vd[i] = dval(D[i]);
    for (unsigned i = 0; i < NF; i++) {
        for (unsigned j = 0; j < NF; j++) {
            float a = vf[i], b = vf[j];
            mix(fbits(a + b)); mix(fbits(a - b)); mix(fbits(a * b)); mix(fbits(a / b));
            mix(fbits(__builtin_fmaxf(a, b))); mix(fbits(__builtin_fminf(a, b)));
            mix(fbits(a > b ? a : b)); mix(a < b); mix(a == b); mix(a >= b); mix(a != b);
        }
        float a = vf[i];
        mix(fbits(__builtin_sqrtf(a))); mix(fbits(-a)); mix(fbits(__builtin_fabsf(a)));
        mix(fbits(__builtin_floorf(a))); mix(fbits(__builtin_ceilf(a))); mix(fbits(__builtin_truncf(a)));
        mix(fbits(__builtin_roundf(a))); mix(fbits(__builtin_rintf(a)));
        mix((u64)(i32)a); mix((u64)(u32)a); mix((u64)(i64)a); mix((u64)a);
        mix(dbits((double)a));
        if (verbose) { out("f "); hex(F[i], 8); out(" "); hex(acc, 16); out("\n"); }
    }
    for (unsigned i = 0; i < ND; i++) {
        for (unsigned j = 0; j < ND; j++) {
            double a = vd[i], b = vd[j];
            mix(dbits(a + b)); mix(dbits(a - b)); mix(dbits(a * b)); mix(dbits(a / b));
            mix(dbits(__builtin_fmax(a, b))); mix(dbits(__builtin_fmin(a, b)));
            mix(a < b); mix(a == b); mix(a <= b);
        }
        double a = vd[i];
        mix(dbits(__builtin_sqrt(a))); mix(dbits(__builtin_floor(a))); mix(dbits(__builtin_ceil(a)));
        mix(dbits(__builtin_round(a))); mix(dbits(__builtin_trunc(a)));
        mix((u64)(i32)a); mix((u64)(u32)a); mix((u64)(i64)a); mix((u64)a);
        mix(fbits((float)a));
        if (verbose) { out("d "); hex(D[i], 16); out(" "); hex(acc, 16); out("\n"); }
    }
    /* integer to float, including values that round */
    for (i64 v = -5; v < 5; v++) {
        i64 big = v * 0x123456789abcdefL + v;
        mix(fbits((float)big)); mix(dbits((double)big)); mix(fbits((float)(u64)big)); mix(dbits((double)(u64)big));
        mix(fbits((float)(i32)big)); mix(dbits((double)(u32)big));
    }
    if (verbose) { out("all "); hex(acc, 16); out("\n"); }
}

static u64 now_ms(void) {
    struct { i64 sec, nsec; } t;
    sys3(113, 1, (i64)&t, 0);
    return (u64)t.sec * 1000 + (u64)t.nsec / 1000000;
}

/* A float-heavy loop of the kind games run: vectors, matrices, distances. */
static float bench_work(int n) {
    float m[16], v[4] = { 1, 2, 3, 1 }, sum = 0;
    for (int i = 0; i < 16; i++) m[i] = (float)(i % 5) * 0.25f + 0.5f;
    for (int k = 0; k < n; k++) {
        float r[4];
        for (int i = 0; i < 4; i++)
            r[i] = m[i * 4] * v[0] + m[i * 4 + 1] * v[1] + m[i * 4 + 2] * v[2] + m[i * 4 + 3] * v[3];
        float len = __builtin_sqrtf(r[0] * r[0] + r[1] * r[1] + r[2] * r[2]);
        float inv = len > 0.0001f ? 1.0f / len : 0.0f;
        v[0] = r[0] * inv; v[1] = r[1] * inv; v[2] = r[2] * inv;
        sum += len > 2.0f ? len - 2.0f : 2.0f - len;
        if ((k & 1023) == 0) m[k % 16] += 0.001f;
    }
    return sum;
}

static int streq(const char *a, const char *b) { while (*a && *a == *b) { a++; b++; } return *a == *b; }

int cmain(i64 *sp) {
    int argc = (int)sp[0];
    char **argv = (char **)(sp + 1);
    if (argc > 1 && streq(argv[1], "bench")) {
        u64 t0 = now_ms();
        float s = bench_work(20000000);
        u64 t1 = now_ms();
        out("fpbench "); hex(fbits(s), 8); out(" ms "); dec((i64)(t1 - t0)); out("\n");
        return 0;
    }
    out("nyanslator fptest\n");
    trace = argc > 1 && streq(argv[1], "trace");
    checks(1);
    return 0;
}

#if defined(__x86_64__)
__asm__(".global _start\n_start:\n  mov %rsp, %rdi\n  and $-16, %rsp\n  call cmain\n  mov %eax, %edi\n  mov $231, %eax\n  syscall\n");
#else
__asm__(".global _start\n_start:\n  mov x0, sp\n  bl cmain\n  mov x8, #94\n  svc #0\n");
#endif
