//! Bounded per-attachment delivery. A queued response holds only a weak route
//! so it cannot address a new controller when its original page closes.
use super::assets::queue_asset_work;
use crate::{
    session_server::window::PushSink,
    session_wire::{ASSET_REQUESTS, PagePush, PageRequest, WindowPush},
};
use laztty_core::ApcDocument;
use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(super) struct Connection {
    push: PushSink,
    assets: Arc<Semaphore>,
    transfer: Arc<Semaphore>,
}
impl Connection {
    pub(super) fn new(push: PushSink) -> Self {
        Self {
            push,
            assets: Arc::new(Semaphore::new(ASSET_REQUESTS)),
            transfer: Arc::new(Semaphore::new(1)),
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
    generation: Option<u64>,
    route: Option<Arc<Route>>,
}

impl Slot {
    pub(super) fn is_bound(&self) -> bool {
        self.route.is_some()
    }

    pub(super) fn bind(&mut self, subscriber: &Arc<Connection>, request: &PageRequest) -> bool {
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

    pub(super) fn close(&mut self, generation: u64) {
        if self.generation == Some(generation) {
            self.route = None;
        }
    }

    pub(super) fn asset(&self, document: Arc<ApcDocument>, request: u64) {
        let Some(route) = &self.route else { return };
        let Ok(permit) = route.connection.assets.clone().try_acquire_owned() else {
            return route.asset(request, Err(503), None);
        };
        let Ok(runtime) = laztty_win_ipc::shared_runtime() else {
            return route.asset(request, Err(503), None);
        };
        let pending = Arc::downgrade(route);
        let transfer = route.connection.transfer.clone();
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
                let result = super::assets::read_document(&document);
                if let Some(route) = pending.upgrade() {
                    route.asset(request, result, Some(transfer));
                }
            }) {
                route.asset(request, Err(503), None);
            }
        });
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(route) = &self.route {
            route.deliver(PagePush::Closed, None);
        }
    }
}

#[cfg(test)]
#[test]
fn an_inflight_asset_delays_only_further_reads_on_its_attachment() {
    use std::{sync::mpsc, time::Duration};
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
    };
    let source = Arc::new(ApcDocument::new("ok".into(), false).unwrap());
    let request = |id| slot.asset(Arc::clone(&source), id);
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
    assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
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
    use std::{sync::mpsc, time::Duration};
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
    };
    let slot_a = make_slot(&connection, 1, 1);
    let slot_b = make_slot(&connection, 2, 2);
    let other_slot = make_slot(&other_connection, 1, 1);
    let source = Arc::new(ApcDocument::new("ok".into(), false).unwrap());

    // Hold the single transfer permit so queued reads consume all per-attachment
    // asset permits before any can complete or return one.
    let held = connection
        .transfer
        .clone()
        .try_acquire_owned()
        .expect("transfer permit");
    for i in 1..=ASSET_REQUESTS as u64 {
        let slot = if i % 2 == 0 { &slot_a } else { &slot_b };
        slot.asset(Arc::clone(&source), i);
    }
    assert_eq!(connection.assets.available_permits(), 0);

    // The next request on either page of the same attachment must get 503.
    slot_b.asset(Arc::clone(&source), 999);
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
    other_slot.asset(Arc::clone(&source), 1);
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
