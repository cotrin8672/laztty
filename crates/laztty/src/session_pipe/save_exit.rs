//! A separate local control channel. It never decodes a Session Wire request
//! or admits a different generation to the ordinary session endpoint.
use super::{Endpoint, Identity, PeerImage, Role, Scope};
use anyhow::{Context, Result};
use std::{io::Write, time::Duration};

const PREFIX: &str = "laztty-session-save-exit-v1";
const SAVE_AND_EXIT: &[u8] = b"laztty.session.save-and-exit\n";
const SAVED: u8 = 1;
const FAILED: u8 = 2;

fn endpoint(generation: &str) -> Result<Endpoint> {
    anyhow::ensure!(
        generation.len() == 64
            && data_encoding::HEXLOWER
                .decode_mut(generation.as_bytes(), &mut [0; 32])
                .is_ok(),
        "invalid runtime generation"
    );
    Endpoint::with_prefix(
        Identity::current()?,
        generation.to_owned(),
        Scope::Logon,
        PREFIX,
    )
}

#[cfg(feature = "client")]
pub(crate) fn stop_generation(generation: &str) -> Result<()> {
    use super::{ERROR_PIPE_BUSY, build, win_error};
    build::split()?.context("save and exit requires a signed split client")?;
    let endpoint = endpoint(generation)?;
    let mut pipe = endpoint.open().map_err(|err| {
        if win_error(&err, ERROR_PIPE_BUSY) {
            anyhow::anyhow!("a save-and-exit request is already in progress")
        } else {
            anyhow::Error::from(err).context("open the local save-and-exit pipe")
        }
    })?;
    endpoint.authenticate_server(
        &pipe,
        PeerImage::Signed {
            role: Role::Server,
            generation: Some(generation),
        },
    )?;
    pipe.write_all(SAVE_AND_EXIT)?;
    let mut response = [0];
    pipe.read_bounded(&mut response, Duration::from_secs(15))
        .context("wait for the selected server's save result")?;
    anyhow::ensure!(
        matches!(response[0], SAVED | FAILED),
        "invalid save-and-exit response"
    );
    // Acknowledge delivery before the server closes this pipe instance.
    pipe.write_all(&response)?;
    anyhow::ensure!(
        response[0] == SAVED,
        "not all workspaces could be saved; the server did not exit. Check the server log and retry"
    );
    Ok(())
}

#[cfg(feature = "server")]
pub(super) fn start(
    generation: &str,
    finished: tokio::sync::watch::Sender<bool>,
    save: impl Fn() -> Result<()> + Send + 'static,
) -> Result<()> {
    use super::connected;
    let endpoint = endpoint(generation)?;
    let security = endpoint.identity.security(Scope::Logon)?;
    let mut pipe = endpoint
        .create(&security, true)
        .context("reserve the local save-and-exit pipe")?;
    std::thread::Builder::new()
        .name("laztty save and exit".into())
        .spawn(move || {
            loop {
                let result = (|| -> Result<bool> {
                    if !connected(&pipe)? {
                        return Ok(false);
                    }
                    endpoint.authenticate_client(
                        &pipe,
                        PeerImage::Signed {
                            role: Role::Client,
                            generation: None,
                        },
                    )?;
                    serve_request(&mut pipe, &save)
                })();
                if matches!(result, Ok(true)) {
                    finished.send_replace(true);
                    break;
                }
                // Keep ownership of the endpoint; there is never a second free
                // instance while a save runs, so repeat requests cannot queue.
                pipe = match endpoint.create(&security, false) {
                    Ok(next) => next,
                    Err(error) => {
                        tracing::warn!("renew the save-and-exit pipe: {error}");
                        break;
                    }
                };
            }
        })?;
    Ok(())
}

#[cfg(feature = "server")]
fn serve_request(pipe: &mut super::Pipe, save: impl FnOnce() -> Result<()>) -> Result<bool> {
    let mut request = [0; SAVE_AND_EXIT.len()];
    pipe.read_bounded(&mut request, Duration::from_secs(2))?;
    anyhow::ensure!(request == SAVE_AND_EXIT, "invalid save-and-exit request");
    let saved = match save() {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!("save and exit: {error:#}");
            false
        }
    };
    if pipe
        .write_all(&[if saved { SAVED } else { FAILED }])
        .is_ok()
    {
        // Mio can complete write submission before the client receives the
        // result. Close after delivery or this short bound, never before save.
        let _ = pipe.read_bounded(&mut [0], Duration::from_secs(2));
    }
    Ok(saved)
}

#[cfg(all(test, feature = "server"))]
pub(crate) fn issue_save_and_exit_for_test(save: impl FnOnce() -> Result<()> + Send) -> bool {
    let (mut server, mut client) = super::tests::window_test_pair();
    std::thread::scope(|tasks| {
        let worker = tasks.spawn(move || serve_request(&mut server, save).unwrap());
        client.write_all(SAVE_AND_EXIT).unwrap();
        let mut reply = [0];
        client
            .read_bounded(&mut reply, Duration::from_secs(8))
            .unwrap();
        client.write_all(&reply).unwrap();
        let finished = worker.join().unwrap();
        assert_eq!(reply, [if finished { SAVED } else { FAILED }]);
        finished
    })
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    use crate::session_pipe::tests::window_test_pair;

    #[test]
    fn unsigned_test_executable_is_not_a_shutdown_caller() {
        let (server, _client) = window_test_pair();
        let endpoint = endpoint(&"a".repeat(64)).unwrap();
        let (access, pid, _image) = endpoint
            .authenticate_client(&server, PeerImage::Logon)
            .unwrap();
        assert_eq!(
            (access, pid),
            (super::super::Access::Owner, std::process::id())
        );
        assert!(
            endpoint
                .authenticate_client(
                    &server,
                    PeerImage::Signed {
                        role: Role::Client,
                        generation: None
                    }
                )
                .is_err()
        );
    }

    #[test]
    fn valid_control_reports_save_outcome_and_unknown_bytes_never_save() {
        for saved in [true, false] {
            assert_eq!(
                issue_save_and_exit_for_test(|| {
                    anyhow::ensure!(saved, "fixture refused to save");
                    Ok(())
                }),
                saved
            );
        }
        let (mut server, mut client) = window_test_pair();
        client.write_all(&[0; SAVE_AND_EXIT.len()]).unwrap();
        assert!(serve_request(&mut server, || panic!("wrong request was executed")).is_err());
    }
}
