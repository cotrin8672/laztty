use super::*;
use crate::host::compose::tests::frame;

fn row(frame: &Frame, index: usize) -> &[Cell] {
    let cols = usize::from(frame.cols);
    &frame.cells[index * cols..(index + 1) * cols]
}

fn text(cells: &[Cell]) -> String {
    cells.iter().map(|cell| cell.text.as_str()).collect()
}

#[test]
fn launcher_scroll_uses_the_same_entries_for_digits_and_clicks() {
    let mut palette = CommandPalette::launcher(&Default::default(), &[]);
    let grid = (120, 4);
    palette.move_by(6);
    let mut view = frame(grid.0, grid.1, "underneath");
    palette.draw(&mut view);
    assert_eq!(text(row(&view, 1)), " 1. Split pane left");
    assert_eq!(text(row(&view, 3)), " 3. Split pane up");
    assert_eq!(row(&view, 3)[0].bg, view.default_fg);
    assert!(!row(&view, 3)[0].default_background);
    assert!(row(&view, 3)[119].default_background);
    assert!(view.cursor.is_none() && view.input_position.is_none());
    let expected = Some(Action::SplitPane(Direction::Above));
    assert!(palette.input_char('3', grid) == expected);
    assert!(palette.input_char('4', grid).is_none());
    palette.press(0, 3, grid);
    assert!(palette.release(0, 2, grid) == (false, None));
    palette.press(0, 3, grid);
    assert!(palette.release(0, 3, grid) == (true, expected));
    palette.press(0, 0, grid);
    assert!(palette.release(0, 0, grid) == (false, None));
    assert!(palette.release(120, 0, grid) == (true, None));
}

#[test]
fn popup_keeps_margin_shortcut_and_wide_glyph_boundary() {
    let mut palette = CommandPalette::new(&Default::default());
    palette.entries[0].shortcut = "Ctrl+N".into();
    let mut view = frame(100, 6, "X");
    let lead = 100 + 3;
    view.cells_mut()[lead].text = "界".into();
    view.cells_mut()[lead].wide = true;
    view.cells_mut()[lead + 1].wide_spacer = true;
    palette.draw(&mut view);
    assert_eq!(row(&view, 0)[4].text, "X");
    assert!(row(&view, 1)[3].text.is_empty() && !row(&view, 1)[3].wide);
    assert_eq!(row(&view, 1)[4].text, ">");
    assert_eq!(row(&view, 1)[96].text, "X");
    let first = &row(&view, 2)[4..96];
    assert!(text(first).starts_with("New Window"));
    assert!(text(first).ends_with("Ctrl+N"));
    assert_ne!(first[0].bg, row(&view, 3)[4].bg);
    assert!(!first[91].default_background);
    assert_eq!(view.input_position, Some((6, 1)));
}

#[test]
fn fuzzy_filter_retains_grapheme_suffix_and_empty_row_is_not_an_action() {
    let mut palette = CommandPalette::launcher(&Default::default(), &[]);
    let grid = (20, 3);
    let mut view = frame(grid.0, grid.1, "X");
    palette.type_text("tab");
    palette.draw(&mut view);
    assert!(text(row(&view, 1)).starts_with("    "));
    assert!(!text(row(&view, 1)).starts_with(" 1."));
    while !palette.query.is_empty() {
        palette.backspace();
    }
    palette.type_text("漢字e\u{301}");
    palette.draw(&mut view);
    assert_eq!(text(row(&view, 0)), "Fuzzy matching: 字e\u{301}");
    assert!(row(&view, 0)[16].wide && row(&view, 0)[17].wide_spacer);
    assert_eq!(text(row(&view, 1)), "No matching commands");
    assert_eq!(view.input_position, Some((19, 0)));
    palette.press(0, 1, grid);
    assert!(palette.release(0, 1, grid) == (false, None));
    assert!(matches!(
        view.cursor.map(|c| c.shape),
        Some(CursorShape::Beam)
    ));
}

#[test]
fn empty_and_single_cell_frames_have_no_partial_rows() {
    let palette = CommandPalette::new(&Default::default());
    for (cols, rows) in [(0, 0), (4, 0), (0, 4)] {
        let mut empty = frame(cols, rows, "X");
        palette.draw(&mut empty);
        assert!(empty.cells.is_empty());
    }
    let mut view = frame(1, 1, "X");
    palette.draw(&mut view);
    assert_eq!(view.cells[0].text, ">");
    assert_eq!(view.input_position, Some((0, 0)));
}

#[test]
fn keymap_description_exposes_the_actual_mapping_in_the_palette() {
    let cfg = crate::config::evaluate(
        std::path::Path::new("palette-keys.ts"),
        r#"import { keymap } from "laztty";
        const opts = { desc: "Submit panel" };
        keymap.set("resize", "ab", "X", opts);
        keymap.set("n", "ab", "<CR>", opts);"#,
    )
    .unwrap();
    let palette = CommandPalette::new(&cfg.keymap);
    let mut entries = palette.entries.iter().filter(|e| e.name == "Submit panel");
    for (shortcut, output) in [("ab", "\r"), ("resize: ab", "X")] {
        let entry = entries.next().unwrap();
        assert_eq!(entry.shortcut, shortcut);
        assert!(matches!(&entry.action, Action::SendString(s) if s == output));
    }
    assert!(entries.next().is_none());
}
