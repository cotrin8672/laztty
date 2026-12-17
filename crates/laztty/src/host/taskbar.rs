use crate::gui::ComApartment;
use laztty_terminal_api::{ProgressState, TerminalProgress};
use std::cell::RefCell;
use windows::{
    Win32::{
        Foundation::HWND,
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::{
            Shell::{
                ITaskbarList3, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL,
                TBPF_PAUSED, TBPFLAG, TaskbarList,
            },
            WindowsAndMessaging::{
                ChangeWindowMessageFilterEx, MSGFLT_ALLOW, RegisterWindowMessageW,
            },
        },
    },
    core::w,
};

pub(super) struct TaskbarProgress {
    hwnd: HWND,
    button_created: u32,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    connection: ShellConnection,
    shown: Option<Indicator>,
}

#[derive(Default)]
enum ShellConnection {
    #[default]
    WaitingForButton,
    WaitingForProgress,
    Available(Shell),
    Unavailable,
}

struct Shell {
    list: ITaskbarList3,
    _apartment: ComApartment,
}

impl Shell {
    fn new() -> windows::core::Result<Self> {
        let apartment = ComApartment::new()?;
        // The apartment outlives the interface and both stay on the GUI thread.
        // SAFETY: COM STA is initialized by `apartment` on this thread.
        let list: ITaskbarList3 =
            unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)? };
        // SAFETY: `list` is a live `ITaskbarList3` COM object on this STA.
        unsafe { list.HrInit()? };
        Ok(Self {
            list,
            _apartment: apartment,
        })
    }

    fn show(&self, hwnd: HWND, indicator: Indicator) -> windows::core::Result<()> {
        // WindowDispatch retains the HWND and queues synchronous window
        // SAFETY: `self.list` and `hwnd` are valid on this STA thread.
        unsafe {
            if indicator.state == TBPF_INDETERMINATE {
                // Clear the old value so Explorer leaves its error/paused bar
                // and starts the animated indicator.
                self.list.SetProgressState(hwnd, TBPF_NOPROGRESS)?;
            }
            self.list.SetProgressState(hwnd, indicator.state)?;
            if let Some(value) = indicator.value {
                self.list.SetProgressValue(hwnd, value, 100)?;
            }
        }
        Ok(())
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
                // Explorer needs a visible segment for error/paused progress
                // even if the pane has never supplied a percentage.
                let blocked = || Some(percent.filter(|&value| value != 0).unwrap_or(10));
                match progress.state {
                    ProgressState::Normal if percent.is_some() => (TBPF_NORMAL, percent),
                    ProgressState::Normal | ProgressState::Indeterminate => {
                        (TBPF_INDETERMINATE, None)
                    }
                    ProgressState::Error => (TBPF_ERROR, blocked()),
                    ProgressState::Paused => (TBPF_PAUSED, blocked()),
                }
            }
        };
        Self { state, value }
    }
}

impl TaskbarProgress {
    pub(super) fn new(hwnd: windows_sys::Win32::Foundation::HWND) -> Self {
        let hwnd = HWND(hwnd);
        // This is installed on an owned HWND before it becomes visible. Allow
        // SAFETY: `hwnd` is live and the message name is a static UTF-16 literal.
        let button_created = unsafe {
            let id = RegisterWindowMessageW(w!("TaskbarButtonCreated"));
            if id != 0 {
                let _ = ChangeWindowMessageFilterEx(hwnd, id, MSGFLT_ALLOW, None);
            }
            id
        };
        Self {
            hwnd,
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
            state.connection = ShellConnection::WaitingForProgress;
            state.shown = None;
        }
        let indicator = Indicator::from(progress);
        if state.shown == Some(indicator) {
            return;
        }
        if progress.is_some() && matches!(state.connection, ShellConnection::WaitingForProgress) {
            state.connection =
                Shell::new().map_or(ShellConnection::Unavailable, ShellConnection::Available);
        }
        let ShellConnection::Available(shell) = &state.connection else {
            return;
        };
        state.shown = shell.show(self.hwnd, indicator).ok().map(|()| indicator);
    }
}

impl Drop for TaskbarProgress {
    fn drop(&mut self) {
        if let ShellConnection::Available(shell) = &self.state.get_mut().connection {
            // SAFETY: `WindowDispatch` retains `self.hwnd` until after this field drops.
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
            (ProgressState::Error, None, TBPF_ERROR, Some(10)),
            (ProgressState::Paused, Some(0), TBPF_PAUSED, Some(10)),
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
