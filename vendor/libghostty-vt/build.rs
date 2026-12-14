fn main() {
    // Rust's own `env!` macro doesn't support fallbacks, so we need
    // to do this in the build script instead
    println!("cargo:rerun-if-env-changed=LIBGHOSTTY_BOOK_URL");
    let url = std::env::var("LIBGHOSTTY_BOOK_URL")
        .unwrap_or_else(|_| "https://rust.libghostty.com".into());
    println!("cargo:rustc-env=BOOK_URL={url}");

    println!("cargo:rustc-check-cfg=cfg(ghostty_text_sizing)");
    println!("cargo:rerun-if-env-changed=DEP_GHOSTTY_VT_INCLUDE");
    // The Windows pkg-config implementation can resolve the static archive
    // without returning an include path. CI also exports its verified headers.
    println!("cargo:rerun-if-env-changed=LAZTTY_GHOSTTY_ABI_INCLUDE");
    let metadata = std::env::var_os("DEP_GHOSTTY_VT_INCLUDE").unwrap_or_default();
    let explicit = std::env::var_os("LAZTTY_GHOSTTY_ABI_INCLUDE");
    let paths = std::env::split_paths(&metadata).chain(explicit.map(std::path::PathBuf::from));
    if let Some(header) = paths
        .map(|path| path.join("ghostty/vt/grid_ref.h"))
        .find(|path| path.is_file())
    {
        println!("cargo:rerun-if-changed={}", header.display());
        if std::fs::read_to_string(&header)
            .is_ok_and(|header| header.contains("ghostty_grid_ref_sized_text("))
        {
            println!("cargo:rustc-cfg=ghostty_text_sizing");
        }
    }
}
