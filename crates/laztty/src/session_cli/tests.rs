use super::*;
use crate::options::Background;
use laztty_session::SshHost;

#[test]
fn ordinary_launch_preserves_the_callers_directory_command_and_window_args() {
    let options = Options::parse(
        [
            "--no-config",
            "--cwd",
            ".",
            "--",
            "cmd.exe",
            "/c",
            "echo a b",
            "",
        ]
        .into_iter()
        .map(String::from),
    )
    .unwrap()
    .unwrap();
    let Request::CreateAuto { launch: request } = ordinary_request(&options, true).unwrap() else {
        panic!("must request a server-assigned name")
    };
    assert_eq!(request.argv, ["cmd.exe", "/c", "echo a b", ""]);
    assert_eq!(
        std::path::Path::new(&request.cwd),
        std::env::current_dir().unwrap()
    );
    assert_eq!(options.window_args, ["--no-config"]);
    let mut options = options;
    options.program_resume = true;
    options.resume_auto = true;
    let Request::CreateAuto { launch: elevated } = ordinary_request(&options, false).unwrap()
    else {
        panic!("missing ordinary request")
    };
    assert!(!elevated.program_resume && !elevated.resume_auto);
    assert_eq!(elevated.argv, request.argv);
    assert_eq!(elevated.cwd, request.cwd);
    assert_eq!(elevated.env, request.env);
}

#[test]
fn launch_filters_private_values_before_unicode_conversion_and_ipc() {
    use std::os::windows::ffi::OsStringExt;
    let env = launch_environment(
        [
            ("oSc7577_ToKen".into(), OsString::from_wide(&[0xd800])),
            ("=C:".into(), "drive".into()),
            ("OSC7577_TOKEN_EXTRA".into(), "keep".into()),
        ]
        .into_iter(),
    )
    .unwrap();
    assert_eq!(env, [("OSC7577_TOKEN_EXTRA".to_owned(), "keep".to_owned())]);
}

fn parse_args(args: &[&str]) -> std::result::Result<ParsedSession, clap::Error> {
    parse(args.iter().map(|arg| (*arg).to_owned()))
}

#[test]
fn only_an_absent_local_pipe_counts_as_an_empty_current_list() {
    let local = Target::Local(Scope::Logon);
    let missing = || std::io::Error::from(std::io::ErrorKind::NotFound);
    let absent = Err(missing()).context(crate::session_pipe::ServerNotRunning::Logon);
    assert!(local.list_response(absent).unwrap().is_empty());
    assert!(
        local
            .list_response(Err(missing()).context("failed to verify server"))
            .is_err()
    );
    assert!(local.list_response(Ok(Reply::Ok)).is_err());
    assert_eq!(
        local
            .list_response(Ok(Reply::Sessions(vec!["local".into()])))
            .unwrap(),
        ["local"]
    );
}

#[test]
fn interactive_window_detach_only_runs_for_outer_window_commands() {
    use std::cell::RefCell;

    for args in [&["attach", "work"][..], &["recover", "work"][..]] {
        let ParsedSession::Command { command, .. } = parse_args(args).unwrap() else {
            panic!("expected command for {args:?}");
        };
        let events = RefCell::new(Vec::new());
        let handled = detach_before_dispatch(&command, false, || {
            events.borrow_mut().push("detach");
            Some(Ok(()))
        })
        .unwrap();
        assert!(handled);
        assert_eq!(*events.borrow(), ["detach"], "{args:?}");

        let handled = detach_before_dispatch(&command, true, || {
            events.borrow_mut().push("unexpected");
            Some(Ok(()))
        })
        .unwrap();
        assert!(!handled);
        assert_eq!(*events.borrow(), ["detach"], "{args:?}");
    }

    for args in [
        &["close", "work"][..],
        &["recover", "work", "--discard"][..],
    ] {
        let ParsedSession::Command { command, .. } = parse_args(args).unwrap() else {
            panic!("expected command for {args:?}");
        };
        let events = RefCell::new(Vec::new());
        let handled = detach_before_dispatch(&command, false, || {
            events.borrow_mut().push("detach");
            Some(Ok(()))
        })
        .unwrap();
        assert!(!handled);
        assert!(events.borrow().is_empty(), "{args:?}");
    }
}

#[test]
fn only_explicit_ask_or_auto_reaches_a_local_logon_launch() {
    let file = tempfile::Builder::new().suffix(".ts").tempfile().unwrap();
    let path = file.path().to_str().unwrap();
    for (setting, expected, auto) in [
        ("config({});", false, false),
        (r#"config({ shell: { resume: "off" } });"#, false, false),
        (r#"config({ shell: { resume: "ask" } });"#, true, false),
        (r#"config({ shell: { resume: "auto" } });"#, true, true),
        (
            r#"config({ shell: { resume: () => "auto" } });"#,
            true,
            false,
        ),
    ] {
        std::fs::write(
            path,
            format!("import {{ config }} from \"laztty\";\n{setting}"),
        )
        .unwrap();
        let ParsedSession::Command {
            command:
                SessionCommand::New {
                    window,
                    child,
                    argv,
                    ..
                },
            window_args,
        } = parse_args(&["new", "work", "--config-file", path]).unwrap()
        else {
            panic!("expected new");
        };
        let options = Options::from_window_and_child(window, *child, argv, window_args).unwrap();
        for (scope, can_persist, enabled) in [
            (Scope::Logon, true, expected),
            (Scope::Logon, false, false),
            (Scope::SshShare, true, false),
        ] {
            let request = new_launch(&options, scope, || Ok(can_persist)).unwrap();
            assert_eq!(
                request.program_resume, enabled,
                "{setting} {scope:?} {can_persist}"
            );
            assert_eq!(
                request.resume_auto,
                auto && enabled,
                "only \"auto\" on a persistent local Logon launch skips the review: {setting} {scope:?}"
            );
        }
    }
}

#[test]
fn recovery_requires_one_local_target_and_explicit_discard() {
    for (args, expected) in [
        (&["recover", "--list"][..], (None, true, false)),
        (&["recover", "work"], (Some("work"), false, false)),
        (
            &["recover", "work", "--discard"],
            (Some("work"), false, true),
        ),
    ] {
        let ParsedSession::Command {
            command:
                SessionCommand::Recover {
                    name,
                    list,
                    discard,
                    ..
                },
            ..
        } = parse_args(args).unwrap()
        else {
            panic!("expected recover for {args:?}");
        };
        assert_eq!((name.as_deref(), list, discard), expected);
    }
    for args in [
        &["recover"][..],
        &["recover", "--discard"],
        &["recover", "--list", "--discard"],
        &["recover", "work", "--list"],
        &["recover", "--list", "--no-config"],
        &[
            "recover",
            "work",
            "--discard",
            "--config-file",
            "invalid.ts",
        ],
        &["recover", "work", "--cwd", "."],
        &["recover", "work", "--ssh-share"],
        &["recover", "--list", "--via-ssh", "host"],
        &["recover", "work", "--ssh", "host"],
        &["recover", "work", "--", "app.exe"],
    ] {
        assert!(parse_args(args).is_err(), "{args:?}");
    }
}

#[test]
fn split_requires_one_direction_and_preserves_child_arguments() {
    let base = ["split", "example", "--pane-id", "4"];
    for directions in [&[][..], &["--right", "--down"][..]] {
        assert!(
            parse_args(
                &base
                    .into_iter()
                    .chain(directions.iter().copied())
                    .collect::<Vec<_>>()
            )
            .is_err()
        );
    }
    let argv = [r"C:\Program Files\child.exe", "--left", "日本語"];
    let args: Vec<_> = base
        .into_iter()
        .chain(["--right", "--"])
        .chain(argv)
        .collect();
    let ParsedSession::Command {
        command:
            SessionCommand::Split {
                pane_id: Some(4),
                direction,
                launch,
                ..
            },
        window_args,
    } = parse_args(&args).unwrap()
    else {
        panic!("expected split");
    };
    assert_eq!(direction.into_direction(), laztty_session::Direction::Right);
    assert_eq!(launch.argv, argv);
    assert!(window_args.is_empty());
}

#[test]
fn control_commands_accept_current_target_and_reject_invalid_directions_or_resize() {
    for args in [
        &["panes"][..],
        &["split", "--left"],
        &["new-tab"],
        &["control", "--stdio"],
        &["focus", "--down"],
        &["resize", "--up", "--cells", "1"],
        &[
            "resize",
            "other",
            "--pane-id",
            "0",
            "--session-id",
            "id",
            "--right",
            "--cells",
            "3",
        ],
    ] {
        assert!(parse_args(args).is_ok(), "{args:?}");
    }
    for args in [
        &["focus"][..],
        &["focus", "--left", "--right"],
        &["resize", "--left"],
        &["resize", "--left", "--cells", "0"],
        &["resize", "--left", "--cells=-1"],
        &["resize", "--left", "--cells", "2147483648"],
    ] {
        assert!(parse_args(args).is_err(), "{args:?}");
    }
}

#[test]
fn shared_actions_require_explicit_destructive_confirmation_and_unambiguous_tab_target() {
    for args in [
        &["activate-tab", "--tab-id", "2"][..],
        &["activate-tab", "--offset=-1"],
        &["close-pane", "--yes"],
        &["close-tab", "work", "--pane-id", "3", "--yes"],
        &["get-text", "--lines", "120"],
        &["clear-scrollback"],
        &["send-text", "--text", "hello 日本語"],
        &["new-tab", "--ssh-host", "lab", "--select"],
        &["split", "--right", "--select"],
    ] {
        assert!(parse_args(args).is_ok(), "{args:?}");
    }
    for args in [
        &["activate-tab"][..],
        &["activate-tab", "--tab-id", "2", "--offset", "1"],
        &["close-pane"],
        &["close-tab"],
        &["get-text", "--lines", "0"],
        &["get-text", "--lines", "10001"],
        &["new-tab", "--ssh-host", "lab", "--", "cmd.exe"],
    ] {
        assert!(parse_args(args).is_err(), "{args:?}");
    }
}

#[test]
fn transport_options_are_scoped_to_remote_attach_and_shared_creation() {
    for mode in ["ssh", "auto", "quic"] {
        assert!(parse_args(&["attach", "work", "--via-ssh", "host", "--transport", mode]).is_ok());
    }
    assert!(
        parse_args(&[
            "new",
            "work",
            "--ssh-share",
            "--quic-listen",
            "127.0.0.1:4433"
        ])
        .is_ok()
    );
    for args in [
        &["new", "work", "--quic-listen", "127.0.0.1:4433"][..],
        &["attach", "work", "--transport", "auto"],
        &["attach", "work", "--via-ssh", "host", "--transport", "udp"],
    ] {
        assert!(parse_args(args).is_err(), "{args:?}");
    }
}

#[test]
fn remote_targets_accept_via_ssh_and_reject_conflicts_or_duplicates() {
    for args in [
        &["attach", "work", "--via-ssh", "user@desktop", "--take-size"][..],
        &[
            "attach",
            "work",
            "--no-config",
            "--via-ssh=user@desktop",
            "--take-size",
        ],
    ] {
        let ParsedSession::Command {
            command:
                SessionCommand::Attach {
                    name,
                    target,
                    take_size,
                    ..
                },
            ..
        } = parse_args(args).unwrap()
        else {
            panic!("expected attach for {args:?}");
        };
        assert_eq!(name, "work");
        assert!(take_size);
        assert_eq!(
            target.into_target(),
            Target::Ssh("user@desktop".parse().unwrap())
        );
    }

    let ParsedSession::Command {
        command: SessionCommand::List { target },
        window_args,
    } = parse_args(&["list", "--via-ssh", "user@desktop"]).unwrap()
    else {
        panic!("expected remote list");
    };
    assert_eq!(
        target.into_target(),
        Target::Ssh("user@desktop".parse().unwrap())
    );
    assert!(window_args.is_empty());

    for args in [
        &["attach", "work", "--via-ssh", "desktop", "--ssh-share"][..],
        &["attach", "work", "--via-ssh", "a", "--via-ssh", "b"],
        &["attach", "work", "--ssh-share", "--ssh-share"],
        &["attach", "work", "--take-size", "--take-size"],
        &["list", "--via-ssh", "desktop", "--ssh-share"],
        &["list", "--via-ssh", "a", "--via-ssh", "b"],
        &["list", "--ssh-share", "--ssh-share"],
        &["new", "work", "--ssh-share", "--ssh-share"],
        &["close", "work", "--ssh-share", "--ssh-share"],
        &["new", "work", "--via-ssh", "desktop"],
    ] {
        assert!(parse_args(args).is_err(), "{args:?}");
    }
}

#[test]
fn ssh_pane_flag_is_not_an_alias_for_remote_targets() {
    for form in [
        &["attach", "work"][..],
        &["list"],
        &["close", "work"],
        &["panes", "work"],
        &["split", "work", "--pane-id", "4", "--right"],
        &["new-tab", "work"],
        &["control", "work", "--stdio"],
    ] {
        for flag in [&["--ssh", "desktop"][..], &["--ssh=desktop"]] {
            let args = [form, flag].concat();
            let error = parse_args(&args).err().expect("pane flag must be rejected");
            assert_eq!(error.kind(), ErrorKind::UnknownArgument, "{args:?}");
            let diagnostic = error.to_string();
            assert!(
                diagnostic.contains("unexpected argument '--ssh'"),
                "{diagnostic}"
            );
            assert!(diagnostic.contains("--via-ssh"), "{diagnostic}");
            assert!(!diagnostic.contains("--ssh-share"), "{diagnostic}");
        }
    }
    let recover_error = parse_args(&["recover", "work", "--ssh", "desktop"])
        .err()
        .expect("recover only supports local workspaces");
    assert!(!recover_error.to_string().contains("--via-ssh"));
    assert!(parse_args(&["new-tab", "work", "--", "example.exe", "--ssh", "desktop"]).is_ok());
}

#[test]
fn shared_control_commands_route_to_the_explicit_host_without_generation_forwarding() {
    let remote = Target::Ssh("user@host".parse().unwrap());
    for form in [
        &["close", "work"][..],
        &["panes", "work"],
        &["split", "work", "--pane-id", "4", "--right"],
        &["new-tab", "work"],
        &["control", "work", "--stdio"],
    ] {
        for (flags, expected) in [
            (&["--ssh-share"][..], &Target::Local(Scope::SshShare)),
            (&["--via-ssh", "user@host"], &remote),
        ] {
            let args = [form, flags].concat();
            let ParsedSession::Command {
                command,
                window_args,
            } = parse_args(&args).unwrap()
            else {
                panic!("expected command for {args:?}");
            };
            assert!(window_args.is_empty());
            let target = match command {
                SessionCommand::Close { target, .. } => target.into_target(),
                SessionCommand::Panes { target, .. }
                | SessionCommand::Split { target, .. }
                | SessionCommand::NewTab { target, .. }
                | SessionCommand::Control { target, .. } => {
                    target.resolve_with(|_| None).unwrap().target
                }
                _ => panic!("unexpected command for {args:?}"),
            };
            assert_eq!(&target, expected, "{args:?}");
        }
        for bad in [
            &["--ssh-share", "--via-ssh", "host"][..],
            &["--via-ssh=-oProxyCommand=unexpected"],
            &["--via-ssh", "a", "--via-ssh", "b"],
        ] {
            assert!(
                parse_args(&[form, bad].concat()).is_err(),
                "{form:?} {bad:?}"
            );
        }
    }
}

#[test]
fn ssh_destination_and_ssh_host_validate_separately() {
    assert!(parse_args(&["attach", "work", "--via-ssh", "user@host"]).is_ok());
    assert!(parse_args(&["list", "--via-ssh", "user@host"]).is_ok());
    assert!(parse_args(&["new", "work", "--ssh", "user@host"]).is_err());
    assert!(parse_args(&["new", "work", "--ssh", "lab-1.example"]).is_ok());
    for invalid in ["", "-invalid", "host with space", "host\n"] {
        let flag = format!("--via-ssh={invalid}");
        assert!(
            parse_args(&["attach", "work", &flag]).is_err(),
            "{invalid:?}"
        );
        assert!(parse_args(&["list", &flag]).is_err(), "{invalid:?}");
    }
}

#[test]
fn new_preserves_child_argv_after_separator_and_attach_rejects_child_options() {
    let cwd = std::env::current_dir().unwrap();
    let cwd_str = cwd.to_str().unwrap();
    let ParsedSession::Command {
        command:
            SessionCommand::New {
                name,
                ssh_share,
                quic_listen: None,
                window,
                child,
                argv,
            },
        window_args,
    } = parse_args(&[
        "new",
        "work",
        "--ssh-share",
        "--no-config",
        "--font-size",
        "10",
        "--font-size=14",
        "--cwd",
        cwd_str,
        "--",
        r"C:\Program Files\child.exe",
        "--ssh",
        "--ssh-share",
        "--help",
    ])
    .unwrap()
    else {
        panic!("expected new");
    };
    assert_eq!(name, "work");
    assert!(ssh_share);
    assert_eq!(
        argv,
        [
            r"C:\Program Files\child.exe",
            "--ssh",
            "--ssh-share",
            "--help"
        ]
    );
    let options = Options::from_window_and_child(window, *child, argv, window_args).unwrap();
    assert_eq!(options.font_size, 14.0);
    assert_eq!(options.cwd, cwd);
    assert_eq!(
        options.command,
        [
            r"C:\Program Files\child.exe",
            "--ssh",
            "--ssh-share",
            "--help"
        ]
    );
    assert_eq!(options.window_args, ["--font-size=14", "--no-config"]);

    let ParsedSession::Command {
        command:
            SessionCommand::New {
                window,
                child,
                argv,
                ..
            },
        window_args,
    } = parse_args(&["new", "dev", "--no-config", "--ssh", "lab-1.example"]).unwrap()
    else {
        panic!("expected new with ssh profile");
    };
    let ssh_options = Options::from_window_and_child(window, *child, argv, window_args).unwrap();
    assert_eq!(
        ssh_options.ssh_host.as_ref().map(SshHost::as_str),
        Some("lab-1.example")
    );
    assert_eq!(ssh_options.command, ["ssh.exe", "lab-1.example"]);
    assert_eq!(ssh_options.window_args, ["--no-config"]);

    for rejected in [
        &["new", "work", "pwsh"][..],
        &["new", "work", "--ssh", "devbox", "--", "pwsh"],
        &["attach", "work", "--cwd", cwd_str],
        &["attach", "work", "--", "pwsh"],
        &["attach", "work", "pwsh"],
    ] {
        assert!(parse_args(rejected).is_err(), "{rejected:?}");
    }
}

#[test]
fn attach_window_args_and_config_precedence_exclude_session_flags() {
    let file = tempfile::Builder::new().suffix(".ts").tempfile().unwrap();
    let path = file.path().to_str().unwrap();
    std::fs::write(
        path,
        "import { config } from \"laztty\";\nconfig({ font: { size: 18 }, window: { opacity: 0.7 } });",
    )
    .unwrap();

    let ParsedSession::Command {
        command: SessionCommand::Attach { window, .. },
        window_args,
    } = parse_args(&[
        "attach",
        "work",
        "--via-ssh",
        "desktop-home",
        "--take-size",
        "--no-config",
        "--config-file",
        path,
        "--font-size",
        "13",
        "--background=transparent",
    ])
    .unwrap()
    else {
        panic!("expected attach");
    };

    assert_eq!(
        window_args,
        [
            "--background=transparent",
            "--font-size=13",
            &format!("--config-file={path}"),
        ]
    );
    let options = Options::from_window(window, window_args).unwrap();
    assert_eq!(options.font_size, 13.0);
    assert_eq!(options.background, Background::Transparent);
    assert_eq!(options.opacity, 0.7);
    let round_trip = Options::parse(options.window_args.into_iter())
        .unwrap()
        .unwrap();
    assert_eq!(round_trip.font_size, 13.0);
    assert_eq!(round_trip.background, Background::Transparent);
    assert_eq!(round_trip.opacity, 0.7);
}

#[test]
fn help_succeeds_for_all_levels_and_invalid_input_fails_clap_parsing() {
    for args in [
        &[][..],
        &["-h"],
        &["--help"],
        &["new", "--help"],
        &["attach", "-h"],
        &["list", "--help"],
        &["recover", "--help"],
        &["close", "--help"],
        &["panes", "--help"],
        &["split", "--help"],
        &["focus", "--help"],
        &["resize", "--help"],
        &["new-tab", "--help"],
        &["control", "--help"],
    ] {
        let Ok(ParsedSession::Help(text)) = parse_args(args) else {
            panic!("expected help for {args:?}");
        };
        assert!(!text.is_empty(), "{args:?}");
    }
    let Ok(ParsedSession::Help(attach_help)) = parse_args(&["attach", "--help"]) else {
        panic!("expected attach help");
    };
    assert!(attach_help.contains("--via-ssh"), "{attach_help}");
    assert!(attach_help.contains("--ssh-share"), "{attach_help}");
    assert!(!attach_help.contains("--cwd"), "{attach_help}");

    let error = parse_args(&["unknown"]).err().unwrap();
    assert_ne!(error.kind(), ErrorKind::DisplayHelp);
}

#[test]
fn retired_internal_generation_subcommands_are_rejected() {
    for args in [
        vec!["__generation-list".to_owned()],
        vec!["__generation-list".to_owned(), "{}".to_owned()],
        vec![
            "__generation".to_owned(),
            "{}".to_owned(),
            "attach".to_owned(),
            "work".to_owned(),
        ],
    ] {
        assert_eq!(run(args.into_iter()), ExitCode::from(2));
    }
}
