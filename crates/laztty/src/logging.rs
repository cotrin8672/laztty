//! Process-wide `tracing` subscriber setup.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    sync::Mutex,
};
use tracing_subscriber::{EnvFilter, fmt::writer::BoxMakeWriter};

pub(crate) const LOG_FILE_ENV: &str = "LAZTTY_LOG_FILE";
pub(crate) const WEBVIEW_BOOTSTRAP_TARGET: &str = "laztty::webview_bootstrap";

// The diagnostic carries only a correlating instance ID, never paths, content,
// or IPC credentials. The default log level leaves this trace disabled.
pub(crate) fn webview_bootstrap(instance: &str, stage: &'static str) {
    tracing::debug!(target: WEBVIEW_BOOTSTRAP_TARGET, stage, instance = %instance, "WebView startup");
}

pub(crate) fn init() {
    let rust_log = std::env::var("RUST_LOG").ok();
    let log_file = std::env::var_os(LOG_FILE_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let (writer, ansi) = resolve_writer(log_file.as_deref());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter(rust_log.as_deref()))
        .with_writer(writer)
        .with_ansi(ansi)
        .try_init();
}

fn env_filter(rust_log: Option<&str>) -> EnvFilter {
    match rust_log {
        Some(spec) if !spec.is_empty() => {
            EnvFilter::try_new(spec).unwrap_or_else(|_| EnvFilter::new("warn"))
        }
        _ => EnvFilter::new("warn"),
    }
}

fn open_log_file(path: &Path) -> Option<File> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }
    OpenOptions::new().create(true).append(true).open(path).ok()
}

fn resolve_writer(log_file: Option<&Path>) -> (BoxMakeWriter, bool) {
    if let Some(file) = log_file.and_then(open_log_file) {
        (BoxMakeWriter::new(Mutex::new(file)), false)
    } else {
        (BoxMakeWriter::new(io::stderr), io::stderr().is_terminal())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    const PROBE_ENV: &str = "LAZTTY_TEST_TRACING_PROBE";

    fn build_subscriber(
        rust_log: Option<&str>,
        log_file: Option<&Path>,
    ) -> impl tracing::Subscriber + Send + Sync {
        let (writer, ansi) = resolve_writer(log_file);
        tracing_subscriber::fmt()
            .with_env_filter(env_filter(rust_log))
            .with_writer(writer)
            .with_ansi(ansi)
            .finish()
    }

    #[test]
    fn file_logging_appends_and_respects_rust_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("laztty.log");

        let default_subscriber = build_subscriber(None, Some(&path));
        tracing::subscriber::with_default(default_subscriber, || {
            tracing::info!("default-filtered-info");
            tracing::warn!("default-visible-warn");
            tracing::error!("default-visible-error");
        });

        let first = fs::read_to_string(&path).unwrap();
        assert!(!first.contains("default-filtered-info"), "{first:?}");
        assert!(first.contains("default-visible-warn"), "{first:?}");
        assert!(first.contains("default-visible-error"), "{first:?}");

        let debug_subscriber = build_subscriber(Some("debug"), Some(&path));
        tracing::subscriber::with_default(debug_subscriber, || {
            tracing::debug!("appended-debug-entry");
        });

        let combined = fs::read_to_string(&path).unwrap();
        assert!(combined.contains("default-visible-warn"), "{combined:?}");
        assert!(combined.contains("appended-debug-entry"), "{combined:?}");
    }

    #[test]
    fn webview_bootstrap_trace_is_opt_in_and_correlatable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("webview.log");
        let instance = "0123456789abcdef0123456789abcdef";

        let default = build_subscriber(None, Some(&path));
        tracing::subscriber::with_default(default, || {
            webview_bootstrap(instance, "apc_server_projected");
        });
        assert_eq!(fs::read_to_string(&path).unwrap(), "");

        let filter = format!("warn,{WEBVIEW_BOOTSTRAP_TARGET}=debug");
        let enabled = build_subscriber(Some(&filter), Some(&path));
        tracing::subscriber::with_default(enabled, || {
            webview_bootstrap(instance, "apc_server_projected");
        });
        let trace = fs::read_to_string(&path).unwrap();
        assert!(!trace.contains("cli_registered"), "{trace:?}");
        assert!(
            trace.contains(&format!(
                "{WEBVIEW_BOOTSTRAP_TARGET}: WebView startup stage=\"apc_server_projected\" instance={instance}"
            )),
            "{trace:?}"
        );
    }

    #[test]
    fn invalid_log_file_falls_back_to_stderr() {
        let dir = tempfile::tempdir().unwrap();
        assert!(open_log_file(dir.path()).is_none());
        let subscriber = build_subscriber(None, Some(dir.path()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("suppressed-at-default-warn");
        });
    }

    #[test]
    fn tracing_probe_child() {
        if std::env::var_os(PROBE_ENV).is_none() {
            return;
        }
        init();
        tracing::info!("probe-info-line");
        tracing::warn!("probe-warn-line");
        tracing::error!("probe-error-line");
    }

    #[test]
    fn tracing_never_writes_to_stdout_and_supports_log_file() {
        let exe = std::env::current_exe().unwrap();

        // Case 1: default (stderr, warn level) never leaks logs to stdout.
        let output = Command::new(&exe)
            .args([
                "--exact",
                "logging::tests::tracing_probe_child",
                "--nocapture",
            ])
            .env(PROBE_ENV, "1")
            .env_remove("RUST_LOG")
            .env_remove(LOG_FILE_ENV)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stdout.contains("probe-info-line"), "stdout={stdout:?}");
        assert!(!stdout.contains("probe-warn-line"), "stdout={stdout:?}");
        assert!(!stdout.contains("probe-error-line"), "stdout={stdout:?}");
        assert!(!stderr.contains("probe-info-line"), "stderr={stderr:?}");
        assert!(stderr.contains("probe-warn-line"), "stderr={stderr:?}");
        assert!(stderr.contains("probe-error-line"), "stderr={stderr:?}");

        // Case 2: LAZTTY_LOG_FILE + RUST_LOG writes to file and keeps stdout/stderr clean.
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("logs").join("gui.log");
        let output = Command::new(&exe)
            .args([
                "--exact",
                "logging::tests::tracing_probe_child",
                "--nocapture",
            ])
            .env(PROBE_ENV, "1")
            .env("RUST_LOG", "info")
            .env(LOG_FILE_ENV, &log_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let file_log = fs::read_to_string(&log_path).unwrap();
        assert!(!stdout.contains("probe-info-line"), "stdout={stdout:?}");
        assert!(!stdout.contains("probe-warn-line"), "stdout={stdout:?}");
        assert!(!stdout.contains("probe-error-line"), "stdout={stdout:?}");
        assert!(stderr.trim().is_empty(), "stderr={stderr:?}");
        assert!(file_log.contains("probe-info-line"), "file={file_log:?}");
        assert!(file_log.contains("probe-warn-line"), "file={file_log:?}");
        assert!(file_log.contains("probe-error-line"), "file={file_log:?}");
    }
}
