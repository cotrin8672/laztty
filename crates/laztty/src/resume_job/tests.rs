use super::verified_server;

#[test]
fn the_live_current_process_matches_the_helper_image() {
    assert!(verified_server(std::process::id()).unwrap());
}

#[test]
fn the_idle_process_is_not_an_authenticated_server() {
    assert!(!verified_server(0).unwrap_or(false));
}
