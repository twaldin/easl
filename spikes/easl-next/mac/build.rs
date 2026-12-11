fn main() {
    println!("cargo:rerun-if-changed=src/web.m");
    cc::Build::new()
        .file("src/web.m")
        .flag("-fobjc-arc")
        .compile("spike_web");
    for framework in ["AppKit", "CoreGraphics", "QuartzCore", "WebKit"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
