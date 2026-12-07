use crate::placement::{InstanceId, PlacementSize};
use std::path::PathBuf;

/// Out-of-band signal raised by a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VtSignal {
    /// An audible bell has been requested; the consumer is responsible
    /// for audio output or visual feedback (e.g. a flash).
    Bell,
    /// The OS title string changed, either because the application set
    /// one (OSC 0 or OSC 2) or because `CSI 23 t` restored a saved one.
    /// An icon name (OSC 1) is ignored.
    Title(String),
    /// The OS title string returned to the host's default, either
    /// because `CSI 23 t` restored a saved absence or because `RIS`
    /// reset the terminal. An empty title is [`VtSignal::Title`] with an
    /// empty string, not this.
    ResetTitle,
    /// The application copied data to the system clipboard via OSC 52.
    ///
    /// An empty `content` leaves the clipboard holding the empty string.
    Clipboard {
        /// The clipboard content that was copied.
        content: String,
    },
    /// The application cleared the system clipboard via OSC 52.
    ClearClipboard,
    /// A new current working directory reported via OSC 7 or the ConEmu
    /// `OSC 9;9` subcommand.
    CurrentDir(PathBuf),
    /// A webview the PTY mounted inline, which the VT accepted and
    /// registered at the cursor anchor.
    WebviewMount {
        /// The host-minted instance this mount registered.
        instance: InstanceId,
        /// The cell rectangle the mount reserved.
        size: PlacementSize,
    },
    /// A mount the VT refused because the per-terminal placement cap was
    /// already full. Nothing was registered, so there is nothing for the
    /// consumer to place.
    WebviewMountRejected {
        /// The instance the refused mount named.
        instance: InstanceId,
    },
    /// The placement the PTY unmounted, or — when `instance` is `None` —
    /// every placement on this terminal.
    WebviewUnmount {
        /// The instance to unmount.
        instance: Option<InstanceId>,
    },
    /// Placements the VT dropped without the host naming them (history
    /// trim, reset, alternate-screen teardown, resize). Consumers despawn
    /// them by id; unknown ids are ignored. A remount's superseded id is
    /// never named here — supersession shows only as the geometry
    /// changing in the frame-carried placement lists.
    WebviewEvicted {
        /// The instances that were evicted.
        placements: Vec<InstanceId>,
    },
}

impl VtSignal {
    /// The eviction naming `placements`; `None` when there is nothing
    /// to name.
    pub fn evicted(placements: Vec<InstanceId>) -> Option<Self> {
        (!placements.is_empty()).then_some(Self::WebviewEvicted { placements })
    }
}
