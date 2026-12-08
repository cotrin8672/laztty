use super::*;
use std::{
    io::{Read, Write},
    sync::atomic::{AtomicUsize, Ordering},
};

fn endpoint() -> Endpoint {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let unique = format!(
        "test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    Endpoint::new(Identity::current().unwrap(), &unique).unwrap()
}

#[test]
fn first_instance_is_exclusive_and_the_authenticated_pipe_is_duplex() {
    let endpoint = endpoint();
    let security = endpoint.identity.security().unwrap();
    let mut server = endpoint.create(&security, true).unwrap();
    let second_first = endpoint.create(&security, true).unwrap_err();
    assert!(win_error(&second_first, ERROR_ACCESS_DENIED));
    let mut client = endpoint.open().unwrap();
    assert!(connected(&server).unwrap());
    endpoint.server(&client).unwrap();
    assert_eq!(endpoint.client(&server).unwrap(), std::process::id());

    client.write_all(b"hello").unwrap();
    let mut bytes = [0; 5];
    server.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"hello");
    server.write_all(b"world").unwrap();
    client.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"world");
}

#[test]
fn build_digest_matches_the_windows_sha256_provider() {
    assert_eq!(
        build::sha256(&b"abc"[..]).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}
