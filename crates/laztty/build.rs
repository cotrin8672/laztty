fn main() {
    if cfg!(any(not(feature = "server"), feature = "server-bin")) {
        // src/session_pipe/build.rs rejects fixture trust without debug assertions at compile time.
        println!("cargo:rerun-if-env-changed=LAZTTY_SPLIT_FIXTURE_PUBLIC_KEY");
    }
    #[cfg(feature = "client")]
    embed_resources();
}

#[cfg(feature = "client")]
fn embed_resources() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // Subclass helpers require the named exports in Common Controls v6.
        // PowerShell waits for a console executable even with redirected stdout.
        // Windows 11 24H2+ can also avoid allocating a console for Explorer launches.
        // embed-manifest 1.5 does not expose consoleAllocationPolicy yet.
        let mut manifest = embed_manifest::new_manifest("cotrin8672.laztty").to_string();
        let end = manifest
            .find("</asmv3:windowsSettings>")
            .expect("Windows settings");
        let policy = r#"<consoleAllocationPolicy xmlns="http://schemas.microsoft.com/SMI/2024/WindowsSettings">detached</consoleAllocationPolicy>"#;
        manifest.insert_str(end, policy);
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        // The split signature authenticates the client image. Bind the exact
        // sidecar inventory to that image, never to an installed JSON file.
        println!("cargo:rerun-if-env-changed=LAZTTY_CEF_MANIFEST");
        let mut inventory = Vec::new();
        if let Some(path) = std::env::var_os("LAZTTY_CEF_MANIFEST") {
            println!("cargo:rerun-if-changed={}", path.display());
            inventory = std::fs::read(path).expect("read CEF package inventory");
            assert!(!inventory.is_empty(), "empty CEF package inventory");
        }
        std::fs::write(out.join("cef.json"), inventory).expect("embed CEF inventory");
        std::fs::write(out.join("laztty.manifest"), manifest)
            .expect("write Windows application manifest");
        // Resource embedding also works with SDKs whose manifest validator
        // predates consoleAllocationPolicy.
        // The library's Windows test harness needs the same v6 imports.
        embed_resource::compile_for_everything("laztty.rc", embed_resource::NONE)
            .manifest_required()
            .expect("embed Windows application icon and manifest");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=laztty.rc");
    println!("cargo:rerun-if-changed=assets/laztty.ico");
}
