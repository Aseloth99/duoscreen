fn main() {
    // (Windows' libraries from its own folder, never from beside the exe: the other half is app_kit::libraries)
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    tauri_build::build()
}
