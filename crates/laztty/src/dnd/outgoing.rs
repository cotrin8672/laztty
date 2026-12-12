//! Drags that start in a pane. The data object serves the client's MIME data,
//! local files as CF_HDROP and files of a remote client as virtual file streams.
//! Data the OS requests during the modal drag arrives on the drag route, not
//! through the UI thread.
mod com;
mod session;
mod virtual_files;

use super::{DndHub, DragRoute, PaneLink, incoming::URI_LIST, registered_format};
use com::{DataObject, DropSource};
use laztty_core::DndInput;
use session::{Session, confirmed_operation};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use windows::Win32::{
    Foundation::DRAGDROP_S_DROP,
    System::{
        Com::IDataObject,
        Ole::{DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, DoDragDrop, IDropSource},
    },
};

use virtual_files::parse_uris;
#[cfg(test)]
pub(crate) use virtual_files::{
    FILE_DESCRIPTOR_SIZE, TreeCollector, drop_files, file_group_descriptor, safe_name, uri_name,
    windows_file_path,
};

/// A drag the pane asked to start, with everything needed outside UI state.
pub(crate) struct DragPlan {
    pub pane: u64,
    pub link: PaneLink,
    pub generation: u64,
    pub operations: u8,
    pub mimes: Vec<String>,
    pub presented: Vec<Option<Vec<u8>>>,
    /// The client runs on another machine: file URIs are not local paths.
    pub remote: bool,
}

/// Run the modal OS drag. The caller must hold no UI state borrow or lock.
pub(crate) fn run(plan: DragPlan, hub: &DndHub) {
    let generation = plan.generation;
    // SAFETY: Reads the asynchronous state of the primary button.
    let held = unsafe {
        windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(
            windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_LBUTTON.into(),
        )
    } < 0;
    if !held {
        let _ = plan.link.send(DndInput::Started {
            generation,
            error: Some("EPERM".into()),
        });
        return;
    }
    let Ok((route, events)) = DragRoute::channel(plan.pane, generation) else {
        let _ = plan.link.send(DndInput::Started {
            generation,
            error: Some("EIO".into()),
        });
        return;
    };
    if !hub.start_drag(route) {
        let _ = plan.link.send(DndInput::Started {
            generation,
            error: Some("EPERM".into()),
        });
        return;
    }
    let uris = plan
        .mimes
        .iter()
        .position(|mime| mime == URI_LIST)
        .and_then(|index| plan.presented.get(index)?.as_deref())
        .map(parse_uris)
        .unwrap_or_default();
    let mut allowed = DROPEFFECT_NONE;
    if plan.operations & 1 != 0 {
        allowed |= DROPEFFECT_COPY;
    }
    if plan.operations & 2 != 0 {
        allowed |= DROPEFFECT_MOVE;
    }
    let session = Rc::new(Session {
        plan,
        events,
        cancelled: Cell::new(false),
        fetching: Cell::new(false),
        accepted: Cell::new(false),
        effect: Cell::new(DROPEFFECT_NONE),
        performed: Cell::new(None),
        logical: Cell::new(None),
        cache: RefCell::default(),
        tree: RefCell::default(),
        uris,
    });
    let formats = session.formats();
    // Nothing the OS can carry, such as a remote URI list without file entries.
    let error = formats.is_empty().then(|| "EINVAL".to_owned());
    let refused = error.is_some();
    if !session.send(DndInput::Started { generation, error }) || refused {
        hub.finish_drag();
        return;
    }
    let data: IDataObject = DataObject {
        session: session.clone(),
        formats,
        performed_format: registered_format("Performed DropEffect"),
        logical_format: registered_format("Logical Performed DropEffect"),
    }
    .into();
    let source: IDropSource = DropSource {
        session: session.clone(),
    }
    .into();
    let mut effect = DROPEFFECT_NONE;
    // SAFETY: Both COM objects live in this STA for the whole modal loop.
    let result = unsafe { DoDragDrop(&data, &source, allowed, &mut effect) };
    let operation = (result == DRAGDROP_S_DROP && !session.cancelled())
        .then(|| {
            confirmed_operation(
                effect,
                session.performed.get(),
                session.logical.get(),
                session.plan.operations,
            )
        })
        .flatten();
    let finished = DndInput::Finished {
        generation,
        cancelled: operation.is_none(),
        operation,
    };
    hub.finish_drag();
    let _ = session.send(finished);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use windows::Win32::UI::Shell::DROPFILES;

    #[test]
    fn drag_completion_uses_only_a_confirmed_operation() {
        assert_eq!(confirmed_operation(DROPEFFECT_NONE, None, None, 3), None);
        assert_eq!(
            confirmed_operation(DROPEFFECT_COPY | DROPEFFECT_MOVE, None, None, 3),
            None
        );
        assert_eq!(confirmed_operation(DROPEFFECT_COPY, None, None, 3), Some(1));
        assert_eq!(
            confirmed_operation(DROPEFFECT_NONE, Some(0), Some(DROPEFFECT_MOVE.0), 3),
            Some(2)
        );
        assert_eq!(
            confirmed_operation(DROPEFFECT_NONE, Some(DROPEFFECT_MOVE.0), None, 1),
            None
        );
    }

    #[test]
    fn drop_files_writes_wide_header_and_double_null_terminated_paths() {
        let bytes = drop_files(&[PathBuf::from("C:\\a.txt"), PathBuf::from("b")]);
        assert_eq!(size_of::<DROPFILES>(), 20);
        assert_eq!(&bytes[0..4], &20u32.to_le_bytes());
        assert_eq!(&bytes[4..16], &[0; 12]);
        assert_eq!(&bytes[16..20], &1u32.to_le_bytes());
        let units: Vec<u16> = bytes[20..]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        let expected: Vec<u16> = "C:\\a.txt\0b\0\0".encode_utf16().collect();
        assert_eq!(units, expected);
    }
}
