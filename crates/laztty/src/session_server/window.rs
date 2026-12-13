use super::{
    Attachment, GUEST_REQUEST_DENIED, Server, guest_can_request, session::PollOutcome,
    view::ViewWake,
};
use crate::{
    session_frame::{WireImageMetaCache, WireImageSent},
    session_pipe::{Access, Pipe},
    session_wire::{self as wire, ClipboardParts, Reply, Request, WindowReply, WireCodec},
};
use anyhow::{Context, Result, bail};
use laztty_core::lock_or_recover;
use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const LONG_POLL_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Default)]
struct Feedback {
    copied: Option<String>,
    notice: Option<String>,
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
        let (polls, pending) = mpsc::sync_channel(1);
        let feedback = Arc::new(Mutex::new(Feedback::default()));
        let updates = Arc::clone(&feedback);
        let session = Arc::clone(&attachment.session);
        let id = attachment.id;
        let wake = session.view_wake(id);
        let output_wake = wake.clone();
        let mut writer = pipe.clone();
        thread::Builder::new()
            .name("session window output".into())
            .spawn(move || {
                let mut confirmed_images =
                    (codec == WireCodec::Binary).then(WireImageMetaCache::default);
                let mut in_flight_images: Option<(u64, Vec<WireImageSent>)> = None;
                for after in pending {
                    if let Some((sent_rev, keys)) = in_flight_images.take()
                        && after == Some(sent_rev)
                        && let Some(cache) = &mut confirmed_images
                    {
                        cache.touch_or_confirm(&keys);
                    }
                    let idle_deadline = Instant::now() + LONG_POLL_TIMEOUT;
                    let (reply, next_in_flight) = loop {
                        let seq = output_wake.as_ref().map_or(0, |w| w.seq());
                        let outcome = session.poll_view(id, after, confirmed_images.as_ref());
                        let Feedback { copied, notice } =
                            std::mem::take(&mut *lock_or_recover(&updates));
                        let dnd = session.take_dnd(id);
                        let clipboard = session.take_clipboard(id);
                        let clipboard_read = session.offer_clipboard_read(id);
                        let program_prompt = session.take_program_prompt(id);
                        match outcome {
                            Ok(PollOutcome::Snapshot {
                                snapshot,
                                sent_assets,
                            }) => {
                                let next = if !sent_assets.is_empty() && confirmed_images.is_some()
                                {
                                    Some((snapshot.revision, sent_assets))
                                } else {
                                    None
                                };
                                break (
                                    WindowReply {
                                        dnd,
                                        view: Reply::Snapshot(snapshot),
                                        program_prompt,
                                        clipboard,
                                        copied,
                                        notice,
                                        clipboard_read,
                                    },
                                    next,
                                );
                            }
                            Ok(PollOutcome::Ended) => {
                                break (
                                    WindowReply {
                                        dnd,
                                        view: Reply::Ended,
                                        program_prompt: None,
                                        clipboard,
                                        copied,
                                        notice,
                                        clipboard_read,
                                    },
                                    None,
                                );
                            }
                            Ok(PollOutcome::Unchanged { image_deadline }) => {
                                let has_sideband = !dnd.is_empty()
                                    || clipboard.is_some()
                                    || copied.is_some()
                                    || notice.is_some()
                                    || clipboard_read.is_some()
                                    || program_prompt.is_some();
                                let now = Instant::now();
                                if has_sideband
                                    || now >= idle_deadline
                                    || output_wake.as_ref().is_none_or(|w| w.is_closed())
                                {
                                    break (
                                        WindowReply {
                                            dnd,
                                            view: Reply::Unchanged,
                                            program_prompt,
                                            clipboard,
                                            copied,
                                            notice,
                                            clipboard_read,
                                        },
                                        None,
                                    );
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
                                break (
                                    WindowReply {
                                        dnd,
                                        view: error_reply(error),
                                        program_prompt: None,
                                        clipboard,
                                        copied,
                                        notice,
                                        clipboard_read,
                                    },
                                    None,
                                );
                            }
                        }
                    };
                    in_flight_images = next_in_flight;
                    let result = if large_views {
                        wire::write_view_with(&mut writer, &reply, codec)
                    } else {
                        wire::write_legacy_view(&mut writer, reply, |reply| &mut reply.view)
                    };
                    if result.is_err() {
                        writer.cancel();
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
        polls: &mpsc::SyncSender<Option<u64>>,
        feedback: &Mutex<Feedback>,
        wake: Option<&ViewWake>,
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
                Request::Poll { after } => {
                    polls
                        .try_send(after)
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
