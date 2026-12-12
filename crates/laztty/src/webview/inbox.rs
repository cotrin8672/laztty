//! WebView2 COM controller wrapper, async step inbox, and input focus lease state.
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use anyhow::Result;
use laztty_core::KeyModifiers;
use serde_json::Value;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::Interface;

use super::{
    FocusEvent,
    protocol::{self, KeyboardFrames, ProtocolPage},
};
use crate::config::{Action, PrintableShortcut, Shortcut};

pub(crate) type ShortcutResolver =
    Rc<dyn Fn(u16, KeyModifiers, bool) -> (Shortcut, Option<Vec<PrintableShortcut>>)>;

pub(super) struct Controller {
    pub(super) composition: ICoreWebView2CompositionController,
    pub(super) base: ICoreWebView2Controller,
}

impl Controller {
    pub(super) fn new(
        composition: ICoreWebView2CompositionController,
    ) -> windows::core::Result<Self> {
        Ok(Self {
            base: composition.cast()?,
            composition,
        })
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        // SAFETY: `self.composition` and `self.base` are live WebView2 COM objects on this STA.
        unsafe {
            let _ = self.composition.SetRootVisualTarget(None);
            let _ = self.base.Close();
        }
    }
}

pub(super) struct Live {
    pub(super) controller: Controller,
    pub(super) view: ICoreWebView2,
}

pub(super) enum Step {
    Environment(windows::core::Result<ICoreWebView2Environment>),
    Controller(windows::core::Result<Controller>),
    ScriptRegistered(usize, windows::core::Result<()>),
    Navigation(windows::core::Result<Option<COREWEBVIEW2_WEB_ERROR_STATUS>>),
}

#[derive(Default)]
pub(super) struct FormInbox {
    pub(super) received: Cell<bool>,
    pub(super) submission: Cell<Option<Result<Value>>>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct InputFocus {
    pub(super) owned: bool,
    pub(super) native: bool,
    pub(super) generation: u64,
}

impl InputFocus {
    pub(super) fn lease(self) -> Option<u64> {
        (self.owned && self.native).then_some(self.generation)
    }
}

pub(super) struct Inbox {
    pub(super) next: Cell<Option<Step>>,
    pub(super) focus_events: RefCell<Vec<FocusEvent>>,
    pub(super) form: Option<FormInbox>,
    pub(super) shortcuts: RefCell<Option<ShortcutResolver>>,
    pub(super) shortcut_actions: RefCell<Vec<(Action, u16, bool)>>,
    pub(super) shortcut_nonce: String,
    pub(super) keyboard_frames: KeyboardFrames,
    pub(super) input_focus: Cell<InputFocus>,
    pub(super) shortcut_leader_until: Cell<u64>,
    pub(super) modal_shortcuts: RefCell<Vec<PrintableShortcut>>,
    pub(super) wake: Arc<dyn Fn() + Send + Sync>,
}

impl Inbox {
    pub(super) fn post(&self, step: Step) {
        // Environment and controller creation each await the preceding step.
        // Once attached, only the most recent navigation result matters.
        self.next.set(Some(step));
        (self.wake)();
    }

    pub(super) fn post_focus(&self, event: FocusEvent) {
        self.focus_events.borrow_mut().push(event);
        (self.wake)();
    }

    pub(super) fn resolve_shortcut(
        &self,
        vk: u16,
        repeated: bool,
        modifiers: impl FnOnce() -> KeyModifiers,
    ) -> Shortcut {
        let Some(resolve) = self.shortcuts.borrow().clone() else {
            return Shortcut::Pass;
        };
        let (shortcut, capture) = resolve(vk, modifiers(), repeated);
        if let Some(keys) = capture {
            self.set_modal_shortcuts(&keys);
        }
        shortcut
    }

    pub(super) fn set_modal_shortcuts(&self, keys: &[PrintableShortcut]) {
        if self.modal_shortcuts.borrow().as_slice() == keys {
            return;
        }
        self.modal_shortcuts.replace(keys.to_vec());
        if let Some(view) = self.keyboard_frames.view() {
            protocol::update_shortcut_capture(view, self);
        }
    }

    pub(super) fn post_shortcut(&self, action: Action, repeats: u16, repeated: bool) {
        self.shortcut_actions
            .borrow_mut()
            .push((action, repeats, repeated));
        (self.wake)();
    }

    pub(super) fn input_lease(&self) -> Option<u64> {
        self.input_focus.get().lease()
    }

    pub(super) fn accepts_input(&self, lease: &str) -> bool {
        self.input_lease()
            .is_some_and(|current| lease.parse::<u64>() == Ok(current))
    }

    pub(super) fn update_input_focus(
        &self,
        change: impl FnOnce(&mut InputFocus),
        page: Option<&ProtocolPage>,
    ) {
        let mut focus = self.input_focus.get();
        let previous = focus.lease();
        change(&mut focus);
        if previous.is_none() && focus.lease().is_some() {
            focus.generation = focus.generation.wrapping_add(1);
        }
        self.input_focus.set(focus);
        if previous == focus.lease() {
            return;
        }
        if focus.lease().is_none() {
            self.shortcut_leader_until.set(0);
            self.shortcut_actions.borrow_mut().clear();
            if let Some(page) = page {
                page.discard_input();
            }
        }
        if let Some(view) = self.keyboard_frames.view() {
            protocol::update_shortcut_capture(view, self);
        }
    }
}
