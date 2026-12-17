fn main() {
    // tauri-build compiles icons/icon.ico into the executable, but does not ask Cargo to
    // run this script again when that file changes: an existing build folder would keep
    // the previous icon.
    println!("cargo:rerun-if-changed=icons/icon.ico");
    tauri_build::build()
}
