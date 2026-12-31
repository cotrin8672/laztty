use super::*;
use crate::{
    session_bridge::{self, Attempt},
    session_quic as net,
};
use laztty_session::SshDestination;
use laztty_win_ipc::shared_runtime;
use laztty_wire::Lane;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Transport {
    #[default]
    Ssh,
    Auto,
    Quic,
}

#[derive(Clone)]
pub(crate) struct Remote {
    host: SshDestination,
    name: String,
    transport: Transport,
    id: Option<String>,
    window: [u8; 16],
    pub attempt: u64,
}

impl Remote {
    pub fn new(host: SshDestination, name: String, transport: Transport) -> Result<Self> {
        let mut window = [0; 16];
        getrandom::fill(&mut window)?;
        Ok(Self {
            host,
            name,
            transport,
            id: None,
            window,
            attempt: 0,
        })
    }

    pub fn connect(
        mut self,
        filter: wire::ShellEventFilter,
        preferred_pane: Option<u64>,
        take_size: bool,
        cancel: Attempt,
    ) -> Result<SessionClient> {
        session_bridge::connect(&self.host.clone(), cancel.clone(), move |mut client| {
            if self.transport != Transport::Ssh {
                let Reply::QuicOffer(offer) = client.request(Request::PrepareQuic {
                    name: self.name.clone(),
                    expected_id: self.id.clone(),
                })?
                else {
                    bail!("invalid QUIC response")
                };
                if let Some(offer) = offer {
                    ensure!(
                        self.id.as_ref().is_none_or(|id| *id == offer.session_id),
                        "session replaced"
                    );
                    self.id = Some(offer.session_id.clone());
                    if let Some(direct) = SessionClient::direct(offer, &cancel)? {
                        client = direct;
                    }
                }
                ensure!(
                    client.quic.is_some() || self.transport == Transport::Auto,
                    "QUIC unavailable"
                );
            }
            let args = wire::RemoteAttach {
                name: self.name.clone(),
                expected_id: self.id.clone(),
                preferred_pane,
                window: self.window,
                attempt: self.attempt,
            };
            let Reply::AttachedSession {
                name,
                id,
                ssh_share: true,
            } = client.request(Request::AttachRemote(args))?
            else {
                bail!("unexpected remote attachment")
            };
            ensure!(
                self.id.as_ref().is_none_or(|old| *old == id) && name == self.name,
                "session replaced"
            );
            self.id = Some(id);
            client.session_name = Some(name);
            client.remote = Some(self);
            client.configure_window(filter, take_size)?;
            client.prepare_window()?;
            Ok(client)
        })
    }
}

impl SessionClient {
    pub(crate) fn direct(offer: wire::QuicOffer, cancel: &Attempt) -> Result<Option<Self>> {
        let build = session_pipe::build_id()?;
        let Some((conn, mut tx, rx)) = shared_runtime()?.block_on(net::connect(&offer, cancel))?
        else {
            return Ok(None);
        };
        let _timer = net::startup_guard(conn.clone());
        wire::write(
            &mut tx,
            &net::Hello {
                version: wire::VERSION,
                build: build.clone(),
                token: offer.token,
            },
        )?;
        let stop = conn.clone();
        let mut client = Self::unverified(rx, tx, move || stop.close(0u32.into(), b"closed"), None);
        client.quic = Some(conn);
        client.read_hello(&build)?;
        Ok(Some(client))
    }
}

pub(super) fn start_lanes(conn: quinn::Connection, worker: Arc<WindowWorker>) -> Result<()> {
    thread::Builder::new()
        .name("session QUIC streams".into())
        .spawn(move || {
            let result = (|| -> Result<()> {
                let rt = shared_runtime()?;
                let mut pending = vec![Lane::Control, Lane::Asset, Lane::Image];
                while !pending.is_empty() {
                    let (tag, reader) = rt.block_on(async {
                        tokio::time::timeout(Duration::from_secs(10), async {
                            let mut stream = conn.accept_uni().await?;
                            let mut tag = [0];
                            stream.read_exact(&mut tag).await?;
                            Ok::<_, anyhow::Error>((tag[0], net::bridge(stream)?))
                        })
                        .await?
                    })?;
                    let index = pending
                        .iter()
                        .position(|&lane| lane as u8 == tag)
                        .context("duplicate or invalid QUIC lane")?;
                    let lane = pending.swap_remove(index);
                    let w = worker.clone();
                    thread::Builder::new()
                        .name("session QUIC receive".into())
                        .spawn(move || {
                            let result = w.read_lane(lane, reader);
                            w.aux_finished(result);
                        })?;
                }
                Ok(())
            })();
            if result.is_err() {
                worker.aux_finished(result);
            }
        })?;
    Ok(())
}

impl WindowWorker {
    fn read_lane(&self, lane: Lane, mut reader: net::Reader) -> Result<()> {
        let mut stream = laztty_wire::WindowReader::default();
        loop {
            if lane == Lane::Image {
                let body = stream.read_lane(&mut reader, WireCodec::Binary, lane)?;
                lock_or_recover(&self.state).images.receive(body)?;
                (self.wake)();
            } else {
                let push: wire::WindowPush =
                    stream.read_lane(&mut reader, WireCodec::Binary, lane)?;
                ensure!(push.is_asset() == (lane == Lane::Asset), "wrong push lane");
                self.receive_webview(push)?;
            }
        }
    }

    pub(super) fn aux_finished(&self, result: Result<()>) {
        if result.is_err() && !self.disconnect.closed() {
            // Let the view reader deliver a final Ended before cancelling all streams.
            thread::sleep(net::GRACE);
            self.finish(result);
        }
    }
}

use crate::session_frame::{DetachedImages, ImageBody, ImageId};
use std::collections::BTreeSet;

pub(super) type Panes = Vec<(u64, DetachedImages)>;

#[derive(Default)]
pub(super) struct Images {
    cache: WireImagePixelCache,
    pending: Option<Panes>,
    displayed: Panes,
    outstanding: BTreeSet<ImageId>,
    revision: Option<u64>,
    dirty: bool,
}
impl Images {
    pub(super) fn separate(snapshot: &mut Snapshot) -> Result<Panes> {
        let mut panes = Vec::new();
        let mut budget = laztty_terminal_api::MAX_FRAME_IMAGE_BYTES;
        for pane in &mut snapshot.panes {
            if let Some(images) = pane.frame.take_separate_images(&mut budget)? {
                panes.push((pane.id, images));
            } else {
                budget = budget
                    .checked_sub(pane.frame.image_byte_count())
                    .context("image limit exceeded")?;
            }
        }
        Ok(panes)
    }

    // Commit alongside the validated cell update. A later poll may complete
    // while the GUI is decoding the previous snapshot outside the lock.
    pub(super) fn stage(&mut self, mut panes: Panes) {
        for (_, images) in &mut panes {
            images.hydrate(&mut self.cache);
        }
        self.pending = Some(panes);
    }

    pub(super) fn present(&mut self, revision: u64) {
        if let Some(panes) = self.pending.take() {
            self.displayed = panes;
            self.revision = Some(revision);
            self.dirty = !self.displayed.is_empty();
        }
    }

    pub(super) fn poll(&mut self, after: u64) -> Option<Request> {
        if !self.outstanding.is_empty() {
            return None;
        }
        let panes = self.pending.as_ref().unwrap_or(&self.displayed);
        self.outstanding.extend(
            panes
                .iter()
                .flat_map(|(_, pane)| pane.missing())
                .take(wire::ASSET_REQUESTS),
        );
        (!self.outstanding.is_empty()).then(|| Request::PollImages {
            after,
            keys: self.outstanding.iter().copied().collect(),
        })
    }

    fn receive(&mut self, body: ImageBody) -> Result<()> {
        ensure!(self.outstanding.remove(&body.id()), "unsolicited image");
        body.cache(&mut self.cache)?;
        for (_, pane) in self
            .displayed
            .iter_mut()
            .chain(self.pending.iter_mut().flatten())
        {
            pane.hydrate(&mut self.cache);
        }
        self.dirty = true;
        Ok(())
    }
}

impl WindowConnection {
    pub(crate) fn update_images(
        &self,
        revision: u64,
        mut apply: impl FnMut(u64, Vec<laztty_terminal_api::ImagePlacement>),
    ) -> bool {
        let mut state = lock_or_recover(&self.window.state);
        let images = &mut state.images;
        if images.revision != Some(revision) || !std::mem::take(&mut images.dirty) {
            return false;
        }
        for (id, refs) in &images.displayed {
            apply(*id, refs.visible());
        }
        true
    }
}

#[test]
fn newer_snapshot_does_not_erase_images_while_gui_decodes_previous_view() -> Result<()> {
    use crate::session_frame::{ImageStore, WireFrame, test_frame};
    use laztty_terminal_api::MAX_FRAME_IMAGE_BYTES;
    let mut frame = test_frame();
    frame.next_image_frame = None;
    let mut budget = MAX_FRAME_IMAGE_BYTES;
    let mut wire = WireFrame::from_frame(&frame, &mut budget)?;
    let mut store = ImageStore::new();
    wire.separate_images(&mut store);
    let mut images = Images::default();
    let mut budget = MAX_FRAME_IMAGE_BYTES;
    images.stage(vec![(7, wire.take_separate_images(&mut budget)?.unwrap())]);
    assert!(matches!(
        images.poll(1),
        Some(Request::PollImages { after: 1, .. })
    ));
    images.present(1);
    images.stage(vec![]);
    for body in store.into_values() {
        images.receive(body)?;
    }
    assert_eq!(images.displayed[0].1.visible().len(), frame.images.len());
    images.present(2);
    assert!(images.displayed.is_empty());
    Ok(())
}
