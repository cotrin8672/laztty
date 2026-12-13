use super::super::*;
use serde_json::json;

fn decode<T: serde::de::DeserializeOwned>(message: &impl Serialize, codec: WireCodec) -> T {
    let mut bytes = Vec::new();
    write_with(&mut bytes, message, codec).unwrap();
    read_with(&mut bytes.as_slice(), codec).unwrap()
}

#[test]
fn only_local_hello_can_opt_in_to_recovery() {
    for codec in [WireCodec::Json, WireCodec::Binary] {
        let legacy = json!({"Hello": {
            "version": 1, "build": "abc", "large_views": true, "binary_wire": true
        }});
        let request: Request = decode(&legacy, codec);
        assert!(matches!(
            request,
            Request::Hello {
                workspace_recovery: false,
                program_resume: false,
                ..
            }
        ));
        assert_eq!(decode::<serde_json::Value>(&request, codec), legacy);
        let enabled = Request::Hello {
            version: VERSION,
            build: "abc".into(),
            large_views: true,
            binary_wire: true,
            workspace_recovery: true,
            program_resume: true,
        };
        assert!(matches!(
            decode(&enabled, codec),
            Request::Hello {
                workspace_recovery: true,
                program_resume: true,
                ..
            }
        ));
        let bridge = json!({"BridgeHello": {
            "version": 1, "build": "abc", "workspace_recovery": true, "program_resume": true
        }});
        let request: Request = decode(&bridge, codec);
        assert!(matches!(request, Request::BridgeHello { .. }));
        let forwarded: serde_json::Value = decode(&request, codec);
        assert!(forwarded["BridgeHello"].get("workspace_recovery").is_none());
        assert!(forwarded["BridgeHello"].get("program_resume").is_none());
    }
}

#[test]
fn listing_recovery_and_discard_preserve_the_exact_generation() {
    let entry = RecoveryEntry {
        target: RecoveryTarget {
            name: "作業".into(),
            id: "workspace-a".into(),
            generation: u64::MAX - 1,
        },
        saved_at_unix_ms: 1_800_000_000_001,
        reason: "interrupted".into(),
    };
    for codec in [WireCodec::Json, WireCodec::Binary] {
        assert!(matches!(
            decode(&Request::ListRecoverable, codec),
            Request::ListRecoverable
        ));
        let listing = Reply::Recoverable(vec![entry.clone()]);
        let Reply::Recoverable(entries) = decode(&listing, codec) else {
            panic!("expected recoverable workspaces");
        };
        assert_eq!(entries.as_slice(), std::slice::from_ref(&entry));
        let discard = Request::Discard {
            target: entry.target.clone(),
        };
        assert!(
            matches!(decode(&discard, codec), Request::Discard { target } if target == entry.target)
        );
        let recover = Request::Recover {
            target: entry.target.clone(),
            launch: Launch {
                argv: vec![],
                program_resume: true,
                ssh_host: None,
                default_command: vec!["pwsh".into(), "-NoLogo".into()],
                cwd: r"C:\作業".into(),
                env: vec![],
                grid: (80, 24),
                cell_px: (9, 18),
                color: ColorOutput::Auto,
                kitty_graphics: Default::default(),
                style: None,
            },
        };
        let Request::Recover { target, mut launch } = decode(&recover, codec) else {
            panic!("expected recovery request");
        };
        assert_eq!(target, entry.target);
        assert!(launch.program_resume);
        launch.program_resume = false;
        let legacy = decode::<serde_json::Value>(&launch, codec);
        assert!(legacy.get("program_resume").is_none());
        assert!(!decode::<Launch>(&legacy, codec).program_resume);
        assert_eq!(launch.default_command, ["pwsh", "-NoLogo"]);
        assert_eq!(launch.cwd, r"C:\作業");
    }
}

#[test]
fn waiting_preserves_the_legacy_pane_and_other_states_are_distinct() {
    let legacy = json!({"id": 7, "rect": [2, 3, 40, 24]});
    for codec in [WireCodec::Json, WireCodec::Binary] {
        let mut pane: DormantPane = decode(&legacy, codec);
        assert_eq!(pane.state, DormantState::Waiting);
        assert_eq!(decode::<serde_json::Value>(&pane, codec), legacy);
        for state in [
            DormantState::Starting,
            DormantState::Failed,
            DormantState::SshPlaceholder,
            DormantState::ResumePending,
        ] {
            pane.state = state;
            assert_eq!(decode::<DormantPane>(&pane, codec).state, state);
        }
    }
}

#[test]
fn pending_resume_only_discloses_a_marker_and_use_shell_targets_the_displayed_pane() {
    let pane = DormantPane {
        id: 7,
        rect: [2, 3, 40, 24],
        state: DormantState::ResumePending,
    };
    for codec in [WireCodec::Json, WireCodec::Binary] {
        assert_eq!(
            decode::<serde_json::Value>(&pane, codec),
            json!({
                "id": 7, "rect": [2, 3, 40, 24], "state": "ResumePending"
            })
        );
        let command: Command = decode(&Command::UseShell(7), codec);
        assert!(matches!(command, Command::UseShell(7)));
        assert!(command.needs_layout());
        assert!(command.changes_selection());
    }
}
