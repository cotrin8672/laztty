use laztty_wire::{Lane, WindowReader, WireCodec, write_window};
use quinn::{ClientConfig, Endpoint, ServerConfig, rustls};
use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    sync::{Notify, mpsc},
    time::{Instant, sleep_until, timeout},
};

const LOCAL: &str = "127.0.0.1:0";
const CODEC: WireCodec = WireCodec::Binary;

// One FIFO for the two directions. Delay each datagram, not each send.
async fn relay(
    socket: UdpSocket,
    server: SocketAddr,
    client: SocketAddr,
    armed: Arc<AtomicU8>,
    observed: Arc<Notify>,
) {
    let (tx, mut rx) = mpsc::channel::<(Instant, Vec<u8>, SocketAddr)>(512);
    let receive = async {
        let mut buf = [0; 65536];
        loop {
            let (len, from) = socket.recv_from(&mut buf).await.unwrap();
            let dest = if from == server {
                if len > 900 {
                    let mode = armed.swap(0, Ordering::Relaxed);
                    if mode != 0 {
                        observed.notify_one();
                    }
                    if mode == 2 {
                        continue;
                    }
                }
                client
            } else if from == client {
                server
            } else {
                continue;
            };
            tx.send((
                Instant::now() + Duration::from_millis(10),
                buf[..len].to_vec(),
                dest,
            ))
            .await
            .unwrap();
        }
    };
    let forward = async {
        while let Some((at, bytes, dest)) = rx.recv().await {
            sleep_until(at).await;
            socket.send_to(&bytes, dest).await.unwrap();
        }
    };
    tokio::join!(receive, forward);
}

fn packet(lane: Lane, body: &str) -> Vec<u8> {
    let out = Mutex::new(Vec::new());
    write_window(&out, CODEC, lane, &body).unwrap();
    out.into_inner().unwrap()
}

fn verify(asset: &[u8], view: &[u8], expected: &str) {
    let mut seen = false;
    let mut bytes = std::io::Cursor::new([asset, view].concat());
    let decoded: String = WindowReader::default()
        .read(
            &mut bytes,
            CODEC,
            |_: &String| true,
            |body| {
                assert_eq!(body, expected);
                seen = true;
                Ok(())
            },
        )
        .unwrap();
    assert!(seen);
    assert_eq!(decoded, "cursor");
}

async fn run(loss: bool) {
    let pair = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = pair.cert.der().clone();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(pair.signing_key.serialize_der());
    let mut config = ServerConfig::with_single_cert(vec![cert.clone()], key.into()).unwrap();
    Arc::get_mut(&mut config.transport)
        .unwrap()
        .mtu_discovery_config(None);
    let server = Endpoint::server(config, LOCAL.parse().unwrap()).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert).unwrap();
    let mut client = Endpoint::client(LOCAL.parse().unwrap()).unwrap();
    client
        .set_default_client_config(ClientConfig::with_root_certificates(Arc::new(roots)).unwrap());
    let proxy = UdpSocket::bind(LOCAL).await.unwrap();
    let addr = proxy.local_addr().unwrap();
    let armed = Arc::new(AtomicU8::new(0));
    let observed = Arc::new(Notify::new());
    let task = tokio::spawn(relay(
        proxy,
        server.local_addr().unwrap(),
        client.local_addr().unwrap(),
        armed.clone(),
        observed.clone(),
    ));
    let (rx, tx) = tokio::join!(client.connect(addr, "localhost").unwrap(), async {
        server.accept().await.unwrap().await
    });
    let (rx, tx) = (rx.unwrap(), tx.unwrap());
    let body = "x".repeat(4096);
    let asset = packet(Lane::Asset, &body);
    let view = packet(Lane::View, "cursor");
    let mut bulk = tx.open_uni().await.unwrap();
    let mut screen = tx.open_uni().await.unwrap();
    bulk.write_all(b"A").await.unwrap();
    screen.write_all(b"V").await.unwrap();
    let mut a = rx.accept_uni().await.unwrap();
    let mut v = rx.accept_uni().await.unwrap();
    for (stream, tag) in [(&mut a, b'A'), (&mut v, b'V')] {
        let mut byte = [0];
        stream.read_exact(&mut byte).await.unwrap();
        assert_eq!(byte[0], tag);
    }

    for i in 0..21 {
        for split in [i % 2 == 0, i % 2 != 0] {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut got_a = vec![0; asset.len()];
            let mut got_v = vec![0; view.len()];
            armed.store(if loss { 2 } else { 1 }, Ordering::Relaxed);
            bulk.write_all(&asset).await.unwrap();
            observed.notified().await;
            let start = Instant::now();
            let send = if split { &mut screen } else { &mut bulk };
            send.write_all(&view).await.unwrap();
            let (vt, at) = if split {
                tokio::join!(
                    async {
                        v.read_exact(&mut got_v).await.unwrap();
                        start.elapsed()
                    },
                    async {
                        a.read_exact(&mut got_a).await.unwrap();
                        start.elapsed()
                    }
                )
            } else {
                a.read_exact(&mut got_a).await.unwrap();
                let at = start.elapsed();
                a.read_exact(&mut got_v).await.unwrap();
                (start.elapsed(), at)
            };
            verify(&got_a, &got_v, &body);
            println!("{i},{loss},{split},{},{}", vt.as_micros(), at.as_micros());
        }
    }
    task.abort();
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    println!("round,loss,split,view_us,asset_us");
    timeout(Duration::from_secs(45), async {
        run(false).await;
        run(true).await
    })
    .await
    .expect("probe timeout");
}
