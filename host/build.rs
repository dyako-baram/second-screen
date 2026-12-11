fn main() {
    println!("cargo:rerun-if-changed=src/macos_capture.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    cc::Build::new()
        .file("src/macos_capture.m")
        .flag("-fobjc-arc")
        .compile("secondscreen_macos_capture");

    for framework in [
        "AppKit",
        "CoreGraphics",
        "ScreenCaptureKit",
        "VideoToolbox",
        "CoreMedia",
        "CoreVideo",
        "Foundation",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
