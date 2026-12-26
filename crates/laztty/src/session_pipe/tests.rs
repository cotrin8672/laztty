use super::*;
use std::{
    io::{Read, Write},
    sync::atomic::{AtomicUsize, Ordering},
};

pub(super) fn endpoint(scope: Scope) -> Endpoint {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let mut endpoint = Endpoint::current(scope).unwrap();
    let unique = format!(
        "-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    endpoint.name.push_str(&unique);
    endpoint.wide_name = endpoint.name.encode_utf16().chain([0]).collect();
    endpoint
}

pub(crate) fn window_test_pair() -> (Pipe, Pipe) {
    let endpoint = endpoint(Scope::Logon);
    let security = endpoint.identity.security(Scope::Logon).unwrap();
    let server = endpoint.create(&security, true).unwrap();
    let client = endpoint.open().unwrap();
    assert!(connected(&server).unwrap());
    (server, client)
}

#[test]
fn the_losing_launcher_cannot_replace_the_winners_registration() {
    let endpoint = endpoint(Scope::Logon);
    let security = endpoint.identity.security(Scope::Logon).unwrap();
    let root = tempfile::tempdir().unwrap();
    let record = root.path().join("owner");
    let attempt = |instance| {
        first_listener(&endpoint, &security, || {
            std::fs::write(&record, instance)?;
            Ok(())
        })
        .unwrap()
    };
    let (winner, ()) = attempt("winner").unwrap();
    assert!(attempt("loser").is_none());
    assert_eq!(std::fs::read_to_string(&record).unwrap(), "winner");
    drop(winner);
}

#[test]
fn a_losing_launcher_waits_while_the_first_client_occupies_the_pipe() {
    let endpoint = endpoint(Scope::Logon);
    let security = endpoint.identity.security(Scope::Logon).unwrap();
    let winner = endpoint.create(&security, true).unwrap();
    let _client = endpoint.open().unwrap();
    assert!(connected(&winner).unwrap());
    assert!(matches!(endpoint.open(), Err(e) if win_error(&e, ERROR_PIPE_BUSY)));

    thread::scope(|scope| {
        let next = scope.spawn(|| {
            thread::sleep(RETRY_DELAY * 2);
            let security = endpoint.identity.security(Scope::Logon).unwrap();
            endpoint.create(&security, false).unwrap()
        });
        let loser = first_listener(&endpoint, &security, || -> Result<()> {
            panic!("the competing server must not register")
        });
        let _next = next.join().unwrap();
        assert!(loser.unwrap().is_none());
        // Returning success on BUSY alone would leave the next instance unused.
        assert!(matches!(endpoint.open(), Err(e) if win_error(&e, ERROR_PIPE_BUSY)));
    });
}

#[test]
fn first_instance_is_exclusive_and_the_authenticated_pipe_is_duplex() {
    for scope in [Scope::Logon, Scope::SshShare] {
        check_duplex(scope);
    }
}

fn check_duplex(scope: Scope) {
    let endpoint = endpoint(scope);
    let security = endpoint.identity.security(scope).unwrap();
    let mut server = endpoint.create(&security, true).unwrap();
    let Err(second_first) = endpoint.create(&security, true) else {
        panic!("a second first pipe instance was created");
    };
    assert!(win_error(&second_first, ERROR_ACCESS_DENIED));
    let mut client = endpoint.open().unwrap();
    assert!(connected(&server).unwrap());
    endpoint.server(&client).unwrap();
    let (access, pid, _image) = endpoint.client(&server).unwrap();
    assert_eq!((access, pid), (Access::Owner, std::process::id()));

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
#[test]
fn paused_peer_can_still_send_input_and_cancel_blocked_output() {
    let endpoint = endpoint(Scope::Logon);
    let security = endpoint.identity.security(Scope::Logon).unwrap();
    let server = endpoint.create(&security, true).unwrap();
    let client = endpoint.open().unwrap();
    assert!(connected(&server).unwrap());

    let (finished, output_result) = std::sync::mpsc::channel();
    let mut writer = server.clone();
    let output = thread::spawn(move || {
        let result = writer.write_all(&vec![b'x'; 2 * 1024 * 1024]);
        let _ = finished.send(result);
    });

    let (sent, emitted) = std::sync::mpsc::channel();
    let mut peer = client.clone();
    let input = thread::spawn(move || {
        let mut prefix = [0];
        peer.read_exact(&mut prefix).unwrap();
        assert_eq!(prefix, [b'x']);
        sent.send(peer.write_all(b"input")).unwrap();
    });

    let (seen, read) = std::sync::mpsc::channel();
    let mut reader = server.clone();
    let receiving = thread::spawn(move || {
        let mut bytes = [0; 5];
        seen.send(reader.read_exact(&mut bytes).map(|()| bytes))
            .unwrap();
    });

    let received = read.recv_timeout(Duration::from_secs(5));
    let still_blocked = matches!(
        output_result.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    );
    server.cancel();
    client.cancel();
    let written = output_result.recv_timeout(Duration::from_secs(5));
    emitted
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert_eq!(received.unwrap().unwrap(), *b"input");
    assert!(
        still_blocked,
        "the peer must stop reading while a write is in flight"
    );
    assert_eq!(
        written.unwrap().unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    output.join().unwrap();
    input.join().unwrap();
    receiving.join().unwrap();
}

#[test]
fn session_pipes_share_the_windows_ipc_runtime() {
    let (runtime, _guard) = io_pipe::enter().unwrap();
    assert!(std::ptr::eq(
        runtime,
        laztty_win_ipc::shared_runtime().unwrap()
    ));
}
