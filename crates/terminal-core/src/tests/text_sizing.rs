use crate::{Screen, Size};

#[test]
fn osc66_advances_the_reported_cursor_after_each_complete_sequence() {
    if !laztty_ghostty::TEXT_SIZING_AVAILABLE {
        return;
    }
    let input = b"\x1b[6n\x1b]66;w=2; \x07\x1b[6n\x1b]66;s=2; \x1b\\\x1b[6n";
    for split in 0..=input.len() {
        let mut screen = Screen::new(Size::new(80, 24).unwrap()).unwrap();
        screen.write_output(&input[..split]);
        screen.write_output(&input[split..]);
        assert_eq!(
            screen.take_replies(),
            [b"\x1b[1;1R", b"\x1b[1;3R", b"\x1b[1;5R"].map(|reply| reply.to_vec()),
            "PTY split at {split}"
        );
    }
}

#[test]
fn osc66_partial_halves_join_and_erasing_one_cell_erases_the_whole_block() {
    if !laztty_ghostty::TEXT_SIZING_AVAILABLE {
        return;
    }
    let mut screen = Screen::new(Size::new(12, 4).unwrap()).unwrap();
    screen.write_output(b"\x1b]66;s=2:w=1:y=0:r=1;A\x07\x1b[2;1H\x1b]66;s=2:w=1:y=1:r=1;A\x1b\\");
    let frame = screen.frame();
    assert_eq!(frame.sized_text.len(), 1);
    assert_eq!(frame.sized_text[0].origin, [0, 0]);
    assert_eq!(frame.sized_text[0].size, [2, 2]);
    assert_eq!(frame.sized_text[0].text, "A");
    assert_eq!(frame.sized_text[0].clips.len(), 2);
    screen.write_output(b"\x1b[2;2H\x1b[X");
    assert!(screen.frame().sized_text.is_empty());
}

#[test]
fn osc66_plain_print_skips_lower_cells_and_overwriting_the_top_releases_them() {
    if !laztty_ghostty::TEXT_SIZING_AVAILABLE {
        return;
    }
    let mut screen = Screen::new(Size::new(12, 4).unwrap()).unwrap();
    screen.write_output(b"\x1b]66;s=2;A\x07\x1b[2;1Habc");
    let frame = screen.frame();
    assert_eq!(frame.sized_text.len(), 1);
    assert_eq!(frame.cells[14].text, "a");
    assert_eq!(frame.cells[16].text, "c");

    screen.write_output(b"\x1b[1;2Hx");
    let frame = screen.frame();
    assert!(frame.sized_text.is_empty());
    assert_eq!(frame.cells[1].text, "x");
    assert_eq!(frame.cells[14].text, "a");
}

#[test]
fn osc66_bad_part_preserves_existing_text_and_cursor() {
    if !laztty_ghostty::TEXT_SIZING_AVAILABLE {
        return;
    }
    let mut screen = Screen::new(Size::new(12, 4).unwrap()).unwrap();
    screen.write_output(b"Q\r\x1b]66;s=2:w=1:y=2:r=1;A\x07\x1b[6n");
    let frame = screen.frame();
    assert!(frame.sized_text.is_empty());
    assert_eq!(frame.cells[0].text, "Q");
    assert_eq!(screen.take_replies(), [b"\x1b[1;1R".to_vec()]);
}

#[test]
fn osc66_natural_width_preserves_graphemes_and_fractional_alignment() {
    if !laztty_ghostty::TEXT_SIZING_AVAILABLE {
        return;
    }
    let mut screen = Screen::new(Size::new(12, 5).unwrap()).unwrap();
    screen.write_output("\x1b]66;s=2:n=2:d=3:v=1:h=2;e\u{301}界\x07\x1b[6n".as_bytes());

    let frame = screen.frame();
    let [accent, wide] = frame.sized_text.as_slice() else {
        panic!("{:?}", frame.sized_text)
    };
    assert_eq!(
        (accent.origin, accent.size, accent.text.as_str()),
        ([0, 0], [2, 2], "e\u{301}")
    );
    assert_eq!(
        (wide.origin, wide.size, wide.text.as_str()),
        ([2, 0], [4, 2], "界")
    );
    assert_eq!(wide.fraction, [2, 3]);
    assert_eq!(wide.align, [2, 1]);
    assert_eq!(screen.take_replies(), [b"\x1b[1;7R".to_vec()]);
}

#[test]
fn osc66_resize_preserves_block_geometry_and_scrolling_clips_its_origin() {
    if !laztty_ghostty::TEXT_SIZING_AVAILABLE {
        return;
    }
    let mut screen = Screen::new(Size::new(12, 5).unwrap()).unwrap();
    screen.write_output(b"\x1b[2;3H\x1b]66;s=3:w=2;ABC\x07");
    screen.ghostty.resize(Size::new(10, 5).unwrap()).unwrap();
    let frame = screen.frame();
    assert_eq!(frame.sized_text.len(), 1);
    let block = &frame.sized_text[0];
    assert_eq!(
        (block.origin, block.size, block.text.as_str()),
        ([2, 1], [6, 3], "ABC")
    );
    assert_eq!(block.clips.len(), 3);

    screen.write_output(b"\x1b[5;1H\r\n\r\n");
    let frame = screen.frame();
    assert_eq!(frame.sized_text.len(), 1);
    assert_eq!(frame.sized_text[0].origin, [2, -1]);
    assert_eq!(frame.sized_text[0].clips[0].offset, [0, 1]);
    assert_eq!(frame.sized_text[0].clips.len(), 2);

    screen.ghostty.scroll(crate::Scroll::Top);
    let frame = screen.frame();
    assert_eq!(frame.sized_text.len(), 1);
    assert_eq!(frame.sized_text[0].origin, [2, 1]);
    assert_eq!(frame.sized_text[0].clips.len(), 3);
}

#[test]
fn osc66_row_and_column_edits_keep_whole_blocks_together() {
    if !laztty_ghostty::TEXT_SIZING_AVAILABLE {
        return;
    }
    let mut screen = Screen::new(Size::new(12, 5).unwrap()).unwrap();
    screen.write_output(b"\x1b[2;3H\x1b]66;s=2;A\x07\x1b[2;1H\x1b[L");
    assert_eq!(screen.frame().sized_text[0].origin, [2, 2]);
    screen.write_output(b"\x1b[4;1H\x1b[P");
    assert!(screen.frame().sized_text.is_empty());

    screen.write_output(b"\x1b[5;3H\x1b]66;w=2;BC\x07\x1b[5;1H\x1b[2@");
    assert_eq!(screen.frame().sized_text[0].origin, [4, 4]);
    screen.write_output(b"\x1b[5;6H\x1b[P");
    assert!(screen.frame().sized_text.is_empty());
}

#[test]
fn osc66_narrowing_preserves_ordinary_text_when_a_block_is_cut() {
    if !laztty_ghostty::TEXT_SIZING_AVAILABLE {
        return;
    }
    let mut screen = Screen::new(Size::new(12, 5).unwrap()).unwrap();
    screen.write_output(b"\x1b[2;7H\x1b]66;s=2:w=2;AB\x07XY");
    screen.ghostty.resize(Size::new(8, 5).unwrap()).unwrap();
    let frame = screen.frame();
    assert!(frame.sized_text.is_empty());
    let xy: String = frame.cells.iter().map(|cell| cell.text.as_str()).collect();
    assert_eq!(xy, "XY");
}

#[test]
fn osc66_grows_storage_and_keeps_the_text_in_history_across_pages() {
    if !laztty_ghostty::TEXT_SIZING_AVAILABLE {
        return;
    }
    let mut screen = Screen::new(Size::new(80, 6).unwrap()).unwrap();
    let payload = "AB".repeat(2_048);
    screen.write_output(format!("\x1b]66;s=2:w=2;{payload}\x07\x1b[3;1H").as_bytes());
    assert_eq!(screen.frame().sized_text[0].text, payload);
    screen.write_output("history\r\n".repeat(1_500).as_bytes());
    assert!(screen.frame().sized_text.is_empty());

    screen.ghostty.resize(Size::new(72, 6).unwrap()).unwrap();
    screen.ghostty.scroll(crate::Scroll::Top);
    let frame = screen.frame();
    let [block] = frame.sized_text.as_slice() else {
        panic!("sized block lost in history")
    };
    assert_eq!(block.text, payload);
    assert_eq!(block.size, [4, 2]);
}
