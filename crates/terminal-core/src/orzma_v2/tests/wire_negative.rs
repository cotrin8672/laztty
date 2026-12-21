use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, write::ZlibEncoder};
use std::io::Write;

fn zip(text: &[u8]) -> String {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(text).unwrap();
    STANDARD.encode(encoder.finish().unwrap())
}

#[test]
fn accepts_only_direct_medium_and_document_bytes_that_match_their_format() {
    let (mut state, mut grid) = (State::default(), Mock::default());
    for (command, expected) in [
        ("Oa=t,i=7,t=f;qg==", "ENOTSUP"),
        ("Oa=t,i=7,t=s;qg==", "ENOTSUP"),
        ("Oa=t,i=7,orz_fmt=svg;bm90LXN2Zw==", "EINVAL"),
        ("Oa=t,i=7;", "EINVAL"),
        ("Oa=t,i=7;AA==", "EINVAL"),
        ("Oa=t,i=7,q=0; ", "EINVAL"),
        ("Oa=t,i=7,q=0;PGI+", "OK"),
    ] {
        let reply = issue(&mut state, &mut grid, command.as_bytes()).unwrap();
        assert_eq!(
            reply,
            format!("\x1b_Oi=7;{expected}\x1b\\").as_bytes(),
            "{command}"
        );
        assert!(grid.drawn.is_empty());
        assert_eq!(state.content.len(), usize::from(expected == "OK"));
    }
    assert!(!state.content[&Id::new(7).unwrap()].document.svg());
    assert_eq!(state.content[&Id::new(7).unwrap()].document.text(), "<b>");
    let svg = "\u{feff} \n<svg xmlns='http://www.w3.org/2000/svg'/>";
    let command = format!(
        "Oa=T,i=8,p=2,r=1,c=2,o=z,orz_fmt=svg,t=d;{}",
        zip(svg.as_bytes())
    );
    assert_eq!(
        issue(&mut state, &mut grid, command.as_bytes()).unwrap(),
        b"\x1b_Oi=8,p=2;OK\x1b\\"
    );
    let document = state.document(*grid.drawn.first().unwrap()).unwrap();
    assert_eq!(document.text(), svg);
    assert!(document.svg());
}

#[test]
fn probe_without_feature_checks_base64_and_zlib_without_installing() {
    let (mut state, mut grid) = (State::default(), Mock::default());
    let source = "<p>色</p>".as_bytes();
    let zlib: &[u8] = &[
        0x78, 0x9c, 0xb3, 0x29, 0xb0, 0x7b, 0xd1, 0xb9, 0xc9, 0x46, 0xbf, 0xc0, 0x0e, 0x00, 0x17,
        0xe5, 0x04, 0x27,
    ];
    for (encoded, expected, compressed) in [
        (b"PHA+6ImyPC9wPg==".as_slice(), source, false),
        (b"eJyzKbB70bnJRr/ADgAX5QQn", zlib, true),
    ] {
        let raw = decode_probe(encoded).expect("valid base64");
        assert_eq!(raw, expected);
        assert_eq!(
            transfer::document(Format::Html, compressed, raw)
                .unwrap()
                .as_bytes(),
            source
        );
    }
    assert_eq!(decode_probe(b"*"), None);
    assert_eq!(
        transfer::document(Format::Html, true, b"not zlib".to_vec()),
        Err(Code::Invalid)
    );
    for (key, data, code) in [
        ("", STANDARD.encode("<p/>"), "OK"),
        ("", "*".into(), "EINVAL"),
        (",o=z", zip(b"<p/>"), "OK"),
        (",o=z", STANDARD.encode("<p/>"), "EINVAL"),
        (",o=z", zip(b"\0"), "EINVAL"),
    ] {
        let query = format!("Oa=q,i=17{key};{data}");
        assert_eq!(
            issue(&mut state, &mut grid, query.as_bytes()).unwrap(),
            format!("\x1b_Oi=17;{code}\x1b\\").as_bytes()
        );
        assert!(state.content.is_empty() && grid.drawn.is_empty());
    }
}

#[test]
fn header_boundary_and_unambiguous_control_pairs() {
    let fields = format!("a=t,i={}9", "0".repeat(249));
    assert_eq!(fields.len(), 256);
    for (suffix, expected) in [("", None), ("0", Some(Code::Full))] {
        let frame = format!("O{fields}{suffix};YQ==");
        assert_eq!(
            wire::parse(frame.as_bytes()).err().map(|e| e.code),
            expected
        );
    }
    for input in [b"Oa=t,i=7,=key;YQ==".as_slice(), b"Oa=t,i=7,t=;YQ=="] {
        let rejected = wire::parse(input).unwrap_err();
        assert_eq!(
            (rejected.code, rejected.reference, rejected.quiet),
            (Code::Invalid, None, Quiet::All)
        );
    }
}

#[test]
fn rejecting_place_or_delete_payload_does_not_modify_the_document() {
    let (mut state, mut grid) = (State::default(), Mock::default());
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=T,I=37,p=2,r=1,c=2;YQ==").unwrap(),
        b"\x1b_Oi=1,I=37,p=2;OK\x1b\\"
    );
    for command in [
        b"Oa=p,i=1,p=3,r=1,c=2;Yg==".as_slice(),
        b"Oa=d,d=I,i=1;Yg==",
    ] {
        assert_eq!(
            issue(&mut state, &mut grid, command).unwrap(),
            b"\x1b_Oi=1;EINVAL\x1b\\"
        );
        assert_eq!(
            state.document(*grid.drawn.first().unwrap()).unwrap().text(),
            "a"
        );
        assert_eq!(grid.drawn.len(), 1);
    }
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=d,d=n,I=37,p=2").unwrap(),
        b"\x1b_Oi=1,p=2;OK\x1b\\"
    );
    assert!(grid.drawn.is_empty());
    assert_eq!(state.content[&Id::MIN].document.text(), "a");
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=d,d=N,I=37").unwrap(),
        b"\x1b_Oi=1;OK\x1b\\"
    );
    assert_eq!(state.bytes, 0);
}

#[test]
fn pane_byte_limit_evicts_the_least_recently_used_unreferenced_document() {
    fn accounted(state: &State) {
        assert_eq!(
            state.bytes,
            state
                .content
                .values()
                .map(|r| r.document.text().len())
                .sum::<usize>()
        );
    }
    let (mut state, mut grid) = (State::default(), Mock::default());
    let install = |state: &mut State, grid: &mut Mock, id: u32, len| {
        state
            .install(
                grid,
                Complete {
                    request: wire::Transfer {
                        reference: Ref::Id(Id::new(id).unwrap()),
                        format: Format::Html,
                        compressed: false,
                        placement: None,
                    },
                    quiet: Quiet::None,
                    text: "x".repeat(len),
                },
            )
            .unwrap();
        accounted(state);
    };

    // Use reverse IDs so walking BTreeMap order cannot pass as LRU.
    let max_document = 4 * 1024 * 1024;
    for id in (1..=16).rev() {
        install(&mut state, &mut grid, id, max_document);
    }
    assert_eq!(state.bytes, 64 * 1024 * 1024);
    assert_eq!(state.content.len(), 16);
    for cmd in [
        b"Oa=p,i=16,p=1,r=1,c=1".as_slice(),
        b"Oa=p,i=15,p=1,r=1,c=1",
        b"Oa=d,d=i,i=15,p=1",
    ] {
        assert!(
            issue(&mut state, &mut grid, cmd)
                .unwrap()
                .ends_with(b";OK\x1b\\")
        );
        accounted(&state);
    }
    install(&mut state, &mut grid, 44, max_document);
    assert_eq!(state.bytes, 64 * 1024 * 1024);
    assert_eq!(state.content.len(), 16);
    assert!(!state.content.contains_key(&Id::new(14).unwrap()));
    for id in [1, 15, 16, 44] {
        assert!(state.content.contains_key(&Id::new(id).unwrap()));
    }
    install(&mut state, &mut grid, 44, 1);
    assert_eq!(state.bytes, 15 * max_document + 1);
    assert_eq!(state.content.len(), 16);

    install(&mut state, &mut grid, 44, max_document);
    let ids: Vec<u32> = state.content.keys().map(|id| id.get()).collect();
    for id in &ids {
        let place = format!("Oa=p,i={id},p=1,r=1,c=1");
        assert!(
            issue(&mut state, &mut grid, place.as_bytes())
                .unwrap()
                .ends_with(b";OK\x1b\\")
        );
        accounted(&state);
    }
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=t,i=45;YQ==").unwrap(),
        b"\x1b_Oi=45;ENOSPC\x1b\\"
    );
    assert_eq!(state.bytes, 64 * 1024 * 1024);
    assert_eq!(
        state.content.keys().map(|id| id.get()).collect::<Vec<_>>(),
        ids
    );
    assert_eq!(grid.drawn.len(), 16);
    accounted(&state);
    drop(state);

    // A large document needs four 1 MiB retirements, not just the first
    // one. Verify both the selected victim set and the actual byte count.
    let (mut state, mut grid) = (State::default(), Mock::default());
    for id in 1..=4 {
        install(&mut state, &mut grid, id, max_document / 4);
    }
    for id in 5..=19 {
        install(&mut state, &mut grid, id, max_document);
    }
    install(&mut state, &mut grid, 20, max_document);
    assert_eq!(state.bytes, 64 * 1024 * 1024);
    assert_eq!(
        state.content.keys().map(|id| id.get()).collect::<Vec<_>>(),
        (5..=20).collect::<Vec<_>>(),
    );
}

#[test]
fn refusing_id_or_revision_overflow_preserves_existing_content() {
    let (mut state, mut grid) = (State::default(), Mock::default());
    state.next_id = u32::MAX - 1;
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=t,I=5;YQ==").unwrap(),
        b"\x1b_Oi=4294967295,I=5;OK\x1b\\"
    );
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=t,I=6;Yg==").unwrap(),
        b"\x1b_OI=6;ENOSPC\x1b\\"
    );
    state.revision = u64::MAX - 1;
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=p,i=4294967295,p=1,r=1,c=1").unwrap(),
        b"\x1b_Oi=4294967295,p=1;OK\x1b\\"
    );
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=p,i=4294967295,p=2,r=1,c=1").unwrap(),
        b"\x1b_Oi=4294967295,p=2;ENOSPC\x1b\\"
    );
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=t,i=4294967295;Yg==").unwrap(),
        b"\x1b_Oi=4294967295;ENOSPC\x1b\\"
    );
    assert_eq!(
        state.document(*grid.drawn.first().unwrap()).unwrap().text(),
        "a"
    );
    assert_eq!(state.bytes, 1);
}

#[test]
fn feature_query_rejects_malformed_token_and_only_echoes_supported_flags() {
    let (mut state, mut grid) = (State::default(), Mock::default());
    for feature in ["7", "TT"] {
        let probe = format!("Oa=q,i=17,e={feature}");
        assert_eq!(
            issue(&mut state, &mut grid, probe.as_bytes()).unwrap(),
            b"\x1b_Oi=17;EINVAL\x1b\\"
        );
    }
    for (probe, fields) in [
        ("Oa=q,i=17,e=e,U=1,C=1,o=z", "i=17"),
        ("Oa=q,i=17,e=t,U=1,C=1,o=z", "i=17,e=t,o=z"),
        ("Oa=q,i=17,e=p,U=1,C=1,o=z", "i=17,e=p,U=1,C=1"),
        ("Oa=q,i=17,e=d,U=1,C=1,o=z", "i=17,e=d"),
    ] {
        assert_eq!(
            issue(&mut state, &mut grid, probe.as_bytes()).unwrap(),
            format!("\x1b_O{fields};OK\x1b\\").as_bytes()
        );
    }
    assert!(state.content.is_empty() && grid.drawn.is_empty());
}

#[test]
fn pending_upload_expires_at_its_advertised_deadline() {
    use crate::{
        Size,
        ghostty::{NativeEvent, Terminal},
    };
    let mut terminal = Terminal::new(Size::new(20, 8).unwrap()).unwrap();
    assert!(terminal.enable_apc_v2());
    terminal.write(b"\x1b_Oa=T,i=5,c=2,r=1,m=1;PGI+\x1b\\");
    let deadline = terminal.apc_transfer_deadline().unwrap();
    terminal.expire_apc_transfer(deadline - std::time::Duration::from_nanos(1));
    assert_eq!(terminal.apc_transfer_deadline(), Some(deadline));
    terminal.expire_apc_transfer(deadline);
    assert_eq!(terminal.apc_transfer_deadline(), None);
    // A continuation has no correlated ID: ENOENT is silent on the wire.
    // A subsequent explicit request for the aborted upload *does* return ENOENT.
    terminal.write(b"\x1b_Om=0;eDwvYj4=\x1b\\\x1b_Oa=p,i=5,c=2,r=1\x1b\\");
    let replies: Vec<_> = terminal
        .take_events()
        .into_iter()
        .filter_map(|event| match event {
            NativeEvent::PtyWrite(bytes) => Some(bytes),
            _ => None,
        })
        .collect();
    assert_eq!(replies, [b"\x1b_Oi=5;ENOENT\x1b\\".to_vec()]);
    assert!(terminal.placements().is_empty());
}
