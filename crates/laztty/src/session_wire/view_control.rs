//! Typed local-window actions, deliberately not the scripting callback/eval API.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "client", derive(clap::Subcommand))]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum ViewAction {
    ShowLauncher,
    ActivateCommandPalette,
    Search,
    ActivateCopyMode,
    ScrollByPrompt {
        #[cfg_attr(feature = "client", arg(allow_negative_numbers = true))]
        count: i16,
    },
    ScrollByPage {
        #[cfg_attr(feature = "client", arg(allow_negative_numbers = true))]
        count: i16,
    },
    ScrollByLine {
        #[cfg_attr(feature = "client", arg(allow_negative_numbers = true))]
        count: i16,
    },
    CopyTo,
    PasteFrom,
    CopyOrInterrupt,
    ActivateKeyTable {
        name: String,
        #[cfg_attr(feature = "client", arg(long))]
        sticky: bool,
    },
    PopKeyTable,
    ReleaseWebViewFocus,
    AdjustSidebarWidth {
        #[cfg_attr(feature = "client", arg(allow_negative_numbers = true))]
        columns: i16,
    },
    ReloadConfiguration,
    MinimizeWindow,
    ToggleMaximizeWindow,
    ToggleFullScreen,
    ToggleBackdrop,
    IncreaseFontSize,
    DecreaseFontSize,
    ResetFontSize,
    SetCursorColor {
        /// Omit to restore the configured color.
        color: Option<String>,
    },
}

impl ViewAction {
    pub fn needs_pane(&self) -> bool {
        matches!(
            self,
            Self::Search
                | Self::ActivateCopyMode
                | Self::ScrollByPrompt { .. }
                | Self::ScrollByPage { .. }
                | Self::ScrollByLine { .. }
                | Self::CopyTo
                | Self::PasteFrom
                | Self::CopyOrInterrupt
                | Self::ReleaseWebViewFocus
        )
    }

    #[cfg(feature = "client")]
    pub fn needs_foreground(&self) -> bool {
        matches!(self, Self::CopyTo | Self::PasteFrom | Self::CopyOrInterrupt)
    }

    pub fn validate_pane(&self, pane: Option<u64>, active: Option<u64>) -> anyhow::Result<()> {
        if self.needs_pane() {
            anyhow::ensure!(
                pane.is_some() && pane == active,
                "the requested pane is not active in this view"
            );
        } else {
            anyhow::ensure!(pane.is_none(), "this window action does not take a pane ID");
        }
        Ok(())
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        match self {
            Self::ActivateKeyTable { name, .. } => {
                anyhow::ensure!(
                    !name.is_empty() && name.len() <= 128 && !name.contains('\0'),
                    "invalid action argument"
                );
            }
            Self::SetCursorColor { color: Some(color) } => {
                // Bound malformed-input error text before parsing the same config format.
                anyhow::ensure!(color.len() <= 128, "invalid color, expected #RRGGBB");
                crate::color::parse_rgb(color)?;
            }
            _ => (),
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub struct ViewInfo {
    pub view_id: u64,
    pub pane_id: u64,
}

#[derive(Serialize, Deserialize)]
pub struct ViewList {
    pub session_id: String,
    pub views: Vec<ViewInfo>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewInvocation {
    pub ticket: u64,
    pub pane_id: Option<u64>,
    pub expires_at_ms: u64,
    pub action: ViewAction,
}

impl ViewInvocation {
    #[cfg(feature = "client")]
    pub fn expired_at(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }
}

pub fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(u64::MAX, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}
