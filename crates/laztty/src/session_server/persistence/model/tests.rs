use super::*;
use serde_json::{Value, json};

const WORKSPACE: &str = "0123456789abcdef0123456789abcdef";
const RECORD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn fixture() -> Value {
    json!({
        "schema_version": 1, "workspace_id": WORKSPACE, "name": "editor",
        "owner_sid": "S-1-5-21-1", "build_id": "build",
        "saved_generation": 8, "last_run_epoch": 3, "shutdown_state": "Running",
        "layout": {
            "next_tab_id": 2, "next_pane_id": 2, "last_location": [0,0],
            "tabs": [
                {"id":0, "active_pane":0, "layout":{"kind":"leaf","pane":0}},
                {"id":1, "active_pane":1, "layout":{"kind":"leaf","pane":1}}
            ],
            "panes": [
                {"id":0, "kind":"Local", "start_dir":"C:/start", "data":{
                    "pane_epoch":2, "observed_dir":"C:/display", "last_attempt":null,
                    "resume":{
                        "record_id":RECORD, "argv":["editor.exe", "", "秘密"],
                        "cwd":"C:/reported", "cwd_source":"Reported", "owner_kind":"Job",
                        "reported_at":123, "exit_state":"Running",
                        "verification_summary":{"image":"C:/apps/editor.exe","relationship":"DirectShellChild"}
                    }
                }},
                {"id":1, "kind":"Local", "start_dir":"C:/second", "data":{
                    "pane_epoch":1, "observed_dir":null, "last_attempt":null, "resume":null
                }}
            ]
        }
    })
}

fn claim() -> Claim {
    Claim {
        workspace_id: WORKSPACE.into(),
        run_epoch: 3,
        pane_id: 0,
        pane_epoch: 2,
        record_id: RECORD.into(),
        expected_revision: 8,
    }
}

#[test]
fn v1_claim_survives_reopen_and_rejects_replay_across_runs() {
    let mut saved: Workspace = serde_json::from_value(fixture()).unwrap();
    assert_eq!(serde_json::to_value(&saved).unwrap(), fixture());
    let resume = saved.claim(claim()).unwrap();
    assert!(resume.confirm);
    assert_eq!(resume.argv, ["editor.exe", "", "秘密"]);
    assert!(!format!("{resume:?}").contains("秘密"));
    saved.saved_generation += 1;
    let mut reopened: Workspace =
        serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
    reopened.validate().unwrap();
    let pane = &reopened.layout.as_ref().unwrap().panes[0].data;
    assert!(pane.resume.is_none());
    assert_eq!(
        pane.last_attempt,
        Some(Attempt {
            record_id: RECORD.into(),
            run_epoch: 3,
            outcome: Outcome::Claimed,
        })
    );
    reopened.last_run_epoch += 1;
    let next = Claim {
        run_epoch: 4,
        expected_revision: 9,
        ..claim()
    };
    assert!(reopened.claim(next.clone()).is_err());
    // Even a file that reintroduces the consumed record into another pane is invalid.
    reopened.layout.as_mut().unwrap().panes[1].data.resume = Some(resume);
    assert!(reopened.validate().is_err());
    assert!(
        reopened
            .claim(Claim {
                pane_id: 1,
                pane_epoch: 1,
                ..next
            })
            .is_err()
    );
}

#[test]
fn mismatched_claim_never_consumes_the_candidate() {
    let original: Workspace = serde_json::from_value(fixture()).unwrap();
    for stale in [
        Claim {
            workspace_id: RECORD.into(),
            ..claim()
        },
        Claim {
            run_epoch: 2,
            ..claim()
        },
        Claim {
            pane_id: 1,
            ..claim()
        },
        Claim {
            pane_epoch: 1,
            ..claim()
        },
        Claim {
            record_id: WORKSPACE.into(),
            ..claim()
        },
        Claim {
            expected_revision: 7,
            ..claim()
        },
    ] {
        let mut saved = original.clone();
        assert!(saved.claim(stale).is_err());
        assert_eq!(saved, original);
    }
}

#[test]
fn deleted_workspace_accepts_an_absent_layout() {
    let mut saved: Workspace = serde_json::from_value(fixture()).unwrap();
    saved.shutdown_state = ShutdownState::Deleted;
    saved.layout = None;
    saved.validate().unwrap();
}

#[test]
fn rejects_attempts_before_the_first_run_or_after_the_last_run() {
    let mut saved: Workspace = serde_json::from_value(fixture()).unwrap();
    saved.claim(claim()).unwrap();
    for epoch in [0, saved.last_run_epoch + 1] {
        let pane = &mut saved.layout.as_mut().unwrap().panes[0].data;
        pane.last_attempt.as_mut().unwrap().run_epoch = epoch;
        assert!(saved.validate().is_err(), "attempt epoch {epoch}");
    }
}

#[test]
fn rejects_invalid_identity_layout_and_restart_evidence() {
    for (path, value) in [
        ("/schema_version", json!(2)),
        ("/workspace_id", json!(WORKSPACE.to_uppercase())),
        ("/name", json!("edit\nor")),
        ("/saved_generation", json!(u64::MAX)),
        ("/shutdown_state", json!("Deleted")),
        ("/layout", Value::Null),
        ("/layout/next_pane_id", json!(1)),
        ("/layout/panes/0/start_dir", json!("relative")),
        ("/layout/panes/0/kind", json!("SshPlaceholder")),
        ("/layout/panes/0/data/pane_epoch", json!(0)),
        ("/layout/panes/0/data/resume/argv", json!(vec!["arg"; 65])),
        ("/layout/panes/0/data/resume/argv/0", json!("bad\0name")),
        ("/layout/panes/0/data/resume/cwd", Value::Null),
        ("/layout/panes/0/data/resume/cwd_source", json!("Default")),
        ("/layout/panes/0/data/resume/owner_kind", json!("Root")),
    ] {
        let mut invalid = fixture();
        *invalid.pointer_mut(path).unwrap() = value;
        let saved: Workspace = serde_json::from_value(invalid).unwrap();
        assert!(saved.validate().is_err(), "{path}");
    }
}

#[test]
fn rejects_unknown_saved_fields() {
    for path in [
        "",
        "/layout",
        "/layout/panes/0/data",
        "/layout/panes/0/data/resume",
        "/layout/panes/0/data/resume/verification_summary",
    ] {
        let mut invalid = fixture();
        invalid.pointer_mut(path).unwrap()["extra"] = json!(true);
        assert!(
            serde_json::from_value::<Workspace>(invalid).is_err(),
            "{path}"
        );
    }
}

#[test]
fn placeholders_retain_no_local_data_and_only_running_workspaces_can_claim() {
    let mut saved: Workspace = serde_json::from_value(fixture()).unwrap();
    saved.layout.as_mut().unwrap().panes[1].kind = PaneKind::SshPlaceholder;
    saved.validate().unwrap();
    saved.shutdown_state = ShutdownState::Clean;
    let original = saved.clone();
    assert!(saved.claim(claim()).is_err());
    assert_eq!(saved, original);
    saved.shutdown_state = ShutdownState::Deleted;
    saved.layout = None;
    assert!(saved.claim(claim()).is_err());
}
