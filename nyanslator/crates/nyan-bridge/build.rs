fn main() {
    // Android finds the bridge by its file name; give it the same soname.
    if std::env::var("TARGET").is_ok_and(|t| t.contains("android")) {
        println!("cargo:rustc-cdylib-link-arg=-soname=libnyanslator.so");
    }
}
