fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Use the headers from the same Ghostty build or prebuilt archive as Rust.
    println!("cargo:rerun-if-env-changed=LAZTTY_GHOSTTY_ABI_INCLUDE");
    if let Ok(include) = std::env::var("LAZTTY_GHOSTTY_ABI_INCLUDE") {
        println!("cargo:rustc-env=LAZTTY_GHOSTTY_ABI_INCLUDE={include}");
    }
    println!(
        "cargo:rustc-env=LAZTTY_GHOSTTY_ABI_TARGET={}",
        std::env::var("TARGET").unwrap(),
    );
}
