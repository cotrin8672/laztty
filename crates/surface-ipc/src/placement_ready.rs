//! Only admission is timed. The admission winner owns the sole result sender,
//! so a timeout can never undo a committed change or report a false failure.
use crate::server::HANDSHAKE;
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::{oneshot, watch};

type Outcome = Result<(), String>;
type Completion = oneshot::Sender<Outcome>;

struct Admission {
    deadline: Instant,
    pending: Mutex<Option<Completion>>,
    closed: watch::Receiver<bool>,
    disconnected: watch::Receiver<bool>,
}

pub struct PlacementReady(Arc<Admission>);
pub struct AcceptedPlacement(Completion);
pub(super) struct Waiting {
    admission: Arc<Admission>,
    result: oneshot::Receiver<Outcome>,
}

impl Admission {
    // Check the deadline while holding the lock, not when entering the queue.
    fn decide(&self, accept: bool, now: impl FnOnce() -> Instant) -> Option<AcceptedPlacement> {
        let mut pending = self.pending.lock().expect("placement admission");
        let sender = pending.take()?;
        let expired = now() >= self.deadline;
        if accept
            && !expired
            && !*self.closed.borrow()
            && !*self.disconnected.borrow()
            && !sender.is_closed()
        {
            return Some(AcceptedPlacement(sender));
        }
        drop(pending);
        let error = if expired { "timeout" } else { "owner_gone" };
        let _ = sender.send(Err(error.into()));
        None
    }
}

impl PlacementReady {
    pub(super) fn new(
        closed: watch::Receiver<bool>,
        disconnected: watch::Receiver<bool>,
    ) -> (Self, Waiting) {
        let (sender, result) = oneshot::channel();
        let admission = Arc::new(Admission {
            deadline: Instant::now() + HANDSHAKE,
            pending: Mutex::new(Some(sender)),
            closed,
            disconnected,
        });
        (Self(admission.clone()), Waiting { admission, result })
    }

    /// Call before validating or mutating terminal state. None means cancelled.
    pub fn accept(self) -> Option<AcceptedPlacement> {
        self.0.decide(true, Instant::now)
    }
}

impl Drop for PlacementReady {
    fn drop(&mut self) {
        self.0.decide(false, Instant::now);
    }
}

impl AcceptedPlacement {
    pub fn complete(self, result: Outcome) {
        let _ = self.0.send(result);
    }
}

impl Waiting {
    pub(super) async fn wait(mut self) -> Result<Outcome, oneshot::error::RecvError> {
        let mut closed = self.admission.closed.clone();
        tokio::select! {
            result=&mut self.result=>return result,
            _=tokio::time::sleep_until(self.admission.deadline.into())=>(),
            _=closed.wait_for(|closed| *closed)=>(),
        }
        self.admission.decide(false, Instant::now);
        self.result.await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (PlacementReady, Waiting) {
        PlacementReady::new(watch::channel(false).1, watch::channel(false).1)
    }

    #[test]
    fn deadline_and_admission_have_one_winner() {
        for waiter_first in [true, false] {
            let (ready, mut waiting) = pair();
            let deadline = waiting.admission.deadline;
            if waiter_first {
                waiting.admission.decide(false, || deadline);
            }
            assert!(ready.0.decide(true, || deadline).is_none());
            assert_eq!(waiting.result.try_recv().unwrap(), Err("timeout".into()));
        }
        let (ready, mut waiting) = pair();
        let accepted = ready.accept().unwrap();
        waiting
            .admission
            .decide(false, || waiting.admission.deadline);
        assert_eq!(
            waiting.result.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        );
        accepted.complete(Ok(()));
        assert_eq!(waiting.result.try_recv().unwrap(), Ok(()));
    }

    #[test]
    fn lost_result_after_acceptance_is_a_transport_failure() {
        let (ready, mut waiting) = pair();
        drop(ready.accept().unwrap());
        assert_eq!(
            waiting.result.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        );
    }
}
