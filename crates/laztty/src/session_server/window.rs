use super::{Attachment, GUEST_REQUEST_DENIED, Server, guest_can_request};
use crate::{
    session_pipe::{Access, Pipe},
    session_wire::{self as wire, Reply, Request, WindowReply},
};
use anyhow::{Context, Result, bail};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
};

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
    ) -> Result<()> {
        let (polls, pending) = mpsc::sync_channel(1);
        let feedback = Arc::new(Mutex::new(Feedback::default()));
        let updates = Arc::clone(&feedback);
        let session = Arc::clone(&attachment.session);
        let id = attachment.id;
        let mut writer = pipe.clone();
        thread::Builder::new()
            .name("session window output".into())
            .spawn(move || {
                for after in pending {
                    let view = session.poll(id, after, None).unwrap_or_else(error_reply);
                    let Feedback { copied, notice } = std::mem::take(&mut *updates.lock().unwrap());
                    let reply = WindowReply {
                        view,
                        clipboard: session.take_clipboard(id),
                        copied,
                        notice,
                    };
                    let result = if large_views {
                        wire::write_view(&mut writer, &reply)
                    } else {
                        wire::write_legacy_view(&mut writer, reply, |reply| &mut reply.view)
                    };
                    if result.is_err() {
                        writer.cancel();
                        break;
                    }
                }
            })?;

        let result = self.receive_window(pipe, attachment, access, &polls, &feedback);
        pipe.cancel();
        result
    }

    fn receive_window(
        &self,
        pipe: &mut Pipe,
        attachment: &Attachment,
        access: Access,
        polls: &mpsc::SyncSender<Option<u64>>,
        feedback: &Mutex<Feedback>,
    ) -> Result<()> {
        // Requests arrive in input order while frame capture, encoding and
        // transport writes run on a separate worker. The window asks for one
        // view at a time, carrying command feedback with the next view.
        loop {
            let request = wire::read(pipe)?;
            if access == Access::Guest && !guest_can_request(&request) {
                feedback.lock().unwrap().notice = Some(GUEST_REQUEST_DENIED.into());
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
                Request::WindowFocus { focused, epoch } => attachment
                    .session
                    .focus_window(attachment.id, focused, epoch)
                    .map(|()| Reply::Ok),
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
                Reply::CopiedOutput(text) => feedback.lock().unwrap().copied = Some(text),
                Reply::Error(message) => feedback.lock().unwrap().notice = Some(message),
                _ => bail!("unexpected session window command response"),
            }
        }
    }
}

fn error_reply(error: anyhow::Error) -> Reply {
    Reply::Error(format!("{error:#}"))
}
