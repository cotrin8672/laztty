//! Line-delimited framing and constant-time token comparison for local IPC streams.

#[cfg(windows)]
use std::{io, time::Duration};
#[cfg(windows)]
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    time::timeout,
};

/// Constant-time comparison for equal-length authentication tokens.
pub fn constant_time_eq(supplied: &str, expected: &str) -> bool {
    supplied.len() == expected.len()
        && supplied
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

/// Read a single newline-terminated frame up to `limit` bytes (excluding the trailing `\n`).
#[cfg(windows)]
pub async fn read_line_bounded(
    reader: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    // The byte beyond the payload limit must be its newline.
    let read = reader
        .take(limit.saturating_add(1) as u64)
        .read_until(b'\n', &mut bytes)
        .await?;
    let complete = bytes.pop() == Some(b'\n');
    if !complete && read > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message exceeds byte limit",
        ));
    }
    if !complete {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "connection closed before newline",
        ));
    }
    Ok(bytes)
}

/// Write a single newline-terminated frame within `write_timeout`.
#[cfg(windows)]
pub async fn write_line(
    writer: &mut (impl AsyncWrite + Unpin),
    mut bytes: Vec<u8>,
    write_timeout: Duration,
) -> io::Result<()> {
    bytes.push(b'\n');
    timeout(write_timeout, writer.write_all(&bytes))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "timed out writing IPC line"))??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::constant_time_eq;

    #[test]
    fn constant_time_eq_checks_exact_match() {
        assert!(constant_time_eq("secret-token", "secret-token"));
        assert!(!constant_time_eq("secret-token", "secret-tokeN"));
        assert!(!constant_time_eq("secret-token", "secret"));
        assert!(constant_time_eq("", ""));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn bounded_line_excludes_newline_and_preserves_pipelined_input() {
        use super::{read_line_bounded, write_line};
        use std::time::Duration;
        use tokio::io::BufReader;

        let mut reader = BufReader::with_capacity(2, &b"abc\n\nx\n"[..]);
        assert_eq!(read_line_bounded(&mut reader, 3).await.unwrap(), b"abc");
        assert!(read_line_bounded(&mut reader, 0).await.unwrap().is_empty());
        assert_eq!(read_line_bounded(&mut reader, 1).await.unwrap(), b"x");
        assert_eq!(
            read_line_bounded(&mut &b"abcd\n"[..], 3)
                .await
                .unwrap_err()
                .to_string(),
            "message exceeds byte limit"
        );
        assert_eq!(
            read_line_bounded(&mut &b"abc"[..], 3)
                .await
                .unwrap_err()
                .to_string(),
            "connection closed before newline"
        );

        let mut sink = Vec::new();
        write_line(&mut sink, b"hello".to_vec(), Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(sink, b"hello\n");
    }
}
