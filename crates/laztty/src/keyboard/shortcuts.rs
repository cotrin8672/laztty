use crate::config::{Action, KeyMap, KeyTableActivation, PrintableShortcut, Shortcut};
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
    pub(crate) leader_deadline: Option<Instant>,
    pub(crate) key_tables: Vec<KeyTableActivation>,
}

impl ShortcutState {
    pub(crate) fn new(keys: KeyMap) -> Self {
        Self {
            keys,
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
        crate::input_state::take_due(&mut self.leader_deadline, now)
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
        if !self.key_tables.is_empty() && modifier {
            return Shortcut::Consumed;
        }
        for index in (0..self.key_tables.len()).rev() {
            let table = &self.key_tables[index];
            let action = self.keys.table_lookup(&table.name, vk, mods).cloned();
            if table.one_shot {
                self.key_tables.remove(index);
            }
            if let Some(action) = action {
                return Shortcut::Action(action);
            }
        }
        let prefix = self.keys.leader_timeout(vk, mods);
        if prefix.is_some() && repeat {
            return Shortcut::Consumed;
        }
        if self.leader_is_active(now) {
            // A modifier may be pressed between the prefix and the bound key.
            if modifier {
                return Shortcut::Consumed;
            }
            self.leader_deadline = None;
            return self
                .keys
                .with_leader(vk, mods)
                .cloned()
                .map_or(Shortcut::Consumed, Shortcut::Action);
        }
        if let Some(timeout) = prefix {
            self.leader_deadline = Some(now + timeout);
            return Shortcut::Leader(timeout);
        }
        let action = if webview {
            self.keys.webview_lookup(vk, mods)
        } else {
            self.keys.lookup(vk, mods)
        };
        action.cloned().map_or(Shortcut::Pass, Shortcut::Action)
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
