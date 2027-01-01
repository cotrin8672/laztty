//! A program description belongs only to the local window that requested it.
mod dialog;

use super::{AttachedWindow, hwnd};
use crate::{
    config::ResumeChoice,
    session_wire::{Command, Input, ProgramAction, ProgramPrompt},
};
use std::fmt::Write;
use windows_sys::Win32::{
    Foundation::HWND,
    UI::Input::KeyboardAndMouse::{GetActiveWindow, GetFocus},
};

/// The answer a resume function gives without the dialog, if any. "auto"
/// asks the server to run the candidate; the server re-checks it first.
fn scripted_action(choice: ResumeChoice) -> Option<ProgramAction> {
    match choice {
        ResumeChoice::Ask => None,
        ResumeChoice::Skip => Some(ProgramAction::Shell),
        ResumeChoice::Auto => Some(ProgramAction::Automatic),
    }
}

fn owns_focus(owner: HWND) -> bool {
    // winit also requires WM_NCACTIVATE, which a private desktop can omit
    // when returning focus to the owner of a modal dialog.
    // SAFETY: Both queries read the input queue of this window's GUI thread.
    unsafe { GetActiveWindow() == owner && GetFocus() == owner }
}

// DialogBox runs a nested message loop. winit delivers the owner's blur
// after the redraw handler returns, even when focus has already come back.
#[derive(Default)]
pub(super) struct ReviewFocus {
    restored: bool,
}

impl ReviewFocus {
    fn finish(&mut self, action: ProgramAction, owner_focused: bool) -> ProgramAction {
        self.restored = owner_focused;
        if self.restored {
            action
        } else {
            ProgramAction::Cancel
        }
    }

    fn update(&mut self, current: &mut bool, focused: bool, owner_focused: bool) -> Option<Input> {
        if std::mem::take(&mut self.restored) && !focused && owner_focused {
            return None;
        }
        *current = focused;
        Some(Input::Focus(focused))
    }
}

impl AttachedWindow {
    pub(super) fn focus_event(&mut self, focused: bool) -> Option<Input> {
        let restored = self.review_focus.restored && hwnd(&self.window).is_ok_and(owns_focus);
        self.review_focus
            .update(&mut self.focused, focused, restored)
    }

    fn can_review(&self, prompt: &ProgramPrompt) -> bool {
        self.focused
            && hwnd(&self.window).is_ok_and(owns_focus)
            && self.window.is_visible() != Some(false)
            && self.window.is_minimized() != Some(true)
            && self.layout_displayed()
            && self
                .scene
                .as_ref()
                .is_some_and(|s| s.reviewing(prompt.pane, prompt.layout))
            && self.client.program_prompt_current(prompt)
    }

    pub(super) fn collect_program_prompt(&mut self) {
        if let Some(prompt) = self.client.take_program_prompt() {
            self.cancel_program_prompt();
            self.program_prompt = Some(prompt);
        }
        if let Some(prompt) = &self.program_prompt {
            if self.can_review(prompt) {
                // Inspection can select a different pane without changing the layout.
                // Wait until the new selection has actually been presented.
                self.window.request_redraw();
            } else {
                self.cancel_program_prompt();
            }
        }
    }

    pub(super) fn cancel_program_prompt(&mut self) {
        if let Some(prompt) = self.program_prompt.take() {
            self.send(Command::DecideProgram {
                id: prompt.id,
                action: ProgramAction::Cancel,
            });
        }
    }

    // Inspect lazily as a recovered pane becomes active; never steal focus to inspect hidden tabs.
    fn inspect_recovery_policy(&mut self) {
        let Some(scene) = self.scene.as_ref() else {
            return;
        };
        let pane = scene.active;
        if self.resume_review.is_some()
            && self.focused
            && self.layout_displayed()
            && scene.reviewing(pane, scene.layout_revision)
            && hwnd(&self.window).is_ok_and(owns_focus)
            && self
                .resume_review
                .as_mut()
                .is_some_and(|r| r.first_inspection(pane))
        {
            self.send(Command::InspectProgram(pane));
        }
    }

    pub(super) fn present_program_prompt(&mut self) {
        let Some(prompt) = self.program_prompt.take() else {
            self.inspect_recovery_policy();
            return;
        };
        let action = if self.can_review(&prompt)
            && let Ok(owner) = hwnd(&self.window)
        {
            let choice = self
                .resume_review
                .as_mut()
                .map_or(ResumeChoice::Ask, |r| r.decide(&prompt));
            if let Some(action) = scripted_action(choice) {
                if owns_focus(owner) {
                    action
                } else {
                    ProgramAction::Cancel
                }
            } else {
                // Key-up may go to the dialog. Only a modal review can cause the delayed blur.
                self.release_keys();
                let action = dialog::ask(owner, &self.client, &prompt);
                self.review_focus.finish(action, owns_focus(owner))
            }
        } else {
            ProgramAction::Cancel
        };
        self.send(Command::DecideProgram {
            id: prompt.id,
            action,
        });
    }
}

// Use a single quoted field for each value. Escape controls, directionality,
// invisible characters and lookalikes; retain ordinary Japanese path text.
fn quote(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            'ぁ'..='ゖ' | 'ァ'..='ヺ' | 'ー' | '一'..='鿿' => out.push(ch),
            _ => out.extend(ch.escape_default()),
        }
    }
    out.push('"');
    out
}

fn can_resume(prompt: &ProgramPrompt) -> bool {
    prompt.reason.is_none()
        && prompt.image.as_deref().is_some_and(|s| !s.is_empty())
        && prompt.argv.first().is_some_and(|s| !s.is_empty())
}

fn details(prompt: &ProgramPrompt) -> String {
    let mut text = String::new();
    if !can_resume(prompt) {
        let reason = prompt.reason.as_deref().unwrap_or("Executable unavailable");
        let _ = write!(text, "Resume unavailable: {}\r\n", quote(reason));
    } else {
        let after = if prompt.job {
            "a local shell opens"
        } else {
            "this pane closes"
        };
        let _ = write!(
            text,
            "Resume runs the program directly. When it exits, {after}.\r\n"
        );
    }
    text.push_str(
        "Shell discards this request and opens a local shell. Cancel keeps it pending.\r\n\r\n",
    );
    let image = prompt
        .image
        .as_deref()
        .map_or_else(|| "(unresolved)".into(), quote);
    let program = prompt
        .image
        .as_ref()
        .or_else(|| prompt.argv.first())
        .and_then(|s| std::path::Path::new(s).file_name())
        .and_then(|name| name.to_str())
        .map_or_else(|| "(unknown)".into(), quote);
    let _ = write!(
        text,
        "Program = {program}\r\nExecutable = {image}\r\nWorking directory = {}\r\nSource = {}\r\n\r\n",
        quote(&prompt.cwd),
        quote(&prompt.source)
    );
    for (index, arg) in prompt.argv.iter().enumerate() {
        let _ = write!(text, "argv[{index}] = {}\r\n", quote(arg));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_skip_and_auto_bypass_the_dialog_and_auto_never_means_resume() {
        assert_eq!(scripted_action(ResumeChoice::Ask), None);
        assert_eq!(
            scripted_action(ResumeChoice::Skip),
            Some(ProgramAction::Shell)
        );
        // `Resume` is the user's own answer and skips the server's gate.
        assert_eq!(
            scripted_action(ResumeChoice::Auto),
            Some(ProgramAction::Automatic)
        );
    }

    #[test]
    fn modal_blur_cannot_expire_a_decision_or_hide_a_real_focus_loss() {
        let mut focus = ReviewFocus::default();
        for action in [
            ProgramAction::Resume,
            ProgramAction::Automatic,
            ProgramAction::Shell,
            ProgramAction::Cancel,
        ] {
            let mut current = true;
            assert_eq!(focus.finish(action, true), action);
            assert!(focus.update(&mut current, false, true).is_none());
            assert!(current, "the next review still belongs to this window");
            assert!(matches!(
                focus.update(&mut current, false, true),
                Some(Input::Focus(false))
            ));
            assert!(!current, "only one stale event can be ignored");

            assert!(matches!(
                focus.update(&mut current, true, true),
                Some(Input::Focus(true))
            ));
            assert_eq!(focus.finish(action, true), action);
            assert!(matches!(
                focus.update(&mut current, false, false),
                Some(Input::Focus(false))
            ));
            assert!(!current, "a real blur must reach the terminal");

            assert_eq!(focus.finish(action, false), ProgramAction::Cancel);
            assert!(matches!(
                focus.update(&mut current, false, true),
                Some(Input::Focus(false))
            ));
            assert_eq!(focus.finish(action, true), action);
            assert!(matches!(
                focus.update(&mut current, true, true),
                Some(Input::Focus(true))
            ));
            assert!(matches!(
                focus.update(&mut current, false, true),
                Some(Input::Focus(false))
            ));
        }
    }

    #[test]
    fn review_preserves_argument_boundaries_and_full_text() {
        let mut prompt = ProgramPrompt {
            id: 7,
            pane: 3,
            layout: 1,
            image: Some(r"C:\bin\app.exe".into()),
            argv: vec![
                "app".into(),
                String::new(),
                "\"\\\n\u{202e}\u{200b}日本語".into(),
                "x".repeat(8192),
            ],
            cwd: r"C:\work".into(),
            source: "report".into(),
            reason: None,
            job: true,
            policy_eligible: false,
        };
        let text = details(&prompt);
        assert!(can_resume(&prompt));
        assert!(text.contains(r#"Program = "app.exe""#));
        assert!(text.contains(r#"Executable = "C:\\bin\\app.exe""#));
        assert!(text.contains("argv[1] = \"\"\r\n"));
        assert!(text.contains(r#"argv[2] = "\"\\\n\u{202e}\u{200b}日本語""#));
        assert!(text.ends_with(&format!("argv[3] = \"{}\"\r\n", "x".repeat(8192))));
        assert!(text.contains("a local shell opens"));
        prompt.job = false;
        assert!(details(&prompt).contains("this pane closes"));
        prompt.reason = Some("missing\npath".into());
        assert!(!can_resume(&prompt));
        assert!(details(&prompt).contains(r"missing\npath"));
        prompt.reason = None;
        prompt.image = None;
        assert!(!can_resume(&prompt));
    }
}
