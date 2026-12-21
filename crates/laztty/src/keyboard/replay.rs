//! Physical input observed while a binding can still grow. Keep chronological order:
//! press A, press B, release A is not two consecutive synthetic taps.
#[cfg(any(windows, kani))]
#[path = "replay/sequence.rs"]
pub(crate) mod sequence;
pub(crate) struct Replay<K, E, A> {
    events: Vec<(usize, K, E)>,
    pub(crate) exact: Option<(usize, A)>,
}

impl<K, E, A> Default for Replay<K, E, A> {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            exact: None,
        }
    }
}

impl<K: Eq, E, A> Replay<K, E, A> {
    pub(crate) fn push(&mut self, depth: usize, key: K, event: E) {
        self.events.push((depth, key, event));
    }

    #[cfg(any(windows, kani, test))]
    pub(crate) fn first_event(&self) -> Option<&E> {
        self.events.first().map(|(_, _, event)| event)
    }

    pub(crate) fn follow(&mut self, key: K, event: impl FnOnce() -> E) -> bool {
        let Some((depth, _, _)) = self.events.iter().rev().find(|(_, id, _)| *id == key) else {
            return false;
        };
        self.push(*depth, key, event());
        true
    }

    pub(crate) fn consume_exact(&mut self, handle: impl FnOnce(A) -> bool) -> usize {
        self.exact
            .take()
            .map_or(0, |(depth, action)| if handle(action) { depth } else { 0 })
    }

    pub(crate) fn remaining(self, consumed: usize) -> impl Iterator<Item = E> {
        self.events
            .into_iter()
            .filter_map(move |(n, _, e)| (n > consumed).then_some(e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]
        #[test]
        fn replay_preserves_original_order_and_modifiers(
            input in prop::collection::vec((0u8..6, any::<bool>(), any::<u8>()), 1..32),
            shorter in 0usize..32, callback_handles in any::<bool>(),
        ) {
            // Independent trace oracle: number each original press and keep the identities
            // of the physical keys. The low-level payload models scancode/modifier/text.
            let mut model = Vec::new();
            let mut active = [None; 6];
            let mut depth = 0;
            let mut saved = Replay::default();
            for (id, down, payload) in input {
                let event = (id, down, payload);
                if down {
                    depth += 1;
                    active[usize::from(id)] = Some(depth);
                    saved.push(depth, id, event);
                    model.push((depth, event));
                    if depth == shorter { saved.exact = Some((depth, ())); }
                } else if let Some(index) = active[usize::from(id)].take() {
                    model.push((index, event));
                    prop_assert!(saved.follow(id, || event));
                }
            }
            prop_assert_eq!(saved.first_event(), model.first().map(|(_,e)|e));
            let consumed = saved.consume_exact(|()| callback_handles);
            let remaining = saved.remaining(consumed);
            let expected: Vec<_> = model.into_iter().filter(|(n,_)| !callback_handles || shorter>depth || *n>shorter)
                .map(|(_, event)|event).collect();
            prop_assert_eq!(remaining.collect::<Vec<_>>(), expected);
        }
    }
}

#[cfg(kani)]
#[path = "replay/kani_tests.rs"]
mod proofs;
