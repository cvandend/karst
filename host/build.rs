// On a Mac the parts of karstd that talk to macOS are Objective-C (src/bin/karstd/mac/native.m).
fn main() {
    println!("cargo:rerun-if-changed=src/bin/karstd/mac/native.m");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    cc::Build::new().file("src/bin/karstd/mac/native.m").flag("-fobjc-arc").flag("-Wno-deprecated-declarations").flag("-Wno-unused-parameter").compile("karstnative");
    for framework in ["AppKit", "ApplicationServices", "Carbon", "CoreMedia", "CoreVideo", "CoreGraphics", "CoreImage", "Foundation", "IOKit", "QuartzCore", "ScreenCaptureKit", "VideoToolbox"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
