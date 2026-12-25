//! A time limit shared by several script calls made for one event.

use std::time::Duration;

use rune_psychoscript::{ErrorKind, ScriptError};

/// Reads the calling thread's CPU time, or `None` where it cannot be read.
pub(super) type Clock = fn() -> Option<Duration>;

/// The clock the script VM charges its own time limit to.
pub(super) fn thread_cpu() -> Option<Duration> {
    rune_psychoscript::psychoscript::thread_clock::ThreadClock::current_now()
}

/// Each handler stays under the VM's per-call limit, so many handlers for one
/// event could still hold the GUI thread for that limit each. This budget caps
/// the handlers of one event together: once they have used `limit`, the rest
/// are skipped, so an event costs at most `limit` plus the last handler's call.
pub(super) struct EventBudget {
    clock: Clock,
    start: Option<Duration>,
    limit: Duration,
}

impl EventBudget {
    pub(super) fn start(limit: Duration, clock: Clock) -> Self {
        Self {
            clock,
            start: clock(),
            limit,
        }
    }

    /// Fails once the handlers run so far have used the whole limit. A clock
    /// that cannot be read never stops an event.
    pub(super) fn check(&self) -> Result<(), ScriptError> {
        let (Some(start), Some(now)) = (self.start, (self.clock)()) else {
            return Ok(());
        };
        if now.saturating_sub(start) < self.limit {
            return Ok(());
        }
        Err(ScriptError::new(
            ErrorKind::Runtime,
            format!(
                "event handlers used the {} ms time limit together; the remaining handlers were skipped",
                self.limit.as_millis()
            ),
        ))
    }
}

#[cfg(test)]
pub(super) mod test_clock {
    use std::{cell::Cell, time::Duration};

    thread_local! {
        static NOW: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        static STEP: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    }

    /// Makes every read of [`stepping`] advance by `step`, starting at zero.
    pub(in super::super) fn set_step(step: Duration) {
        NOW.with(|now| now.set(Duration::ZERO));
        STEP.with(|value| value.set(step));
    }

    pub(in super::super) fn stepping() -> Option<Duration> {
        let step = STEP.with(Cell::get);
        Some(NOW.with(|now| {
            let current = now.get();
            now.set(current + step);
            current
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unreadable() -> Option<Duration> {
        None
    }

    #[test]
    fn budget_ends_exactly_when_the_limit_is_used() {
        test_clock::set_step(Duration::from_millis(40));
        let budget = EventBudget::start(Duration::from_millis(100), test_clock::stepping);
        assert!(budget.check().is_ok()); // 40 ms
        assert!(budget.check().is_ok()); // 80 ms
        let error = budget.check().unwrap_err(); // 120 ms
        assert!(error.message.contains("100 ms"), "{}", error.message);
        assert_eq!(error.kind, ErrorKind::Runtime);

        test_clock::set_step(Duration::from_millis(50));
        let budget = EventBudget::start(Duration::from_millis(100), test_clock::stepping);
        assert!(budget.check().is_ok()); // 50 ms
        assert!(budget.check().is_err()); // exactly 100 ms
    }

    #[test]
    fn an_unreadable_clock_never_stops_an_event() {
        let budget = EventBudget::start(Duration::ZERO, unreadable);
        assert!(budget.check().is_ok());
    }
}
