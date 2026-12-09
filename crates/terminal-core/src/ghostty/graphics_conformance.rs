use crate::{Frame, Screen, Size};

#[test]
fn virtual_anchor_relative_chain_tracks_scroll_and_delete() {
    let size = Size::new(24, 12).unwrap();
    let mut screen = Screen::new(size).unwrap();
    screen.ghostty.set_cell_size(8, 16);
    screen.ghostty.resize(size).unwrap();

    // One virtual parent and a two-level relative chain. The parent only
    // becomes visible when its image and placement IDs occur in the grid.
    screen.write_output(
        concat!(
            "\x1b_Ga=T,f=32,s=1,v=1,i=17,p=5,U=1,c=1,r=1,q=2;/wAA/w==\x1b\\",
            "\x1b_Ga=t,f=32,s=1,v=1,i=18,q=2;AP8A/w==\x1b\\",
            "\x1b_Ga=t,f=32,s=1,v=1,i=19,q=2;AAD//w==\x1b\\",
            "\x1b_Ga=p,i=18,p=6,P=17,Q=5,H=2,V=1,c=1,r=1,q=2;\x1b\\",
            "\x1b_Ga=p,i=19,p=7,P=18,Q=6,H=-1,V=2,c=1,r=1,q=2;\x1b\\",
        )
        .as_bytes(),
    );
    assert!(screen.frame().images.is_empty());

    screen.write_output(
        concat!(
            "\x1b[5;4H\x1b[38;2;0;0;17m\x1b[58;2;0;0;5m",
            "\u{10eeee}\u{0305}\u{0305}\x1b[0m",
        )
        .as_bytes(),
    );
    let initial = screen.frame();
    assert_eq!(positions(&initial), [(17, 3, 4), (18, 5, 5), (19, 4, 7)]);
    assert_eq!(initial.images.len(), 3);
    let mut geometry = initial
        .images
        .iter()
        .map(|p| (p.image.id, p.offset, p.size))
        .collect::<Vec<_>>();
    geometry.sort_unstable();
    assert_eq!(
        geometry,
        [
            (17, [0, 4], [8, 8]),
            (18, [0, 0], [8, 16]),
            (19, [0, 0], [8, 16])
        ]
    );

    screen.write_output(b"\x1b[12;1H\r\n\r\n");
    assert_eq!(
        positions(&screen.frame()),
        [(17, 3, 2), (18, 5, 3), (19, 4, 5)]
    );

    screen.write_output(b"\x1b_Ga=d,d=i,i=17,p=5,q=2;\x1b\\");
    assert!(screen.frame().images.is_empty());
}

fn positions(frame: &Frame) -> Vec<(u32, i32, i32)> {
    let mut positions = frame
        .images
        .iter()
        .map(|placement| (placement.image.id, placement.col, placement.row))
        .collect::<Vec<_>>();
    positions.sort_unstable();
    positions
}

#[test]
fn compressed_chunks_wait_for_completion_and_respect_quiet_replies() {
    let size = Size::new(24, 12).unwrap();
    let mut screen = Screen::new(size).unwrap();
    screen.ghostty.set_cell_size(8, 16);
    screen.ghostty.resize(size).unwrap();
    let expected = [3, 7, 17, 255, 11, 31, 103, 33, 9, 8, 7, 6, 5, 4, 3, 2];

    // Base64-encoded zlib stream for the 2x2 RGBA sample above. Split the
    // first APC across writes, then move the cursor before the last packet.
    screen.write_output(b"\x1b_Ga=T,f=32,s=2,v=2,i=1,C=1,q=1,o=z,m=1;eJxjZ");
    screen.write_output(b"hf8zy2frsjJ\x1b\\");
    assert!(screen.frame().images.is_empty());
    assert!(screen.take_replies().is_empty());

    screen.write_output(b"\x1b[3;4H\x1b_Gm=0;wc7GysLMBAAWggH5");
    assert!(screen.frame().images.is_empty());
    screen.write_output(b"\x1b");
    screen.write_output(b"\\");
    let frame = screen.frame();
    assert_eq!(positions(&frame), [(1, 3, 2)]);
    assert_eq!(*frame.images[0].image.rgba, expected);
    assert!(screen.take_replies().is_empty());

    screen.write_output(b"\x1b_Ga=p,i=403,q=2;\x1b\\\x1b_Ga=p,i=404,q=1;\x1b\\");
    let replies = screen.take_replies();
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(replies[0].starts_with(b"\x1b_Gi=404;ENOENT:"));
    assert!(replies[0].ends_with(b"\x1b\\"));
}

#[test]
fn composing_into_the_displayed_animation_frame_updates_generation() {
    let size = Size::new(24, 12).unwrap();
    let mut screen = Screen::new(size).unwrap();
    screen.ghostty.set_cell_size(8, 16);
    screen.ghostty.resize(size).unwrap();

    screen.write_output(
        concat!(
            "\x1b_Ga=T,f=32,s=2,v=1,i=7,C=1,q=2;/wAA//8AAP8=\x1b\\",
            "\x1b_Ga=f,f=32,s=2,v=1,i=7,q=2;AAD//wAA//8=\x1b\\",
            "\x1b_Ga=a,i=7,c=2,q=2;\x1b\\",
        )
        .as_bytes(),
    );
    let before = &screen.frame().images[0].image;
    assert_eq!(*before.rgba, [0, 0, 255, 255, 0, 0, 255, 255]);

    screen.write_output(b"\x1b_Ga=c,i=7,r=1,c=2,x=1,w=1,h=1,C=1,q=2;\x1b\\");
    let composed = &screen.frame().images[0].image;
    assert_eq!(*composed.rgba, [0, 0, 255, 255, 255, 0, 0, 255]);
    assert_ne!(before.generation, composed.generation);
    assert_eq!(*before.rgba, [0, 0, 255, 255, 0, 0, 255, 255]);
}
