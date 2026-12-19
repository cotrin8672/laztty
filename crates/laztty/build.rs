fn main() {
    if cfg!(any(not(feature = "server"), feature = "server-bin")) {
        const FIXTURE: &str = "LAZTTY_SPLIT_FIXTURE_PUBLIC_KEY";
        println!("cargo:rerun-if-env-changed={FIXTURE}");
        assert!(
            std::env::var_os(FIXTURE).is_none()
                || std::env::var("PROFILE").as_deref() == Ok("debug"),
            "fixture trust requires the debug profile"
        );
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
