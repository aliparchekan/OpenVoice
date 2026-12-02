fn main() {
    cc::Build::new()
        .file("src/capture.m")
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .compile("capture");
    for framework in ["AppKit", "ApplicationServices", "AVFoundation"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
    println!("cargo:rerun-if-changed=src/capture.m");
    tauri_build::build()
}
