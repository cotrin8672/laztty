use super::{Host, PaneId};
use crate::config::UserVarHandlers;
use std::{
    collections::BTreeSet,
    sync::{
        Arc, OnceLock, RwLock,
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant},
};

pub(super) struct UserVarEvent {
    // Shell output may arrive before its pane has been inserted into the mux.
    source: Arc<OnceLock<PaneId>>,
    name: String,
    value: String,
}

pub(super) struct UserVarNotifications {
    names: RwLock<BTreeSet<String>>,
    queue: SyncSender<UserVarEvent>,
}

impl UserVarNotifications {
    pub(super) fn new(handlers: &UserVarHandlers) -> (Self, Receiver<UserVarEvent>) {
        let (queue, events) = mpsc::sync_channel(64);
        let names = RwLock::new(handlers.names().map(str::to_owned).collect());
        (Self { names, queue }, events)
    }

    pub(super) fn update(&self, handlers: &UserVarHandlers) {
        *self.names.write().unwrap() = handlers.names().map(str::to_owned).collect();
    }

    pub(super) fn send(&self, source: &Arc<OnceLock<PaneId>>, name: String, value: String) -> bool {
        if !self.names.read().unwrap().contains(&name) {
            return false;
        }
        // The parser notifies after releasing the screen lock. Backpressure
        // here bounds the queue while preserving separate assignments.
        self.queue
            .send(UserVarEvent {
                source: source.clone(),
                name,
                value,
            })
            .is_ok()
    }
}

impl Host {
    pub(super) fn poll_user_vars(&mut self) {
        let active_until = Instant::now() + Duration::from_millis(4);
        for _ in 0..16 {
            let Ok(event) = self.user_var_events.try_recv() else {
                return;
            };
            if let Some(&pane) = event.source.get()
                && pane == self.session.active_id()
            {
                let result = self
                    .options
                    .user_var_handlers
                    .dispatch(pane, &event.name, &event.value)
                    .and_then(|action| action.map_or(Ok(()), |action| self.perform(action)));
                if let Err(error) = result
                    && self.user_var_error.is_none()
                {
                    let message = format!("User variable error: {error:#}")
                        .chars()
                        .take(320)
                        .map(|c| if c.is_control() { ' ' } else { c })
                        .collect::<String>();
                    eprintln!("laztty: {message}");
                    self.user_var_error = Some(message);
                    self.invalidate();
                }
                if self.exit {
                    return;
                }
            }
            if Instant::now() >= active_until {
                break;
            }
        }
        self.notifications.wake(&self.output_proxy);
    }
}
