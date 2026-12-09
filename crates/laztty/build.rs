fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // Subclass helpers require the named exports in Common Controls v6.
        embed_manifest::embed_manifest(embed_manifest::new_manifest("cotrin8672.laztty"))
            .expect("embed Windows application manifest");
        embed_resource::compile_for("laztty.rc", ["laztty"], embed_resource::NONE)
            .manifest_required()
            .expect("embed Windows application icon");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=laztty.rc");
    println!("cargo:rerun-if-changed=assets/laztty.ico");
}
