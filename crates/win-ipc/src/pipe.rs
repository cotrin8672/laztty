//! Windows Named Pipe server and client helpers with explicit security attributes.

use crate::security::{SecurityDescriptor, win_error};
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::fs::OpenOptionsExt,
    ptr, thread,
    time::{Duration, Instant},
};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::{
    Foundation::ERROR_PIPE_BUSY,
    Storage::FileSystem::{FILE_FLAG_OVERLAPPED, SECURITY_IDENTIFICATION},
};

/// Create a local-only Windows Named Pipe server instance protected by `security`.
pub fn create_server(
    path: &str,
    security: &SecurityDescriptor,
    first_instance: bool,
    max_instances: Option<usize>,
) -> io::Result<NamedPipeServer> {
    let mut options = ServerOptions::new();
    options
        .first_pipe_instance(first_instance)
        .reject_remote_clients(true);
    if let Some(max) = max_instances {
        options.max_instances(max);
    }
    let mut attributes = security.attributes();
    // SAFETY: `security` and `attributes` remain alive through `CreateNamedPipeW`.
    unsafe {
        options.create_with_security_attributes_raw(path, ptr::from_mut(&mut attributes).cast())
    }
}

/// Open a blocking client connection to a local named pipe with `SECURITY_IDENTIFICATION`,
/// retrying on `ERROR_PIPE_BUSY` until `timeout` elapses.
pub fn connect_blocking(path: &str, timeout: Duration, retry_delay: Duration) -> io::Result<File> {
    let until = Instant::now() + timeout;
    loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(path)
        {
            Ok(pipe) => return Ok(pipe),
            Err(error) if win_error(&error, ERROR_PIPE_BUSY) && Instant::now() < until => {
                thread::sleep(retry_delay);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Open an overlapped client handle to a local named pipe with `SECURITY_IDENTIFICATION`
/// and optional custom Win32 `access_mode`.
pub fn open_client_overlapped(path: &str, access_mode: Option<u32>) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        // The server may identify this client, but must not impersonate it.
        .security_qos_flags(SECURITY_IDENTIFICATION);
    if let Some(access_mode) = access_mode {
        options.access_mode(access_mode);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::framing::{read_line_bounded, write_line};
    use std::io::{Read, Write};
    use tokio::io::BufReader;

    #[tokio::test]
    async fn server_and_blocking_client_exchange_framed_lines() {
        let acl = SecurityDescriptor::for_current_user("", "GA").unwrap();
        let path = format!(r"\\.\pipe\laztty-win-ipc-pipe-test-{}", std::process::id());
        let server = create_server(&path, &acl, true, Some(2)).unwrap();
        assert!(create_server(&path, &acl, true, Some(2)).is_err());

        let client_path = path.clone();
        let client_thread = thread::spawn(move || {
            let mut client = connect_blocking(
                &client_path,
                Duration::from_secs(2),
                Duration::from_millis(10),
            )
            .unwrap();
            client.write_all(b"ping\n").unwrap();
            let mut buf = [0u8; 5];
            client.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"pong\n");
        });

        server.connect().await.unwrap();
        let mut io = BufReader::new(server);
        let line = read_line_bounded(&mut io, 64).await.unwrap();
        assert_eq!(line, b"ping");
        write_line(&mut io, b"pong".to_vec(), Duration::from_secs(2))
            .await
            .unwrap();
        client_thread.join().unwrap();
    }
}
