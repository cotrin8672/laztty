fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Use the headers from the same Ghostty build or prebuilt archive as Rust.
    if let Ok(include) = std::env::var("DEP_GHOSTTY_VT_INCLUDE") {
        println!("cargo:rustc-env=LAZTTY_GHOSTTY_ABI_INCLUDE={include}");
    }
    println!(
        "cargo:rustc-env=LAZTTY_GHOSTTY_ABI_TARGET={}",
        std::env::var("TARGET").unwrap(),
    );
}
