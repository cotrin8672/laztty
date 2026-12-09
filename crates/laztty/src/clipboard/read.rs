//! The GUI's decision about an OSC 52 clipboard query. Asking never blocks the
//! window thread: the dialog runs on its own thread and wakes the window.

use crate::config::ClipboardReadPolicy;
use std::{
    ptr::null_mut,
    sync::mpsc::{self, TryRecvError},
    thread,
};
use windows_sys::{
    Win32::UI::WindowsAndMessaging::{
        IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW,
    },
    w,
};

/// At most one dialog at a time. A query that arrives while it is open is
/// denied; the program can ask again after the user answers.
pub(crate) struct ReadGate<T> {
    asking: Option<(Option<T>, mpsc::Receiver<bool>)>,
}

impl<T> Default for ReadGate<T> {
    fn default() -> Self {
        Self { asking: None }
    }
}

impl<T> ReadGate<T> {
    /// Returns the request with its decision, unless the user is being asked.
    /// `eligible` is whether the query comes from the focused window's pane.
    pub fn offer(
        &mut self,
        policy: ClipboardReadPolicy,
        eligible: bool,
        request: T,
        ask: impl FnOnce() -> Option<mpsc::Receiver<bool>>,
    ) -> Option<(T, bool)> {
        let allowed = match policy {
            _ if !eligible => false,
            ClipboardReadPolicy::Allow => true,
            ClipboardReadPolicy::Deny => false,
            ClipboardReadPolicy::Ask if self.asking.is_some() => false,
            ClipboardReadPolicy::Ask => match ask() {
                Some(decision) => {
                    self.asking = Some((Some(request), decision));
                    return None;
                }
                None => false,
            },
        };
        Some((request, allowed))
    }

    /// The asked request once the user has answered. A closed dialog denies.
    pub fn poll(&mut self) -> Option<(T, bool)> {
        let allowed = match self.asking.as_ref()?.1.try_recv() {
            Ok(allowed) => allowed,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => false,
        };
        let (request, _) = self.asking.take()?;
        request.map(|request| (request, allowed))
    }

    /// Release a request on a pane switch while retaining the open dialog.
    pub fn cancel(&mut self) {
        if let Some((request, _)) = &mut self.asking {
            *request = None;
        }
    }
}

/// Show the question on a separate thread and call `wake` with the answer ready.
pub(crate) fn ask(wake: impl Fn() + Send + 'static) -> Option<mpsc::Receiver<bool>> {
    let (answer, decision) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("clipboard read prompt".into())
        .spawn(move || {
            // An owner on another thread would be disabled and share input
            // with this dialog, so the dialog has no owner and stays on top.
            // SAFETY: The strings are static and terminated.
            let choice = unsafe {
                MessageBoxW(
                    null_mut(),
                    w!(
                        "A program in the focused pane asked to read the clipboard.\n\nAllow it to read the current clipboard text?"
                    ),
                    w!("laztty"),
                    MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_SETFOREGROUND | MB_TOPMOST,
                )
            };
            let _ = answer.send(choice == IDYES);
            wake();
        })
        .ok()?;
    Some(decision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ClipboardReadPolicy::{Allow, Ask, Deny};

    #[test]
    fn policy_decides_without_asking_and_ask_holds_one_request() {
        let mut gate = ReadGate::default();
        let never = || -> Option<mpsc::Receiver<bool>> { panic!("asked") };
        assert_eq!(gate.offer(Allow, true, 1, never), Some((1, true)));
        assert_eq!(gate.offer(Deny, true, 2, never), Some((2, false)));
        assert_eq!(gate.offer(Allow, false, 3, never), Some((3, false)));
        assert_eq!(gate.offer(Ask, false, 4, never), Some((4, false)));

        let (answer, decision) = mpsc::sync_channel(1);
        let mut decision = Some(decision);
        assert_eq!(gate.offer(Ask, true, 5, || decision.take()), None);
        assert_eq!(gate.poll(), None, "the user has not answered");
        assert_eq!(gate.offer(Ask, true, 6, never), Some((6, false)));
        answer.send(true).unwrap();
        assert_eq!(gate.poll(), Some((5, true)));
        assert_eq!(gate.poll(), None);

        let (answer, decision) = mpsc::sync_channel(1);
        let mut decision = Some(decision);
        assert_eq!(gate.offer(Ask, true, 7, || decision.take()), None);
        drop(answer);
        assert_eq!(gate.poll(), Some((7, false)), "a failed dialog denies");
        assert_eq!(gate.offer(Ask, true, 8, || None), Some((8, false)));

        let (answer, decision) = mpsc::sync_channel(1);
        assert_eq!(gate.offer(Ask, true, 9, || Some(decision)), None);
        gate.cancel();
        assert_eq!(gate.offer(Ask, true, 10, never), Some((10, false)));
        answer.send(true).unwrap();
        assert_eq!(
            gate.poll(),
            None,
            "an approval cannot survive a pane switch"
        );
    }
}
