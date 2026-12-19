use super::Terminal;
use std::time::Instant;

impl Terminal {
    pub(crate) fn tick_image_animation(&mut self, now: Instant) -> Option<Instant> {
        if self.hold.is_some() {
            return None;
        }
        self.native.tick_image_animation(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ImageLayer, Screen, Scroll, Size};
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use std::{sync::Arc, time::Duration};

    fn screen() -> Screen {
        let size = Size::new(8, 4).unwrap();
        let mut screen = Screen::new(size).unwrap();
        screen.ghostty.set_cell_size(10, 20);
        screen.ghostty.resize(size).unwrap();
        screen
    }

    fn graphics(screen: &mut Screen, options: &str, pixels: &[u8]) {
        let data = STANDARD.encode(pixels);
        screen.write_output(format!("\x1b_Gq=2,{options};{data}\x1b\\").as_bytes());
    }

    #[test]
    fn fixed_image_tracks_viewport_and_keeps_owned_pixels_after_deletion() {
        let mut screen = screen();
        screen.write_output(b"\x1b[2;3H");
        graphics(
            &mut screen,
            "a=T,i=17,f=24,s=1,v=1,c=1,r=1,C=1,X=2,Y=3,z=-7",
            &[10, 20, 30],
        );
        let frame = screen.frame_for_display(false);
        let [image] = frame.images.as_slice() else {
            panic!("expected a fixed image");
        };
        assert_eq!((image.col, image.row), (2, 1));
        assert_eq!(image.offset, [2, 3]);
        assert_eq!(image.size, [8, 17]);
        assert_eq!(image.layer, ImageLayer::BelowText);
        assert_eq!(image.z, -7);
        assert_eq!(image.source, [0, 0, 1, 1]);
        assert_eq!(&*image.image.rgba, &[10, 20, 30, 255]);
        assert!(frame.next_image_frame.is_none());

        screen.write_output(b"\x1b[3;1H");
        let cursor_moved = screen.frame_for_display(false);
        assert!(Arc::ptr_eq(
            &image.image.rgba,
            &cursor_moved.images[0].image.rgba
        ));

        screen.write_output(b"\x1b[4;1H\r\n");
        let moved = screen.frame_for_display(false);
        assert_eq!(moved.images[0].row, 0);
        assert!(Arc::ptr_eq(&image.image.rgba, &moved.images[0].image.rgba));

        screen.write_output(b"\r\n");
        screen.scroll_fraction = 0.5;
        let preceding = screen.frame_for_display(true);
        assert!(preceding.preceding.is_some());
        assert_eq!(preceding.images[0].row, -1);
        assert!(Arc::ptr_eq(
            &image.image.rgba,
            &preceding.images[0].image.rgba
        ));

        graphics(&mut screen, "a=d,d=I,i=17", &[]);
        assert!(screen.frame_for_display(true).images.is_empty());
        assert_eq!(&*image.image.rgba, &[10, 20, 30, 255]);
    }

    #[test]
    fn different_viewports_reuse_pixels_and_rebuild_geometry() {
        let mut screen = screen();
        graphics(
            &mut screen,
            "a=T,i=7,f=32,s=1,v=1,c=1,r=1,C=1",
            &[10, 20, 30, 255],
        );
        screen.write_output(b"\r\n\r\n\r\n\r\n\r\n");
        graphics(
            &mut screen,
            "a=T,i=8,f=32,s=1,v=1,c=1,r=1,C=1",
            &[40, 50, 60, 255],
        );
        assert!(screen.set_scroll(Scroll::Top));
        let first = screen.frame();
        assert_eq!(first.images.len(), 1);
        let original = &first.images[0];
        assert_eq!(original.image.id, 7);
        assert_eq!(original.size, [10, 20]);

        assert!(screen.set_scroll(Scroll::Bottom));
        let live = screen.frame();
        assert_eq!(live.images.len(), 1);
        assert_eq!(live.images[0].image.id, 8);

        screen.ghostty.set_cell_size(12, 24);
        screen.ghostty.resize(Size::new(8, 4).unwrap()).unwrap();
        assert!(screen.set_scroll(Scroll::Top));
        let history = screen.frame();
        assert_eq!(history.images.len(), 1);
        let resized = &history.images[0];
        assert_eq!(resized.image.id, original.image.id);
        assert_eq!(resized.image.generation, original.image.generation);
        assert_eq!(resized.size, [12, 24]);
        assert_eq!(resized.source, [0, 0, 1, 1]);
        assert_eq!(&*resized.image.rgba, &[10, 20, 30, 255]);
        assert!(Arc::ptr_eq(&original.image.rgba, &resized.image.rgba));

        assert!(screen.set_scroll(Scroll::Bottom));
        let returned = screen.frame();
        assert_eq!(returned.images.len(), 1);
        assert_eq!(returned.images[0].size, [12, 24]);
        assert!(Arc::ptr_eq(
            &live.images[0].image.rgba,
            &returned.images[0].image.rgba
        ));
    }

    #[test]
    fn native_removal_and_screen_switch_release_hidden_pixels() {
        let mut screen = screen();
        let transmit = "a=T,i=7,f=32,s=1,v=1,c=1,r=1,C=1";
        graphics(&mut screen, transmit, &[10, 20, 30, 255]);
        let image = screen.frame().images.pop().unwrap().image;
        let generation = image.generation;
        let deleted = Arc::downgrade(&image.rgba);
        drop(image);
        screen.write_output(b"\r\n\r\n\r\n\r\n\r\n");
        assert!(screen.frame().images.is_empty());
        assert!(deleted.upgrade().is_some());
        graphics(&mut screen, "a=d,d=I,i=7", &[]);
        assert!(screen.frame().images.is_empty());
        assert!(deleted.upgrade().is_none());
        screen.set_scroll(Scroll::Top);
        assert!(screen.frame().images.is_empty());

        screen.set_scroll(Scroll::Bottom);
        graphics(&mut screen, transmit, &[40, 50, 60, 255]);
        let primary = screen.frame().images.pop().unwrap().image;
        assert_eq!(&*primary.rgba, &[40, 50, 60, 255]);
        assert_ne!(primary.generation, generation);
        let hidden_primary = Arc::downgrade(&primary.rgba);
        let primary_generation = primary.generation;
        drop(primary);
        screen.write_output(b"\r\n\r\n\r\n\r\n\r\n");
        assert!(screen.frame().images.is_empty());
        assert!(hidden_primary.upgrade().is_some());

        screen.write_output(b"\x1b[?1049h");
        graphics(&mut screen, transmit, &[70, 80, 90, 255]);
        let alternate = screen.frame().images.pop().unwrap().image;
        assert_eq!(alternate.id, 7);
        assert_ne!(alternate.generation, primary_generation);
        assert_eq!(&*alternate.rgba, &[70, 80, 90, 255]);
        assert!(hidden_primary.upgrade().is_none());

        screen.write_output(b"\x1b[?1049l");
        assert!(screen.set_scroll(Scroll::Delta(5)));
        let restored = screen.frame().images.pop().unwrap().image;
        assert_eq!(restored.generation, primary_generation);
        assert_eq!(&*restored.rgba, &[40, 50, 60, 255]);
    }

    #[test]
    fn dropping_deleted_pixels_needs_no_viewport_capture() {
        let mut screen = screen();
        graphics(&mut screen, "a=T,i=7,f=32,s=1,v=1,C=1", &[7, 0, 0, 255]);
        screen.write_output(b"\r\n");
        graphics(&mut screen, "a=T,i=8,f=32,s=1,v=1,C=1", &[8, 0, 0, 255]);
        let frame = screen.frame();
        let pixels = |id| {
            &frame
                .images
                .iter()
                .find(|p| p.image.id == id)
                .unwrap()
                .image
                .rgba
        };
        let deleted = Arc::downgrade(pixels(7));
        let unchanged = pixels(8).clone();
        drop(frame);

        graphics(&mut screen, "a=d,d=I,i=7", &[]);
        assert!(deleted.upgrade().is_some());
        screen.ghostty.native().trim_stale_render_images();
        assert!(deleted.upgrade().is_none());
        let visible = screen.frame();
        assert_eq!(visible.images.len(), 1);
        assert_eq!(visible.images[0].image.id, 8);
        assert!(Arc::ptr_eq(&visible.images[0].image.rgba, &unchanged));
    }

    #[test]
    fn animation_updates_owned_image_generation_and_deadline() {
        let mut screen = screen();
        let first = [255, 0, 0, 255];
        let second = [0, 0, 255, 100];
        graphics(&mut screen, "a=T,i=2,f=32,s=1,v=1,C=1", &first);
        graphics(&mut screen, "a=f,i=2,f=32,s=1,v=1,z=40", &second);
        graphics(&mut screen, "a=a,i=2,r=1,z=40,s=3", &[]);

        let now = Instant::now();
        let next = screen.ghostty.tick_image_animation(now).unwrap();
        let before = screen.frame();
        assert_eq!(&*before.images[0].image.rgba, &first);
        assert!(next > now);

        screen.write_output(b"\r\n\r\n\r\n\r\n\r\n");
        assert!(screen.frame().images.is_empty());
        let after_deadline = next + Duration::from_millis(1);
        assert!(screen.ghostty.tick_image_animation(after_deadline).unwrap() > after_deadline);
        assert!(screen.frame().images.is_empty());
        assert!(screen.set_scroll(Scroll::Top));
        let after = screen.frame();
        assert_eq!(&*after.images[0].image.rgba, &second);
        assert_ne!(
            before.images[0].image.generation,
            after.images[0].image.generation
        );
        assert_eq!(&*before.images[0].image.rgba, &first);
    }

    #[test]
    fn changing_only_cell_pixels_updates_image_layout() {
        let mut screen = screen();
        graphics(
            &mut screen,
            "a=T,i=7,f=32,s=1,v=1,c=1,r=1,C=1",
            &[1, 2, 3, 4],
        );
        let old = screen.frame();
        assert_eq!(old.images[0].size, [10, 20]);

        screen.ghostty.set_cell_size(12, 24);
        assert!(screen.ghostty.native.cell_size_changed());
        screen.ghostty.resize(Size::new(8, 4).unwrap()).unwrap();
        let new = screen.frame();
        assert_eq!(new.images[0].size, [12, 24]);
        assert!(!screen.ghostty.native.cell_size_changed());
        assert!(Arc::ptr_eq(
            &old.images[0].image.rgba,
            &new.images[0].image.rgba
        ));
    }

    #[test]
    fn synchronized_output_holds_image_pixels_until_release() {
        let mut screen = screen();
        let transmit = "a=T,i=7,f=32,s=1,v=1,C=1";
        graphics(&mut screen, transmit, &[42, 0, 0, 255]);
        let before = screen.frame();
        screen.write_output(b"\x1b[?2026h");
        graphics(&mut screen, transmit, &[0, 42, 0, 255]);

        let held = screen.frame_for_display(false);
        assert!(held.next_image_frame.is_none());
        assert!(Arc::ptr_eq(
            &before.images[0].image.rgba,
            &held.images[0].image.rgba
        ));

        screen.write_output(b"\x1b[?2026l");
        let released = screen.frame();
        assert_eq!(&*released.images[0].image.rgba, &[0, 42, 0, 255]);
        assert_ne!(
            before.images[0].image.generation,
            released.images[0].image.generation
        );
    }
}
