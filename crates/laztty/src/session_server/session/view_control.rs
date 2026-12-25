use super::super::Server;
use super::{Session, View};
use crate::session_wire::{
    Reply, Request, ViewAction, ViewInfo, ViewInvocation, ViewList, unix_ms,
};
use anyhow::{Context, Result, ensure};
use std::{sync::mpsc, time::Duration};

const ACTION_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Default)]
pub(in crate::session_server) struct ViewActions {
    enabled: bool,
    next_ticket: u64,
    pending: Option<Pending>,
}

struct Pending {
    ticket: u64,
    message: Option<ViewInvocation>,
    answer: mpsc::Sender<Option<String>>,
}

impl ViewActions {
    fn queue(
        &mut self,
        pane_id: Option<u64>,
        action: ViewAction,
    ) -> Result<(u64, mpsc::Receiver<Option<String>>)> {
        ensure!(self.enabled, "view is not a local native window");
        ensure!(self.pending.is_none(), "another window action is pending");
        let ticket = self
            .next_ticket
            .checked_add(1)
            .context("view action ticket exhausted")?;
        self.next_ticket = ticket;
        let (answer, receiver) = mpsc::channel();
        self.pending = Some(Pending {
            ticket,
            message: Some(ViewInvocation {
                ticket,
                pane_id,
                action,
                expires_at_ms: unix_ms()
                    .saturating_add(u64::try_from(ACTION_TIMEOUT.as_millis()).unwrap_or(u64::MAX)),
            }),
            answer,
        });
        Ok((ticket, receiver))
    }

    fn take(&mut self) -> Option<ViewInvocation> {
        self.pending.as_mut()?.message.take()
    }

    fn cancel(&mut self, ticket: u64) -> Option<Pending> {
        if self.pending.as_ref()?.ticket == ticket {
            return self.pending.take();
        }
        None
    }

    fn cancel_undelivered(&mut self, ticket: u64) {
        // After dispatch, wait for the old acknowledgment before accepting another action.
        // Otherwise the next action might overtake one queued on a slow GUI.
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.message.is_some())
        {
            self.cancel(ticket);
        }
    }

    fn finish(&mut self, ticket: u64, error: Option<String>) -> Result<()> {
        let Some(pending) = self.pending.as_ref() else {
            return Ok(());
        };
        if pending.ticket != ticket {
            return Ok(());
        }
        ensure!(pending.message.is_none(), "view action was not delivered");
        if let Some(pending) = self.cancel(ticket) {
            let _ = pending.answer.send(error);
        }
        Ok(())
    }
}

fn controlled(view: &View) -> bool {
    view.host_desktop
        && view
            .window
            .as_ref()
            .is_some_and(super::UpdateWindow::belongs_to_peer)
        && view.actions.enabled
}

impl Server {
    pub(in crate::session_server) fn view_request(
        &self,
        request: Request,
        local_workspace: bool,
    ) -> Result<Reply> {
        ensure!(
            local_workspace,
            "window control requires a local logon owner"
        );
        match request {
            Request::ListViews { name } => Ok(Reply::Views(self.get(&name)?.list_views()?)),
            Request::InvokeView {
                name,
                session_id,
                view_id,
                pane_id,
                action,
            } => {
                let session = self.get(&name)?;
                ensure!(
                    session.id() == session_id,
                    "session {name:?} has been replaced"
                );
                session.invoke_view(view_id, pane_id, action)?;
                Ok(Reply::Ok)
            }
            _ => anyhow::bail!("start a session window before replying to an action"),
        }
    }
}

impl Session {
    pub(in crate::session_server) fn start_view_actions(&self, id: u64) {
        if let Some(view) = self
            .lock_live()
            .as_mut()
            .and_then(|live| live.views.get_mut(&id))
        {
            view.actions.enabled = view.host_desktop && view.window.is_some();
        }
    }

    pub(in crate::session_server) fn list_views(&self) -> Result<ViewList> {
        let guard = self.lock_live();
        let live = guard.as_ref().context("session has ended")?;
        Ok(ViewList {
            session_id: self.id().into(),
            views: live
                .views
                .iter()
                .filter(|(_, view)| controlled(view))
                .map(|(&view_id, view)| ViewInfo {
                    view_id,
                    pane_id: view.location.pane,
                })
                .collect(),
        })
    }

    pub(in crate::session_server) fn invoke_view(
        &self,
        id: u64,
        pane: Option<u64>,
        action: ViewAction,
    ) -> Result<()> {
        action.validate()?;
        let (ticket, receiver) = {
            let mut guard = self.lock_live();
            ensure!(!self.frozen(), "session is shutting down");
            let live = guard.as_mut().context("session has ended")?;
            let view = live
                .views
                .get_mut(&id)
                .filter(|view| controlled(view))
                .context("unknown local window view")?;
            action.validate_pane(pane, Some(view.location.pane))?;
            let ticket = view.actions.queue(pane, action)?;
            view.wake.notify();
            ticket
        };
        match receiver.recv_timeout(ACTION_TIMEOUT) {
            Ok(None) => Ok(()),
            Ok(Some(error)) => anyhow::bail!("{error}"),
            Err(error) => {
                if let Some(view) = self
                    .lock_live()
                    .as_mut()
                    .and_then(|live| live.views.get_mut(&id))
                {
                    view.actions.cancel_undelivered(ticket);
                }
                anyhow::bail!("window did not confirm the action; outcome unknown ({error})")
            }
        }
    }

    pub(in crate::session_server) fn take_view_action(&self, id: u64) -> Option<ViewInvocation> {
        self.lock_live()
            .as_mut()?
            .views
            .get_mut(&id)?
            .actions
            .take()
    }

    pub(in crate::session_server) fn finish_view_action(
        &self,
        id: u64,
        ticket: u64,
        error: Option<String>,
    ) -> Result<()> {
        let mut guard = self.lock_live();
        let view = guard
            .as_mut()
            .and_then(|live| live.views.get_mut(&id))
            .context("unknown window view")?;
        ensure!(controlled(view), "view is not a local native window");
        view.actions.finish(ticket, error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_delivery_matching_ack_and_no_retarget_on_timeout() {
        let mut queue = ViewActions::default();
        assert!(queue.queue(None, ViewAction::IncreaseFontSize).is_err());
        queue.enabled = true;
        let (ticket, receiver) = queue.queue(None, ViewAction::IncreaseFontSize).unwrap();
        assert!(queue.queue(None, ViewAction::ResetFontSize).is_err());
        assert!(queue.finish(ticket, None).is_err());
        assert_eq!(queue.take().unwrap().ticket, ticket);
        assert!(queue.take().is_none());
        queue.finish(ticket + 1, None).unwrap();
        assert!(receiver.try_recv().is_err());
        queue.finish(ticket, None).unwrap();
        assert_eq!(receiver.recv().unwrap(), None);
        let (ticket2, receiver2) = queue.queue(None, ViewAction::ResetFontSize).unwrap();
        assert!(ticket2 > ticket);
        queue.finish(ticket, None).unwrap();
        assert!(receiver2.try_recv().is_err());
        queue.cancel_undelivered(ticket2);
        assert!(queue.pending.is_none());
        assert!(queue.take().is_none());
        assert!(receiver2.recv().is_err());
        let (ticket3, receiver3) = queue.queue(None, ViewAction::ResetFontSize).unwrap();
        assert_eq!(queue.take().unwrap().ticket, ticket3);
        queue.cancel_undelivered(ticket3);
        assert!(queue.queue(None, ViewAction::IncreaseFontSize).is_err());
        drop(receiver3); // the CLI gave up while the GUI still had the action
        queue.finish(ticket3, None).unwrap();
        assert!(queue.queue(None, ViewAction::IncreaseFontSize).is_ok());
    }

    #[test]
    fn pane_actions_require_a_live_specific_target() {
        let action = ViewAction::PasteFrom;
        assert!(action.validate_pane(Some(5), Some(5)).is_ok());
        for pane in [None, Some(6)] {
            assert!(action.validate_pane(pane, Some(5)).is_err());
        }
        assert!(action.validate_pane(Some(5), None).is_err());
        assert!(
            ViewAction::ResetFontSize
                .validate_pane(Some(5), Some(5))
                .is_err()
        );
    }
}
