use super::{Reply, Request, Scope, SessionClient, wire};
use anyhow::{Context, Result, bail};
use std::path::PathBuf;

pub(crate) struct LocalSession {
    scope: Scope,
    name: String,
    id: String,
}

impl SessionClient {
    pub(super) fn attached_session(&mut self) -> Result<Option<LocalSession>> {
        if !self.local_pipe
            || self.window_started
            || !self
                .features
                .iter()
                .any(|f| f == wire::FEATURE_LOCAL_SESSION)
        {
            return Ok(None);
        }
        let Reply::AttachedSession {
            name,
            id,
            ssh_share,
        } = self.request(Request::AttachedSession)?
        else {
            bail!("unexpected session identity response")
        };
        Ok(Some(LocalSession {
            scope: if ssh_share {
                Scope::SshShare
            } else {
                Scope::Logon
            },
            name,
            id,
        }))
    }
}

impl LocalSession {
    /// A terminal label can contain an SSH path. Only use the resolved local
    /// directory of the same session generation for a new window.
    pub(crate) fn directory(&self, pane: u64) -> Result<PathBuf> {
        let mut client = SessionClient::connect(self.scope, false)?;
        let reply = client.request(Request::Control {
            name: self.name.clone(),
            session_id: Some(self.id.clone()),
            operation: wire::Control::Panes {},
        })?;
        let Reply::Controlled(wire::ControlReply::Panes { panes }) = reply else {
            bail!("unexpected pane list response")
        };
        let pane = panes
            .into_iter()
            .find(|p| p.pane_id == pane)
            .context("pane has ended")?;
        Ok(pane.cwd.into())
    }
}
