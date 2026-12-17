//! Terminal input shared by the session server and attached windows.
//! No native key events or drag-and-drop state cross this boundary.
use std::path::{Path, PathBuf};

pub(crate) fn append_text(output: &mut String, text: &str, repeats: usize, alt: bool) {
    for c in text.chars() {
        for _ in 0..repeats {
            if alt {
                output.push('\x1b');
            }
            output.push(c);
        }
    }
}

/// Quote dropped paths for the pane's shell.
pub(crate) fn shell_paste_text(paths: &[PathBuf], program: Option<&str>) -> String {
    let quoting = program.map_or(Quoting::Windows, Quoting::for_program);
    arguments(paths.iter().filter_map(|path| path.to_str()), quoting)
}

#[derive(Clone, Copy)]
enum Quoting {
    Windows,
    Nushell,
    PowerShell,
}

impl Quoting {
    fn for_program(program: &str) -> Self {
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

fn arguments<'a>(paths: impl IntoIterator<Item = &'a str>, quoting: Quoting) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alt_text_prefixes_each_repeated_unicode_scalar() {
        let mut output = String::new();
        append_text(&mut output, "A界💡", 2, true);
        assert_eq!(output, "\x1bA\x1bA\x1b界\x1b界\x1b💡\x1b💡");
    }

    #[test]
    fn dropped_shell_paths_keep_shell_specific_quotes() {
        let paths = [PathBuf::from(r"C:\日本語\O'Brien x")];
        let quote = |program| shell_paste_text(&paths, program);
        assert_eq!(quote(None), r#""C:\日本語\O'Brien x" "#);
        assert_eq!(quote(Some("nu.exe")), r#""C:\\日本語\\O'Brien x" "#);
        assert_eq!(quote(Some("PowerShell.exe")), r"'C:\日本語\O''Brien x' ");
    }
}
