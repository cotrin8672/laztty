//! Only the first token selects a laztty command. The owning clap parser must
//! receive the rest verbatim, including any `--` before a child program.
use clap::ValueEnum;
use std::iter::Peekable;

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub(super) enum Entry {
    #[value(skip)]
    Window,
    Session,
    View,
    Test,
    #[value(name = "__session-window")]
    SessionWindow,
    #[value(name = crate::session_pipe::SERVER_SUBCOMMAND)]
    Server,
    #[value(name = "__session-bridge")]
    Bridge,
    #[value(name = "__resume-job")]
    ResumeJob,
}

impl Entry {
    pub(super) fn take(args: &mut Peekable<impl Iterator<Item = String>>) -> Self {
        match args.peek().and_then(|arg| Self::from_str(arg, false).ok()) {
            Some(command) => {
                args.next();
                command
            }
            None => Self::Window,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_exact_leading_command_can_take_over_from_the_window() {
        for argv in [
            &[][..],
            &["--help"],
            &["help"],
            &["Session", "list"],
            &["--", "session", "list"],
            &["--no-config", "view", "--help"],
            &["pwsh", "-Command", "__resume-job"],
            &["session.exe"],
            &["__session-server-extra"],
            &["日本語.exe", "", "--", "test"],
        ] {
            let mut args = argv.iter().map(|s| s.to_string()).peekable();
            assert_eq!(Entry::take(&mut args), Entry::Window, "{argv:?}");
            assert!(args.eq(argv.iter().copied()), "{argv:?}");
        }
    }

    #[test]
    fn dispatch_preserves_the_argument_boundary_for_each_parser() {
        for (expected, argv) in [
            (
                Entry::Session,
                &["session", "new", "work", "--", "test", "--help"][..],
            ),
            (
                Entry::SessionWindow,
                &["__session-window", "__generation", "id", "attach", "work"],
            ),
            (Entry::Test, &["test", "--worker", "webview"]),
            (Entry::View, &["view", "--", "日本語 1.html"]),
            (Entry::Server, &["__session-server", "--ssh-share"]),
            (Entry::Bridge, &["__session-bridge"]),
            (Entry::ResumeJob, &["__resume-job", "id"]),
        ] {
            let mut args = argv.iter().map(|s| s.to_string()).peekable();
            assert_eq!(Entry::take(&mut args), expected, "{argv:?}");
            assert!(args.eq(argv.iter().skip(1).copied()), "{argv:?}");
        }
    }
}
