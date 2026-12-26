/*
 * Nyanslator self-test: a freestanding ARM64 Linux program (no libc).
 * Prints one line per check; its output under Nyanslator must match the
 * output under Google's translator (or a real ARM64 device) byte for byte.
 *
 *   selftest          the checks
 *   selftest bench    a CPU-heavy loop, with its time in ms
 *
 * Build (integer instructions only for now):
 *   clang --target=aarch64-linux-gnu -O2 -static -nostdlib -ffreestanding
 *         -fno-stack-protector -mgeneral-regs-only -fuse-ld=lld
 *         -o selftest selftest.c
 */

typedef unsigned long u64;
typedef long i64;
typedef unsigned int u32;
typedef unsigned char u8;

#if defined(__x86_64__)
/* Native x86-64 build of the same program: the ceiling for any translator. */
static i64 sys3(i64 n, i64 a, i64 b, i64 c) {
    if (n == 64) n = 1;        /* write */
    else if (n == 113) n = 228; /* clock_gettime */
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

void *memset(void *d, int c, unsigned long n) {
    u8 *p = d;
    while (n--) *p++ = (u8)c;
    return d;
}
void *memcpy(void *d, const void *s, unsigned long n) {
    u8 *p = d;
    const u8 *q = s;
    while (n--) *p++ = *q++;
    return d;
}

static unsigned long slen(const char *s) { unsigned long n = 0; while (s[n]) n++; return n; }
static void out(const char *s) { sys3(64 /* write */, 1, (i64)s, slen(s)); }
static void hex(u64 v) {
    char b[19] = "0x";
    for (int i = 0; i < 16; i++) b[2 + i] = "0123456789abcdef"[(v >> (60 - 4 * i)) & 15];
    b[18] = 0;
    out(b);
}
static void dec(i64 v) {
    char b[24]; int i = 23; b[i] = 0;
    int neg = v < 0; u64 u = neg ? -(u64)v : (u64)v;
    do { b[--i] = '0' + u % 10; u /= 10; } while (u);
    if (neg) b[--i] = '-';
    out(b + i);
}
static int quiet;
static u64 now_ms(void);
static u64 spent[10];
static u64 mark;
static void lap(int i) { if (!quiet) return; u64 t = now_ms(); spent[i] += t - mark; mark = t; }
static void line(const char *name, u64 v) { if (quiet) return; out(name); out(" "); hex(v); out("\n"); }

static u64 rng_state = 0x9e3779b97f4a7c15UL;
static u64 rng(void) {
    rng_state ^= rng_state << 13;
    rng_state ^= rng_state >> 7;
    rng_state ^= rng_state << 17;
    return rng_state;
}

static u32 crc32(const u8 *p, unsigned long n) {
    u32 c = 0xffffffffu;
    while (n--) {
        c ^= *p++;
        for (int k = 0; k < 8; k++) c = (c >> 1) ^ (0xedb88320u & -(c & 1));
    }
    return ~c;
}

static void quicksort(i64 *a, i64 lo, i64 hi) {
    while (lo < hi) {
        i64 p = a[(lo + hi) / 2], i = lo, j = hi;
        while (i <= j) {
            while (a[i] < p) i++;
            while (a[j] > p) j--;
            if (i <= j) { i64 t = a[i]; a[i] = a[j]; a[j] = t; i++; j--; }
        }
        if (j - lo < hi - i) { quicksort(a, lo, j); lo = i; }
        else { quicksort(a, i, hi); hi = j; }
    }
}

struct item { int id; short kind; char tag; i64 value; };

static u8 sieve[200000];
static i64 arr[20000];
static u8 buf[65536];

static u64 checks(void) {
    u64 all = 0;
    mark = now_ms();
    /* 1: plain loop */
    u64 s = 0;
    for (u64 i = 1; i <= 1000000; i++) s += i * i;
    lap(0);
    line("sum_squares", s); all ^= s;
    /* 2: fibonacci, 64-bit wrap */
    u64 a = 0, b = 1;
    for (int i = 0; i < 200; i++) { u64 t = a + b; a = b; b = t; }
    lap(1);
    line("fib200_wrapped", a); all ^= a;
    /* 3: primes below 200000 */
    u64 count = 0;
    for (int i = 2; i < 200000; i++) {
        if (!sieve[i]) { count++; for (int j = i * 2; j < 200000; j += i) sieve[j] = 1; }
    }
    lap(2);
    line("primes", count); all ^= count;
    /* 4: crc32 of pseudo-random bytes */
    for (int i = 0; i < 65536; i++) buf[i] = (u8)rng();
    u64 c = crc32(buf, sizeof buf);
    lap(3);
    line("crc32", c); all ^= c;
    /* 5: sort */
    for (int i = 0; i < 20000; i++) arr[i] = (i64)(rng() % 2000001) - 1000000;
    quicksort(arr, 0, 19999);
    u64 sorted = 1, h = 0;
    for (int i = 0; i < 20000; i++) { if (i && arr[i - 1] > arr[i]) sorted = 0; h = h * 31 + (u64)arr[i]; }
    lap(4);
    line("sort_ok", sorted); line("sort_hash", h); all ^= h + sorted;
    /* 6: 128-bit products, division and modulo, signed and unsigned */
    u64 m = 0;
    for (int i = 0; i < 1000; i++) {
        u64 x = rng(), y = rng() | 1;
        unsigned __int128 p = (unsigned __int128)x * y;
        __int128 sp = (__int128)(i64)x * (i64)y;
        m += (u64)(p >> 64) ^ (u64)(sp >> 64);
        m += x / y + x % (y >> 32 | 1) + (u64)((i64)x / (i64)(y | 3)) + (u32)x / ((u32)y | 1);
        m ^= (u64)((int)x % ((int)y | 1));
    }
    lap(5);
    line("muldiv", m); all ^= m;
    /* 7: bit operations */
    u64 bits = 0;
    for (int i = 0; i < 1000; i++) {
        u64 x = rng() >> (i & 31);
        bits += __builtin_clzl(x | 1) + __builtin_ctzl(x | (1UL << 63)) + __builtin_popcountl(x);
        bits ^= __builtin_bswap64(x) + __builtin_bswap32((u32)x) + __builtin_bitreverse64(x);
        bits += (x << (i & 63)) | (x >> ((64 - i) & 63));
        bits += (u64)((i64)x >> (i & 63)) + (u64)(int)((int)x >> (i & 31));
    }
    lap(6);
    line("bits", bits); all ^= bits;
    /* 8: narrow loads/stores and sign extension through a struct array */
    struct item items[64];
    for (int i = 0; i < 64; i++) {
        items[i].id = i * 1000 - 30000;
        items[i].kind = (short)(i * 1234);
        items[i].tag = (char)(i * 7 - 100);
        items[i].value = (i64)rng();
    }
    i64 st = 0;
    for (int i = 0; i < 64; i++) st += items[i].id + items[i].kind + items[i].tag + (items[i].value >> 40);
    lap(7);
    line("struct", (u64)st); all ^= (u64)st;
    /* 9: conditional selects and compares */
    i64 cs = 0;
    for (int i = -500; i < 500; i++) {
        i64 v = (i64)rng() % 1000;
        cs += v > i ? v : i;
        cs += (v & 1) ? -v : v + 1;
        cs += (i < 0 && v > 0) || (i > 100 && v < -100);
    }
    lap(8);
    line("select", (u64)cs); all ^= (u64)cs;
    return all;
}

static u64 now_ms(void) {
    struct { i64 sec, nsec; } t;
    sys3(113 /* clock_gettime */, 1 /* CLOCK_MONOTONIC */, (i64)&t, 0);
    return (u64)t.sec * 1000 + (u64)t.nsec / 1000000;
}

static int streq(const char *a, const char *b) {
    while (*a && *a == *b) { a++; b++; }
    return *a == *b;
}

int cmain(i64 *sp) {
    int argc = (int)sp[0];
    char **argv = (char **)(sp + 1);
    if (argc > 1 && streq(argv[1], "bench")) {
        quiet = 1;
        u64 t0 = now_ms(), r = 0;
        for (int round = 0; round < 200; round++) {
            memset(sieve, 0, sizeof sieve);
            rng_state = 0x9e3779b97f4a7c15UL + round;
            r ^= checks();
        }
        u64 t1 = now_ms();
        out("bench "); hex(r); out(" ms "); dec((i64)(t1 - t0));
        static const char *names[9] = {"loop", "fib", "primes", "crc", "sort", "muldiv", "bits", "struct", "select"};
        for (int i = 0; i < 9; i++) { out(" "); out(names[i]); out("="); dec((i64)spent[i]); }
        out("\n");
        return 0;
    }
    out("nyanslator selftest\n");
    u64 all = checks();
    line("all", all);
    return 0;
}

#if defined(__x86_64__)
__asm__(".global _start\n"
        "_start:\n"
        "  mov %rsp, %rdi\n"
        "  and $-16, %rsp\n"
        "  call cmain\n"
        "  mov %eax, %edi\n"
        "  mov $231, %eax\n"
        "  syscall\n");
#else
__asm__(".global _start\n"
        "_start:\n"
        "  mov x0, sp\n"
        "  bl cmain\n"
        "  mov x8, #94\n" /* exit_group */
        "  svc #0\n");
#endif
