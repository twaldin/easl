fn main() {
    println!("cargo:rerun-if-changed=src/native.m");
    cc::Build::new()
        .file("src/native.m")
        .flag("-fobjc-arc")
        .compile("scene_native");
    for framework in ["AppKit", "CoreGraphics", "QuartzCore", "Metal"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
