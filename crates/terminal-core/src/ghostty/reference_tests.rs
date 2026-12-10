use super::Terminal;
use crate::Size;
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    name: String,
    cols: u16,
    rows: u16,
    stream: String,
    display: Vec<String>,
    cursor: (u16, u16),
}

#[test]
fn common_vt_recordings_match_reference_display_and_cursor() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("../../../../tests/fixtures/vt-reference.json")).unwrap();
    for case in cases {
        let mut terminal = Terminal::new(Size::new(case.cols, case.rows).unwrap()).unwrap();
        terminal.write(case.stream.as_bytes());
        let display: Vec<String> = (0..case.rows)
            .map(|row| {
                let screen_row = terminal.native.history_rows() + u32::from(row);
                let mut line = String::new();
                for col in 0..case.cols {
                    let cell = terminal.native.text_cell(col, screen_row, false).unwrap();
                    if cell.text.is_empty() {
                        line.push(' ');
                    } else {
                        line.push_str(&cell.text);
                    }
                }
                line
            })
            .collect();
        assert_eq!(display, case.display, "{}", case.name);
        assert_eq!(
            terminal.native.cursor_position(),
            case.cursor,
            "{}",
            case.name
        );
    }
}
