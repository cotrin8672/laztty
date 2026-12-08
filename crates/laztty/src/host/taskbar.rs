use crate::gui::ComApartment;
use laztty_core::{ProgressState, TerminalProgress};
use std::{cell::RefCell, ptr::null_mut};
use windows::Win32::{
    Foundation::HWND,
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    UI::Shell::{
        ITaskbarList3, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED,
        TBPFLAG, TaskbarList,
    },
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, MSGFLT_ALLOW, RegisterWindowMessageW,
};

pub(super) struct TaskbarProgress {
    hwnd: HWND,
    button_created: u32,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    ready: bool,
    shell: Option<Shell>,
    shown: Option<Indicator>,
}

struct Shell {
    list: ITaskbarList3,
    _apartment: ComApartment,
}

impl Shell {
    fn new() -> windows::core::Result<Self> {
        let apartment = ComApartment::new()?;
        // The apartment outlives the interface and both stay on the GUI thread.
        let list: ITaskbarList3 =
            unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)? };
        unsafe { list.HrInit()? };
        Ok(Self {
            list,
            _apartment: apartment,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Indicator {
    state: TBPFLAG,
    value: Option<u64>,
}

impl From<Option<TerminalProgress>> for Indicator {
    fn from(progress: Option<TerminalProgress>) -> Self {
        let (state, value) = match progress {
            None => (TBPF_NOPROGRESS, None),
            Some(progress) => {
                let percent = progress.percent.map(u64::from);
                match progress.state {
                    ProgressState::Normal if percent.is_some() => (TBPF_NORMAL, percent),
                    ProgressState::Normal | ProgressState::Indeterminate => {
                        (TBPF_INDETERMINATE, None)
                    }
                    // Use a full bar when no amount is available. Explorer otherwise
                    // keeps the last value, which could belong to a different pane.
                    ProgressState::Error => (TBPF_ERROR, Some(percent.unwrap_or(100))),
                    ProgressState::Paused => (TBPF_PAUSED, Some(percent.unwrap_or(100))),
                }
            }
        };
        Self { state, value }
    }
}

impl TaskbarProgress {
    pub(super) fn new(hwnd: windows_sys::Win32::Foundation::HWND) -> Self {
        // This is installed on an owned HWND before it becomes visible. Allow
        // Explorer to report button creation when laztty runs elevated as well.
        let button_created = unsafe {
            let id = RegisterWindowMessageW(windows_sys::w!("TaskbarButtonCreated"));
            if id != 0 {
                ChangeWindowMessageFilterEx(hwnd, id, MSGFLT_ALLOW, null_mut());
            }
            id
        };
        Self {
            hwnd: HWND(hwnd),
            button_created,
            state: RefCell::default(),
        }
    }

    pub(super) fn is_button_created(&self, message: u32) -> bool {
        self.button_created != 0 && message == self.button_created
    }

    pub(super) fn update(&self, progress: Option<TerminalProgress>, button_created: bool) {
        let mut state = self.state.borrow_mut();
        if button_created {
            // Explorer can recreate the button after a restart.
            state.ready = true;
            state.shell = None;
            state.shown = None;
        }
        let indicator = Indicator::from(progress);
        if !state.ready || state.shown == Some(indicator) {
            return;
        }
        if state.shell.is_none() {
            if progress.is_none() {
                return;
            }
            state.shell = Shell::new().ok();
        }
        let Some(shell) = &state.shell else { return };
        // The window dispatch holds the model borrow, so synchronous messages
        // queue until these COM calls and the state update return.
        let result = unsafe {
            shell
                .list
                .SetProgressState(self.hwnd, indicator.state)
                .and_then(|()| {
                    if let Some(value) = indicator.value {
                        shell.list.SetProgressValue(self.hwnd, value, 100)?;
                    }
                    Ok(())
                })
        };
        state.shown = result.ok().map(|()| indicator);
    }
}

impl Drop for TaskbarProgress {
    fn drop(&mut self) {
        if let Some(shell) = &self.state.get_mut().shell {
            // WindowDispatch retains its HWND until after this field drops.
            let _ = unsafe { shell.list.SetProgressState(self.hwnd, TBPF_NOPROGRESS) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taskbar_indicator_maps_the_selected_panes_progress_or_clears() {
        for (state, percent, flags, value) in [
            (ProgressState::Normal, Some(42), TBPF_NORMAL, Some(42)),
            (ProgressState::Normal, None, TBPF_INDETERMINATE, None),
            (ProgressState::Paused, Some(37), TBPF_PAUSED, Some(37)),
            (ProgressState::Error, None, TBPF_ERROR, Some(100)),
            (
                ProgressState::Indeterminate,
                Some(1),
                TBPF_INDETERMINATE,
                None,
            ),
        ] {
            assert_eq!(
                Indicator::from(Some(TerminalProgress { state, percent })),
                Indicator {
                    state: flags,
                    value
                }
            );
        }
        assert_eq!(
            Indicator::from(None),
            Indicator {
                state: TBPF_NOPROGRESS,
                value: None,
            }
        );
    }
}
