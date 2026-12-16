use anyhow::{Context, Result, anyhow};
use std::thread::{self, ScopedJoinHandle};

pub(super) struct Pending<'scope, T>(Option<ScopedJoinHandle<'scope, Result<T>>>);

impl<T> Pending<'_, T> {
    pub(super) fn finish(&mut self) -> Result<T> {
        self.0
            .take()
            .context("the startup connection has already been taken")?
            .join()
            .map_err(|_| anyhow!("the startup connection worker panicked"))?
    }
}

/// Prepare the connection while the GUI thread initializes the hidden window.
pub(super) fn overlap<T: Send>(
    connect: impl FnOnce() -> Result<T> + Send,
    gui: impl FnOnce(&mut Pending<'_, T>) -> Result<()>,
) -> Result<()> {
    thread::scope(|scope| {
        let worker = thread::Builder::new()
            .name("laztty initial session connection".into())
            .spawn_scoped(scope, connect)
            .context("start the session connection worker")?;
        let mut pending = Pending(Some(worker));
        let result = gui(&mut pending);
        if pending.0.is_some() {
            // The event loop failed before the constructor could join our
            // worker. Finish it and drop any connection here, preserving
            // the order in which connection vs GUI errors are reported.
            drop(pending.finish()?);
        }
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn connection_and_gui_can_work_before_joining() {
        let (connection_started, started) = mpsc::channel();
        let (gui_ready, ready) = mpsc::channel();
        overlap(
            move || {
                connection_started.send(())?;
                ready.recv_timeout(Duration::from_secs(5))?;
                Ok("attached")
            },
            |pending| {
                started.recv_timeout(Duration::from_secs(5))?;
                gui_ready.send(())?;
                assert_eq!(pending.finish()?, "attached");
                Ok(())
            },
        )
        .unwrap();
    }

    #[test]
    fn an_early_gui_error_drops_the_unconsumed_connection() {
        let (peer, disconnected) = mpsc::channel::<()>();
        let error = overlap(move || Ok(peer), |_| Err(anyhow!("graphics error"))).unwrap_err();
        assert_eq!(error.to_string(), "graphics error");
        assert!(matches!(
            disconnected.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn an_early_connect_failure_is_not_masked_by_the_gui() {
        let error = overlap(
            || Err::<(), _>(anyhow!("attach error")),
            |_| Err(anyhow!("graphics error")),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "attach error");
    }
}
