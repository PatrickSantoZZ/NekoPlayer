/* libunwind stand-in for libnyanslator.so: the bridge is built with
 * panic=abort, so nothing unwinds; std only links these for backtraces. */
typedef unsigned long uintptr_t;
extern void abort(void);
int _Unwind_Backtrace(void *trace, void *arg) { (void)trace; (void)arg; return 5; /* _URC_END_OF_STACK */ }
uintptr_t _Unwind_GetIP(void *c) { (void)c; return 0; }
uintptr_t _Unwind_GetIPInfo(void *c, int *before) { (void)c; *before = 0; return 0; }
uintptr_t _Unwind_GetCFA(void *c) { (void)c; return 0; }
uintptr_t _Unwind_GetLanguageSpecificData(void *c) { (void)c; return 0; }
uintptr_t _Unwind_GetRegionStart(void *c) { (void)c; return 0; }
uintptr_t _Unwind_GetTextRelBase(void *c) { (void)c; return 0; }
uintptr_t _Unwind_GetDataRelBase(void *c) { (void)c; return 0; }
void *_Unwind_FindEnclosingFunction(void *pc) { (void)pc; return 0; }
void _Unwind_SetGR(void *c, int i, uintptr_t v) { (void)c; (void)i; (void)v; }
void _Unwind_SetIP(void *c, uintptr_t v) { (void)c; (void)v; }
int _Unwind_RaiseException(void *e) { (void)e; abort(); return 0; }
void _Unwind_Resume(void *e) { (void)e; abort(); }
void _Unwind_DeleteException(void *e) { (void)e; }
