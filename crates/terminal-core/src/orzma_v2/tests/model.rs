//! An independent, small-state oracle driven by APC request sequences.
use super::super::*;
use proptest::{
    prelude::*,
    test_runner::{Config, FileFailurePersistence, RngSeed, TestRunner},
};

#[derive(Clone, Copy, Debug)]
enum Target {
    Id(u32),
    Number(u32),
}

impl Target {
    fn field(self) -> String {
        match self {
            Self::Id(id) => format!("i={id}"),
            Self::Number(n) => format!("I={n}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Kind {
    Cursor,
    Viewport,
    Virtual,
    Child(u32),
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Mount {
    name: u32,
    kind: Kind,
}

impl Mount {
    fn fields(self) -> String {
        let anchor = match self.kind {
            Kind::Cursor => ",C=1".into(),
            Kind::Viewport => ",orz_vp=1".into(),
            Kind::Virtual => ",U=1".into(),
            Kind::Child(parent) => format!(",P={parent},Q=1"),
        };
        format!(",p={},r=2,c=3{anchor}", self.name)
    }

    fn from_wire(placement: Placement) -> Self {
        let kind = match placement.anchor {
            wire::Anchor::Cursor { .. } => Kind::Cursor,
            wire::Anchor::Viewport => Kind::Viewport,
            wire::Anchor::Relative { id, placement, .. } => {
                assert_eq!(placement.get(), 1);
                Kind::Child(id.get())
            }
        };
        Self {
            name: placement.id.unwrap().get(),
            kind,
        }
    }
}

type DrawSet = BTreeMap<(u32, u32), Mount>;

#[derive(Default)]
struct Oracle {
    documents: Vec<(u32, Option<u32>, String)>, // oldest to newest
    draws: DrawSet,
    pending: Option<(Target, Option<Mount>, String)>,
    numbered: u32,
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Begin(Target, Option<Mount>, bool),
    Continue(bool),
    Place(Target, Mount),
    Delete(Option<Target>, Option<u32>, bool),
    Query,
}

impl Step {
    fn wire(self) -> String {
        match self {
            Self::Begin(target, mount, split) => format!(
                "Oa={},{}{},m={};{}",
                if mount.is_some() { 'T' } else { 't' },
                target.field(),
                mount.map(Mount::fields).unwrap_or_default(),
                u8::from(split),
                if split { "aGk6" } else { "aGk=" },
            ),
            Self::Continue(true) => "Om=1;eWVz".into(),
            Self::Continue(false) => "Om=0;ZW5k".into(),
            Self::Place(target, mount) => format!("Oa=p,{}{}", target.field(), mount.fields()),
            Self::Delete(target, name, release) => {
                let kind = match target {
                    None => 'a',
                    Some(Target::Id(_)) => 'i',
                    Some(Target::Number(_)) => 'n',
                };
                let kind = if release {
                    kind.to_ascii_uppercase()
                } else {
                    kind
                };
                let target = target
                    .map(|t| format!(",{}", t.field()))
                    .unwrap_or_default();
                let name = name.map(|p| format!(",p={p}")).unwrap_or_default();
                format!("Oa=d,d={kind}{target}{name}")
            }
            Self::Query => "Oa=q,i=77,e=T,C=1,o=z,q=2".into(),
        }
    }

    fn expected(self, model: &mut Oracle) -> Option<String> {
        match self {
            Self::Begin(target, mount, split) => {
                if mount.is_some_and(|m| m.kind == Kind::Virtual) {
                    return Some(model_reply(&target.field(), None, "ENOTSUP"));
                }
                if model.pending.is_some() {
                    return Some(model_reply(&target.field(), None, "EBUSY"));
                }
                if split {
                    model.pending = Some((target, mount, "hi:".into()));
                    None
                } else {
                    Some(model.register(target, mount, "hi".into()))
                }
            }
            Self::Continue(more) => {
                let (target, mount, mut text) = model.pending.take()?;
                if more {
                    text.push_str("yes");
                    model.pending = Some((target, mount, text));
                    None
                } else {
                    text.push_str("end");
                    Some(model.register(target, mount, text))
                }
            }
            Self::Place(target, mount) => {
                if mount.kind == Kind::Virtual {
                    return Some(model_reply(&target.field(), None, "ENOTSUP"));
                }
                let id = model.resolve(target);
                let result = id.ok_or("ENOENT").and_then(|id| model.place(id, mount));
                Some(outcome(target, Some(mount.name), result, None))
            }
            Self::Delete(target, name, release) => {
                model.pending = None;
                model.delete(target, name, release)
            }
            Self::Query => Some(model_reply("i=77,e=T,C=1,o=z", None, "OK")),
        }
    }
}

fn model_reply(fields: &str, name: Option<u32>, code: &str) -> String {
    let name = name.map(|p| format!(",p={p}")).unwrap_or_default();
    format!("\x1b_O{fields}{name};{code}\x1b\\")
}

fn outcome(
    target: Target,
    name: Option<u32>,
    result: Result<u32, &'static str>,
    number: Option<u32>,
) -> String {
    match result {
        Ok(id) => {
            let mut fields = format!("i={id}");
            if let Some(n) = number {
                fields.push_str(&format!(",I={n}"));
            }
            model_reply(&fields, name, "OK")
        }
        Err(code) => model_reply(&target.field(), name, code),
    }
}

impl Oracle {
    fn resolve(&self, target: Target) -> Option<u32> {
        self.documents
            .iter()
            .rev()
            .find_map(|&(id, n, _)| match target {
                Target::Id(want) => (id == want).then_some(id),
                Target::Number(want) => (n == Some(want)).then_some(id),
            })
    }

    fn register(&mut self, target: Target, mount: Option<Mount>, text: String) -> String {
        let (id, n) = match target {
            Target::Id(id) => (id, None),
            Target::Number(n) => {
                self.numbered += 1;
                while self.resolve(Target::Id(self.numbered)).is_some() {
                    self.numbered += 1;
                }
                (self.numbered, Some(n))
            }
        };
        let result = if self.draws.len() == 64
            && mount.is_some_and(|m| !self.draws.contains_key(&(id, m.name)))
        {
            Err("ENOSPC")
        } else {
            Ok(id) // Combined registration gives the new mount its own identity.
        };
        if result.is_ok() {
            self.draws = self
                .draws
                .iter()
                .filter_map(|(&key, &old)| {
                    let retired = key.0 == id || old.kind == Kind::Child(id);
                    (!retired).then_some((key, old))
                })
                .collect();
            if let Some(m) = mount {
                self.draws.insert((id, m.name), m);
            }
            self.documents.retain(|(key, _, _)| *key != id);
            self.documents.push((id, n, text));
        }
        outcome(target, mount.map(|m| m.name), result, n)
    }

    fn place(&mut self, id: u32, mount: Mount) -> Result<u32, &'static str> {
        let slot = (id, mount.name);
        if self.draws.len() == 64 && !self.draws.contains_key(&slot) {
            return Err("ENOSPC");
        }
        if let Kind::Child(parent) = mount.kind
            && !self
                .draws
                .get(&(parent, 1))
                .is_some_and(|m| matches!(m.kind, Kind::Cursor | Kind::Viewport))
        {
            return Err("ENOENT");
        }
        if mount.name == 1
            && mount.kind == Kind::Virtual
            && self.draws.values().any(|m| m.kind == Kind::Child(id))
        {
            return Err("EINVAL");
        }
        self.draws.insert(slot, mount);
        Ok(id)
    }

    fn delete(
        &mut self,
        target: Option<Target>,
        name: Option<u32>,
        release: bool,
    ) -> Option<String> {
        let id = match target {
            Some(t) => match self.resolve(t) {
                Some(id) => Some(id),
                None => return Some(model_reply(&t.field(), name, "ENOENT")),
            },
            None => None,
        };
        let picked: Vec<(u32, u32)> = self
            .draws
            .iter()
            .filter_map(|(&key, m)| {
                let selected = match id {
                    Some(id) => key.0 == id && name.is_none_or(|p| key.1 == p),
                    None => m.kind != Kind::Virtual && m.name != 3, // fake viewport
                };
                selected.then_some(key)
            })
            .collect();
        if let Some(p) = name
            && picked.is_empty()
        {
            return Some(model_reply(&target.unwrap().field(), Some(p), "ENOENT"));
        }
        self.draws.retain(|key, mount| {
            !picked.contains(key)
                && !matches!(mount.kind, Kind::Child(parent) if picked.contains(&(parent, 1)))
        });
        if release {
            self.documents.retain(|(key, _, _)| {
                let candidate = id == Some(*key) || picked.iter().any(|&(id, _)| id == *key);
                !candidate || self.draws.keys().any(|&(id, _)| id == *key)
            });
        }
        id.map(|id| model_reply(&format!("i={id}"), name, "OK"))
    }
}

#[derive(Default)]
struct ParentedGrid(BTreeMap<Serial, (Mount, Option<Serial>)>);

impl Grid for ParentedGrid {
    fn place(
        &mut self,
        key: Serial,
        placement: Placement,
        parent: Option<Serial>,
    ) -> Result<(), Code> {
        let mount = Mount::from_wire(placement);
        if let Some(parent) = parent {
            let (parent, _) = self.0.get(&parent).ok_or(Code::NotFound)?;
            if parent.kind == Kind::Virtual {
                return Err(Code::NotFound);
            }
        }
        if mount.kind == Kind::Virtual && self.0.values().any(|(_, parent)| *parent == Some(key)) {
            return Err(Code::Invalid);
        }
        self.0.insert(key, (mount, parent));
        Ok(())
    }

    fn visible(&self, key: Serial) -> bool {
        self.0[&key].0.name != 3
    }

    fn remove(&mut self, key: Serial) {
        assert!(self.0.remove(&key).is_some());
    }
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let target = prop_oneof![
        (101..107u32).prop_map(Target::Id),
        (1..4u32).prop_map(Target::Number)
    ];
    // Explicit IDs 101..103 are roots; other IDs and numbered docs may have children.
    let kind = prop_oneof![
        Just(Kind::Cursor),
        Just(Kind::Viewport),
        Just(Kind::Virtual)
    ];
    let mount = (1..5u32, kind.clone()).prop_map(|(name, kind)| Mount { name, kind });
    let for_place = (target.clone(), 1..5u32, kind, 101..104u32, any::<bool>()).prop_map(
        |(t, name, kind, parent, child)| {
            let child = child && !matches!(t, Target::Id(101..=103));
            Step::Place(
                t,
                Mount {
                    name,
                    kind: if child { Kind::Child(parent) } else { kind },
                },
            )
        },
    );
    prop::collection::vec(
        prop_oneof![
            4 => (target.clone(), prop::option::of(mount), any::<bool>()).prop_map(|(t,m,b)| Step::Begin(t,m,b)),
            2 => any::<bool>().prop_map(Step::Continue),
            4 => for_place,
            3 => (prop::option::of(target), prop::option::of(1..5u32), any::<bool>())
                .prop_map(|(t,p,r)| Step::Delete(t, t.and(p), r)),
            1 => Just(Step::Query),
        ],
        1..180,
    )
}

fn matches_state(state: &State, grid: &ParentedGrid, model: &Oracle) -> Result<(), TestCaseError> {
    let expected: BTreeMap<_, _> = model
        .documents
        .iter()
        .map(|(id, n, text)| (*id, (*n, text.as_str())))
        .collect();
    let observed: BTreeMap<_, _> = state
        .content
        .iter()
        .map(|(id, doc)| (id.get(), (doc.number.map(Id::get), doc.document.text())))
        .collect();
    prop_assert_eq!(&observed, &expected);
    prop_assert_eq!(
        state.bytes,
        expected.values().map(|(_, text)| text.len()).sum::<usize>()
    );
    prop_assert!(state.draws.len() <= 64 && state.draws.len() == grid.0.len());
    let mut projected = DrawSet::new();
    for (ticket, draw) in &state.draws {
        let (mount, parent) = grid.0[ticket];
        prop_assert_eq!(mount, Mount::from_wire(draw.placement));
        let id = draw.content.get();
        prop_assert!(observed.contains_key(&id));
        prop_assert!(projected.insert((id, mount.name), mount).is_none());
        if let Kind::Child(parent_id) = mount.kind {
            let parent = parent.and_then(|p| state.draws.get(&p));
            let expected = parent.map(|p| (p.content.get(), Mount::from_wire(p.placement)));
            prop_assert!(
                matches!(expected, Some((id, Mount { name: 1, kind: Kind::Cursor | Kind::Viewport })) if id == parent_id),
                "relative parent must be a live root"
            );
        } else {
            prop_assert!(parent.is_none());
        }
    }
    prop_assert_eq!(projected, model.draws.clone());
    Ok(())
}

#[test]
fn state_sequences_match_reference_and_release_budget() {
    // Fresh libtest process avoids racing every other State/Document test on the global counter.
    const CHILD: &str = "LAZTTY_TEST_ORZMA_MODEL_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "orzma_v2::tests::model::state_sequences_match_reference_and_release_budget",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    // Exercise the exact process limit without allocating a 256 MiB String.
    // The same isolation used for the state lifetime makes this check race-free.
    let baseline = LIVE_CONTENT_BYTES.load(Ordering::Relaxed);
    let budget = ContentBudget::reserve(256 * 1024 * 1024 - baseline).unwrap();
    assert_eq!(ContentBudget::reserve(1).unwrap_err(), Code::Full);
    drop(budget);
    assert_eq!(LIVE_CONTENT_BYTES.load(Ordering::Relaxed), baseline);

    let now = Instant::now();
    let mut runner = TestRunner::new(Config {
        cases: 128,
        rng_seed: RngSeed::Fixed(8672),
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/proptest-regressions/orzma_v2/state_sequences.txt"
        )))),
        ..Config::default()
    });
    runner
        .run(&steps(), |random| {
            let baseline = LIVE_CONTENT_BYTES.load(Ordering::Relaxed);
            let (mut state, mut grid, mut model) =
                (State::default(), ParentedGrid::default(), Oracle::default());
            let root = |name| Mount {
                name,
                kind: Kind::Cursor,
            };
            // Pin same-placement-name / different-document deletion, then use the model for random sequences.
            let [a, b] = [Target::Id(101), Target::Id(102)];
            let start = [
                Step::Begin(a, Some(root(1)), false),
                Step::Begin(b, Some(root(1)), false),
                Step::Place(a, root(2)),
                Step::Begin(Target::Id(106), None, false),
                Step::Place(
                    Target::Id(106),
                    Mount {
                        name: 1,
                        kind: Kind::Child(101),
                    },
                ),
                Step::Delete(Some(a), Some(1), false),
                Step::Delete(Some(a), Some(2), true),
            ];
            for op in start.into_iter().chain(random) {
                let request = op.wire();
                let expected = op.expected(&mut model).map(String::into_bytes);
                prop_assert_eq!(
                    state.dispatch(&mut grid, request.as_bytes(), now),
                    expected,
                    "{}",
                    request
                );
                matches_state(&state, &grid, &model)?;
            }
            drop(state);
            prop_assert_eq!(LIVE_CONTENT_BYTES.load(Ordering::Relaxed), baseline);
            Ok(())
        })
        .unwrap();
}

#[test]
fn at_document_capacity_evicts_oldest_unplaced_and_not_a_live_document() {
    let (mut state, mut grid) = (State::default(), super::Mock::default());
    for id in 1..=256 {
        let wire = if id == 1 {
            format!("Oa=T,i={id},p=1,r=1,c=1;YQ==")
        } else {
            format!("Oa=t,i={id};YQ==")
        };
        assert!(
            super::issue(&mut state, &mut grid, wire.as_bytes())
                .unwrap()
                .ends_with(b";OK\x1b\\")
        );
    }
    let reply = super::issue(&mut state, &mut grid, b"Oa=t,i=257;YWJj").unwrap();
    assert_eq!(reply, b"\x1b_Oi=257;OK\x1b\\");
    let contents = state.content.keys().map(|id| id.get()).collect::<Vec<_>>();
    assert_eq!(contents, [1].into_iter().chain(3..=257).collect::<Vec<_>>());
    assert_eq!(state.bytes, 258);
}

#[test]
fn placement_capacity_allows_named_update_but_not_an_extra_slot() {
    let (mut state, mut grid) = (State::default(), ParentedGrid::default());
    let now = Instant::now();
    let doc = Target::Id(101);
    let mount = |name| Mount {
        name,
        kind: Kind::Cursor,
    };
    let first = Step::Begin(doc, Some(mount(1)), false).wire();
    assert_eq!(
        state.dispatch(&mut grid, first.as_bytes(), now).unwrap(),
        b"\x1b_Oi=101,p=1;OK\x1b\\"
    );
    let first_serial = *grid.0.first_key_value().unwrap().0;
    for name in 2..=65 {
        let request = Step::Place(doc, mount(name)).wire();
        let code = if name <= 64 { "OK" } else { "ENOSPC" };
        let expected = model_reply("i=101", Some(name), code).into_bytes();
        assert_eq!(
            state.dispatch(&mut grid, request.as_bytes(), now),
            Some(expected)
        );
    }
    let moved = Step::Place(
        doc,
        Mount {
            name: 1,
            kind: Kind::Viewport,
        },
    )
    .wire();
    assert_eq!(
        state.dispatch(&mut grid, moved.as_bytes(), now).unwrap(),
        b"\x1b_Oi=101,p=1;OK\x1b\\"
    );
    assert_eq!(state.draws.len(), 64);
    assert_eq!(grid.0[&first_serial].0.kind, Kind::Viewport);
}
