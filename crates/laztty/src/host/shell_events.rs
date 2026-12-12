use super::{Host, PaneId};
use crate::{
    config::{SHELL_CALLBACK_BUDGET, SHELL_CALLBACKS_PER_WAKE, ShellHandlers},
    session_wire::{PaneEvent, SHELL_EVENT_QUEUE_CAPACITY, ShellEventFilter},
};
use laztty_core::ShellEvent;
use laztty_core::{read_or_recover, write_or_recover};
use std::{
    sync::{
        RwLock,
        mpsc::{self, Receiver, SyncSender},
    },
    time::Instant,
};

pub(super) struct ShellNotifications {
    filter: RwLock<ShellEventFilter>,
    queue: SyncSender<PaneEvent>,
}

impl ShellNotifications {
    pub(super) fn new(handlers: &ShellHandlers) -> (Self, Receiver<PaneEvent>) {
        let (queue, events) = mpsc::sync_channel(SHELL_EVENT_QUEUE_CAPACITY);
        let filter = RwLock::new(handlers.filter());
        (Self { filter, queue }, events)
    }

    pub(super) fn update(&self, handlers: &ShellHandlers) {
        *write_or_recover(&self.filter) = handlers.filter();
    }

    pub(super) fn send(&self, pane_id: PaneId, event: ShellEvent) -> bool {
        if !read_or_recover(&self.filter).accepts(&event) {
            return false;
        }
        // The terminal worker also answers requests from the GUI thread.
        self.queue.try_send(PaneEvent { pane_id, event }).is_ok()
    }
}

impl Host {
    pub(super) fn poll_shell_events(&mut self) {
        let active_until = Instant::now() + SHELL_CALLBACK_BUDGET;
        for _ in 0..SHELL_CALLBACKS_PER_WAKE {
            let Ok(event) = self.shell_events.try_recv() else {
                return;
            };
            if self.focused && event.pane_id == self.session.active_id() {
                let result = self
                    .options
                    .shell_handlers
                    .dispatch(&event)
                    .and_then(|action| action.map_or(Ok(()), |action| self.perform(action)));
                if let Err(error) = result {
                    self.report_lua_error("Shell event error", error);
                }
                if self.exit {
                    return;
                }
            }
            if Instant::now() >= active_until {
                break;
            }
        }
        self.notifications.wake();
    }

    /// Shows the first Lua error until the configuration reloads.
    pub(super) fn report_lua_error(&mut self, heading: &str, error: anyhow::Error) {
        if self.shell_event_error.is_some() {
            return;
        }
        let message = format!("{heading}: {error:#}")
            .chars()
            .take(320)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>();
        tracing::warn!("{message}");
        self.shell_event_error = Some(message);
        self.invalidate();
    }
}
