//! Per-attachment delivery and bounded RPC/resource work. Only a live page
//! holds its route strongly. A late file read cannot address a replacement.
use super::assets::{AssetSource, queue_asset_work};
use crate::{
    session_server::window::PushSink,
    session_wire::{ASSET_REQUESTS, PAGE_CALLS, PagePush, WindowPush},
};
use laztty_surface::{MountId, PageOutcome, SocketHost, WebviewCommand};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
};

pub(super) struct Connection {
    push: PushSink,
    assets: Arc<Semaphore>,
    transfer: Arc<Semaphore>,
    calls: Arc<Semaphore>,
}
impl Connection {
    pub(super) fn new(push: PushSink) -> Self {
        Self {
            push,
            assets: Arc::new(Semaphore::new(ASSET_REQUESTS)),
            transfer: Arc::new(Semaphore::new(1)),
            calls: Arc::new(Semaphore::new(PAGE_CALLS)),
        }
    }
}

struct Route {
    connection: Arc<Connection>,
    pane: u64,
    id: u64,
    generation: u64,
}
impl Route {
    fn send(&self, action: PagePush) {
        self.deliver(action, None);
    }
    fn deliver(&self, action: PagePush, transfer: Option<OwnedSemaphorePermit>) {
        (self.connection.push)(
            WindowPush {
                pane: self.pane,
                id: self.id,
                generation: self.generation,
                action,
            },
            transfer,
        );
    }
    fn asset(
        &self,
        request: u64,
        result: Result<(String, Vec<u8>), u16>,
        transfer: Option<OwnedSemaphorePermit>,
    ) {
        let (status, mime, bytes) = match result {
            Ok((mime, bytes)) => (200, mime, bytes),
            Err(status) => (status, String::new(), Vec::new()),
        };
        self.deliver(
            PagePush::Asset {
                request,
                status,
                mime,
                bytes,
            },
            transfer,
        );
    }
}

#[derive(Default)]
pub(super) struct Slot {
    // Keep the high water mark even after a navigation destroys a page.
    generation: Option<u64>,
    route: Option<Arc<Route>>,
    pub(super) visible: bool,
    pub(super) ready: bool,
    calls: HashMap<String, Call>,
}

struct Call {
    page_req: String,
    timeout: JoinHandle<()>,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Call {
    fn drop(&mut self) {
        self.timeout.abort();
    }
}

impl Slot {
    pub(super) fn bind(
        &mut self,
        socket: &SocketHost,
        mount: MountId,
        subscriber: &Arc<Connection>,
        request: &crate::session_wire::PageRequest,
    ) -> bool {
        if self
            .generation
            .is_some_and(|generation| request.generation <= generation)
        {
            return self.generation == Some(request.generation) && self.route.is_some();
        }
        self.close(socket, mount);
        self.generation = Some(request.generation);
        self.route = Some(Arc::new(Route {
            connection: subscriber.clone(),
            pane: request.pane,
            id: request.id,
            generation: request.generation,
        }));
        true
    }
    pub(super) fn bind_offline(
        &mut self,
        subscriber: &Arc<Connection>,
        request: &crate::session_wire::PageRequest,
    ) -> bool {
        if self
            .generation
            .is_some_and(|generation| request.generation <= generation)
        {
            return self.generation == Some(request.generation) && self.route.is_some();
        }
        self.generation = Some(request.generation);
        self.route = Some(Arc::new(Route {
            connection: subscriber.clone(),
            pane: request.pane,
            id: request.id,
            generation: request.generation,
        }));
        true
    }

    pub(super) fn close_offline(&mut self, generation: u64) {
        if self.generation == Some(generation) {
            self.route = None;
        }
    }

    pub(super) fn close(&mut self, socket: &SocketHost, mount: MountId) {
        self.route = None;
        self.ready = false;
        for (key, _) in self.calls.drain() {
            let _ = socket.expire_call(mount, &key);
        }
    }

    pub(super) fn push(&self, action: PagePush) {
        if let Some(route) = &self.route {
            route.send(action);
        }
    }

    pub(super) fn asset(
        &self,
        source: Option<&Arc<AssetSource>>,
        handle: &str,
        request: u64,
        url: String,
    ) {
        let Some(route) = &self.route else { return };
        let Some(source) = source.cloned() else {
            return route.asset(request, Err(404), None);
        };
        let Ok(permit) = route.connection.assets.clone().try_acquire_owned() else {
            return route.asset(request, Err(503), None);
        };
        let Ok(runtime) = laztty_surface::shared_runtime() else {
            return route.asset(request, Err(503), None);
        };
        let pending = Arc::downgrade(route);
        let transfer = route.connection.transfer.clone();
        let handle = handle.to_owned();
        // Wait for the previous write without occupying an asset worker or
        // holding a page alive. Queue only request metadata, not file bodies.
        runtime.spawn(async move {
            let Ok(transfer) = transfer.acquire_owned().await else {
                return;
            };
            let Some(route) = pending.upgrade() else {
                return;
            };
            if !queue_asset_work(move || {
                let _permit = permit;
                if pending.strong_count() == 0 {
                    return;
                }
                let result = source.read_asset(&url, &handle);
                if let Some(route) = pending.upgrade() {
                    route.asset(request, result, Some(transfer));
                }
            }) {
                route.asset(request, Err(503), None);
            }
        });
    }

    pub(super) fn call(
        &mut self,
        socket: &SocketHost,
        mount: MountId,
        page_req: String,
        method: String,
        params: serde_json::Value,
    ) {
        let Some(route) = &self.route else { return };
        let reject = |reason: &str| {
            route.send(PagePush::Reply {
                page_req: page_req.clone(),
                outcome: Err(reason.into()),
            })
        };
        let Ok(permit) = route.connection.calls.clone().try_acquire_owned() else {
            return reject("overloaded");
        };
        let Ok(runtime) = laztty_surface::shared_runtime() else {
            return reject("owner_unavailable");
        };
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let key = NEXT.fetch_add(1, Ordering::Relaxed).to_string();
        let command = WebviewCommand::PageCall {
            mount,
            page_req: key.clone(),
            method,
            params,
        };
        if socket.command(command).is_err() {
            return reject("owner_unavailable");
        }
        // Upstream sends a PageReply for both refusal and deadline. Only the
        // first reply consumes the route. Expiration cannot cancel CLI effects.
        let host = socket.clone();
        let relay = key.clone();
        let timeout = runtime.spawn(async move {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if let Err(error) = host.expire_call(mount, &relay) {
                tracing::warn!("expire Orzma call: {error:#}");
            }
        });
        self.calls.insert(
            key,
            Call {
                page_req,
                timeout,
                _permit: permit,
            },
        );
    }

    pub(super) fn reply(&mut self, key: &str, outcome: &mut Option<PageOutcome>) {
        if let Some(call) = self.calls.remove(key)
            && let Some(result) = outcome.take()
        {
            self.push(PagePush::Reply {
                page_req: call.page_req.clone(),
                outcome: result,
            });
        }
    }
}

#[cfg(test)]
#[test]
fn an_inflight_asset_delays_only_further_reads_on_its_attachment() {
    use std::sync::mpsc;
    let (tx, rx) = mpsc::channel();
    let connection = Arc::new(Connection::new(Arc::new(move |push, permit| {
        tx.send((push.action, permit)).is_ok()
    })));
    let slot = Slot {
        route: Some(Arc::new(Route {
            connection: connection.clone(),
            pane: 1,
            id: 2,
            generation: 3,
        })),
        generation: Some(3),
        visible: true,
        ready: true,
        calls: HashMap::new(),
    };
    let source = Arc::new(AssetSource::Inline(Arc::new(b"ok".to_vec())));
    let request = |id| slot.asset(Some(&source), "demo", id, "orzma://demo/index.html".into());
    let receive = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
    request(1);
    let (first, held) = receive();
    assert!(matches!(
        first,
        PagePush::Asset {
            request: 1,
            status: 200,
            ..
        }
    ));
    assert_eq!(connection.transfer.available_permits(), 0);
    request(2);
    slot.push(PagePush::Reply {
        page_req: "rpc".into(),
        outcome: Ok(true.into()),
    });
    assert!(matches!(receive().0, PagePush::Reply { .. }));
    drop(held);
    assert!(matches!(
        receive().0,
        PagePush::Asset {
            request: 2,
            status: 200,
            ..
        }
    ));
}

#[cfg(test)]
#[test]
fn asset_limit_is_shared_across_all_pages_on_one_attachment() {
    use std::sync::mpsc;
    let (tx, rx) = mpsc::channel();
    let connection = Arc::new(Connection::new(Arc::new(move |push, permit| {
        tx.send((push, permit)).is_ok()
    })));
    let (other_tx, other_rx) = mpsc::channel();
    let other_connection = Arc::new(Connection::new(Arc::new(move |push, permit| {
        other_tx.send((push, permit)).is_ok()
    })));
    let make_slot = |conn: &Arc<Connection>, pane: u64, id: u64| Slot {
        route: Some(Arc::new(Route {
            connection: conn.clone(),
            pane,
            id,
            generation: 1,
        })),
        generation: Some(1),
        visible: true,
        ready: true,
        calls: HashMap::new(),
    };
    let slot_a = make_slot(&connection, 1, 1);
    let slot_b = make_slot(&connection, 2, 2);
    let other_slot = make_slot(&other_connection, 1, 1);
    let source = Arc::new(AssetSource::Inline(Arc::new(b"ok".to_vec())));
    let url = || "orzma://demo/index.html".to_owned();

    // Hold the single transfer permit so queued reads consume all per-attachment
    // asset permits before any can complete or return one.
    let held = connection
        .transfer
        .clone()
        .try_acquire_owned()
        .expect("transfer permit");
    for i in 1..=ASSET_REQUESTS as u64 {
        let slot = if i % 2 == 0 { &slot_a } else { &slot_b };
        slot.asset(Some(&source), "demo", i, url());
    }
    assert_eq!(connection.assets.available_permits(), 0);

    // The next request on either page of the same attachment must get 503.
    slot_b.asset(Some(&source), "demo", 999, url());
    let (overflow, permit) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(permit.is_none());
    assert!(matches!(
        overflow.action,
        PagePush::Asset {
            request: 999,
            status: 503,
            ..
        }
    ));

    // A separate GUI attachment still has its own independent asset quota.
    other_slot.asset(Some(&source), "demo", 1, url());
    let (other, _) = other_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(
        other.action,
        PagePush::Asset {
            request: 1,
            status: 200,
            ..
        }
    ));

    // Releasing the held transfer drains all queued requests and restores the quota.
    drop(held);
    let mut completed = 0;
    while completed < ASSET_REQUESTS {
        let (push, transfer) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(push.action, PagePush::Asset { status: 200, .. }));
        drop(transfer);
        completed += 1;
    }
    // The worker releases its asset permit after the push is delivered.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while connection.assets.available_permits() != ASSET_REQUESTS {
        assert!(
            std::time::Instant::now() < deadline,
            "asset permits were not restored"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        for call in self.calls.values() {
            self.push(PagePush::Reply {
                page_req: call.page_req.clone(),
                outcome: Err("owner_gone".into()),
            });
        }
        self.push(PagePush::Closed);
    }
}
