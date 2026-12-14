use super::{Args, DemoMode};
use crate::view_cli::{WebView, open_console, write_console_vt};
use anyhow::{Context, Result};
use std::{fmt::Write as _, io, thread};
const HTML: &str = include_str!("demo.html");
// Six RGB pixels arranged as equal red, green, and blue bands.
const STRIPES: &str = "\x1b_Ga=T,f=24,s=6,v=1,c=18,r=3,C=1,q=2;2kJW2kJWJ7VzJ7VzRXzkRXzk\x1b\\";

pub(super) fn run(Args { mode, here, .. }: Args) -> Result<()> {
    let console = open_console()?;
    let (view, failure) = if mode == DemoMode::Kgp {
        (None, None)
    } else {
        match WebView::inline(HTML) {
            Ok(view) => (Some(view), None),
            Err(error) if here => return Err(error),
            Err(error) => (None, Some(error)),
        }
    };
    write_console_vt(
        &console,
        &layout(mode, here, view.as_ref().map(|view| view.instance.as_str())),
    )?;
    if let Some(error) = failure {
        eprintln!("WebView2 test: {error:#}");
    }
    if here {
        return view.map_or(Ok(()), interact);
    }
    if let Some(view) = view {
        // The test window also accepts Enter with focus in the terminal.
        // Closing the worker releases its socket and the pane's test page.
        thread::spawn(move || {
            if let Err(error) = interact(view) {
                eprintln!("WebView2 test: {error:#}");
            }
        });
    }
    io::stdin()
        .read_line(&mut String::new())
        .context("read Enter from the test window")?;
    Ok(())
}

fn layout(mode: DemoMode, here: bool, instance: Option<&str>) -> String {
    let mut text = String::from(if here { "\r\n" } else { "\x1b[2J\x1b[H" });
    text.push_str("laztty test\r\n\r\n");
    if mode != DemoMode::Webview {
        text.push_str("Kitty Graphics (expect red, green, and blue bands)\r\n  ");
        text.push_str(STRIPES);
        text.push_str("\r\n\r\n\r\n\r\n");
    }
    if mode != DemoMode::Kgp {
        text.push_str("WebView2\r\n  ");
        if let Some(instance) = instance {
            write!(text, "\x1b_Omount;n={instance},r=8,c=48\x1b\\").unwrap();
        } else {
            text.push_str("Could not register the test page.");
        }
        text.push_str("\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n");
    }
    if here {
        if instance.is_some() {
            text.push_str("Use Close on the WebView2 panel to dismiss it.\r\n");
        }
    } else {
        text.push_str("Press Enter in the terminal area to close this test window.\r\n");
    }
    text
}

fn interact(mut view: WebView) -> Result<()> {
    loop {
        let (event, value) = view.next_event()?;
        match (event.as_str(), value.as_str()) {
            ("verify", Some(text)) => view.emit("verified", text)?,
            ("close", _) => return Ok(()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_uses_an_output_anchor_and_keeps_here_mode_out_of_input_path() {
        let instance = "00000000000000000000000000000001";
        let here = layout(DemoMode::All, true, Some(instance));
        assert!(here.starts_with("\r\nlaztty test"));
        assert!(!here.contains("\x1b[2J"));
        assert_eq!(
            here.split("\r\n").position(|row| row.contains(STRIPES)),
            Some(4)
        );
        assert_eq!(
            here.split("\r\n").position(|row| row.contains("Omount")),
            Some(9)
        );
        let kgp = layout(DemoMode::Kgp, false, None);
        assert!(kgp.contains(STRIPES));
        assert!(!kgp.contains("WebView2"));
        let webview = layout(DemoMode::Webview, false, Some(instance));
        assert!(!webview.contains(STRIPES));
        assert_eq!(
            webview.split("\r\n").position(|row| row.contains("Omount")),
            Some(3)
        );
    }
}
