use super::*;
use crate::session_wire::{CLIPBOARD_PART_BYTES, ClipboardParts};
use std::sync::mpsc;

#[test]
fn writes_follow_the_emitting_pane_and_do_not_survive_detach() {
    let clipboard = Clipboard::default();
    let first = clipboard.source();
    first.clone().bind(3);
    let other = clipboard.source();
    other.clone().bind(4);

    first.write("detached".into());
    clipboard.focus(11, 3, Some(1), false);
    assert!(clipboard.take(11).is_none());

    clipboard.focus(12, 4, Some(1), false);
    first.write("one".into());
    other.write("different pane".into());
    clipboard.focus(13, 3, Some(2), false);
    assert!(clipboard.take(11).is_none());
    assert!(clipboard.take(13).is_none());
    assert_eq!(clipboard.take(12).unwrap().text, "different pane");

    first.write(String::new());
    let clear = clipboard.take(13).unwrap();
    assert_eq!(clear.epoch, 2);
    assert!(clear.text.is_empty());
    assert!(clipboard.take(13).is_none());
    assert!(clipboard.take(11).is_none());

    first.write("stale".into());
    clipboard.detach(13);
    clipboard.detach(11);
    clipboard.focus(21, 3, Some(1), false);
    assert!(clipboard.take(21).is_none());
    first.write("old pane".into());
    clipboard.select(21, 4);
    assert!(clipboard.take(21).is_none());
    first.write("background pane".into());
    assert!(clipboard.take(21).is_none());
    other.write("foreground pane".into());
    assert_eq!(clipboard.take(21).unwrap().text, "foreground pane");
}

fn deliver(clipboard: &Clipboard, view: u64, parts: &mut ClipboardParts) -> Vec<String> {
    let mut complete = Vec::new();
    while let Some(write) = clipboard.take(view) {
        assert!(write.text.len() <= CLIPBOARD_PART_BYTES);
        let mut message = Vec::new();
        crate::session_wire::write(&mut message, &write).unwrap();
        let write: ClipboardWrite = crate::session_wire::read(&mut message.as_slice()).unwrap();
        complete.extend(parts.accept(write.part, write.text));
    }
    complete
}

#[test]
fn large_writes_arrive_in_ordered_parts_and_v1_windows_keep_the_old_limit() {
    let clipboard = Clipboard::default();
    let source = clipboard.source();
    source.clone().bind(3);
    // Multibyte characters straddle every part boundary.
    let large = "あ".repeat(CLIPBOARD_PART_BYTES);
    clipboard.focus(1, 3, Some(1), true);
    source.write(large.clone());
    let mut parts = ClipboardParts::default();
    assert_eq!(deliver(&clipboard, 1, &mut parts), [large.as_str()]);

    // A later write replaces a write whose first part was already sent.
    source.write(large.clone());
    let first = clipboard.take(1).unwrap();
    assert!(first.part.is_some());
    assert_eq!(parts.accept(first.part, first.text), None);
    source.write("later".into());
    assert_eq!(deliver(&clipboard, 1, &mut parts), ["later"]);

    // Losing focus cancels the rest; the incomplete text never completes.
    source.write(large.clone());
    let first = clipboard.take(1).unwrap();
    assert_eq!(parts.accept(first.part, first.text), None);
    clipboard.focus(1, 3, None, true);
    clipboard.focus(1, 3, Some(2), true);
    assert!(clipboard.take(1).is_none());

    // A v1 window keeps whole writes up to 1 MiB and never receives parts.
    clipboard.focus(2, 3, Some(1), false);
    source.write(large);
    assert!(clipboard.take(2).is_none());
    let limit = "x".repeat(LEGACY_CLIPBOARD_BYTES);
    source.write(limit.clone());
    let write = clipboard.take(2).unwrap();
    assert_eq!((write.text, write.part), (limit, None));
}

#[test]
fn reads_belong_to_the_focused_view_and_are_released_when_it_cannot_answer() {
    let clipboard = Clipboard::default();
    let source = clipboard.source();
    source.clone().bind(3);
    let (observer, released) = mpsc::channel();
    let request = |id| ClipboardReadRequest::observed(id, observer.clone());

    // No focused window, or only a v1 window: released at once.
    source.read(request(1));
    assert_eq!(released.try_recv(), Ok((1, None)));
    clipboard.focus(9, 3, Some(1), false);
    source.read(request(2));
    assert_eq!(released.try_recv(), Ok((2, None)));

    clipboard.focus(10, 3, Some(1), true);
    clipboard.focus(11, 4, Some(1), true);
    source.read(request(3));
    assert!(clipboard.offer_read(11).is_none(), "another pane's window");
    let prompt = clipboard.offer_read(10).unwrap();
    assert_eq!(prompt.pane, 3);
    assert!(clipboard.offer_read(10).is_none(), "offered once");
    // A window that was not offered the query cannot answer it, even with its id.
    clipboard.answer_read(11, prompt.id, Some("wrong window".into()));
    assert!(released.try_recv().is_err());
    // The prompt may take keyboard focus; the read stays with its view.
    clipboard.focus(10, 3, None, true);
    clipboard.answer_read(10, prompt.id, Some("allowed".into()));
    assert_eq!(released.try_recv(), Ok((3, Some("allowed".into()))));
    clipboard.answer_read(10, prompt.id, Some("twice".into()));
    assert!(released.try_recv().is_err());

    // A newer query supersedes; switching panes or detaching releases.
    clipboard.focus(10, 3, Some(2), true);
    source.read(request(4));
    source.read(request(5));
    assert_eq!(released.try_recv(), Ok((4, None)));
    clipboard.answer_read(10, prompt.id, Some("superseded".into()));
    assert!(released.try_recv().is_err());
    let previous = clipboard.offer_read(10).unwrap();
    clipboard.select(10, 4);
    assert_eq!(released.try_recv(), Ok((5, None)));
    let other = clipboard.source();
    other.clone().bind(4);
    other.read(request(5));
    let next = clipboard.offer_read(10).unwrap();
    assert_eq!(next.pane, 4);
    assert_ne!(
        previous.id, next.id,
        "worker-local IDs can repeat across panes"
    );
    clipboard.answer_read(10, previous.id, Some("old approval".into()));
    assert!(released.try_recv().is_err());
    clipboard.answer_read(10, next.id, None);
    assert_eq!(released.try_recv(), Ok((5, None)));
    clipboard.select(10, 3);
    source.read(request(7));
    clipboard.detach(10);
    assert_eq!(released.try_recv(), Ok((7, None)));
}
