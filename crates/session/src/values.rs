pub use kukaku::Rect as PaneRect;
use laztty_display::TerminalProgress;
use serde::{Deserialize, Serialize};

/// Cardinal direction for splitting, focusing, and resizing panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Direction {
    #[serde(alias = "left")]
    Left,
    #[serde(alias = "right")]
    Right,
    #[serde(rename = "Up", alias = "up", alias = "Above", alias = "above")]
    Above,
    #[serde(rename = "Down", alias = "down", alias = "Below", alias = "below")]
    Below,
}

impl From<Direction> for kukaku::Direction {
    fn from(direction: Direction) -> Self {
        match direction {
            Direction::Left => Self::Left,
            Direction::Right => Self::Right,
            Direction::Above => Self::Above,
            Direction::Below => Self::Below,
        }
    }
}

pub type PaneId = u64;
pub const FIRST_PANE_ID: PaneId = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanePlacement {
    pub id: PaneId,
    pub rect: PaneRect,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabSummary {
    pub directory: String,
    pub program: String,
    pub program_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<TerminalProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TabId(pub(crate) u64);

impl TabId {
    pub fn get(self) -> u64 {
        self.0
    }
}
