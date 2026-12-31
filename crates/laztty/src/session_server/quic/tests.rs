use super::super::tests::{Harness, fixture};
use super::*;
use crate::{
    session_bridge::Attempt,
    session_client::{SessionClient, WindowUpdate},
    session_pipe,
};
use std::sync::mpsc;

#[test]
fn direct_window_requires_live_ticket_and_replaces_only_older_attempts() -> Result<()> {
    let mut h = Harness::new();
    h.server.scope = session_pipe::Scope::SshShare;
    h.server.build = session_pipe::build_id()?;
    let server = Arc::new(h.server);
    lock_or_recover(&server.quic).owner = Arc::downgrade(&server);
    let listen = std::net::UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
    let mut owner = None;
    let name = "direct-test";
    server.request(
        &mut owner,
        Request::CreateShared {
            name: name.into(),
            launch: fixture(),
            listen,
        },
        std::process::id(),
    )?;
    let mut guard = OfferGuard::new(&server);
    assert!(guard.prepare(name, Some("old")).is_err());
    let mut guard = OfferGuard::new(&server);
    let Reply::QuicOffer(Some(revoked)) = guard.prepare(name, None)? else {
        panic!()
    };
    guard.revoke()?;
    assert!(guard.prepare(name, None).is_err());
    let mut guard = OfferGuard::new(&server);
    let dial = |ticket| SessionClient::direct(ticket, &Attempt::default());
    assert!(dial(revoked).is_err());
    let Reply::QuicOffer(Some(ticket)) = guard.prepare(name, None)? else {
        panic!()
    };
    let mut wrong = ticket.clone();
    wrong.certificate = rcgen::generate_simple_self_signed(vec![listen.ip().to_string()])?
        .cert
        .der()
        .to_vec();
    assert!(dial(wrong).is_err());
    let mut client = dial(ticket.clone())?.context("no QUIC")?;
    assert!(!client.host_desktop());
    assert!(guard.revoke().is_err());
    assert!(dial(ticket.clone()).is_err());
    let mut guard = OfferGuard::new(&server);
    let Reply::QuicOffer(Some(other)) = guard.prepare(name, None)? else {
        panic!()
    };
    let mut restricted = dial(other)?.context("no second QUIC connection")?;
    assert!(restricted.request(Request::List).is_err());
    drop(restricted);
    drop(guard);
    let attach = |attempt| wire::RemoteAttach {
        name: name.into(),
        expected_id: Some(ticket.session_id.clone()),
        preferred_pane: None,
        window: [1; 16],
        attempt,
    };
    assert!(matches!(
        client.request(Request::AttachRemote(attach(1)))?,
        Reply::AttachedSession {
            ssh_share: true,
            ..
        }
    ));
    client.prepare_window()?;
    let (tx, rx) = mpsc::channel();
    let window = client.start(
        move || {
            let _ = tx.send(());
        },
        None,
    )?;
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        rx.recv_timeout(until.saturating_duration_since(Instant::now()))?;
        if let Some(update) = window.take_update() {
            assert!(matches!(update?, WindowUpdate::Snapshot(_)));
            break;
        }
    }
    let mut replacement = None;
    assert!(
        server
            .attach_remote(&mut replacement, attach(1), Arc::new(|| {}))
            .is_err()
    );
    server.attach_remote(&mut replacement, attach(2), Arc::new(|| {}))?;
    while !window.closed() {
        rx.recv_timeout(until.saturating_duration_since(Instant::now()))?;
    }
    assert!(
        server
            .attach_remote(&mut None, attach(1), Arc::new(|| {}))
            .is_err()
    );
    server.request(
        &mut replacement,
        Request::AttachedSession,
        std::process::id(),
    )?;
    let mut guard = OfferGuard::new(&server);
    let Reply::QuicOffer(Some(last)) = guard.prepare(name, None)? else {
        panic!()
    };
    let mut client = dial(last)?.context("no final QUIC connection")?;
    client.request(Request::AttachRemote(attach(3)))?;
    drop(replacement);
    // Force shutdown before the WebView subscription instead of relying
    // on the scheduler to hit this narrow startup race.
    server.request(
        &mut owner,
        Request::Close { name: name.into() },
        std::process::id(),
    )?;
    client.prepare_window()?;
    let (tx, rx) = mpsc::channel();
    let window = client.start(
        move || {
            let _ = tx.send(());
        },
        None,
    )?;
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        rx.recv_timeout(until.saturating_duration_since(Instant::now()))?;
        if let Some(update) = window.take_update()
            && matches!(update?, WindowUpdate::Ended)
        {
            break;
        }
    }
    assert!(lock_or_recover(&server.quic).enabled.is_empty());
    Ok(())
}

#[test]
fn listener_requires_shared_owner_and_survives_overlapping_reservations() -> Result<()> {
    use super::super::NewName;
    let mut h = Harness::new();
    let addr = std::net::UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
    let create = || Request::CreateShared {
        name: "denied".into(),
        launch: fixture(),
        listen: addr,
    };
    assert!(
        h.server
            .request(&mut None, create(), std::process::id())
            .is_err()
    );
    h.server.scope = session_pipe::Scope::SshShare;
    assert!(
        h.server
            .request_as(&mut None, create(), std::process::id(), false)
            .is_err()
    );
    assert!(lock_or_recover(&h.server.quic).listener.is_none());
    let server = Arc::new(h.server);
    lock_or_recover(&server.quic).owner = Arc::downgrade(&server);
    let reserve = |name: &str, addr| server.reserve(NewName::Shared(name.into(), addr));
    let first = reserve("one", addr)?;
    let second = reserve("two", addr)?;
    let mut other = addr;
    other.set_port(if addr.port() == 50000 { 50001 } else { 50000 });
    assert!(reserve("other", other).is_err());
    server.remove(&first);
    assert!(lock_or_recover(&server.quic).enabled.contains(&second.id));
    server.remove(&second);
    let next = reserve("one", addr)?;
    server.remove(&first);
    assert!(lock_or_recover(&server.quic).enabled.contains(&next.id));
    server.remove(&next);
    Ok(())
}
