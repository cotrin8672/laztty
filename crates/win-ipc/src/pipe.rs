//! Windows Named Pipe server and overlapped client helpers with explicit security attributes.
#![warn(clippy::multiple_unsafe_ops_per_block)]

use crate::security::SecurityDescriptor;
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::fs::OpenOptionsExt,
    ptr,
};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, SECURITY_IDENTIFICATION};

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
    use std::time::Duration;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::windows::named_pipe::ClientOptions,
        time::timeout,
    };

    #[tokio::test]
    async fn server_and_client_exchange_bytes() {
        let acl = SecurityDescriptor::for_current_user("", "GA").unwrap();
        let path = format!(r"\\.\pipe\laztty-win-ipc-pipe-test-{}", std::process::id());
        let mut server = create_server(&path, &acl, true, Some(2)).unwrap();
        assert!(create_server(&path, &acl, true, Some(2)).is_err());

        let mut client = ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&path)
            .unwrap();
        timeout(Duration::from_secs(5), async {
            server.connect().await.unwrap();
            let mut buf = [0; 4];
            client.write_all(b"ping").await.unwrap();
            server.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ping");
            server.write_all(b"pong").await.unwrap();
            client.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"pong");
        })
        .await
        .expect("named pipe round trip timed out");
    }
}
