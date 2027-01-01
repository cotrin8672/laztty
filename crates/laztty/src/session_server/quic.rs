//! One shared endpoint. Only a live SSH bridge can mint a session-bound ticket.
use super::{Command, Reply, Request, Server, lock_or_recover, window, wire};
use crate::session_quic::{self as net, Hello};
use anyhow::{Context, Result, bail, ensure};
use laztty_win_ipc::shared_runtime;
use quinn::{Connection, Endpoint, ServerConfig, rustls::pki_types::PrivatePkcs8KeyDer};
use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    sync::{Arc, Weak},
    time::{Duration, Instant},
};
use tokio::{sync::Semaphore, time::timeout};

struct Listener {
    endpoint: Endpoint,
    config: ServerConfig,
    certificate: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Registry {
    pub owner: Weak<Server>,
    listener: Option<Listener>,
    // Includes Starting slots. Updated under the same lock as reserve/remove.
    enabled: HashSet<u64>,
    tickets: HashMap<[u8; 32], (Instant, String)>,
}

impl Registry {
    pub fn reserve(&mut self, addr: SocketAddr, id: u64) -> Result<()> {
        ensure!(
            addr.port() != 0 && !addr.ip().is_unspecified() && !addr.ip().is_multicast(),
            "specify a unicast IP and nonzero QUIC port"
        );
        if let Some(l) = &self.listener {
            ensure!(
                l.endpoint.local_addr()? == addr,
                "shared server already bound to {}",
                l.endpoint.local_addr()?
            );
            if self.enabled.is_empty() {
                l.endpoint.set_server_config(Some(l.config.clone()));
            }
        } else {
            let pair = rcgen::generate_simple_self_signed(vec![addr.ip().to_string()])?;
            let key = PrivatePkcs8KeyDer::from(pair.signing_key.serialize_der());
            let cert = pair.cert.der().clone();
            let mut config = ServerConfig::with_single_cert(vec![cert.clone()], key.into())?;
            config
                .transport_config(net::transport(true))
                .max_incoming(32)
                .incoming_buffer_size(65536)
                .incoming_buffer_size_total(1048576);
            let rt = shared_runtime()?;
            let _enter = rt.enter();
            let endpoint = Endpoint::server(config.clone(), addr)?;
            rt.spawn(accept(endpoint.clone(), self.owner.clone()));
            self.listener = Some(Listener {
                endpoint,
                config,
                certificate: cert.to_vec(),
            });
        }
        self.enabled.insert(id);
        Ok(())
    }

    pub fn remove(&mut self, id: u64) {
        if self.enabled.remove(&id) && self.enabled.is_empty() {
            self.tickets.clear();
            if let Some(l) = &self.listener {
                l.endpoint.set_server_config(None);
            }
        }
    }

    fn consume(&mut self, token: &[u8; 32]) -> Result<String> {
        let (expiry, id) = crate::session_transitions::claim_ticket(&mut self.tickets, token)
            .context("invalid QUIC ticket")?;
        ensure!(expiry > Instant::now(), "expired QUIC ticket");
        Ok(id)
    }
}
impl Drop for Registry {
    fn drop(&mut self) {
        if let Some(l) = &self.listener {
            l.endpoint.close(0u32.into(), b"shutdown");
        }
    }
}

pub(super) struct OfferGuard<'a> {
    server: &'a Server,
    token: Option<[u8; 32]>,
    prepared: bool,
}
impl<'a> OfferGuard<'a> {
    pub fn new(server: &'a Server) -> Self {
        Self {
            server,
            token: None,
            prepared: false,
        }
    }
    pub fn prepare(&mut self, name: &str, expected: Option<&str>) -> Result<Reply> {
        ensure!(!self.prepared, "duplicate QUIC offer");
        self.prepared = true;
        let session = self.server.get_checked(name, expected)?;
        let mut state = lock_or_recover(&self.server.quic);
        if !state.enabled.contains(&session.key().id) {
            return Ok(Reply::QuicOffer(None));
        }
        let now = Instant::now();
        state.tickets.retain(|_, (expiry, _)| *expiry > now);
        if state.tickets.len() >= 128 {
            return Ok(Reply::RetryQuic);
        }
        let mut token = [0; 32];
        getrandom::fill(&mut token)?;
        let listener = state.listener.as_ref().context("QUIC unavailable")?;
        let offer = wire::QuicOffer {
            addr: listener.endpoint.local_addr()?,
            certificate: listener.certificate.clone(),
            session_id: session.id().to_owned(),
            token,
        };
        state.tickets.insert(
            token,
            (now + Duration::from_secs(10), offer.session_id.clone()),
        );
        self.token = Some(token);
        Ok(Reply::QuicOffer(Some(offer)))
    }
    pub fn revoke(&mut self) -> Result<()> {
        if let Some(key) = self.token.take() {
            ensure!(
                crate::session_transitions::claim_ticket(
                    &mut lock_or_recover(&self.server.quic).tickets,
                    &key
                )
                .is_some(),
                "QUIC offer no longer active"
            );
        }
        Ok(())
    }
}
impl Drop for OfferGuard<'_> {
    fn drop(&mut self) {
        let _ = self.revoke();
    }
}

async fn accept(endpoint: Endpoint, owner: Weak<Server>) {
    let slots = Arc::new(Semaphore::new(8));
    while let Some(incoming) = endpoint.accept().await {
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let Some(server) = owner.upgrade() else { break };
        tokio::spawn(async move {
            let Ok(Ok((conn, mut tx, rx, hello))) = timeout(Duration::from_secs(5), async {
                let conn = incoming.accept()?.await?;
                let (tx, mut rx) = conn.accept_bi().await?;
                tx.set_priority(1)?;
                let mut len = [0; 4];
                rx.read_exact(&mut len).await?;
                let size = u32::from_le_bytes(len) as usize;
                ensure!((1..=4096).contains(&size), "invalid QUIC hello");
                let mut bytes = vec![0; size];
                rx.read_exact(&mut bytes).await?;
                let hello: Hello = serde_json::from_slice(&bytes)?;
                Ok::<_, anyhow::Error>((conn, tx, rx, hello))
            })
            .await
            else {
                return;
            };
            let result = wire::check_protocol(hello.version, &hello.build, &server.build)
                .and_then(|()| lock_or_recover(&server.quic).consume(&hello.token));
            let id = match result {
                Ok(id) => id,
                Err(e) => {
                    let mut data = Vec::new();
                    let _ = wire::write(&mut data, &Reply::Error(e.to_string()));
                    let _ = timeout(net::GRACE, async {
                        let _ = tx.write_all(&data).await;
                        let _ = tx.finish();
                        conn.closed().await
                    })
                    .await;
                    return;
                }
            };
            drop(permit);
            let deadline = net::startup_guard(conn.clone());
            let _ = std::thread::Builder::new()
                .name("QUIC session".into())
                .spawn(move || {
                    let _ = server.serve_quic(conn, tx, rx, id, deadline);
                });
        });
    }
}

impl Server {
    fn serve_quic(
        &self,
        conn: Connection,
        tx: quinn::SendStream,
        rx: quinn::RecvStream,
        id: String,
        deadline: tokio_util::task::AbortOnDropHandle<()>,
    ) -> Result<()> {
        let mut input = net::bridge(rx)?;
        let mut out = net::bridge(tx)?;
        wire::write(
            &mut out,
            &Reply::Hello {
                version: wire::VERSION,
                build: self.build.clone(),
                instance: self.instance.clone(),
                server_pid: std::process::id(),
                host_desktop: false,
            },
        )?;
        let codec = wire::WireCodec::Binary;
        let mut slot = None;
        let cancel = net::cancel(&conn);
        let mut watched = false;
        let mut sized = false;
        loop {
            let request = wire::read_with(&mut input, codec)?;
            let start = matches!(request, Request::StartWindow);
            let reply = (|| -> Result<Reply> {
                if let Request::AttachRemote(args) = request {
                    ensure!(
                        args.expected_id.as_deref() == Some(&id),
                        "wrong QUIC session"
                    );
                    return self.attach_remote(&mut slot, args, cancel.clone());
                }
                let a = slot.as_ref().context("attach required")?;
                match request {
                    Request::WatchShellEvents(filter) if !watched => {
                        watched = true;
                        a.session.watch_shell_events(a.id, filter)?;
                        Ok(Reply::Ok)
                    }
                    Request::Command {
                        command: Command::TakeSize,
                        layout: None,
                    } if !sized => {
                        sized = true;
                        self.command(a, None, None, Command::TakeSize)
                    }
                    Request::StartWindow => Ok(Reply::Ok),
                    _ => bail!("request not allowed on QUIC"),
                }
            })();
            match reply {
                Err(err) => {
                    wire::write_with(&mut out, &Reply::Error(err.to_string()), codec)?;
                    net::drain(&conn, out);
                    return Ok(());
                }
                Ok(reply) => wire::write_with(&mut out, &reply, codec)?,
            }
            if start {
                break;
            }
        }
        let outputs = window::Outputs::quic(out, &conn)?;
        drop(deadline);
        self.run_window(
            &mut input,
            slot.as_ref().context("attach required")?,
            outputs,
        )
    }
}

#[cfg(all(test, feature = "client"))]
mod tests;
