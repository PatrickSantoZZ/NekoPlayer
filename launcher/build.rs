fn main() {
    // Android finds the activity's code by this file name.
    if std::env::var("TARGET").is_ok_and(|t| t.contains("android")) {
        println!("cargo:rustc-cdylib-link-arg=-soname=libnekolauncher.so");
    }
}
