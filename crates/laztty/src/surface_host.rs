//! Each pane's WebViews stay in a dedicated STA process. Only the server
//! endpoint owns page commands and responses. GUI clients see frames and
//! can send a closed set of input events, never scripts or asset handles.
mod child;
mod process;
mod protocol;
#[cfg(test)]
mod tests;

use crate::webview::{AssetSource, NativePageEvent};
use laztty_surface::{ForwardChord, MountSpec, Navigation, PageOutcome};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc};

pub(crate) use child::run;
pub(crate) use process::{Host, Restart, Visibility};

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Frame {
    pub width: u32,
    pub height: u32,
    /// WebView2's already encoded screenshot. Keep these bytes compressed
    /// through the server and decode only in windows displaying the page.
    pub png: String,
    pub caret: Option<[i32; 2]>,
}

impl Frame {
    /// The snapshot budget must accommodate either representation of the frame.
    pub(crate) fn snapshot_cost(&self) -> usize {
        (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4)
            .max(self.png.len())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Input {
    Focus(bool),
    Cancel,
    Mouse {
        kind: u32,
        keys: u32,
        data: u32,
        x: i32,
        y: i32,
    },
    Key {
        down: bool,
        vk: u32,
        modifiers: u8,
        text: String,
    },
    Commit(String),
    Preedit(String),
}

impl Input {
    fn button_messages() -> impl Iterator<Item = (u32, u32, u32)> {
        use laztty_core::MouseButton;
        [MouseButton::Left, MouseButton::Middle, MouseButton::Right]
            .into_iter()
            .map(crate::host::webview::input::button_message)
    }

    pub fn release_buttons(mut buttons: u32) -> impl Iterator<Item = Self> {
        Self::button_messages().filter_map(move |(mask, _, kind)| {
            if buttons & mask == 0 {
                return None;
            }
            buttons &= !mask;
            Some(Self::Mouse {
                kind,
                keys: buttons,
                data: 0,
                x: -1,
                y: -1,
            })
        })
    }

    pub fn leave() -> Self {
        Self::Mouse {
            kind: windows_sys::Win32::UI::Controls::WM_MOUSELEAVE,
            keys: 0,
            data: 0,
            x: 0,
            y: 0,
        }
    }
}

pub(crate) enum HostCommand {
    Form {
        id: u64,
        path: PathBuf,
        size: (u32, u32),
    },
    Mount {
        id: u64,
        spec: MountSpec,
        asset: Option<Arc<AssetSource>>,
        size: (u32, u32),
    },
    Resize {
        id: u64,
        size: (u32, u32),
    },
    Capture {
        id: u64,
        visible: bool,
    },
    Input {
        id: u64,
        input: Input,
    },
    Close {
        id: u64,
    },
    Navigate {
        id: u64,
        navigation: Navigation,
    },
    Reply {
        id: u64,
        page_req: String,
        outcome: PageOutcome,
    },
    Event {
        id: u64,
        event: String,
        payload: Value,
    },
    ForwardKeys {
        id: u64,
        keys: Vec<ForwardChord>,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) enum HostEvent<E = NativePageEvent> {
    Frame { id: u64, frame: Frame },
    Ready { id: u64 },
    Submitted { id: u64, value: Value },
    Protocol { id: u64, event: E },
    Failed { id: u64 },
    Exited,
}
