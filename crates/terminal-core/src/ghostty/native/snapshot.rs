use super::NativeTerminal;
use crate::ghostty::writer::collect_bytes;
use ghostty_vt_rs_sys as vt;
use std::ptr::from_mut;

// The native writer includes both screens and auxiliary state. Keep its
// Rust buffer bounded and use the render projection if more space is needed.
const MAX_BYTES: usize = 32 * 1024 * 1024;

impl NativeTerminal {
    pub(in crate::ghostty) fn capture_snapshot(&self, expected: usize) -> Option<Vec<u8>> {
        // The encoder visits both screens, even when the alternate is inactive.
        // The caller also checks for partial transfers, which are not counted here.
        let mut usage = vt::sized!(vt::TerminalMemoryUsage);
        // SAFETY: MEMORY_USAGE writes into this size-initialized struct.
        let status = unsafe {
            vt::ghostty_terminal_get(
                self.raw(),
                vt::TerminalData::MEMORY_USAGE,
                from_mut(&mut usage).cast(),
            )
        };
        if status != vt::Result::SUCCESS
            || usage.primary_image_bytes != 0
            || usage.alternate_image_bytes != 0
        {
            return None;
        }

        // SAFETY: The terminal and buffer stay live throughout the synchronous encode.
        unsafe {
            collect_bytes(expected, MAX_BYTES, |writer| {
                vt::ghostty_snapshot_encode(self.raw(), writer)
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;

    #[test]
    fn snapshot_refuses_resident_images_on_either_screen() {
        for alternate in [false, true] {
            let mut terminal = NativeTerminal::new(Size::new(20, 4).unwrap()).unwrap();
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
