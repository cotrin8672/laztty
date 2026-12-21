//! WebView2 COM controller wrapper, async step inbox, and input focus lease state.
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

use laztty_terminal_api::KeyModifiers;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::Interface;

use super::FocusEvent;
use crate::config::{Action, PrintableShortcut, Shortcut};

pub(crate) type ShortcutResolver =
    Rc<dyn Fn(u16, KeyModifiers, bool) -> (Shortcut, Option<Vec<PrintableShortcut>>)>;

pub(super) struct Controller {
    pub(super) composition: ICoreWebView2CompositionController,
    pub(super) base: ICoreWebView2Controller,
    pub(super) lease: Option<super::offline::ControllerLease>,
}

impl Controller {
    pub(super) fn new(
        composition: ICoreWebView2CompositionController,
    ) -> windows::core::Result<Self> {
        Ok(Self {
            base: composition.cast()?,
            composition,
            lease: None,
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
    Navigation(windows::core::Result<Option<COREWEBVIEW2_WEB_ERROR_STATUS>>),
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
    pub(super) shortcuts: RefCell<Option<ShortcutResolver>>,
    pub(super) shortcut_actions: RefCell<Vec<(Action, u16, bool)>>,
    pub(super) input_focus: Cell<InputFocus>,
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
        resolve(vk, modifiers(), repeated).0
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

    pub(super) fn update_input_focus(&self, change: impl FnOnce(&mut InputFocus)) {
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
            self.shortcut_actions.borrow_mut().clear();
        }
    }
}
