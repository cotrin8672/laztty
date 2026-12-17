use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct ClipboardWrite {
    pub epoch: u64,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<ClipboardPart>,
}

/// An OSC 52 query from a pane, offered to the focused window that shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardReadPrompt {
    pub id: u64,
    pub pane: u64,
}

/// One UTF-8 slice of a clipboard text larger than one message carries.
/// `offset` and `total` count bytes; `serial` names the whole text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardPart {
    pub serial: u64,
    pub offset: u64,
    pub total: u64,
}

/// Clipboard text in one message stays far below `LIMIT` even when JSON
/// escapes every byte and the same reply carries a full frame.
pub const CLIPBOARD_PART_BYTES: usize = 1 << 20;
/// A v1 window receives a write only when it fits in one message, as before.
pub const LEGACY_CLIPBOARD_BYTES: usize = 1 << 20;

/// The slice of `text` that starts at `offset`. Text that fits in one part is
/// sent whole without a part header, as v1 did.
pub fn clipboard_part(serial: u64, text: &str, offset: usize) -> (Option<ClipboardPart>, &str) {
    if offset == 0 && text.len() <= CLIPBOARD_PART_BYTES {
        return (None, text);
    }
    let end = text.floor_char_boundary(offset.saturating_add(CLIPBOARD_PART_BYTES));
    let part = ClipboardPart {
        serial,
        offset: offset as u64,
        total: text.len() as u64,
    };
    (Some(part), &text[offset..end])
}

/// Reassembles parts in order. A part that does not continue the current text
/// discards it, so only a whole text is ever returned.
#[derive(Default)]
pub struct ClipboardParts(Option<(ClipboardPart, String)>);

impl ClipboardParts {
    pub fn accept(&mut self, part: Option<ClipboardPart>, text: String) -> Option<String> {
        let Some(part) = part else {
            self.0 = None;
            return Some(text);
        };
        if part.offset == 0 {
            self.0 = Some((part, String::new()));
        }
        let (first, mut whole) = self.0.take()?;
        let end = part.offset.checked_add(text.len() as u64)?;
        if (first.serial, first.total) != (part.serial, part.total)
            || whole.len() as u64 != part.offset
            || end > part.total
            || text.is_empty()
        {
            return None;
        }
        whole.push_str(&text);
        if end == part.total {
            return Some(whole);
        }
        self.0 = Some((first, whole));
        None
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }

    /// An incomplete text is waiting for its next part.
    pub fn waiting(&self) -> bool {
        self.0.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_text_stays_on_utf8_boundaries_and_a_changed_serial_discards_the_prefix() {
        let text = "a".repeat(CLIPBOARD_PART_BYTES - 1) + "日";
        let (head, prefix) = clipboard_part(9, &text, 0);
        assert_eq!(prefix.len(), CLIPBOARD_PART_BYTES - 1);
        let (tail, suffix) = clipboard_part(9, &text, prefix.len());
        assert_eq!(suffix, "日");
        let mut parts = ClipboardParts::default();
        assert_eq!(parts.accept(head, prefix.into()), None);
        assert!(parts.waiting());
        assert_eq!(
            parts.accept(tail, suffix.into()).as_deref(),
            Some(text.as_str())
        );
        assert!(!parts.waiting());
        let (wrong, _) = clipboard_part(10, &text, prefix.len());
        assert_eq!(parts.accept(head, prefix.into()), None);
        assert_eq!(parts.accept(wrong, suffix.into()), None);
        assert!(!parts.waiting());
        assert_eq!(parts.accept(tail, suffix.into()), None);
        assert_eq!(clipboard_part(11, "短い", 0), (None, "短い"));
    }
}
