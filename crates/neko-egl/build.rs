//! Every ANGLE EGL entry point this library does not implement itself gets a
//! stub that jumps to the same function of ANGLE's own libEGL, renamed
//! libEGL_angle.dll. The addresses are looked up on the first call of any
//! stub (`forward::resolve`). Module-definition forwarders would be simpler,
//! but link.exe drops them next to the module definition rustc passes for a
//! cdylib; a raw-dylib import of the same name binds to the stub itself.
const OWN: &[&str] = &[
    "eglGetProcAddress",
    "eglCreateSyncKHR",
    "eglClientWaitSyncKHR",
    "eglWaitSyncKHR",
    "eglGetSyncAttribKHR",
    "eglDestroySyncKHR",
    "eglCreateWindowSurface",
    "eglCreatePlatformWindowSurface",
    "eglCreatePlatformWindowSurfaceEXT",
    "eglSwapBuffers",
];

fn main() {
    println!("cargo:rerun-if-changed=angle-exports.txt");
    let list = std::fs::read_to_string("angle-exports.txt").expect("angle-exports.txt");
    let names: Vec<&str> = list.split_whitespace().filter(|n| !OWN.contains(n)).collect();
    let mut out = String::new();
    out.push_str(&format!("pub const COUNT: usize = {};\n", names.len()));
    out.push_str("pub static NAMES: [&core::ffi::CStr; COUNT] = [\n");
    for n in &names {
        out.push_str(&format!("    c\"{n}\",\n"));
    }
    out.push_str("];\n");
    for (i, n) in names.iter().enumerate() {
        out.push_str(&format!(
            "#[unsafe(naked)]\n#[unsafe(no_mangle)]\npub unsafe extern \"system\" fn {n}() {{\n    core::arch::naked_asm!(\n        \"lea r11, [rip + {{slots}}]\",\n        \"mov rax, qword ptr [r11 + {off}]\",\n        \"test rax, rax\",\n        \"jz 2f\",\n        \"jmp rax\",\n        \"2:\",\n        \"mov r10d, {i}\",\n        \"jmp {{slow}}\",\n        slots = sym SLOTS,\n        slow = sym slow,\n    )\n}}\n",
            off = 8 * i
        ));
    }
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("forward.rs");
    std::fs::write(path, out).unwrap();
}
