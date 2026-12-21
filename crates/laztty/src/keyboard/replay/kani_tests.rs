//! Prove one pending lookup through completion, mismatch (retry the current
//! key), or timeout. Native key decoding, Lua evaluation and key-table lookup
//! are inputs, not mocked implementations claimed as proven.
use super::{
    Replay,
    sequence::{Next, Sequence},
};

fn pending<const LEN: usize, const MATCH: usize, const CALLBACK: bool>() {
    let pattern: [u8; 3] = kani::any();
    let mut keys = pattern;
    if MATCH < LEN {
        keys[MATCH] = kani::any();
        kani::assume(keys[MATCH] != pattern[MATCH]);
    }
    let payload: [u8; 3] = kani::any();
    let len = LEN;
    let short: [bool; 2] = kani::any();
    let exact = |n: usize| (n == 3 || short[n - 1]).then_some(n);
    let callback = CALLBACK;
    let handled: bool = kani::any();
    let mut state = Sequence::bounded_for_proof(3);
    let mut action = None;
    let mut retry = None;
    let mut batch = None;

    // A pending mapping starts only on the first chord of its table entry.
    let started = MATCH != 0;
    if started {
        state.start(keys[0], Some((keys[0], payload[0])), exact(1));
        for i in 1..len {
            let next = state.advance(
                keys[i],
                |prefix| {
                    assert_eq!(prefix.len(), i + 1);
                    for j in 0..=i {
                        assert_eq!(prefix[j], keys[j]);
                    }
                    if i < MATCH {
                        (exact(i + 1), i + 1 < 3)
                    } else {
                        (None, false)
                    }
                },
                || Some((keys[i], payload[i])),
                |_| true,
                |_| callback,
            );
            match next {
                Next::Wait => continue,
                Next::Action(a) => action = Some(a),
                Next::Deferred(b) => batch = Some(b),
                Next::Retry(b) => {
                    batch = Some(b);
                    retry = Some(i);
                }
            }
            break;
        }
    }
    if started && action.is_none() && batch.is_none() {
        let mut deadline = Some(1);
        assert!(state.expire(&mut deadline, 0).is_none());
        let now: u8 = kani::any();
        kani::assume(now >= 1);
        batch = state.expire(&mut deadline, now);
        assert!(batch.is_some() && deadline.is_none());
        assert!(state.expire(&mut deadline, now).is_none());
    }

    // Independent spec: inspect the longest common prefix once, then select
    // its deepest bound length. No state, matcher, or replay implementation.
    let matched = (0..len).take_while(|&i| pattern[i] == keys[i]).count();
    let expected_action = (1..=matched).rev().find(|&n| n == 3 || short[n - 1]);
    assert_eq!(retry, (matched != 0 && matched < len).then_some(matched));
    let consumes = handled || (matched == 3 && !callback);
    let mut observed = [0; 3];
    let mut count = 0;
    if let Some(mut b) = batch {
        let consumed = b.consume_exact(|a| {
            action = Some(a);
            handled
        });
        for e in b.remaining(consumed) {
            observed[count] = e;
            count += 1;
        }
    }
    assert_eq!(action, expected_action);
    let consumed = expected_action.filter(|_| consumes).unwrap_or(0);
    assert_eq!(count, matched - consumed);
    for i in 0..count {
        assert_eq!(observed[i], payload[i + consumed]);
    }
}

fn physical<const LEN: usize, const PRESS_MASK: u8>() {
    let keys: [u8; 3] = kani::any();
    let payload: [u8; 3] = kani::any();
    let press = [
        PRESS_MASK & 1 != 0,
        PRESS_MASK & 2 != 0,
        PRESS_MASK & 4 != 0,
    ];
    let len = LEN;
    let chosen: usize = kani::any();
    let handles: bool = kani::any();
    kani::assume(chosen <= 3);
    let mut replay = Replay::default();
    replay.events.reserve_exact(3);
    let mut expected = [None; 3];
    let mut depth = 0;
    for i in 0..len {
        if press[i] {
            depth += 1;
            replay.push(depth, keys[i], payload[i]);
            expected[i] = Some(depth);
            if depth == chosen {
                replay.exact = Some((depth, ()));
            }
        } else {
            let owner = (0..i).rev().find(|&j| press[j] && keys[j] == keys[i]);
            expected[i] = owner.and_then(|j| expected[j]);
            assert_eq!(replay.follow(keys[i], || payload[i]), owner.is_some());
        }
    }
    let consumed = replay.consume_exact(|()| handles);
    let mut result = replay.remaining(consumed);
    for i in 0..len {
        if expected[i].is_some_and(|n| !handles || chosen > depth || n > chosen) {
            assert_eq!(result.next(), Some(payload[i]));
        }
    }
    assert_eq!(result.next(), None);
}

// Partition by control flow, not by key identity or payload: each proof has
// symbolic physical keys, callback result, and prefix bindings. Splitting
// avoids asking CBMC to retain several unrelated allocator states at once.
macro_rules! cases {
    ($f:ident, $($name:ident: $n:expr, $m:expr);+ $(;)?) => {$(
        #[kani::proof]
        #[kani::unwind(5)]
        fn $name() { $f::<$n, $m>(); }
    )+}
}
fn pending_callback<const N: usize, const M: usize>() {
    pending::<N, M, true>();
}
#[kani::proof]
#[kani::unwind(5)]
fn three_direct() {
    pending::<3, 3, false>();
}
cases!(pending_callback,
    zero: 0,0; one_miss: 1,0; one_wait: 1,1;
    two_miss0: 2,0; two_miss1: 2,1; two_wait: 2,2;
    three_miss0: 3,0; three_miss1: 3,1; three_miss2: 3,2; three_bound: 3,3);
cases!(physical,
    no_events: 0,0; follow: 1,0; press: 1,1;
    ff: 2,0; pf: 2,1; fp: 2,2; pp: 2,3;
    fff: 3,0; pff: 3,1; fpf: 3,2; ppf: 3,3;
    ffp: 3,4; pfp: 3,5; fpp: 3,6; ppp: 3,7);

/// A following event or a shorter accepted binding must never become the
/// origin of a pending batch, even when physical keys alias.
#[kani::proof]
#[kani::unwind(5)]
fn original_owner_survives_follow_and_shorter_action() {
    let mut batch = Sequence::<u8, u8, u64, ()>::bounded_for_proof(3).fallback;
    let first: u64 = kani::any();
    let key: u8 = kani::any();
    assert!(batch.first_event().is_none());
    batch.push(1, key, first);
    batch.exact = Some((1, ()));
    batch.push(2, kani::any(), kani::any());
    let other: u64 = kani::any();
    batch.follow(key, || other);
    batch.consume_exact(|()| kani::any());
    assert_eq!(batch.first_event(), Some(&first));
}
