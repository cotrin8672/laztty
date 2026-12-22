use super::{
    KeyPress,
    replay::{
        Replay,
        sequence::{Next, Sequence},
    },
};
use crate::config::{
    Action, KeyMap, KeyTableActivation, PrintableShortcut, Shortcut, chord_pressed,
    direct_over_webview, page_prefix,
};
use laztty_terminal_api::KeyModifiers;
use rune_window::keyboard::PhysicalKey;
use std::time::Instant;

pub(crate) enum SavedEvent {
    Press(u64, Box<KeyPress>),
    Release(PhysicalKey, KeyModifiers),
}
pub(crate) type DeferredKeys = Replay<PhysicalKey, SavedEvent, Action>;
#[derive(Clone, Copy)]
struct Stroke<'a> {
    chord: (u16, u8),
    source: Option<(u64, &'a KeyPress)>,
}
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SHIFT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyRoute {
    Forward,
    Consumed,
    Interrupt,
}

pub(crate) struct ShortcutState {
    keys: KeyMap,
    sequence: Sequence<(u16, u8), PhysicalKey, SavedEvent, Action>,
    mode: String,
    pub(crate) deferred: Vec<DeferredKeys>,

    pub(crate) leader_deadline: Option<Instant>,
    pub(crate) key_tables: Vec<KeyTableActivation>,
}

impl ShortcutState {
    pub(crate) fn new(keys: KeyMap) -> Self {
        Self {
            keys,
            sequence: Sequence::default(),
            mode: String::new(),
            deferred: Vec::new(),
            leader_deadline: None,
            key_tables: Vec::new(),
        }
    }

    pub(crate) fn bind_webview(
        state: &std::rc::Rc<std::cell::RefCell<Self>>,
        view: &crate::webview::WebView,
    ) {
        let keys = state.borrow().printable_shortcuts();
        view.set_modal_shortcuts(&keys);
        let state = std::rc::Rc::clone(state);
        view.set_shortcuts(std::rc::Rc::new(move |vk, mods, repeat| {
            state.borrow_mut().resolve_webview(vk, mods, repeat)
        }));
    }

    pub(crate) fn resolve_webview(
        &mut self,
        vk: u16,
        mods: KeyModifiers,
        repeat: bool,
    ) -> (Shortcut, Option<Vec<PrintableShortcut>>) {
        let table_count = self.key_tables.len();
        let (shortcut, _) = self.resolve(vk, mods, repeat, true, Instant::now(), None);
        let capture = (self.key_tables.len() != table_count).then(|| self.printable_shortcuts());
        (shortcut, capture)
    }

    pub(crate) fn printable_shortcuts(&self) -> Vec<PrintableShortcut> {
        self.keys.printable_shortcuts(&self.key_tables)
    }

    pub(crate) fn leader_is_active(&self, now: Instant) -> bool {
        self.leader_deadline.is_some_and(|end| now < end)
    }

    pub(crate) fn expire_leader(&mut self, now: Instant) -> bool {
        let Some(batch) = self.sequence.expire(&mut self.leader_deadline, now) else {
            return false;
        };
        self.deferred.push(batch);
        true
    }

    pub(crate) fn resolve(
        &mut self,
        vk: u16,
        mods: KeyModifiers,
        repeat: bool,
        webview: bool,
        now: Instant,
        key: Option<(u64, &KeyPress)>,
    ) -> (Shortcut, bool) {
        let before = self.leader_deadline;
        self.expire_leader(now);
        let shortcut = match self.route(
            Stroke {
                chord: chord_pressed(vk, mods),
                source: key,
            },
            repeat,
            webview,
            now,
        ) {
            // A key function reads the terminal pane, which a focused page is
            // not. Direct bindings already pass to the page; a key after the
            // leader or in a key table stays captured like an unbound one.
            Shortcut::Action(Action::KeyCallback(_)) if webview => Shortcut::Consumed,
            shortcut => shortcut,
        };
        (shortcut, self.leader_deadline != before)
    }

    fn route(
        &mut self,
        mut stroke: Stroke<'_>,
        repeat: bool,
        webview: bool,
        now: Instant,
    ) -> Shortcut {
        let vk = match stroke.chord.0 {
            VK_LCONTROL | VK_RCONTROL => VK_CONTROL,
            VK_LSHIFT | VK_RSHIFT => VK_SHIFT,
            VK_LMENU | VK_RMENU => VK_MENU,
            vk => vk,
        };
        let modifier = matches!(vk, VK_SHIFT | VK_CONTROL | VK_MENU | VK_LWIN | VK_RWIN);
        stroke.chord.0 = vk;
        if self.leader_deadline.is_some() {
            if modifier || repeat {
                if repeat && let Some((pane, key)) = stroke.source {
                    self.sequence.fallback.follow(key.identity(), || {
                        SavedEvent::Press(pane, Box::new(key.clone()))
                    });
                }
                return Shortcut::Consumed;
            }
            if let Some(shortcut) = self.continue_sequence(stroke, webview, now) {
                return shortcut;
            }
        } else {
            // Focus changes cancel pending mappings without executing them.
            self.sequence.take();
        }
        if modifier && !self.key_tables.is_empty() {
            return Shortcut::Consumed;
        }
        self.start_sequence(stroke, repeat, webview, now)
    }

    fn start_sequence(
        &mut self,
        stroke: Stroke<'_>,
        repeat: bool,
        webview: bool,
        now: Instant,
    ) -> Shortcut {
        for i in (0..=self.key_tables.len()).rev() {
            let mode = if i == 0 {
                "n"
            } else {
                &self.key_tables[i - 1].name
            };
            let (exact, longer) = self
                .keys
                .matching(mode, std::slice::from_ref(&stroke.chord));
            let longer = longer && (!webview || exact.is_none() && page_prefix(stroke.chord));
            if longer {
                self.mode.clear();
                self.mode.push_str(mode);
            }
            if i != 0 && self.key_tables[i - 1].one_shot {
                self.key_tables.remove(i - 1);
            }
            if longer {
                if repeat {
                    return Shortcut::Consumed;
                }
                self.sequence
                    .start(stroke.chord, saved_event(stroke), exact.cloned());
                return self.wait(now);
            }
            if let Some(action) = exact {
                if i == 0 && webview && !direct_over_webview(action) {
                    return Shortcut::Pass;
                }
                return Shortcut::Action(action.clone());
            }
        }
        Shortcut::Pass
    }

    fn continue_sequence(
        &mut self,
        stroke: Stroke<'_>,
        webview: bool,
        now: Instant,
    ) -> Option<Shortcut> {
        let step = self.sequence.advance(
            stroke.chord,
            |prefix| {
                let (a, longer) = self.keys.matching(&self.mode, prefix);
                (a.cloned(), longer && (!webview || a.is_none()))
            },
            || saved_event(stroke),
            |a| !webview || direct_over_webview(a),
            |a| matches!(a, Action::KeyCallback(_)) && stroke.source.is_some() && !webview,
        );
        self.leader_deadline = None;
        match step {
            Next::Wait => Some(self.wait(now)),
            Next::Action(action) => Some(Shortcut::Action(action)),
            Next::Deferred(batch) => {
                self.deferred.push(batch);
                Some(Shortcut::Consumed)
            }
            Next::Retry(batch) => {
                self.deferred.push(batch);
                None
            }
        }
    }

    fn wait(&mut self, now: Instant) -> Shortcut {
        self.leader_deadline = Some(now + self.keys.timeout);
        Shortcut::Leader
    }

    pub(crate) fn record_release(&mut self, id: PhysicalKey, mods: KeyModifiers) -> bool {
        self.leader_deadline.is_some()
            && self
                .sequence
                .fallback
                .follow(id, || SavedEvent::Release(id, mods))
    }

    pub(crate) fn resolve_step(
        &mut self,
        vk: u16,
        mods: KeyModifiers,
        repeat: bool,
        webview: bool,
        now: Instant,
        key: Option<(u64, &KeyPress)>,
    ) -> ResolvedShortcut {
        let (shortcut, leader_changed) = self.resolve(vk, mods, repeat, webview, now, key);
        let cancel_composition = leader_changed && !webview && self.leader_is_active(now);
        ResolvedShortcut {
            shortcut,
            leader_changed,
            cancel_composition,
        }
    }
}

fn saved_event(stroke: Stroke<'_>) -> Option<(PhysicalKey, SavedEvent)> {
    stroke.source.map(|(pane, key)| {
        (
            key.identity(),
            SavedEvent::Press(pane, Box::new(key.clone())),
        )
    })
}

pub(crate) enum ShortcutDecision {
    Action { action: Action, from_lua: bool },
    CopyOrInterrupt,
    Route(KeyRoute),
}

pub(crate) struct ShortcutStep {
    pub leader_changed: bool,
    pub cancel_composition: bool,
    pub decision: ShortcutDecision,
}

pub(crate) struct ResolvedShortcut {
    pub shortcut: Shortcut,
    pub leader_changed: bool,
    pub cancel_composition: bool,
}

pub(crate) fn finish_shortcut_step(
    resolved: ResolvedShortcut,
    key_callback: impl FnOnce(usize) -> Shortcut,
) -> ShortcutStep {
    let (shortcut, from_lua) = match resolved.shortcut {
        Shortcut::Action(Action::KeyCallback(index)) => (key_callback(index), true),
        shortcut => (shortcut, false),
    };
    let decision = match shortcut {
        Shortcut::Action(Action::CopyOrInterrupt) => ShortcutDecision::CopyOrInterrupt,
        Shortcut::Action(action) => ShortcutDecision::Action { action, from_lua },
        Shortcut::Consumed | Shortcut::Leader => ShortcutDecision::Route(KeyRoute::Consumed),
        Shortcut::Pass => ShortcutDecision::Route(KeyRoute::Forward),
    };
    ShortcutStep {
        leader_changed: resolved.leader_changed,
        cancel_composition: resolved.cancel_composition,
        decision,
    }
}

#[cfg(test)]
pub(crate) fn prepare_shortcut_step(
    state: &mut ShortcutState,
    vk: u16,
    mods: KeyModifiers,
    repeat: bool,
    webview: bool,
    now: Instant,
    key_callback: impl FnOnce(usize) -> Shortcut,
) -> ShortcutStep {
    let resolved = state.resolve_step(vk, mods, repeat, webview, now, None);
    finish_shortcut_step(resolved, key_callback)
}
