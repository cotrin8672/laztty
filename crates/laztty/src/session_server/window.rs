use super::{Attachment, Server, session::PollOutcome, view::ViewWake};
use crate::lock_or_recover;
use crate::{
    session_frame::{WireImageMetaCache, WireImageSent},
    session_pipe::{Pipe, Scope},
    session_wire::{self as wire, ClipboardParts, Reply, Request, WindowReply, WireCodec},
};
use anyhow::{Context, Result, bail};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const LONG_POLL_TIMEOUT: Duration = Duration::from_millis(250);

struct ViewPoll {
    images: Vec<crate::session_frame::ImageId>,
    after: Option<u64>,
    resync: bool,
}

// Pipe views confirm inline pixels on the next poll. A QUIC view keeps
// only the pixels the client may request from its most recent snapshot.
enum ImageDelivery {
    Inline {
        confirmed: WireImageMetaCache,
        sent: Option<(u64, Vec<WireImageSent>)>,
    },
    Separate {
        sender: mpsc::SyncSender<Vec<crate::session_frame::ImageBody>>,
        previous: Option<u64>,
        store: crate::session_frame::ImageStore,
    },
}

impl ImageDelivery {
    fn begin(&mut self, poll: &ViewPoll) -> Result<Option<&WireImageMetaCache>> {
        match self {
            Self::Inline { confirmed, sent } => {
                anyhow::ensure!(poll.images.is_empty(), "no image stream");
                if let Some((rev, keys)) = sent.take()
                    && poll.after == Some(rev)
                {
                    confirmed.touch_or_confirm(&keys);
                }
                Ok(Some(confirmed))
            }
            Self::Separate {
                sender,
                previous,
                store,
            } => {
                if !poll.images.is_empty() {
                    anyhow::ensure!(poll.after == *previous, "stale image request");
                    let batch = poll
                        .images
                        .iter()
                        .map(|key| store.get(key).cloned())
                        .collect::<Option<Vec<_>>>()
                        .context("unknown image")?;
                    sender
                        .try_send(batch)
                        .map_err(|_| anyhow::anyhow!("image stream unavailable"))?;
                }
                Ok(None)
            }
        }
    }

    fn prepare(&mut self, snapshot: &mut wire::Snapshot, keys: Vec<WireImageSent>) {
        match self {
            Self::Inline { sent, .. } => {
                *sent = (!keys.is_empty()).then_some((snapshot.revision, keys));
            }
            Self::Separate {
                previous, store, ..
            } => {
                *previous = Some(snapshot.revision);
                store.clear();
                for pane in &mut snapshot.panes {
                    pane.frame.separate_images(store);
                }
            }
        }
    }
}

impl ViewPoll {
    fn reply(
        &self,
        session: &super::Session,
        id: u64,
        wake: Option<&ViewWake>,
        updates: &Mutex<Feedback>,
        confirmed_images: Option<&WireImageMetaCache>,
    ) -> (WindowReply, Vec<WireImageSent>) {
        let idle_deadline = Instant::now() + LONG_POLL_TIMEOUT;
        loop {
            let seq = wake.map_or(0, |w| w.seq());
            let outcome = session.poll_view(id, self.capture_after(), confirmed_images);
            let Feedback {
                copied,
                notice,
                link,
            } = std::mem::take(&mut *lock_or_recover(updates));
            let mut reply = WindowReply {
                view_action: session.take_view_action(id),
                link,
                dnd: session.take_dnd(id),
                view: Reply::Unchanged,
                clipboard: session.take_clipboard(id),
                clipboard_read: session.offer_clipboard_read(id),
                copied,
                notice,
                program_prompt: None,
            };
            match outcome {
                Ok(PollOutcome::Snapshot {
                    snapshot,
                    sent_assets,
                }) => {
                    reply.view = Reply::Snapshot(snapshot);
                    reply.program_prompt = session.take_program_prompt(id);
                    return (reply, sent_assets);
                }
                Ok(PollOutcome::Ended) => {
                    reply.view = Reply::Ended;
                    return (reply, Vec::new());
                }
                Ok(PollOutcome::Unchanged { image_deadline }) => {
                    reply.program_prompt = session.take_program_prompt(id);
                    let now = Instant::now();
                    if reply.has_updates()
                        || now >= idle_deadline
                        || wake.is_none_or(|w| w.is_closed())
                    {
                        return (reply, Vec::new());
                    }
                    let wait_until = image_deadline
                        .map_or(idle_deadline, |deadline| deadline.min(idle_deadline));
                    let timeout = wait_until.saturating_duration_since(now);
                    if !timeout.is_zero()
                        && let Some(wake) = wake
                    {
                        wake.wait_timeout(seq, timeout);
                    }
                }
                Err(error) => {
                    reply.view = error_reply(error);
                    return (reply, Vec::new());
                }
            }
        }
    }

    fn capture_after(&self) -> Option<u64> {
        if self.resync { None } else { self.after }
    }
}

mod delivery;
pub(super) use delivery::PushSink;
use delivery::push_sink;

#[derive(Default)]
struct Feedback {
    link: Option<crate::session_wire::LinkResult>,
    copied: Option<String>,
    notice: Option<String>,
}

impl WindowReply {
    fn has_updates(&self) -> bool {
        self.view_action.is_some()
            || !self.dnd.is_empty()
            || self.link.is_some()
            || self.clipboard.is_some()
            || self.copied.is_some()
            || self.notice.is_some()
            || self.clipboard_read.is_some()
            || self.program_prompt.is_some()
    }
}

type Output = Arc<Mutex<Box<dyn std::io::Write + Send>>>;
fn output(writer: impl std::io::Write + Send + 'static) -> Output {
    Arc::new(Mutex::new(Box::new(writer)))
}

pub(super) struct Outputs {
    view: Output,
    control: Output,
    asset: Output,
    image: Option<crate::session_quic::Writer>,
    cancel: super::Cancel,
    connection: Option<quinn::Connection>,
}

impl Outputs {
    pub(super) fn quic(
        view: crate::session_quic::Writer,
        conn: &quinn::Connection,
    ) -> Result<Self> {
        use crate::session_quic as net;
        laztty_win_ipc::shared_runtime()?.block_on(async {
            Ok(Self {
                view: output(view),
                control: output(net::lane(conn, wire::Lane::Control).await?),
                asset: output(net::lane(conn, wire::Lane::Asset).await?),
                image: Some(net::lane(conn, wire::Lane::Image).await?),
                cancel: net::cancel(conn),
                connection: Some(conn.clone()),
            })
        })
    }
}

impl Server {
    pub(super) fn serve_window(&self, pipe: &mut Pipe, attachment: &Attachment) -> Result<()> {
        let writer = output(pipe.clone());
        let stop = pipe.clone();
        self.run_window(
            pipe,
            attachment,
            Outputs {
                view: writer.clone(),
                control: writer.clone(),
                asset: writer,
                image: None,
                cancel: Arc::new(move || stop.cancel()),
                connection: None,
            },
        )
    }

    pub(super) fn run_window(
        &self,
        pipe: &mut impl std::io::Read,
        attachment: &Attachment,
        outputs: Outputs,
    ) -> Result<()> {
        let codec = WireCodec::Binary;
        let (polls, pending) = mpsc::sync_channel::<ViewPoll>(1);
        let feedback = Arc::new(Mutex::new(Feedback::default()));
        let updates = Arc::clone(&feedback);
        let session = Arc::clone(&attachment.session);
        let id = attachment.id;
        let wake = session.view_wake(id);
        let output_wake = wake.clone();
        let Outputs {
            view: writer,
            control,
            asset,
            image,
            cancel,
            connection,
        } = outputs;
        let sink = push_sink(&cancel, &control, &asset, codec)?;
        attachment.session.subscribe_webviews(attachment.id, sink)?;
        let mut images = match image {
            Some(writer) => ImageDelivery::Separate {
                sender: delivery::images(writer, cancel.clone())?,
                previous: None,
                store: Default::default(),
            },
            None => ImageDelivery::Inline {
                confirmed: Default::default(),
                sent: None,
            },
        };
        let stop = cancel.clone();
        if self.scope == Scope::Logon {
            session.start_view_actions(id);
        }
        thread::Builder::new()
            .name("session window output".into())
            .spawn(move || {
                for poll in pending {
                    let Ok(cache) = images.begin(&poll) else {
                        stop();
                        break;
                    };
                    let (mut reply, sent) =
                        poll.reply(&session, id, output_wake.as_deref(), &updates, cache);
                    if let Reply::Snapshot(snapshot) = &mut reply.view {
                        images.prepare(snapshot, sent);
                    }
                    let result = wire::write_window(&writer, codec, wire::Lane::View, &reply);
                    if matches!(reply.view, Reply::Ended)
                        && let Some(conn) = &connection
                    {
                        // Let the client consume Ended before releasing the auxiliary lanes.
                        drop(writer);
                        if let Ok(rt) = laztty_win_ipc::shared_runtime() {
                            rt.block_on(async {
                                let _ =
                                    tokio::time::timeout(crate::session_quic::GRACE, conn.closed())
                                        .await;
                            });
                        }
                        stop();
                        break;
                    }
                    if result.is_err() {
                        stop();
                        break;
                    }
                }
            })?;

        let result =
            self.receive_window(pipe, attachment, codec, &polls, &feedback, wake.as_deref());
        cancel();
        if let Some(wake) = &wake {
            wake.close();
        }
        result
    }

    fn receive_window(
        &self,
        pipe: &mut impl std::io::Read,
        attachment: &Attachment,
        codec: WireCodec,
        polls: &mpsc::SyncSender<ViewPoll>,
        feedback: &Arc<Mutex<Feedback>>,
        wake: Option<&ViewWake>,
    ) -> Result<()> {
        // Requests arrive in input order while frame capture, encoding and
        // transport writes run on a separate worker. The window asks for one
        // view at a time, carrying command feedback with the next view.
        let mut clipboard_reply = ClipboardParts::default();
        loop {
            let request = wire::read_with(pipe, codec)?;
            let reply = match request {
                Request::Webview(request) => attachment
                    .session
                    .webview(attachment.id, request)
                    .map(|()| Reply::Ok),
                Request::ViewActionResult { ticket, error } => {
                    attachment
                        .session
                        .finish_view_action(attachment.id, ticket, error)?;
                    continue;
                }
                Request::LinkAt(point) => {
                    let link = attachment.session.link_at(
                        attachment.id,
                        point,
                        self.scope == crate::session_pipe::Scope::Logon,
                    );
                    lock_or_recover(feedback).link =
                        Some(crate::session_wire::LinkResult { point, link });
                    if let Some(wake) = wake {
                        wake.notify();
                    }
                    continue;
                }
                Request::PollImages { after, keys } => {
                    anyhow::ensure!(
                        !keys.is_empty()
                            && keys.len() <= wire::ASSET_REQUESTS
                            && keys.iter().collect::<std::collections::HashSet<_>>().len()
                                == keys.len(),
                        "invalid image request"
                    );
                    polls
                        .try_send(ViewPoll {
                            after: Some(after),
                            resync: false,
                            images: keys,
                        })
                        .context("session window poll queue is full")?;
                    continue;
                }
                Request::PollCells { after, resync } => {
                    polls
                        .try_send(ViewPoll {
                            after,
                            resync,
                            images: Vec::new(),
                        })
                        .context("session window poll queue is full")?;
                    continue;
                }
                Request::Scroll { layout, scroll } => attachment
                    .session
                    .scroll(attachment.id, layout, scroll)
                    .map(|()| Reply::Ok),
                Request::WindowFocus { focused, epoch } => attachment
                    .session
                    .focus_window(attachment.id, focused, epoch)
                    .map(|()| Reply::Ok),
                Request::ClipboardReply { id, text, part } => {
                    let text = match text {
                        Some(text) => match clipboard_reply.accept(part, text) {
                            Some(text) => Some(text),
                            None if clipboard_reply.waiting() => continue,
                            // An out-of-order part discards the text and denies.
                            None => None,
                        },
                        None => {
                            clipboard_reply.clear();
                            None
                        }
                    };
                    attachment
                        .session
                        .answer_clipboard_read(attachment.id, id, text);
                    continue;
                }
                Request::Command {
                    layout,
                    command:
                        wire::Command::DecideProgram {
                            id,
                            action:
                                action @ (wire::ProgramAction::Resume | wire::ProgramAction::Automatic),
                        },
                } => {
                    let feedback = Arc::clone(feedback);
                    let wake = attachment.session.view_wake(attachment.id);
                    let automatic = action == wire::ProgramAction::Automatic;
                    attachment.session.resume_from_window(
                        attachment.id,
                        layout,
                        id,
                        automatic,
                        move |error| {
                            lock_or_recover(&feedback).notice = Some(format!("{error:#}"));
                            if let Some(wake) = wake {
                                wake.notify();
                            }
                        },
                    )
                }
                Request::Command { layout, command } => {
                    self.command(attachment, layout, None, command)
                }
                Request::PaneCommand { pane_id, command } => {
                    self.command(attachment, None, Some(pane_id), command)
                }
                _ => bail!("unexpected request on a session window connection"),
            };
            match reply.unwrap_or_else(error_reply) {
                Reply::Ok | Reply::Ended => (),
                Reply::CopiedOutput(text) => {
                    lock_or_recover(feedback).copied = Some(text);
                    if let Some(wake) = wake {
                        wake.notify();
                    }
                }
                Reply::Error(message) => {
                    lock_or_recover(feedback).notice = Some(message);
                    if let Some(wake) = wake {
                        wake.notify();
                    }
                }
                _ => bail!("unexpected session window command response"),
            }
        }
    }
}

fn error_reply(error: anyhow::Error) -> Reply {
    Reply::Error(format!("{error:#}"))
}
