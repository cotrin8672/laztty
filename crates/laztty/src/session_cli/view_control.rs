use super::{Scope, SessionClient, attach_cli};
use crate::session_wire::{Reply, Request, ViewAction};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use std::io::{self, Write};
use windows_sys::Win32::System::Console::STD_OUTPUT_HANDLE;

#[derive(Args)]
pub(super) struct ViewArgs {
    #[command(subcommand)]
    command: ViewCommand,
}

#[derive(Subcommand)]
enum ViewCommand {
    /// List started local windows and their active panes.
    List { name: String },
    /// Invoke an action on one explicit view; never starts or selects another GUI.
    Run {
        name: String,
        #[arg(long)]
        session_id: String,
        #[arg(long)]
        view_id: u64,
        #[arg(long)]
        pane_id: Option<u64>,
        #[command(subcommand)]
        action: ViewAction,
    },
}

fn request(args: ViewArgs) -> Result<Request> {
    Ok(match args.command {
        ViewCommand::List { name } => Request::ListViews { name },
        ViewCommand::Run {
            name,
            session_id,
            view_id,
            pane_id,
            action,
        } => {
            action.validate()?;
            ensure!(
                action.needs_pane() == pane_id.is_some(),
                "this action requires an explicit pane ID, or does not accept one"
            );
            Request::InvokeView {
                name,
                session_id,
                view_id,
                pane_id,
                action,
            }
        }
    })
}

pub(super) fn run(args: ViewArgs) -> Result<()> {
    let request = request(args)?;
    ensure!(
        attach_cli(STD_OUTPUT_HANDLE),
        "view control requires standard output"
    );
    let mut client = SessionClient::connect(Scope::Logon, false)
        .context("could not connect to the local session server")?;
    let mut output = io::stdout().lock();
    match client.request(request)? {
        Reply::Views(views) => serde_json::to_writer(&mut output, &views)?,
        // The same GUI implementation as shortcuts has returned, not a speculative queued reply.
        Reply::Ok => serde_json::to_writer(&mut output, &serde_json::json!({"result":"invoked"}))?,
        _ => bail!("unexpected view control response"),
    }
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_cli::{SessionCli, SessionCommand};
    use clap::Parser;

    fn parse(args: &[&str]) -> Result<Request> {
        let parsed = SessionCli::try_parse_from(
            ["laztty session", "view"]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let Some(SessionCommand::View(args)) = parsed.command else {
            panic!("wrong command")
        };
        request(args)
    }

    #[test]
    fn view_control_requires_explicit_session_and_view_and_pins_pane_actions() {
        let base = ["run", "work", "--session-id", "fresh", "--view-id", "3"];
        assert!(matches!(
            parse(&[base.as_slice(), &["--pane-id", "7", "scroll-by-line", "-2"]].concat())
                .unwrap(),
            Request::InvokeView {
                view_id: 3,
                pane_id: Some(7),
                action: ViewAction::ScrollByLine { count: -2 },
                ..
            }
        ));
        assert!(parse(&["run", "work", "reset-font-size"]).is_err());
        assert!(parse(&[base.as_slice(), &["paste-from"]].concat()).is_err());
        assert!(
            parse(&[base.as_slice(), &["--pane-id", "7", "reset-font-size"]].concat()).is_err()
        );
        for forbidden in ["key-callback", "eval", "send-key"] {
            assert!(parse(&[base.as_slice(), &[forbidden]].concat()).is_err());
        }
    }

    #[test]
    fn cli_rejects_invalid_cursor_colors_before_connecting() {
        let base = [
            "run",
            "work",
            "--session-id",
            "fresh",
            "--view-id",
            "3",
            "set-cursor-color",
        ];
        assert!(parse(&base).is_ok()); // reset
        for color in ["#000000", "#aBcDeF", "#FFFFFF"] {
            assert!(parse(&[base.as_slice(), &[color]].concat()).is_ok());
        }
        for color in ["red", "#123", "123456", "#12345678", "#nothex"] {
            assert!(parse(&[base.as_slice(), &[color]].concat()).is_err());
        }
        let oversized = "x".repeat(129);
        let error = parse(&[base.as_slice(), &[oversized.as_str()]].concat())
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "invalid color, expected #RRGGBB");
    }
}
