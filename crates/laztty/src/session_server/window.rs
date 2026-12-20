use super::{
    Attachment, GUEST_REQUEST_DENIED, Server, guest_can_request, session::PollOutcome,
    view::ViewWake,
};
use crate::lock_or_recover;
use crate::{
    session_frame::{WireImageMetaCache, WireImageSent},
    session_pipe::{Access, Pipe},
    session_wire::{self as wire, ClipboardParts, Reply, Request, WindowReply, WireCodec},
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const LONG_POLL_TIMEOUT: Duration = Duration::from_millis(250);

struct ViewPoll {
    after: Option<u64>,
    cell_deltas: bool,
    resync: bool,
}

impl ViewPoll {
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
        !self.dnd.is_empty()
            || self.link.is_some()
            || self.clipboard.is_some()
            || self.copied.is_some()
            || self.notice.is_some()
            || self.clipboard_read.is_some()
            || self.program_prompt.is_some()
    }
}

fn subscribe(
    pipe: &Pipe,
    writer: &Arc<Mutex<Pipe>>,
    codec: WireCodec,
    attachment: &Attachment,
    access: Access,
    large_views: bool,
) -> Result<Option<PushSink>> {
    if !large_views {
        return Ok(None);
    }
    let sink = push_sink(pipe, writer, codec)?;
    attachment
        .session
        .subscribe_webviews(attachment.id, Arc::clone(&sink), false)?;
    Ok((access == Access::Guest).then_some(sink))
}

impl Server {
    pub(super) fn serve_window(
        &self,
        pipe: &mut Pipe,
        attachment: &Attachment,
        access: Access,
        large_views: bool,
        codec: WireCodec,
    ) -> Result<()> {
        let (polls, pending) = mpsc::sync_channel::<ViewPoll>(1);
        let feedback = Arc::new(Mutex::new(Feedback::default()));
        let updates = Arc::clone(&feedback);
        let session = Arc::clone(&attachment.session);
        let id = attachment.id;
        let wake = session.view_wake(id);
        let output_wake = wake.clone();
        let writer = Arc::new(Mutex::new(pipe.clone()));
        let cancel = pipe.clone();
        let push = subscribe(pipe, &writer, codec, attachment, access, large_views)?;
        thread::Builder::new()
            .name("session window output".into())
            .spawn(move || {
                let mut confirmed_images =
                    (codec == WireCodec::Binary).then(WireImageMetaCache::default);
                let mut in_flight_images: Option<(u64, Vec<WireImageSent>)> = None;
                for poll in pending {
                    if let Some((sent_rev, keys)) = in_flight_images.take()
                        && poll.after == Some(sent_rev)
                        && let Some(cache) = &mut confirmed_images
                    {
                        cache.touch_or_confirm(&keys);
                    }
                    let idle_deadline = Instant::now() + LONG_POLL_TIMEOUT;
                    let (reply, next_in_flight) = loop {
                        let seq = output_wake.as_ref().map_or(0, |w| w.seq());
                        let outcome = session.poll_view(
                            id,
                            poll.capture_after(),
                            confirmed_images.as_ref(),
                            poll.cell_deltas,
                        );
                        let Feedback {
                            copied,
                            notice,
                            link,
                        } = std::mem::take(&mut *lock_or_recover(&updates));
                        let mut reply = WindowReply {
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
                                let next = (!sent_assets.is_empty() && confirmed_images.is_some())
                                    .then_some((snapshot.revision, sent_assets));
                                reply.view = Reply::Snapshot(snapshot);
                                reply.program_prompt = session.take_program_prompt(id);
                                break (reply, next);
                            }
                            Ok(PollOutcome::Ended) => {
                                reply.view = Reply::Ended;
                                break (reply, None);
                            }
                            Ok(PollOutcome::Unchanged { image_deadline }) => {
                                reply.program_prompt = session.take_program_prompt(id);
                                let now = Instant::now();
                                if reply.has_updates()
                                    || now >= idle_deadline
                                    || output_wake.as_ref().is_none_or(|w| w.is_closed())
                                {
                                    break (reply, None);
                                }
                                let wait_until = image_deadline
                                    .map_or(idle_deadline, |deadline| deadline.min(idle_deadline));
                                let timeout = wait_until.saturating_duration_since(now);
                                if !timeout.is_zero()
                                    && let Some(wake) = &output_wake
                                {
                                    wake.wait_timeout(seq, timeout);
                                }
                            }
                            Err(error) => {
                                reply.view = error_reply(error);
                                break (reply, None);
                            }
                        }
                    };
                    in_flight_images = next_in_flight;
                    let result = if large_views {
                        wire::write_window(&writer, codec, wire::Lane::View, &reply)
                    } else {
                        wire::write_legacy_view(&mut *lock_or_recover(&writer), reply, |reply| {
                            &mut reply.view
                        })
                    };
                    if result.is_err() {
                        cancel.cancel();
                        break;
                    }
                }
            })?;

        let result = self.receive_window(
            pipe,
            attachment,
            access,
            codec,
            &polls,
            &feedback,
            wake.as_deref(),
            push,
        );
        pipe.cancel();
        if let Some(wake) = &wake {
            wake.close();
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn receive_window(
        &self,
        pipe: &mut Pipe,
        attachment: &Attachment,
        access: Access,
        codec: WireCodec,
        polls: &mpsc::SyncSender<ViewPoll>,
        feedback: &Arc<Mutex<Feedback>>,
        wake: Option<&ViewWake>,
        mut push: Option<PushSink>,
    ) -> Result<()> {
        // Requests arrive in input order while frame capture, encoding and
        // transport writes run on a separate worker. The window asks for one
        // view at a time, carrying command feedback with the next view.
        let mut clipboard_reply = ClipboardParts::default();
        loop {
            let request = wire::read_with(pipe, codec)?;
            if access == Access::Guest && !guest_can_request(&request) {
                lock_or_recover(feedback).notice = Some(GUEST_REQUEST_DENIED.into());
                if let Some(wake) = wake {
                    wake.notify();
                }
                continue;
            }
            let reply = match request {
                Request::EnableWebviews => {
                    let sink = push.take().context("unexpected WebView subscription")?;
                    attachment
                        .session
                        .subscribe_webviews(attachment.id, sink, true)?;
                    continue;
                }
                Request::Webview(request) => attachment
                    .session
                    .webview(attachment.id, request)
                    .map(|()| Reply::Ok),
                Request::LinkAt(point) => {
                    let link = attachment.session.link_at(attachment.id, point);
                    lock_or_recover(feedback).link =
                        Some(crate::session_wire::LinkResult { point, link });
                    if let Some(wake) = wake {
                        wake.notify();
                    }
                    continue;
                }
                Request::Poll { after } => {
                    polls
                        .try_send(ViewPoll {
                            after,
                            cell_deltas: false,
                            resync: false,
                        })
                        .context("session window poll queue is full")?;
                    continue;
                }
                Request::PollCells { after, resync } => {
                    ensure!(
                        codec == WireCodec::Binary,
                        "cell deltas require binary window framing"
                    );
                    polls
                        .try_send(ViewPoll {
                            after,
                            cell_deltas: true,
                            resync,
                        })
                        .context("session window poll queue is full")?;
                    continue;
                }
                Request::Scroll { layout, scroll, .. } => attachment
                    .session
                    .scroll(attachment.id, layout, scroll)
                    .map(|()| Reply::Ok),
                Request::WindowFocus {
                    focused,
                    epoch,
                    clipboard_transfer,
                } => attachment
                    .session
                    .focus_window(attachment.id, focused, epoch, clipboard_transfer)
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
                            action: wire::ProgramAction::Resume,
                        },
                } => {
                    let feedback = Arc::clone(feedback);
                    let wake = attachment.session.view_wake(attachment.id);
                    attachment
                        .session
                        .resume_from_window(attachment.id, layout, id, move |error| {
                            lock_or_recover(&feedback).notice = Some(format!("{error:#}"));
                            if let Some(wake) = wake {
                                wake.notify();
                            }
                        })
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
