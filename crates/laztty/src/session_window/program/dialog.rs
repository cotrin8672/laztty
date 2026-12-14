use super::{ProgramAction, ProgramPrompt, can_resume, details};
use crate::session_client::WindowConnection;
use std::ptr;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{
        BS_DEFPUSHBUTTON, DLGITEMTEMPLATE, DLGTEMPLATE, DS_CENTER, DS_MODALFRAME, DS_SETFONT,
        DialogBoxIndirectParamW, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, EndDialog,
        GWLP_USERDATA, GetDlgItem, GetWindowLongPtrW, GetWindowTextLengthW, IDCANCEL,
        SetDlgItemTextW, SetTimer, SetWindowLongPtrW, SetWindowTextW, WA_INACTIVE, WM_ACTIVATE,
        WM_CLOSE, WM_COMMAND, WM_INITDIALOG, WM_TIMER, WS_BORDER, WS_CAPTION, WS_CHILD, WS_SYSMENU,
        WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
    },
};

const RESUME: u16 = 1001;
const SHELL: u16 = 1002;
const DETAILS: u16 = 1003;

// Standard Win32 in-memory dialog templates align every item on a DWORD.
// All variable strings here are fixed, terminated UTF-16. The private text is
// assigned to the read-only, wrapping edit control after creation.
#[repr(C, align(4))]
struct Item<const N: usize> {
    header: DLGITEMTEMPLATE,
    class: [u16; 2],
    text: [u16; N],
    extra_bytes: u16,
}

#[repr(C, align(4))]
struct Template {
    header: DLGTEMPLATE,
    menu_class_title: [u16; 3],
    points: u16,
    font: [u16; 9],
    cancel: Item<7>,
    details: Item<1>,
    shell: Item<6>,
    resume: Item<7>,
}

fn wide<const N: usize>(s: &str) -> [u16; N] {
    let mut value = [0; N];
    for (slot, unit) in value[..N - 1].iter_mut().zip(s.encode_utf16()) {
        *slot = unit;
    }
    value
}

fn button<const N: usize>(id: u16, x: i16, text: &str) -> Item<N> {
    Item {
        header: DLGITEMTEMPLATE {
            style: WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | if i32::from(id) == IDCANCEL {
                    BS_DEFPUSHBUTTON as u32
                } else {
                    0
                },
            x,
            y: 204,
            cx: 60,
            cy: 16,
            id,
            ..Default::default()
        },
        class: [0xffff, 0x80],
        text: wide(text),
        extra_bytes: 0,
    }
}

fn template(enabled: bool) -> Template {
    Template {
        header: DLGTEMPLATE {
            style: WS_CAPTION | WS_SYSMENU | (DS_CENTER | DS_MODALFRAME | DS_SETFONT) as u32,
            cdit: if enabled { 4 } else { 3 },
            cx: 360,
            cy: 228,
            ..Default::default()
        },
        menu_class_title: [0; 3],
        points: 9,
        font: wide("Segoe UI"),
        cancel: button(IDCANCEL as u16, 292, "Cancel"),
        details: Item {
            header: DLGITEMTEMPLATE {
                style: WS_CHILD
                    | WS_VISIBLE
                    | WS_TABSTOP
                    | WS_BORDER
                    | WS_VSCROLL
                    | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
                x: 8,
                y: 8,
                cx: 344,
                cy: 188,
                id: DETAILS,
                ..Default::default()
            },
            class: [0xffff, 0x81],
            text: [0],
            extra_bytes: 0,
        },
        shell: button(SHELL, 226, "Shell"),
        // Keep this last so cdit excludes it entirely when execution is unavailable.
        resume: button(RESUME, 160, "Resume"),
    }
}

struct Review<'a> {
    client: &'a WindowConnection,
    prompt: &'a ProgramPrompt,
    text: Vec<u16>,
}

pub(super) fn ask(owner: HWND, client: &WindowConnection, prompt: &ProgramPrompt) -> ProgramAction {
    let template = template(can_resume(prompt));
    let review = Review {
        client,
        prompt,
        text: details(prompt).encode_utf16().chain(Some(0)).collect(),
    };
    // SAFETY: The aligned template, owner, and immutable review outlive this
    // synchronous modal call. No window retains the review after it returns.
    let result = unsafe {
        DialogBoxIndirectParamW(
            ptr::null_mut(),
            ptr::from_ref(&template).cast(),
            owner,
            Some(procedure),
            ptr::from_ref(&review) as LPARAM,
        )
    };
    decision(
        result,
        can_resume(prompt),
        client.program_prompt_current(prompt),
    )
}

fn decision(result: isize, enabled: bool, current: bool) -> ProgramAction {
    match result {
        r if current && enabled && r == RESUME as isize => ProgramAction::Resume,
        r if current && r == SHELL as isize => ProgramAction::Shell,
        _ => ProgramAction::Cancel,
    }
}

unsafe extern "system" fn procedure(window: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    // SAFETY: DialogBoxIndirectParamW provides the live HWND and passes the
    // Review pointer on initialization. This procedure runs only on its thread.
    unsafe {
        let result = match msg {
            WM_INITDIALOG => {
                let review = &*(lp as *const Review<'_>);
                SetWindowLongPtrW(window, GWLP_USERDATA, lp);
                let edit = i32::from(DETAILS);
                if SetWindowTextW(window, windows_sys::w!("laztty - Resume pending")) != 0
                    && SetDlgItemTextW(window, edit, review.text.as_ptr()) != 0
                    && GetWindowTextLengthW(GetDlgItem(window, edit)) as usize
                        == review.text.len() - 1
                    && SetTimer(window, 1, 200, None) != 0
                {
                    return 1; // Cancel is the first tab stop and default button.
                }
                IDCANCEL
            }
            WM_COMMAND
                if wp == IDCANCEL as usize || wp == SHELL as usize || wp == RESUME as usize =>
            {
                wp as i32
            }
            WM_CLOSE => IDCANCEL,
            WM_ACTIVATE
                if wp as u16 == WA_INACTIVE as u16
                    && GetWindowLongPtrW(window, GWLP_USERDATA) != 0 =>
            {
                IDCANCEL
            }
            WM_TIMER if wp == 1 => {
                let data = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Review<'_>;
                if let Some(review) = data.as_ref()
                    && review.client.program_prompt_current(review.prompt)
                {
                    return 1;
                }
                IDCANCEL
            }
            _ => return 0,
        };
        // Ending the dialog can itself deactivate it. Do not turn a button
        // click into a second (cancel) result during that transition.
        SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        EndDialog(window, result as isize);
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_or_invalidated_prompts_cannot_approve_execution() {
        let count = template(false).header.cdit;
        assert_eq!(count, 3);
        assert_eq!(
            decision(RESUME as isize, false, true),
            ProgramAction::Cancel
        );
        assert_eq!(decision(SHELL as isize, false, true), ProgramAction::Shell);
        assert_eq!(decision(RESUME as isize, true, true), ProgramAction::Resume);
        for id in [RESUME, SHELL, IDCANCEL as u16] {
            assert_eq!(decision(id as isize, true, false), ProgramAction::Cancel);
        }
        assert_eq!(
            decision(IDCANCEL as isize, true, true),
            ProgramAction::Cancel
        );
        assert_eq!(decision(-1, true, true), ProgramAction::Cancel);
    }
}
