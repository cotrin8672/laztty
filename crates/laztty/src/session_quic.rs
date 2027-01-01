//! QUIC streams expose the same synchronous wire codec as the pipe workers.
use anyhow::Result;
use laztty_win_ipc::shared_runtime;
use quinn::{Connection, TransportConfig};
use std::{sync::Arc, time::Duration};
use tokio_util::{io::SyncIoBridge, task::AbortOnDropHandle};

#[cfg(feature = "client")]
pub type Reader = SyncIoBridge<quinn::RecvStream>;
pub type Writer = SyncIoBridge<quinn::SendStream>;
pub const GRACE: Duration = Duration::from_secs(2);

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Hello {
    pub version: u32,
    pub build: String,
    pub token: [u8; 32],
}

pub fn transport(server: bool) -> Arc<TransportConfig> {
    let mut config = TransportConfig::default();
    config
        .max_concurrent_bidi_streams(u32::from(server).into())
        .max_concurrent_uni_streams(if server { 0u32 } else { 3 }.into())
        .max_idle_timeout(Some(Duration::from_secs(30).try_into().unwrap()))
        .datagram_receive_buffer_size(None);
    Arc::new(config)
}

pub fn bridge<T: Unpin>(stream: T) -> Result<SyncIoBridge<T>> {
    Ok(SyncIoBridge::new_with_handle(
        stream,
        shared_runtime()?.handle().clone(),
    ))
}

#[cfg(feature = "server")]
pub async fn lane(connection: &Connection, lane: laztty_wire::Lane) -> Result<Writer> {
    let mut stream = connection.open_uni().await?;
    stream.set_priority(i32::from(lane == laztty_wire::Lane::Control))?;
    stream.write_all(&[lane as u8]).await?;
    bridge(stream)
}

#[cfg(feature = "client")]
pub async fn connect(
    offer: &crate::session_wire::QuicOffer,
    cancel: &crate::session_bridge::Attempt,
) -> Result<Option<(Connection, Writer, Reader)>> {
    use quinn::{ClientConfig, Endpoint, rustls};
    let mut roots = rustls::RootCertStore::empty();
    roots.add(offer.certificate.clone().into())?;
    let mut config = ClientConfig::with_root_certificates(Arc::new(roots))?;
    config.transport_config(transport(false));
    let bind = if offer.addr.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let endpoint = Endpoint::client(bind.parse()?)?;
    // The endpoint is private to this attempt, including the handshake.
    let stop = endpoint.clone();
    cancel.register(move || stop.close(0u32.into(), b"cancelled"));
    let connecting = endpoint.connect_with(config, offer.addr, &offer.addr.ip().to_string())?;
    let Ok(result) = tokio::time::timeout(Duration::from_secs(3), connecting).await else {
        return Ok(None);
    };
    let connection = result?;
    let (tx, rx) = connection.open_bi().await?;
    Ok(Some((connection, bridge(tx)?, bridge(rx)?)))
}

pub fn startup_guard(conn: Connection) -> AbortOnDropHandle<()> {
    AbortOnDropHandle::new(
        shared_runtime()
            .expect("QUIC runtime initialized")
            .spawn(async move {
                if tokio::time::timeout(Duration::from_secs(15), conn.closed())
                    .await
                    .is_err()
                {
                    conn.close(1u32.into(), b"window startup timeout");
                }
            }),
    )
}
#[cfg(feature = "server")]
pub fn cancel(conn: &Connection) -> Arc<dyn Fn() + Send + Sync> {
    let c = conn.clone();
    Arc::new(move || c.close(0u32.into(), b"session closed"))
}

#[cfg(feature = "server")]
pub fn drain(conn: &Connection, writer: Writer) {
    let mut out = writer.into_inner();
    let _ = out.finish();
    if let Ok(rt) = shared_runtime() {
        rt.block_on(async {
            let _ = tokio::time::timeout(GRACE, async {
                let _ = out.stopped().await;
                conn.closed().await
            })
            .await;
        });
    }
}
