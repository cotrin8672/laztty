//! Enumerate external choices; run the same transitions as the client and server.
#[path = "../src/remote_display.rs"]
mod remote_display;
#[path = "../src/session_transitions.rs"]
mod transitions;

use std::{
    collections::{BTreeMap, HashMap},
    fmt::Debug,
    hash::Hash,
};
use tokimori::{Limits, Model, find_state_with_stats};
use transitions::{Completion, Decision, Phase, Write};

type Steps<S> = Vec<(&'static str, S)>;
struct Safety<S> {
    start: S,
    next: fn(&S) -> Steps<S>,
    safe: fn(&S) -> bool,
}

impl<S: Clone + Eq + Hash> Model for Safety<S> {
    type State = S;
    type Atom = ();
    type Action = &'static str;
    fn initial(&self) -> Vec<S> {
        vec![self.start.clone()]
    }
    fn successors(&self, s: &S) -> Steps<S> {
        (self.next)(s)
    }
    fn holds(&self, s: &S, _: &()) -> bool {
        !(self.safe)(s)
    }
}

impl<S: Clone + Eq + Hash + Debug> Safety<S> {
    fn check(self, minimum: usize) {
        let report = find_state_with_stats(&self, (), Limits::default());
        if let Some(path) = report.result.unwrap() {
            panic!("{path:?}")
        }
        let count = report.stats.model_states;
        println!("{}: {count} states", std::any::type_name::<S>());
        assert!(count >= minimum, "only reached {count} states");
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Resume {
    offers: u8,
    decisions: BTreeMap<u64, Decision>,
    saved: BTreeMap<u64, ()>,
    pending: bool,
    frozen: bool,
    starts: u8,
    reservations: u8,
}

#[test]
fn program_resume() {
    // An in-flight shell preparation also owns the slot.
    assert!(
        transitions::candidate(
            &BTreeMap::from([(1, Decision::Preparing(None))]),
            &BTreeMap::from([(1, ())]),
            1
        )
        .is_none()
    );
    Safety {
        start: Resume {
            offers: 2,
            saved: BTreeMap::from([(1, ())]),
            ..Resume::default()
        },
        safe: |s| s.reservations <= 1 && s.starts <= 1,
        next: |s| {
            let mut toggled = s.clone();
            toggled.frozen = !s.frozen;
            let mut out = vec![("toggle freeze", toggled)];
            if s.offers > 0
                && transitions::allowed(s.frozen, || {
                    transitions::candidate(&s.decisions, &s.saved, 1).is_some()
                })
            {
                let mut a = s.clone();
                a.offers -= 1;
                transitions::reserve(&mut a.decisions, 1);
                a.reservations += 1;
                out.push(("approve", a));
            }
            if s.reservations > 0 {
                for ok in [false, true] {
                    let mut a = s.clone();
                    transitions::finish_claim(&mut a.decisions, &mut a.saved, 1, ok).unwrap();
                    a.reservations -= 1;
                    a.pending |= ok;
                    out.push(("claim", a));
                }
            }
            if s.pending && transitions::allowed(s.frozen, || true) {
                let mut a = s.clone();
                // Count the launch permission shared by program and fallback shell.
                a.pending = false;
                a.starts += 1;
                out.push(("start", a));
            }
            for (_, t) in &out {
                assert!(s.offers == t.offers || (!s.frozen && !s.saved.is_empty()));
                assert!(s.starts == t.starts || (!s.frozen && s.saved.is_empty()));
            }
            out
        },
    }
    .check(18)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Remote {
    tickets: [bool; 2],
    ssh: u64,
    quic: u64,
    attached: u64,
    views: BTreeMap<u64, u64>,
    current: u64,
    displayed: u64,
}

#[test]
fn remote_attach() {
    Safety {
        start: Remote {
            tickets: [true; 2],
            current: 1,
            ..Remote::default()
        },
        safe: |s| {
            s.ssh & s.quic == 0
                && s.views.len() <= 1
                && (s.displayed == 0
                    || (s.displayed == s.current && s.views.contains_key(&s.displayed)))
                && (s.attached & 2 == 0 || s.views.contains_key(&2))
        },
        next: |s| {
            let mut out = vec![];
            if s.current == 1 {
                let mut retry = s.clone();
                retry.current = 2;
                retry.displayed = 0;
                out.push(("retry", retry));
            }
            // The two attempt IDs also serve as bit masks and attachment IDs.
            for i in 1..=s.current {
                let index = i as usize - 1;
                let mut tickets = HashMap::new();
                if s.tickets[index] {
                    tickets.insert(i, ());
                }
                if transitions::claim_ticket(&mut tickets, &i).is_some() {
                    let mut a = s.clone();
                    a.tickets[index] = tickets.contains_key(&i);
                    let mut ssh = a.clone();
                    let mut quic = a.clone();
                    ssh.ssh |= i;
                    quic.quic |= i;
                    out.extend([("expire", a), ("ssh", ssh), ("quic", quic)]);
                }
                if remote_display::ready(i == s.current, s.views.contains_key(&i)) {
                    let mut painted = s.clone();
                    painted.displayed = i;
                    out.push(("paint", painted));
                }
                if (s.ssh | s.quic) & i == 0 {
                    continue;
                }
                if s.attached & i == 0
                    && let Ok(retire) =
                        transitions::replacement(&s.views, i, |&attempt| Some((attempt, ())))
                {
                    let mut a = s.clone();
                    a.views.insert(i, i);
                    if let Some((id, _)) = retire {
                        transitions::detach(&mut a.views, id);
                    }
                    a.attached |= i;
                    out.push(("attach", a));
                }
                let mut a = s.clone();
                a.attached &= !i;
                a.ssh &= !i;
                a.quic &= !i;
                transitions::detach(&mut a.views, i);
                if a.displayed == i {
                    a.displayed = 0;
                }
                out.push(("detach", a));
            }
            out
        },
    }
    .check(58)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Writer {
    phase: Phase,
    latest: u8,
    retry: Option<(Write, u8)>,
    disk: u8,
    barrier: Option<Write>,
    snapshot: u8,
    stopped: bool,
}
// Disk values 0..=2 identify layouts, 3 a deletion, 4 a clean shutdown.
impl Writer {
    fn apply(mut self, write: Write, generation: u8, ok: bool) -> Self {
        if self
            .retry
            .is_some_and(|(failed, _)| !write.supersedes(failed))
            || !self.phase.begin(write)
        {
            return self;
        }
        self.retry = None;
        if write != Write::Layout && self.barrier.is_none() {
            self.barrier = Some(write);
            self.snapshot = self.disk;
        }
        if write == Write::Layout {
            self.latest = generation;
        }
        if ok {
            self.disk = generation;
        }
        match self.phase.complete(ok) {
            Completion::Stop => self.stopped = true,
            Completion::Failed => {
                if self.phase.retry(|| true) {
                    self.retry = Some((write, generation));
                } else if write == Write::Delete {
                    self.stopped = true;
                }
            }
            Completion::Park | Completion::Published => {}
        }
        self
    }
}

#[test]
fn workspace_writer() {
    let mut phase = Phase::Unpublished;
    assert!(phase.begin(Write::Layout));
    assert_eq!(phase.complete(true), Completion::Published);
    Safety {
        start: Writer {
            phase,
            latest: 0,
            retry: None,
            disk: 0,
            barrier: None,
            snapshot: 0,
            stopped: false,
        },
        safe: |s| {
            let fresh = s.retry.is_none_or(|(kind, id)| {
                kind != Write::Layout || (s.barrier.is_none() && id == s.latest)
            });
            fresh
                && s.barrier.is_none_or(|kind| {
                    s.disk
                        == if !s.stopped {
                            s.snapshot
                        } else if kind == Write::Delete {
                            3
                        } else {
                            4
                        }
                })
        },
        next: |s| {
            let mut out = vec![];
            if s.stopped {
                return out;
            }
            if let Some((kind, id)) = s.retry {
                out.push(("retry", s.apply(kind, id, true)));
            }
            // Try late requests even after a failed terminal write.
            for ok in [true, false] {
                // Model the first failure and a successful terminal retry.
                if !ok && s.barrier.is_some() {
                    continue;
                }
                if s.latest < 2 {
                    out.push(("layout", s.apply(Write::Layout, s.latest + 1, ok)));
                }
                out.push(("delete", s.apply(Write::Delete, 3, ok)));
                out.push(("seal", s.apply(Write::Seal(true), 4, ok)));
            }
            if let Some(kind) = s.barrier {
                for (_, t) in &out {
                    assert_eq!(t.phase, s.phase, "terminal mode changed after {kind:?}");
                    assert_eq!(s.latest, t.latest, "late layout accepted");
                }
            }
            out
        },
    }
    .check(36)
}
