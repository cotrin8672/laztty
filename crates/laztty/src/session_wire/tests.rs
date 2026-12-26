use super::*;
use laztty_terminal_api::{DndInput, PhysicalKey, TerminalProgress};
use std::path::PathBuf;

mod recovery;

#[test]
fn window_asset_requests_cannot_name_resources_or_send_page_messages() {
    for input in [
        r#"{"Protocol":{"Emit":["submit","text"]}}"#,
        r#"{"Asset":{"request":9,"url":"other"}}"#,
    ] {
        assert!(
            serde_json::from_str::<PageAction>(input).is_err(),
            "{input}"
        );
    }
}

#[test]
fn page_commands_keep_origin_and_request_on_both_codecs() {
    for codec in [WireCodec::Json, WireCodec::Binary] {
        let message = Request::Webview(PageRequest {
            pane: 4,
            id: 7,
            generation: 8,
            action: PageAction::Asset { request: 9 },
        });
        let mut bytes = Vec::new();
        write_with(&mut bytes, &message, codec).unwrap();
        assert!(matches!(
            read_with::<Request>(&mut bytes.as_slice(), codec).unwrap(),
            Request::Webview(PageRequest {
                pane: 4,
                id: 7,
                generation: 8,
                action: PageAction::Asset { request: 9 },
            })
        ));
    }
}

#[test]
fn version_three_handshake_is_one_fixed_json_frame() {
    fn golden<T: Serialize + serde::de::DeserializeOwned>(value: T, json: &[u8]) {
        let mut expected = (json.len() as u32).to_le_bytes().to_vec();
        expected.extend_from_slice(json);
        let mut bytes = Vec::new();
        write(&mut bytes, &value).unwrap();
        assert_eq!(bytes, expected);
        let mut input = expected.as_slice();
        let decoded: T = read(&mut input).unwrap();
        assert!(input.is_empty());
        assert_eq!(serde_json::to_vec(&decoded).unwrap(), json);
    }
    golden(
        Request::Hello {
            version: VERSION,
            build: "abc".into(),
        },
        br#"{"Hello":{"version":3,"build":"abc"}}"#,
    );
    golden(
        Request::BridgeHello {
            version: VERSION,
            build: "abc".into(),
        },
        br#"{"BridgeHello":{"version":3,"build":"abc"}}"#,
    );
    golden(Reply::Hello { version: VERSION, build: "abc".into(), instance: "session".into(), server_pid: 7, host_desktop:true },
        br#"{"Hello":{"version":3,"server_pid":7,"build":"abc","instance":"session","host_desktop":true}}"#);
}

#[test]
fn physical_input_keeps_v1_wire_key_numbers() {
    let modifiers = concat!(
        r#"{"shift":false,"alt":false,"ctrl":false,"super_key":false,"caps_lock":false,"num_lock":false,"#,
        r#""right_shift":false,"right_alt":false,"right_ctrl":false,"right_super":false}"#,
    );
    for (key, code) in [
        (PhysicalKey::UNIDENTIFIED, 0),
        (PhysicalKey::A, 20),
        (PhysicalKey::PASTE, 175),
        (PhysicalKey::from_code(u32::MAX), u32::MAX),
    ] {
        let body = format!(
            concat!(
                r#"{{"Physical":{{"event":{{"key":{},"action":"Repeat","modifiers":{},"consumed_modifiers":{},"#,
                r#""unshifted":"a","text":"a","composing":false}},"legacy":null,"mods":{{"shift":false,"alt":false,"ctrl":false}}}}}}"#,
            ),
            code, modifiers, modifiers,
        );
        let mut v1 = (body.len() as u32).to_le_bytes().to_vec();
        v1.extend(body.bytes());

        let Input::Physical {
            event,
            legacy,
            mods,
        } = read(&mut v1.as_slice()).unwrap()
        else {
            panic!("expected physical input");
        };
        assert_eq!(event.event().key, key);

        let mut encoded = Vec::new();
        write(
            &mut encoded,
            &Input::Physical {
                event: Physical::from(event.event()),
                legacy,
                mods,
            },
        )
        .unwrap();
        assert_eq!(encoded, v1, "v1 key code {code}");
    }
}

#[test]
fn window_focus_sends_only_focus_and_epoch() {
    let mut bytes = Vec::new();
    let focus = Request::WindowFocus {
        focused: true,
        epoch: 2,
    };
    write_with(&mut bytes, &focus, WireCodec::Binary).unwrap();
    let decoded: serde_json::Value = read_with(&mut bytes.as_slice(), WireCodec::Binary).unwrap();
    assert_eq!(
        decoded,
        serde_json::json!({"WindowFocus": {"focused": true, "epoch": 2}})
    );
}

#[test]
fn small_clipboard_writes_do_not_need_a_part_header() {
    let reply: WindowReply =
        serde_json::from_str(r#"{"view":"Unchanged","clipboard":{"epoch":1,"text":"a"}}"#).unwrap();
    assert!(reply.clipboard.unwrap().part.is_none() && reply.clipboard_read.is_none());
    let small = ClipboardWrite {
        epoch: 1,
        text: "a".into(),
        part: None,
    };
    assert_eq!(
        serde_json::to_string(&small).unwrap(),
        r#"{"epoch":1,"text":"a"}"#
    );
}

#[test]
fn clipboard_parts_split_on_characters_and_reject_gaps() {
    let text = format!("{}日本", "x".repeat(CLIPBOARD_PART_BYTES - 1));
    let (first, head) = clipboard_part(4, &text, 0);
    assert_eq!(head.len(), CLIPBOARD_PART_BYTES - 1, "no split inside 日");
    let (second, tail) = clipboard_part(4, &text, head.len());
    assert_eq!(tail, "日本");
    // Escaped JSON for a full part of control characters fits in one message.
    let controls = "\u{1}".repeat(CLIPBOARD_PART_BYTES * 2);
    let (part, slice) = clipboard_part(5, &controls, 0);
    let mut message = Vec::new();
    write(
        &mut message,
        &ClipboardWrite {
            epoch: 1,
            text: slice.into(),
            part,
        },
    )
    .unwrap();

    let mut parts = ClipboardParts::default();
    assert_eq!(parts.accept(first, head.into()), None);
    assert!(parts.waiting());
    assert_eq!(parts.accept(second, tail.into()), Some(text.clone()));
    assert!(!parts.waiting());
    // Out of order, repeated or overlong parts discard the incomplete text.
    for (index, bad) in [
        second,
        Some(ClipboardPart {
            serial: 5,
            ..second.unwrap()
        }),
        Some(ClipboardPart {
            total: 1,
            ..second.unwrap()
        }),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(parts.accept(first, head.into()), None);
        let text = if index == 0 { head } else { tail };
        assert_eq!(parts.accept(bad, text.into()), None, "{index}");
        assert!(!parts.waiting(), "{index}");
        assert_eq!(parts.accept(second, tail.into()), None, "{index}");
    }
    assert_eq!(parts.accept(None, "whole".into()), Some("whole".into()));
}

#[test]
fn reads_messages_individually_and_rejects_invalid_lengths() {
    let mut data = Vec::new();
    write(&mut data, &Request::List).unwrap();
    write(&mut data, &Request::Attach { name: "β".into() }).unwrap();
    let mut remaining = data.as_slice();
    assert!(matches!(read(&mut remaining).unwrap(), Request::List));
    assert!(matches!(read(&mut remaining).unwrap(), Request::Attach { name } if name == "β"));
    assert!(remaining.is_empty());
    for size in [0, LIMIT as u32 + 1, u32::MAX] {
        assert!(read::<Request>(&mut size.to_le_bytes().as_slice()).is_err());
    }
    assert!(read::<Request>(&mut &data[..6]).is_err());
}

#[test]
fn follow_selection_is_an_optional_input_field() {
    let input = |follow_selection| Command::Input {
        pane: 7,
        input: Input::Text("q".into()),
        follow_selection,
    };
    let explicit = serde_json::to_string(&input(false)).unwrap();
    assert!(!explicit.contains("follow_selection"));
    assert!(matches!(
        serde_json::from_str::<Command>(r#"{"Input":{"pane":7,"input":{"Text":"q"}}}"#).unwrap(),
        Command::Input {
            follow_selection: false,
            ..
        }
    ));
    // A peer without the field keeps the explicit pane.
    #[derive(Deserialize)]
    enum Previous {
        Input { pane: u64 },
    }
    let followed = serde_json::to_string(&input(true)).unwrap();
    let Previous::Input { pane } = serde_json::from_str::<Previous>(&followed).unwrap();
    assert_eq!(pane, 7);
}

#[test]
fn binary_wire_roundtrip_avoids_base64_and_rejects_corrupt_cbor() {
    use laztty_terminal_api::{DndBytes, DndKey, ShellEvent};

    let raw_payload = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0xFF, 0x42, 0x13];
    let request = Request::Command {
        layout: Some(9),
        command: Command::KittyDnd {
            pane: 3,
            input: DndInput::ReadData {
                generation: 11,
                key: DndKey {
                    x: 1,
                    y: 2,
                    handle: 3,
                },
                kind: 0,
                link: None,
                data: DndBytes(raw_payload.clone()),
                end: true,
            },
            fallback_paths: vec![PathBuf::from("file.txt")],
        },
    };
    let mut json_wire = Vec::new();
    write_with(&mut json_wire, &request, WireCodec::Json).unwrap();
    let mut bin_wire = Vec::new();
    write_with(&mut bin_wire, &request, WireCodec::Binary).unwrap();
    assert!(bin_wire.len() < json_wire.len());

    let decoded: Request = read_with(&mut bin_wire.as_slice(), WireCodec::Binary).unwrap();
    match decoded {
        Request::Command {
            layout: Some(9),
            command:
                Command::KittyDnd {
                    pane: 3,
                    input:
                        DndInput::ReadData {
                            generation: 11,
                            data,
                            end: true,
                            ..
                        },
                    ..
                },
        } => assert_eq!(data.0, raw_payload),
        _ => panic!("unexpected decoded binary request"),
    }

    // Flattened ShellEvent inside PaneEvent roundtrips cleanly over CBOR.
    let reply = Reply::Snapshot(Snapshot {
        surfaces: Vec::new(),
        dormant: vec![],
        revision: 4,
        layout_revision: 2,
        grid: (80, 24),
        active: 1,
        tab: 0,
        tabs: 1,
        labels: vec![TabSummary {
            directory: "C:\\work".into(),
            program: "pwsh".into(),
            program_status: Some("ok".into()),
            progress: Some(TerminalProgress {
                state: laztty_terminal_api::ProgressState::Normal,
                percent: Some(50),
            }),
            ssh_host: Some("dev".into()),
            id: Some(1),
            title: Some("pwsh".into()),
        }],
        panes: Vec::new(),
        scroll_ack: Some(ScrollAck {
            serial: 7,
            moved: true,
        }),
        shell_events: vec![PaneEvent {
            pane_id: 1,
            event: ShellEvent::CommandFinished { exit_code: 0 },
        }],
    });
    let mut reply_bin = Vec::new();
    write_with(&mut reply_bin, &reply, WireCodec::Binary).unwrap();
    let Reply::Snapshot(decoded_snapshot) =
        read_with(&mut reply_bin.as_slice(), WireCodec::Binary).unwrap()
    else {
        panic!("expected decoded snapshot");
    };
    assert_eq!(decoded_snapshot.revision, 4);
    assert_eq!(decoded_snapshot.shell_events.len(), 1);
    assert!(matches!(
        decoded_snapshot.shell_events[0].event,
        ShellEvent::CommandFinished { exit_code: 0 }
    ));

    // Truncated CBOR or trailing garbage within the length frame must fail cleanly.
    assert!(read_with::<Request>(&mut &bin_wire[..bin_wire.len() - 1], WireCodec::Binary).is_err());
    let body_len = u32::from_le_bytes(bin_wire[..4].try_into().unwrap()) + 1;
    let mut trailing = body_len.to_le_bytes().to_vec();
    trailing.extend_from_slice(&bin_wire[4..]);
    trailing.push(0x00);
    assert!(read_with::<Request>(&mut trailing.as_slice(), WireCodec::Binary).is_err());
}

#[test]
fn tab_summary_wire_json_omits_optional_progress_and_ssh_host() {
    let minimal = TabSummary {
        directory: "C:\\work".into(),
        program: "nu".into(),
        program_status: None,
        progress: None,
        ssh_host: None,
        id: None,
        title: None,
    };
    let json = serde_json::to_string(&minimal).unwrap();
    assert_eq!(
        json,
        r#"{"directory":"C:\\work","program":"nu","program_status":null}"#
    );
    let decoded: TabSummary = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, minimal);
}
