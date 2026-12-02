use std::path::Path;
use windows_sys::Win32::UI::Shell::{DragFinish, DragQueryFileW, HDROP};

pub(super) unsafe fn take_paths(drop: HDROP) -> Vec<String> {
    let mut paths = Vec::new();
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
        for index in 0..count {
            let len = DragQueryFileW(drop, index, std::ptr::null_mut(), 0);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0; len as usize + 1];
            if DragQueryFileW(drop, index, buf.as_mut_ptr(), len + 1) != len {
                continue;
            }
            if let Ok(path) = String::from_utf16(&buf[..len as usize])
                && !path.chars().any(char::is_control)
            {
                paths.push(path);
            }
        }
        DragFinish(drop);
    }
    paths
}

#[derive(Clone, Copy)]
pub(super) enum Quoting {
    Windows,
    Nushell,
    PowerShell,
}

impl Quoting {
    pub(super) fn for_program(program: &str) -> Self {
        let name = Path::new(program)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        match name.to_ascii_lowercase().as_str() {
            "nu" => Self::Nushell,
            "pwsh" | "powershell" => Self::PowerShell,
            _ => Self::Windows,
        }
    }
}

pub(super) fn arguments(paths: &[String], quoting: Quoting) -> String {
    let mut text = String::new();
    for path in paths {
        if path
            .chars()
            .all(|c| c.is_alphanumeric() || "_.:/\\-".contains(c))
        {
            text.push_str(path);
        } else if matches!(quoting, Quoting::Nushell) && path.contains('\'') {
            text.push('"');
            text.push_str(&path.replace('\\', "\\\\").replace('"', "\\\""));
            text.push('"');
        } else if matches!(quoting, Quoting::Nushell | Quoting::PowerShell) {
            text.push('\'');
            for c in path.chars() {
                if matches!(quoting, Quoting::PowerShell)
                    && matches!(c, '\'' | '‘' | '’' | '‚' | '‛')
                {
                    text.push(c);
                }
                text.push(c);
            }
            text.push('\'');
        } else {
            text.push('"');
            text.push_str(path);
            text.push('"');
        }
        text.push(' ');
    }
    text
}
