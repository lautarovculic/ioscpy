fn main() {
    // Embed an Info.plist so macOS treats the binary as a real app. Without it,
    // a terminal-launched binary can't become key window and the render window
    // never gets keyboard events, Cmd shortcuts especially.
    //
    // Resolved from the *target*, not from cfg(target_os) on this build script:
    // a build script is compiled for the host, so cfg(target_os = "macos") would
    // still be true when cross-compiling to Linux, and it would try to compile the
    // Objective-C shim with the host toolchain.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg=-Wl,-sectcreate,__TEXT,__info_plist,{dir}/Info.plist");
        println!("cargo:rerun-if-changed=Info.plist");

        // build the VideoToolbox H.264 decode shim and link its frameworks. ARC
        // handles the ObjC bits, CoreFoundation memory is freed by hand.
        cc::Build::new()
            .file("src/h264_decoder.m")
            .flag("-fobjc-arc")
            .compile("ioscpy_h264_decoder");
        println!("cargo:rerun-if-changed=src/h264_decoder.m");
        println!("cargo:rustc-link-lib=framework=VideoToolbox");
        println!("cargo:rustc-link-lib=framework=CoreMedia");
        println!("cargo:rustc-link-lib=framework=CoreVideo");
        println!("cargo:rustc-link-lib=framework=CoreFoundation");

        // Metal renderer for the window. Separate from the decoder shim because it
        // is needed only by the on-screen path (not --record, --snapshot, --bench),
        // and it pulls in Metal and QuartzCore.
        cc::Build::new()
            .file("src/metal_view.m")
            .flag("-fobjc-arc")
            .compile("ioscpy_metal_view");
        println!("cargo:rerun-if-changed=src/metal_view.m");
        println!("cargo:rustc-link-lib=framework=Metal");
        println!("cargo:rustc-link-lib=framework=MetalKit");
        println!("cargo:rustc-link-lib=framework=QuartzCore");
        println!("cargo:rustc-link-lib=framework=Cocoa");
    }
}
