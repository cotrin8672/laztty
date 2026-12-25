use super::{Args, DemoMode};
use crate::{
    cli_console::{open_console, write_console_vt},
    display_command::apc_frames,
};
use anyhow::{Context, Result};
use std::io;

const HTML: &str = include_str!("demo.html");
// Six RGB pixels arranged as equal red, green, and blue bands.
const STRIPES: &str = "\x1b_Ga=T,f=24,s=6,v=1,c=18,r=3,C=1,q=2;2kJW2kJWJ7VzJ7VzRXzkRXzk\x1b\\";

pub(super) fn run(Args { mode, here, .. }: Args) -> Result<()> {
    let console = open_console()?;
    let id = getrandom::u32()
        .map_err(|error| anyhow::anyhow!("select demo document id: {error}"))?
        .max(1);
    write_console_vt(&console, [layout(mode, here, id)])?;
    if !here {
        io::stdin()
            .read_line(&mut String::new())
            .context("read Enter from the test window")?;
    }
    Ok(())
}

fn layout(mode: DemoMode, here: bool, id: u32) -> String {
    let mut text = String::from(if here { "\r\n" } else { "\x1b[2J\x1b[H" });
    text.push_str("laztty test\r\n\r\n");
    if mode != DemoMode::Webview {
        text.push_str("Kitty Graphics (expect red, green, and blue bands)\r\n  ");
        text.push_str(STRIPES);
        text.push_str("\r\n\r\n\r\n\r\n");
    }
    if mode != DemoMode::Kgp {
        text.push_str("WebView2\r\n  ");
        // This demo never opens any connection other than its output stream.
        let header = format!("a=T,i={id},r=8,c=48,C=1,q=2");
        text.extend(apc_frames('O', &header, HTML.as_bytes()));
        text.push_str("\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n");
    }
    if !here {
        text.push_str("Press Enter in the terminal area to close this test window.\r\n");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    #[test]
    fn demo_is_a_quiet_v2_document_and_keeps_its_output_anchor() {
        let here = layout(DemoMode::All, true, 9);
        assert!(here.starts_with("\r\nlaztty test"));
        assert!(!here.contains("\x1b[2J"));
        assert_eq!(
            here.split("\r\n").position(|row| row.contains(STRIPES)),
            Some(4)
        );
        let (before, payload) = here
            .split_once("\x1b_Oa=T,i=9,r=8,c=48,C=1,q=2,m=0;")
            .unwrap();
        assert_eq!(before.split("\r\n").count(), 10);
        let payload = payload.split_once("\x1b\\").unwrap().0;
        assert!(payload.len() <= 4096);
        assert_eq!(STANDARD.decode(payload).unwrap(), HTML.as_bytes());
        let kgp = layout(DemoMode::Kgp, false, 9);
        assert!(kgp.contains(STRIPES));
        assert!(!kgp.contains("WebView2"));
        let webview = layout(DemoMode::Webview, false, 9);
        assert!(!webview.contains(STRIPES));
        assert_eq!(
            webview
                .split("\r\n")
                .position(|row| row.contains("\x1b_Oa=T")),
            Some(3)
        );
    }
}
