use super::*;
use laztty_terminal_api::DndKey;

#[test]
fn hmac_preserves_kitty_dnd_machine_identifier_digests() {
    for (guid, expected) in [
        (
            "00112233-4455-6677-8899-aabbccddeeff",
            "855b566936522f78d62032aaa3e53acbdb59ce779555a18d5b9baeabea723d79",
        ),
        (
            "00112233-4455-6677-8899-AABBCCDDEEFF",
            "8f671e71176f7abccd313205bb6f665cf1ec42fac00359b251f35c934bedb3ba",
        ),
    ] {
        assert_eq!(
            hmac_sha256_hex(b"tty-dnd-protocol-machine-id", guid.as_bytes()),
            expected
        );
    }
}

#[test]
fn registered_formats_keep_stable_nonzero_ids() {
    for name in [
        "FileGroupDescriptorW",
        "FileContents",
        "PNG",
        "UniformResourceLocatorW",
    ] {
        let id = registered_format(name);
        assert_ne!(id, 0, "{name}");
        assert_eq!(registered_format(name), id, "{name}");
    }
}

#[test]
fn replaced_drop_never_reads_the_new_native_payload_for_an_old_generation() {
    let hub = DndHub::new(|| {});
    let (jobs, original) = mpsc::channel();
    let original_alive = Arc::new(AtomicBool::new(true));
    hub.start_reader(3, 12, jobs, original_alive.clone());
    hub.deliver(
        3,
        DndEvent::DropStarted {
            transfer: 12,
            generation: 7,
        },
    );

    let (jobs, replacement) = mpsc::channel();
    let replacement_alive = Arc::new(AtomicBool::new(true));
    hub.start_reader(3, 13, jobs, replacement_alive.clone());
    assert!(!original_alive.load(Ordering::Acquire));
    assert!(original.try_recv().is_err());

    let read = |generation| DndEvent::Read {
        generation,
        key: DndKey {
            x: 1,
            y: 0,
            handle: 0,
        },
    };
    hub.deliver(3, read(7));
    hub.deliver(3, DndEvent::DropRejected { transfer: 12 });
    hub.deliver(
        3,
        DndEvent::DropStarted {
            transfer: 13,
            generation: 8,
        },
    );
    hub.deliver(
        3,
        DndEvent::DropFinished {
            generation: 7,
            operation: 1,
        },
    );
    hub.deliver(3, read(8));

    assert!(matches!(
        replacement.try_recv(),
        Ok(DndEvent::Read { generation: 8, .. })
    ));
    assert!(replacement.try_recv().is_err());
    assert!(replacement_alive.load(Ordering::Acquire));
    hub.deliver(
        3,
        DndEvent::DropFinished {
            generation: 8,
            operation: 1,
        },
    );
    assert!(!replacement_alive.load(Ordering::Acquire));
}

#[test]
fn rejecting_current_drop_releases_its_reader() {
    let hub = DndHub::new(|| {});
    let (jobs, _) = mpsc::channel();
    let alive = Arc::new(AtomicBool::new(true));
    hub.start_reader(3, 12, jobs, alive.clone());
    hub.deliver(3, DndEvent::DropRejected { transfer: 12 });
    assert!(!alive.load(Ordering::Acquire));
}

#[test]
fn stop_reader_releases_only_a_matching_transfer() {
    let hub = DndHub::new(|| {});
    let (jobs, _) = mpsc::channel();
    let alive = Arc::new(AtomicBool::new(true));
    hub.start_reader(3, 12, jobs, alive.clone());
    hub.stop_reader(3, 11);
    assert!(alive.load(Ordering::Acquire));
    hub.stop_reader(3, 12);
    assert!(!alive.load(Ordering::Acquire));
}

#[test]
fn status_for_a_previous_drag_does_not_authorize_a_new_hover() {
    let hub = DndHub::new(|| {});
    hub.deliver(
        3,
        DndEvent::DropStatus {
            hover: 1,
            status: KittyDropStatus::Copy,
        },
    );
    assert_eq!(hub.status(3, 1), Some(KittyDropStatus::Copy));
    assert_eq!(hub.status(3, 2), None);
    assert_eq!(hub.status(4, 1), None);
}

#[test]
fn virtual_paths_use_only_listed_entries_and_preserve_windows_names() {
    use super::outgoing::{FILE_DESCRIPTOR_SIZE, TreeCollector, file_group_descriptor, safe_name};
    let mut tree = TreeCollector::default();
    let root = DndKey {
        x: 2,
        y: 0,
        handle: 0,
    };
    let child = DndKey {
        x: 2,
        y: 1,
        handle: 8,
    };
    tree.expect(root, "旅行".into()).unwrap();
    tree.add(root, 8, b"CON.txt".to_vec(), true).unwrap();
    assert!(!tree.done());
    assert_eq!(safe_name(".."), None);
    assert!(
        tree.add(DndKey { x: 1, ..child }, 0, Vec::new(), true)
            .is_none()
    );
    tree.add(child, 0, b"file ".to_vec(), false).unwrap();
    tree.add(child, 0, b"bytes".to_vec(), true).unwrap();
    assert!(tree.done());
    let files = tree.finish();
    assert_eq!(files.len(), 2);
    assert!(files[0].directory);
    assert_eq!(files[1].path, "旅行\\_CON.txt");
    assert_eq!(files[1].data, b"file bytes");
    let descriptor = file_group_descriptor(&files);
    assert_eq!(descriptor[..4], 2_u32.to_le_bytes());
    let file = &descriptor[4 + FILE_DESCRIPTOR_SIZE..];
    assert_eq!(file[68..72], 10_u32.to_le_bytes());
    let name: Vec<_> = file[72..]
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .take_while(|unit| *unit != 0)
        .collect();
    assert_eq!(String::from_utf16(&name).unwrap(), "旅行\\_CON.txt");
}

#[test]
fn yazi_and_standard_windows_file_uris_use_the_same_native_path() {
    use super::outgoing::windows_file_path;
    let path = std::path::Path::new(r"C:\Cases\Test\drag me.txt");
    assert_eq!(
        windows_file_path("file://C%3A%5CCases%5CTest%5Cdrag%20me.txt").as_deref(),
        Some(path)
    );
    assert_eq!(
        windows_file_path("file:///C:/Cases/Test/drag%20me.txt").as_deref(),
        Some(path)
    );
    assert_eq!(windows_file_path("file://%5C%5C.%5CCON"), None);
}

#[test]
fn uri_name_parses_standard_and_yazi_file_uris() {
    use super::outgoing::uri_name;
    assert_eq!(
        uri_name("file://remote/home/user/drag%20me.txt").as_deref(),
        Some("drag me.txt")
    );
    assert_eq!(
        uri_name("file://remote/home/user/dir/?ignored=1").as_deref(),
        Some("dir")
    );
    assert_eq!(uri_name("file://remote/"), None);
    assert_eq!(
        uri_name("file://C%3A%5CCases%5CTest%5Cdrag%20me.txt").as_deref(),
        Some("drag me.txt")
    );
}

#[test]
fn machine_id_reads_windows_machine_guid() {
    let id = machine_id();
    let digest = id.strip_prefix("1:").expect("machine id prefix");
    assert_eq!(digest.len(), 64);
    assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()));
}

#[test]
fn drop_after_state_poison_still_marks_readers_dead() {
    let hub = DndHub::new(|| {});
    let (jobs, _) = mpsc::channel();
    let alive = Arc::new(AtomicBool::new(true));
    hub.start_reader(3, 1, jobs, alive.clone());
    let poisoned = hub.clone();
    let _ = std::thread::spawn(move || {
        let _guard = poisoned.state.lock().expect("fresh lock");
        panic!("poison hub state");
    })
    .join();
    assert!(hub.state.is_poisoned());
    drop(hub);
    assert!(!alive.load(Ordering::Acquire));
}
