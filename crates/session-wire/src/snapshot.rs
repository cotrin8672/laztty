use crate::frame::{MAX_FRAME_CELLS, WireFrame};
use serde::{Deserialize, Serialize};

/// The frame protocol treats the application-specific metadata as opaque.
/// Keep these fields in wire order, with their original defaults.
#[derive(Serialize, Deserialize)]
pub struct Snapshot<Surface, TabSummary, PaneEvent> {
    #[serde(default = "Vec::new", skip_serializing_if = "Vec::is_empty")]
    pub surfaces: Vec<Surface>,
    pub revision: u64,
    pub layout_revision: u64,
    pub grid: (u16, u16),
    pub active: u64,
    pub tab: usize,
    pub tabs: usize,
    pub labels: Vec<TabSummary>,
    pub panes: Vec<PaneFrame>,
    /// Non-running placements carry no terminal cells, history, or modes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dormant: Vec<DormantPane>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_ack: Option<ScrollAck>,
    #[serde(default = "Vec::new", skip_serializing_if = "Vec::is_empty")]
    pub shell_events: Vec<PaneEvent>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct ScrollAck {
    pub serial: u64,
    pub moved: bool,
}

/// The GUI also allocates display cells for waiting panes. Include these
/// in the same budget on both sides before committing any cached frames.
pub fn fits_cell_limit(panes: &[PaneFrame], dormant: &[DormantPane]) -> bool {
    panes
        .iter()
        .map(|pane| pane.frame.cell_count())
        .chain(
            dormant
                .iter()
                .map(|pane| usize::from(pane.rect[2]) * usize::from(pane.rect[3])),
        )
        .try_fold(0usize, usize::checked_add)
        .is_some_and(|cells| cells <= MAX_FRAME_CELLS)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DormantState {
    #[default]
    Waiting,
    Starting,
    Failed,
    SshPlaceholder,
    /// No candidate arguments or other launch details travel in a snapshot.
    ResumePending,
    /// Waiting for the shell needed to resume a job. The pane can still be cancelled.
    PreparingShell,
}

impl DormantState {
    fn is_waiting(&self) -> bool {
        *self == Self::Waiting
    }
}

#[derive(Serialize, Deserialize)]
pub struct DormantPane {
    pub id: u64,
    pub rect: [u16; 4],
    #[serde(default, skip_serializing_if = "DormantState::is_waiting")]
    pub state: DormantState,
}

#[derive(Serialize, Deserialize)]
pub struct PaneFrame {
    pub id: u64,
    /// Column, row, width and height in the common terminal grid.
    pub rect: [u16; 4],
    pub frame: WireFrame,
    #[serde(default)]
    pub history_rows: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_revision: Option<u64>,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(
        size_of::<PaneFrame>() <= 408,
        "hot-path layout budget exceeded; re-measure on x64 and see docs/quality.md before raising"
    );
    assert!(
        size_of::<ScrollAck>() <= 16,
        "hot-path layout budget exceeded; re-measure on x64 and see docs/quality.md before raising"
    );
    assert!(
        size_of::<DormantPane>() <= 24,
        "hot-path layout budget exceeded; re-measure on x64 and see docs/quality.md before raising"
    );
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_optional_fields_keep_the_original_json_and_cbor_bytes() {
        type View = Snapshot<String, String, String>;
        let json = br#"{"revision":1,"layout_revision":2,"grid":[2,1],"active":1,"tab":0,"tabs":1,"labels":["x"],"panes":[]}"#;
        // A definite-length CBOR map. None of the optional fields are sent.
        let cbor = b"\xa8\x68revision\x01\x6flayout_revision\x02\x64grid\x82\x02\x01\
                     \x66active\x01\x63tab\x00\x64tabs\x01\x66labels\x81\x61x\x65panes\x80";
        let view: View = serde_json::from_slice(json).unwrap();
        assert!(
            view.surfaces.is_empty() && view.dormant.is_empty() && view.shell_events.is_empty()
        );
        assert!(view.scroll_ack.is_none());
        let mut encoded = Vec::new();
        ciborium::into_writer(&view, &mut encoded).unwrap();
        assert_eq!(encoded, cbor);
        let decoded: View = ciborium::from_reader(cbor.as_slice()).unwrap();
        assert_eq!(serde_json::to_vec(&decoded).unwrap(), json);
    }

    #[test]
    fn waiting_panes_count_towards_the_same_cell_limit() {
        let pane = |id, rows| DormantPane {
            id,
            rect: [0, 0, 1000, rows],
            state: DormantState::Waiting,
        };
        assert!(fits_cell_limit(&[], &[pane(1, 1000)]));
        assert!(!fits_cell_limit(&[], &[pane(1, 1000), pane(2, 1)]));
    }
}
