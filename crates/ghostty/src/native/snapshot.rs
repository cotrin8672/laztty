use super::NativeTerminal;
use std::io::{self, Write};

// This cap applies to the complete snapshot, including the inactive screen.
const MAX_BYTES: usize = 32 * 1024 * 1024;

struct SnapshotBytes {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for SnapshotBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other(
                "terminal snapshot exceeded its size limit",
            ));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl NativeTerminal {
    pub fn capture_snapshot(&mut self, expected: usize) -> Option<Vec<u8>> {
        let usage = self.inner.memory_usage().ok()?;
        if usage.primary.image_bytes != 0 || usage.alternate.image_bytes != 0 {
            return None;
        }
        let mut snapshot = SnapshotBytes {
            bytes: Vec::with_capacity(expected.min(MAX_BYTES)),
            limit: MAX_BYTES,
        };
        self.inner.encode_snapshot(&mut snapshot).ok()?;
        Some(snapshot.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_writer_preserves_bytes_at_the_limit() {
        let mut output = SnapshotBytes {
            bytes: Vec::new(),
            limit: 4,
        };
        output.write_all(b"ab").unwrap();
        output.write_all(b"cd").unwrap();
        assert!(output.write_all(b"e").is_err());
        assert_eq!(output.bytes, b"abcd");
    }

    #[test]
    fn snapshot_refuses_resident_images_on_either_screen() {
        for alternate in [false, true] {
            let mut terminal = NativeTerminal::new(20, 4).unwrap();
            assert!(terminal.capture_snapshot(1024).is_some());
            if alternate {
                terminal.write(b"\x1b[?47h");
            }
            terminal.write(b"\x1b_Ga=t,f=24,s=1,v=1,i=1,q=2;////\x1b\\");
            if alternate {
                terminal.write(b"\x1b[?47l");
            }
            assert!(
                terminal.capture_snapshot(1024).is_none(),
                "alternate {alternate}"
            );
        }
    }
}
