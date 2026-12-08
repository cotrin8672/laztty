use super::{Attachment, Server};
use crate::{
    session_pipe::Pipe,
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
    pub(super) fn serve_window(&self, pipe: &mut Pipe, attachment: &Attachment) -> Result<()> {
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
                    if wire::write(&mut writer, &reply).is_err() {
                        writer.cancel();
                        break;
                    }
                }
            })?;

        let result = self.receive_window(pipe, attachment, &polls, &feedback);
        pipe.cancel();
        result
    }

    fn receive_window(
        &self,
        pipe: &mut Pipe,
        attachment: &Attachment,
        polls: &mpsc::SyncSender<Option<u64>>,
        feedback: &Mutex<Feedback>,
    ) -> Result<()> {
        // Requests arrive in input order while frame capture, encoding and
        // transport writes run on a separate worker. The window asks for one
        // view at a time and commands don't need a success acknowledgement.
        loop {
            let reply = match wire::read(pipe)? {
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
                Request::Command { layout, command } => self.command(attachment, layout, command),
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
