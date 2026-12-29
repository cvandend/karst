// On a Mac the parts of karstd that talk to macOS are Objective-C (src/bin/karstd/mac/native.m).
fn main() {
    println!("cargo:rerun-if-changed=src/bin/karstd/mac/native.m");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    // The tray's Services window uses the buttons and fields of today's Windows, not those of 1995.
    if os == "windows" && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=karst-tray=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=karst-tray=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
    }
    if os != "macos" {
        return;
    }
    cc::Build::new().file("src/bin/karstd/mac/native.m").flag("-fobjc-arc").flag("-Wno-deprecated-declarations").flag("-Wno-unused-parameter").compile("karstnative");
    for framework in ["AppKit", "ApplicationServices", "Carbon", "CoreMedia", "CoreVideo", "CoreGraphics", "CoreImage", "Foundation", "IOKit", "QuartzCore", "ScreenCaptureKit", "VideoToolbox"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
