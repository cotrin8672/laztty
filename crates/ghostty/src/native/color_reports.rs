//! Conformance of the color control sequences that Ghostty answers on the
//! pane's behalf. laztty does not parse these OSCs itself, so these tests pin
//! the bytes a program receives and the interplay with configured defaults.
use super::{NativeEvent, NativeTerminal};
use crate::Rgb;

const FG: Rgb = Rgb {
    r: 0x12,
    g: 0x34,
    b: 0x56,
};
const BG: Rgb = Rgb {
    r: 0xfe,
    g: 0xdc,
    b: 0xba,
};
const RED: Rgb = Rgb {
    r: 0xa1,
    g: 0x02,
    b: 0x03,
};
const GREEN: Rgb = Rgb {
    r: 0x04,
    g: 0xb5,
    b: 0x06,
};

fn palette() -> [Rgb; 256] {
    let mut palette = [Rgb { r: 0, g: 0, b: 0 }; 256];
    palette[1] = RED;
    palette[2] = GREEN;
    palette[255] = Rgb {
        r: 0xee,
        g: 0xee,
        b: 0xee,
    };
    palette
}

fn terminal(cursor: Option<Rgb>) -> NativeTerminal {
    let mut terminal = NativeTerminal::new(20, 4).unwrap();
    terminal.set_colors(&palette(), FG, BG, cursor);
    terminal
}

/// Write `input` and return everything the terminal sent back to the program.
fn replies(terminal: &mut NativeTerminal, input: &[u8]) -> Vec<Vec<u8>> {
    terminal.write(input);
    terminal
        .take_events()
        .into_iter()
        .filter_map(|event| match event {
            NativeEvent::PtyWrite(bytes) => Some(bytes),
            _ => None,
        })
        .collect()
}

fn reply(terminal: &mut NativeTerminal, input: &[u8]) -> String {
    let replies = replies(terminal, input);
    let [reply] = replies.as_slice() else {
        panic!("expected one reply to {input:?}, got {replies:?}");
    };
    String::from_utf8(reply.clone()).unwrap()
}

#[test]
fn palette_query_reports_16_bit_components_with_the_request_terminator() {
    let mut terminal = terminal(None);
    assert_eq!(
        reply(&mut terminal, b"\x1b]4;1;?\x07"),
        "\x1b]4;1;rgb:a1a1/0202/0303\x07"
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]4;1;?\x1b\\"),
        "\x1b]4;1;rgb:a1a1/0202/0303\x1b\\"
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]4;255;?\x07"),
        "\x1b]4;255;rgb:eeee/eeee/eeee\x07"
    );
}

#[test]
fn several_palette_queries_in_one_sequence_answer_in_order_in_one_write() {
    let mut terminal = terminal(None);
    assert_eq!(
        reply(&mut terminal, b"\x1b]4;2;?;1;?\x1b\\"),
        "\x1b]4;2;rgb:0404/b5b5/0606\x1b\\\x1b]4;1;rgb:a1a1/0202/0303\x1b\\"
    );
}

#[test]
fn dynamic_color_queries_report_the_configured_defaults() {
    let mut terminal = terminal(None);
    assert_eq!(
        reply(&mut terminal, b"\x1b]10;?\x07"),
        "\x1b]10;rgb:1212/3434/5656\x07"
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]11;?\x1b\\"),
        "\x1b]11;rgb:fefe/dcdc/baba\x1b\\"
    );
    // Without a cursor color the cursor is drawn in the foreground color.
    assert_eq!(
        reply(&mut terminal, b"\x1b]12;?\x07"),
        "\x1b]12;rgb:1212/3434/5656\x07"
    );
    let mut terminal = self::terminal(Some(GREEN));
    assert_eq!(
        reply(&mut terminal, b"\x1b]12;?\x07"),
        "\x1b]12;rgb:0404/b5b5/0606\x07"
    );
}

#[test]
fn queries_follow_overrides_and_resets_return_to_the_configured_defaults() {
    let mut terminal = terminal(None);
    assert!(replies(&mut terminal, b"\x1b]4;1;#010203\x07\x1b]10;#0a0b0c\x07").is_empty());
    assert!(
        replies(
            &mut terminal,
            b"\x1b]11;rgb:11/22/33\x07\x1b]12;#445566\x07"
        )
        .is_empty()
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]4;1;?\x07"),
        "\x1b]4;1;rgb:0101/0202/0303\x07"
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]10;?\x07"),
        "\x1b]10;rgb:0a0a/0b0b/0c0c\x07"
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]11;?\x07"),
        "\x1b]11;rgb:1111/2222/3333\x07"
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]12;?\x07"),
        "\x1b]12;rgb:4444/5555/6666\x07"
    );

    assert!(
        replies(
            &mut terminal,
            b"\x1b]104;1\x07\x1b]110\x07\x1b]111\x07\x1b]112\x07"
        )
        .is_empty()
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]4;1;?\x07"),
        "\x1b]4;1;rgb:a1a1/0202/0303\x07"
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]10;?\x07"),
        "\x1b]10;rgb:1212/3434/5656\x07"
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]11;?\x07"),
        "\x1b]11;rgb:fefe/dcdc/baba\x07"
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]12;?\x07"),
        "\x1b]12;rgb:1212/3434/5656\x07"
    );
}

#[test]
fn bare_palette_reset_restores_every_overridden_entry() {
    let mut terminal = terminal(None);
    terminal.write(b"\x1b]4;1;#000001;2;#000002\x07\x1b]104\x07");
    assert_eq!(
        reply(&mut terminal, b"\x1b]4;1;?;2;?\x07"),
        "\x1b]4;1;rgb:a1a1/0202/0303\x07\x1b]4;2;rgb:0404/b5b5/0606\x07"
    );
}

#[test]
fn new_configured_defaults_keep_program_overrides() {
    // A config reload or theme switch changes the defaults. A program that set
    // its own colors keeps them until it resets them.
    let mut terminal = terminal(None);
    terminal.write(b"\x1b]4;1;#010203\x07\x1b]11;#112233\x07");
    let mut changed = palette();
    changed[1] = Rgb {
        r: 0x70,
        g: 0x71,
        b: 0x72,
    };
    changed[2] = Rgb {
        r: 0x80,
        g: 0x81,
        b: 0x82,
    };
    let new_bg = Rgb {
        r: 0x90,
        g: 0x91,
        b: 0x92,
    };
    terminal.set_colors(&changed, FG, new_bg, None);
    terminal.take_events();
    assert_eq!(
        reply(&mut terminal, b"\x1b]4;1;?;2;?\x07"),
        "\x1b]4;1;rgb:0101/0202/0303\x07\x1b]4;2;rgb:8080/8181/8282\x07"
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]11;?\x07"),
        "\x1b]11;rgb:1111/2222/3333\x07"
    );
    // The reset now lands on the new defaults.
    terminal.write(b"\x1b]104;1\x07\x1b]111\x07");
    assert_eq!(
        reply(&mut terminal, b"\x1b]4;1;?\x07"),
        "\x1b]4;1;rgb:7070/7171/7272\x07"
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]11;?\x07"),
        "\x1b]11;rgb:9090/9191/9292\x07"
    );
}

#[test]
fn kitty_color_protocol_reports_and_resets_colors() {
    let mut terminal = terminal(None);
    assert_eq!(
        reply(
            &mut terminal,
            b"\x1b]21;foreground=?;background=?;1=?\x1b\\"
        ),
        "\x1b]21;foreground=rgb:12/34/56;background=rgb:fe/dc/ba;1=rgb:a1/02/03\x1b\\"
    );
    terminal.write(b"\x1b]21;background=#112233;2=#445566\x1b\\");
    assert_eq!(
        replies(&mut terminal, b"\x1b]11;?\x07\x1b]4;2;?\x07"),
        [
            b"\x1b]11;rgb:1111/2222/3333\x07".to_vec(),
            b"\x1b]4;2;rgb:4444/5555/6666\x07".to_vec(),
        ]
    );
    terminal.write(b"\x1b]21;background;2\x1b\\");
    assert_eq!(
        reply(&mut terminal, b"\x1b]21;background=?;2=?\x1b\\"),
        "\x1b]21;background=rgb:fe/dc/ba;2=rgb:04/b5/06\x1b\\"
    );
}

#[test]
fn unsupported_color_sequences_send_nothing_and_change_nothing() {
    let mut terminal = terminal(None);
    // Selection (17/19), special (5) and their resets are not implemented.
    assert!(
        replies(
            &mut terminal,
            b"\x1b]17;?\x07\x1b]19;?\x07\x1b]5;0;?\x07\x1b]17;#000000\x07\x1b]117\x07\x1b]105\x07",
        )
        .is_empty()
    );
    assert_eq!(
        reply(&mut terminal, b"\x1b]10;?\x07"),
        "\x1b]10;rgb:1212/3434/5656\x07"
    );
    // Malformed colors leave the previous value in place.
    assert!(replies(&mut terminal, b"\x1b]10;#12345\x07\x1b]4;1;nope\x07").is_empty());
    assert_eq!(
        replies(&mut terminal, b"\x1b]10;?\x07\x1b]4;1;?\x07"),
        [
            b"\x1b]10;rgb:1212/3434/5656\x07".to_vec(),
            b"\x1b]4;1;rgb:a1a1/0202/0303\x07".to_vec(),
        ]
    );
}
