//! Pending multi-key mappings. Native input, Lua and the clock are adapters;
//! matching a prefix and deciding which original events survive are not.
use super::Replay;

pub(crate) struct Sequence<C, K, E, A> {
    prefix: Vec<C>,
    pub(crate) fallback: Replay<K, E, A>,
}
impl<C, K, E, A> Default for Sequence<C, K, E, A> {
    fn default() -> Self {
        Self {
            prefix: Vec::new(),
            fallback: Replay::default(),
        }
    }
}
pub(crate) enum Next<A, B> {
    Wait,
    Action(A),
    Deferred(B),
    Retry(B),
}

impl<C, K: Eq, E, A> Sequence<C, K, E, A> {
    #[cfg(kani)]
    pub(super) fn bounded_for_proof(n: usize) -> Self {
        let mut state = Self::default();
        state.prefix.reserve_exact(n);
        state.fallback.events.reserve_exact(n);
        state
    }

    pub(crate) fn start(&mut self, chord: C, event: Option<(K, E)>, exact: Option<A>) {
        self.prefix.push(chord);
        self.remember(event, exact);
    }

    fn remember(&mut self, event: Option<(K, E)>, exact: Option<A>) {
        let n = self.prefix.len();
        if let Some((k, e)) = event {
            self.fallback.push(n, k, e);
        }
        if let Some(action) = exact {
            self.fallback.exact = Some((n, action));
        }
    }

    pub(crate) fn advance(
        &mut self,
        chord: C,
        lookup: impl FnOnce(&[C]) -> (Option<A>, bool),
        event: impl FnOnce() -> Option<(K, E)>,
        keep_pending: impl FnOnce(&A) -> bool,
        defer_exact: impl FnOnce(&A) -> bool,
    ) -> Next<A, Replay<K, E, A>> {
        self.prefix.push(chord);
        let (exact, longer) = lookup(&self.prefix);
        if longer {
            self.remember(event(), exact.filter(keep_pending));
            return Next::Wait;
        }
        match exact {
            Some(action) if defer_exact(&action) => {
                self.remember(event(), Some(action));
                Next::Deferred(self.take())
            }
            Some(action) => {
                self.take();
                Next::Action(action)
            }
            None => Next::Retry(self.take()),
        }
    }

    pub(crate) fn expire<T: Ord>(
        &mut self,
        deadline: &mut Option<T>,
        now: T,
    ) -> Option<Replay<K, E, A>> {
        if deadline.as_ref().is_some_and(|end| *end <= now) {
            *deadline = None;
            Some(self.take())
        } else {
            None
        }
    }

    pub(crate) fn take(&mut self) -> Replay<K, E, A> {
        self.prefix.clear();
        std::mem::take(&mut self.fallback)
    }
}
