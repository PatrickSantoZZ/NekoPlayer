/*
 * Nyanslator call benchmark: a freestanding ARM64 Linux program (no libc)
 * whose time goes into calls and returns, like il2cpp code: recursion,
 * small functions called with BL, and "virtual" calls through function
 * pointers (BLR). Prints a checksum and the time of each part in ms.
 *
 *   callbench
 *
 * Build (ARM64 and the native x86-64 ceiling):
 *   clang --target=aarch64-linux-gnu -O2 -static -nostdlib -ffreestanding
 *         -fno-stack-protector -mgeneral-regs-only -fuse-ld=lld
 *         -fno-inline-functions -fno-optimize-sibling-calls
 *         -o callbench callbench.c
 *   (and --target=x86_64-linux-gnu -o callbench-x86)
 */

typedef unsigned long u64;
typedef long i64;

#if defined(__x86_64__)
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
static u64 now_ms(void) {
    struct { i64 sec, nsec; } t;
    sys3(113 /* clock_gettime */, 1 /* CLOCK_MONOTONIC */, (i64)&t, 0);
    return (u64)t.sec * 1000 + (u64)t.nsec / 1000000;
}

/* 1: recursion */
__attribute__((noinline)) static u64 fib(u64 n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }

/* 2: small functions, like property getters and helpers */
struct obj { u64 a, b; struct obj *next; };
__attribute__((noinline)) static u64 get_a(struct obj *o) { return o->a; }
__attribute__((noinline)) static u64 get_b(struct obj *o) { return o->b; }
__attribute__((noinline)) static u64 mix(u64 x, u64 y) { return (x ^ (y >> 3)) * 0x9e3779b97f4a7c15UL; }
__attribute__((noinline)) static struct obj *next_of(struct obj *o) { return o->next; }

/* 3: virtual calls through a table, like il2cpp's vtables */
typedef u64 (*method)(struct obj *, u64);
__attribute__((noinline)) static u64 m0(struct obj *o, u64 x) { return x + o->a; }
__attribute__((noinline)) static u64 m1(struct obj *o, u64 x) { return x ^ o->b; }
__attribute__((noinline)) static u64 m2(struct obj *o, u64 x) { return x * 3 + 1; }
__attribute__((noinline)) static u64 m3(struct obj *o, u64 x) { return (x << 1) | (o->a & 1); }
static method vtable[4] = {m0, m1, m2, m3};

static struct obj objs[64];

/* 4: one helper called from many places (each returns somewhere else) */
#define C8(x) x x x x x x x x
__attribute__((noinline)) static u64 many_sites(struct obj *o, u64 s) {
    C8(C8(s = mix(s, get_a(o));))
    return s;
}

int cmain(i64 *sp) {
    (void)sp;
    for (int i = 0; i < 64; i++) {
        objs[i].a = (u64)i * 7 + 1;
        objs[i].b = (u64)i * 13 + 5;
        objs[i].next = &objs[(i * 17 + 3) & 63];
    }
    u64 sum = 0, t[5];
    t[0] = now_ms();
    sum += fib(30);
    t[1] = now_ms();
    struct obj *o = &objs[0];
    for (int i = 0; i < 20000000; i++) {
        sum = mix(sum, get_a(o) + get_b(o));
        o = next_of(o);
    }
    t[2] = now_ms();
    o = &objs[0];
    for (int i = 0; i < 20000000; i++) {
        sum = vtable[(sum >> 7) & 3](o, sum);
        o = o->next;
    }
    t[3] = now_ms();
    o = &objs[0];
    for (int i = 0; i < 300000; i++) {
        sum = many_sites(o, sum);
        o = o->next;
    }
    t[4] = now_ms();
    out("callbench "); hex(sum);
    out(" ms "); dec((i64)(t[4] - t[0]));
    out(" recursion="); dec((i64)(t[1] - t[0]));
    out(" small="); dec((i64)(t[2] - t[1]));
    out(" virtual="); dec((i64)(t[3] - t[2]));
    out(" sites="); dec((i64)(t[4] - t[3]));
    out("\n");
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
