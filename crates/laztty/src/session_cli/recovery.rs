use super::*;
use crate::session_wire::{RecoveryEntry, RecoveryTarget};

pub(super) fn run(
    name: Option<String>,
    discard: bool,
    window: WindowArgs,
    window_args: Vec<String>,
) -> Result<()> {
    let mut client = SessionClient::connect(Scope::Logon, true)?;
    let Reply::Recoverable(mut entries) = client.request(Request::ListRecoverable)? else {
        bail!("unexpected workspace recovery list response");
    };
    let Some(name) = name else {
        let compatible: Vec<_> = generations::Catalog::load(true).entries().collect();
        // The same saved tree may be visible both to this server and to
        // its original runtime. Keep the original runtime's recovery status.
        entries.retain(|entry| !compatible.iter().any(|other| other.target == entry.target));
        entries.extend(compatible);
        entries.sort_by(|a, b| a.target.name.cmp(&b.target.name));
        attach_cli(STD_OUTPUT_HANDLE);
        println!("{}", listing(&entries));
        return Ok(());
    };
    let target = select(entries, &name).map_err(|error| {
        if discard {
            error
        } else {
            attach_hint(error, &name, client.request(Request::List))
        }
    })?;
    generations::check_target(&target)?;
    if discard {
        return client.execute(Request::Discard { target });
    }

    let mut options = Options::from_window(window, window_args)?;
    options.resume_review = options.shell_handlers.take_resume_review();
    let request = Request::Recover {
        target,
        launch: recovery_launch(&options)?,
    };
    let filter = options.shell_handlers.filter();
    host::run_connecting(options, move || {
        attach_window(&mut client, request, filter)
            .map_err(|error| attach_hint(error, &name, client.request(Request::List)))?;
        Ok(client)
    })
}

fn attach_hint(error: anyhow::Error, name: &str, running: Result<Reply>) -> anyhow::Error {
    // A competing recover may have reserved the name but not yet published
    // the session in List. Keep the original error in either case.
    let running = matches!(running, Ok(Reply::Sessions(names)) if names.iter().any(|n| n == name));
    if !running && error.to_string() != format!("session {name:?} already exists") {
        return error;
    }
    let arg = crate::session_wire::command_name(name);
    let status = if running {
        "session already running"
    } else {
        "once the session is running"
    };
    error.context(format!("{status}, use laztty session attach {arg}"))
}

fn listing(entries: &[RecoveryEntry]) -> serde_json::Value {
    entries
        .iter()
        .map(|entry| {
            serde_json::json!({
                "name": entry.target.name,
                "generation": entry.target.generation,
                "saved_at_unix_ms": entry.saved_at_unix_ms,
                "reason": entry.reason,
            })
        })
        .collect()
}

fn select(entries: Vec<RecoveryEntry>, name: &str) -> Result<RecoveryTarget> {
    let mut matches = entries
        .into_iter()
        .filter(|entry| entry.target.name == name);
    let entry = matches
        .next()
        .context("no matching recoverable workspace")?;
    ensure!(
        matches.next().is_none(),
        "ambiguous recoverable workspace name"
    );
    Ok(entry.target)
}

fn recovery_launch(options: &Options) -> Result<Launch> {
    ensure!(
        options
            .default_command
            .first()
            .is_some_and(|exe| !exe.trim().is_empty())
            && !options.default_command.iter().any(|arg| arg.contains('\0')),
        "invalid recovery shell"
    );
    Ok(Launch {
        argv: Vec::new(),
        ssh_host: None,
        ..launch(options, Scope::Logon)?
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_advice_keeps_the_failure_and_covers_a_concurrent_reservation() {
        let missing = "no matching recoverable workspace";
        let occupied = "session \"work\" already exists";
        for (reason, names) in [(missing, vec!["work".into()]), (occupied, vec![])] {
            let error = attach_hint(anyhow::anyhow!(reason), "work", Ok(Reply::Sessions(names)));
            let message = format!("{error:#}");
            assert!(message.contains("laztty session attach work"));
            assert!(message.contains(reason));
        }
        for reply in [
            Ok(Reply::Sessions(vec!["other".into()])),
            Err(anyhow::anyhow!("closed")),
        ] {
            let error = attach_hint(anyhow::anyhow!("stale generation"), "work", reply);
            assert_eq!(format!("{error:#}"), "stale generation");
        }
    }

    #[test]
    fn listing_hides_identity_but_selection_keeps_the_exact_generation() {
        let entry = RecoveryEntry {
            target: RecoveryTarget {
                name: "work".into(),
                id: "internal".into(),
                generation: 17,
            },
            saved_at_unix_ms: 1234,
            reason: "interrupted".into(),
        };
        assert_eq!(listing(&[]), serde_json::json!([]));
        assert_eq!(
            listing(std::slice::from_ref(&entry)),
            serde_json::json!([{
                "name": "work", "generation": 17,
                "saved_at_unix_ms": 1234, "reason": "interrupted"
            }])
        );
        assert!(select(vec![entry.clone()], "other").is_err());
        assert!(select(vec![entry.clone(), entry.clone()], "work").is_err());
        assert_eq!(select(vec![entry.clone()], "work").unwrap(), entry.target);
    }

    #[test]
    fn recovery_only_passes_the_current_default_command() {
        let config = tempfile::Builder::new().suffix(".lua").tempfile().unwrap();
        std::fs::write(
            config.path(),
            r#"return { default_prog = { "pwsh.exe", "-NoLogo" } }"#,
        )
        .unwrap();
        let path = config.path().to_str().unwrap();
        let parse_window = || {
            let args = ["recover", "work", "--config-file", path, "--font-size=15"];
            let ParsedSession::Command {
                command: SessionCommand::Recover { window, .. },
                window_args,
            } = parse(args.into_iter().map(str::to_owned)).unwrap()
            else {
                panic!("expected recovery window");
            };
            Options::from_window(window, window_args)
        };
        let mut options = parse_window().unwrap();
        assert_eq!(options.font_size, 15.0);
        assert_eq!(
            options.window_args,
            ["--font-size=15", &format!("--config-file={path}")]
        );
        let request = recovery_launch(&options).unwrap();
        assert!(!request.program_resume);
        for (setting, enabled) in [
            ("'off'", false),
            ("'ask'", true),
            ("{mode='off'}", false),
            ("{mode='ask'}", true),
        ] {
            std::fs::write(
                config.path(),
                format!("return {{program_resume={setting}}}"),
            )
            .unwrap();
            let recovery = recovery_launch(&parse_window().unwrap()).unwrap();
            assert_eq!(recovery.program_resume, enabled, "{setting}");
            assert!(
                recovery.resume_rules.is_empty(),
                "{setting} is not approval"
            );
        }
        std::fs::write(
            config.path(),
            "return {program_resume=function(p) return 'skip' end}",
        )
        .unwrap();
        let mut options_with_filter = parse_window().unwrap();
        assert!(
            options_with_filter.resume_review.is_none(),
            "normal window must not run the callback"
        );
        let recovery = recovery_launch(&options_with_filter).unwrap();
        assert!(recovery.program_resume && recovery.resume_rules.is_empty());
        assert!(
            options_with_filter
                .shell_handlers
                .take_resume_review()
                .is_some()
        );
        assert_eq!(request.default_command, ["pwsh.exe", "-NoLogo"]);
        assert!(request.argv.is_empty() && request.ssh_host.is_none());
        options.default_command.push("bad\0argument".into());
        assert!(recovery_launch(&options).is_err());
        std::fs::write(config.path(), "return {").unwrap();
        assert!(parse_window().is_err());
    }
}
