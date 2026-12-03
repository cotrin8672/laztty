fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // Subclass helpers require the named exports in Common Controls v6.
        embed_manifest::embed_manifest(embed_manifest::new_manifest("cotrin8672.laztty"))
            .expect("embed Windows application manifest");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
