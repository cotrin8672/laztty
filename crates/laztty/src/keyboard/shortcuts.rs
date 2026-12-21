use crate::config::{
    Action, KeyMap, KeyTableActivation, PrintableShortcut, Shortcut, chord_pressed,
    direct_over_webview,
};
use laztty_terminal_api::KeyModifiers;
use std::time::Instant;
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
    prefix: Vec<(u16, u8)>,
    mode: String,
    fallback: Vec<Action>,
    pub(crate) deferred: Vec<Action>,

    pub(crate) leader_deadline: Option<Instant>,
    pub(crate) key_tables: Vec<KeyTableActivation>,
}

impl ShortcutState {
    pub(crate) fn new(keys: KeyMap) -> Self {
        Self {
            keys,
            prefix: Vec::new(),
            mode: String::new(),
            fallback: Vec::new(),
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
        let (shortcut, _) = self.resolve(vk, mods, repeat, true, Instant::now());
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
        if !crate::input_state::take_due(&mut self.leader_deadline, now) {
            return false;
        }
        self.deferred.append(&mut self.fallback);
        self.prefix.clear();
        true
    }

    pub(crate) fn resolve(
        &mut self,
        vk: u16,
        mods: KeyModifiers,
        repeat: bool,
        webview: bool,
        now: Instant,
    ) -> (Shortcut, bool) {
        let before = self.leader_deadline;
        self.expire_leader(now);
        let shortcut = match self.route(vk, mods, repeat, webview, now) {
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
        vk: u16,
        mods: KeyModifiers,
        repeat: bool,
        webview: bool,
        now: Instant,
    ) -> Shortcut {
        let vk = match vk {
            VK_LCONTROL | VK_RCONTROL => VK_CONTROL,
            VK_LSHIFT | VK_RSHIFT => VK_SHIFT,
            VK_LMENU | VK_RMENU => VK_MENU,
            vk => vk,
        };
        let modifier = matches!(vk, VK_SHIFT | VK_CONTROL | VK_MENU | VK_LWIN | VK_RWIN);
        let pressed = chord_pressed(vk, mods);
        if self.leader_deadline.is_some() {
            if modifier || repeat {
                return Shortcut::Consumed;
            }
            if let Some(shortcut) = self.continue_sequence(pressed, webview, now) {
                return shortcut;
            }
        } else {
            // Focus changes cancel pending mappings without executing them.
            self.prefix.clear();
            self.fallback.clear();
        }
        if modifier && !self.key_tables.is_empty() {
            return Shortcut::Consumed;
        }
        self.start_sequence(pressed, repeat, webview, now)
    }

    fn start_sequence(
        &mut self,
        pressed: (u16, u8),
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
            let (exact, longer) = self.keys.matching(mode, std::slice::from_ref(&pressed));
            if longer.is_some() {
                self.mode.clear();
                self.mode.push_str(mode);
            }
            if i != 0 && self.key_tables[i - 1].one_shot {
                self.key_tables.remove(i - 1);
            }
            if let Some(byte) = longer {
                if repeat {
                    return Shortcut::Consumed;
                }
                self.prefix.push(pressed);
                Self::remember(&mut self.fallback, exact, byte, webview);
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
        pressed: (u16, u8),
        webview: bool,
        now: Instant,
    ) -> Option<Shortcut> {
        self.prefix.push(pressed);
        let (exact, longer) = self.keys.matching(&self.mode, &self.prefix);
        if let Some(byte) = longer {
            Self::remember(&mut self.fallback, exact, byte, webview);
            return Some(self.wait(now));
        }
        self.leader_deadline = None;
        self.prefix.clear();
        if let Some(action) = exact {
            self.fallback.clear();
            return Some(Shortcut::Action(action.clone()));
        }
        self.deferred.append(&mut self.fallback);
        None
    }

    fn wait(&mut self, now: Instant) -> Shortcut {
        self.leader_deadline = Some(now + self.keys.timeout);
        Shortcut::Leader(self.keys.timeout)
    }

    fn remember(fallback: &mut Vec<Action>, exact: Option<&Action>, byte: &str, webview: bool) {
        if let Some(action) = exact {
            fallback.clear();
            if !webview || direct_over_webview(action) {
                fallback.push(action.clone());
            }
        } else if !webview {
            if let Some(Action::SendString(s)) = fallback.last_mut() {
                s.push_str(byte);
            } else {
                fallback.push(Action::SendString(byte.to_owned()));
            }
        }
    }

    pub(crate) fn resolve_step(
        &mut self,
        vk: u16,
        mods: KeyModifiers,
        repeat: bool,
        webview: bool,
        now: Instant,
    ) -> ResolvedShortcut {
        let (shortcut, leader_changed) = self.resolve(vk, mods, repeat, webview, now);
        let cancel_composition = leader_changed && !webview && self.leader_is_active(now);
        ResolvedShortcut {
            shortcut,
            leader_changed,
            cancel_composition,
        }
    }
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
        Shortcut::Consumed | Shortcut::Leader(_) => ShortcutDecision::Route(KeyRoute::Consumed),
        Shortcut::Pass => ShortcutDecision::Route(KeyRoute::Forward),
    };
    ShortcutStep {
        leader_changed: resolved.leader_changed,
        cancel_composition: resolved.cancel_composition,
        decision,
    }
}

pub(crate) fn prepare_shortcut_step(
    state: &mut ShortcutState,
    vk: u16,
    mods: KeyModifiers,
    repeat: bool,
    webview: bool,
    now: Instant,
    key_callback: impl FnOnce(usize) -> Shortcut,
) -> ShortcutStep {
    let resolved = state.resolve_step(vk, mods, repeat, webview, now);
    finish_shortcut_step(resolved, key_callback)
}
