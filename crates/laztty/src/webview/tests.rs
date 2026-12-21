use super::messages::MAX_EVENT;
use super::*;
use messages::decode_shortcut_message;

#[test]
fn shortcut_message_origin_matches_local_navigation() {
    let origin = Url::parse("https://page.laztty.invalid/form.html")
        .unwrap()
        .origin();
    assert!(allows_local_page(
        "https://page.laztty.invalid/form.html#result",
        &origin
    ));
    assert!(!allows_local_page(
        "https://page.laztty.invalid@other.invalid/form.html",
        &origin
    ));
    assert!(!allows_local_page(
        "blob:https://page.laztty.invalid/result",
        &origin
    ));
}

#[test]
fn shortcut_message_decodes_japanese_json() {
    let json: Vec<u16> = r#"{"message":"日本語🗾"}"#.encode_utf16().collect();
    assert_eq!(
        decode_shortcut_message(&json).unwrap(),
        serde_json::json!({"message": "日本語🗾"})
    );
}

#[test]
fn shortcut_message_rejects_invalid_json_and_oversized_utf8() {
    let invalid: Vec<u16> = "not JSON".encode_utf16().collect();
    assert!(decode_shortcut_message(&invalid).is_err());

    let oversized = format!("\"{}\"", "字".repeat(MAX_EVENT / 3 + 1));
    let oversized: Vec<u16> = oversized.encode_utf16().collect();
    assert!(oversized.len() < MAX_EVENT);
    assert!(decode_shortcut_message(&oversized).is_err());
}

#[test]
fn local_page_url_escapes_the_file_name_as_one_segment() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("入力 #100%.HTML");
    std::fs::write(&file, "<!doctype html>").unwrap();
    let page = Page::new(&file).unwrap();
    assert_eq!(page.directory(), folder.path());
    assert_eq!(
        page.url("page.laztty.invalid").unwrap().as_str(),
        "https://page.laztty.invalid/%E5%85%A5%E5%8A%9B%20%23100%25.HTML"
    );
}

#[test]
fn local_directory_mapping_keeps_parent_assets_reachable_from_a_nested_entry() {
    let folder = tempfile::tempdir().unwrap();
    let nested = folder.path().join("app #1");
    std::fs::create_dir(&nested).unwrap();
    let file = nested.join("index.html");
    std::fs::write(&file, "<!doctype html>").unwrap();
    let canonical_root = folder.path().canonicalize().unwrap();
    let page = Page::from_directory(&canonical_root, &file.canonicalize().unwrap()).unwrap();
    assert_eq!(page.directory(), dunce::simplified(&canonical_root));
    let url = page.url("page.laztty.invalid").unwrap();
    assert_eq!(url.path(), "/app%20%231/index.html");
    assert_eq!(url.join("../style.css").unwrap().path(), "/style.css");
}
