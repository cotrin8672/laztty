//! Media retained by one sidebar, including the clock for live Rune canvases.
use rune::{Image, ImageCache, ImageLimits, LottieControl, OwnedIcon};
use rune_vector::LottieAnimation;
use std::{
    cell::{Cell, OnceCell, RefCell},
    rc::Rc,
    sync::Arc,
};

#[derive(Clone, Default)]
pub struct UiMedia(Rc<Media>);

#[derive(Default)]
struct Media {
    scale: Cell<f32>,
    reduced_motion: Cell<bool>,
    cache: OnceCell<ImageCache>,
    images: RefCell<Vec<Image>>,
    icons: RefCell<Vec<(String, OwnedIcon)>>,
    players: RefCell<Vec<Player>>,
    next: Cell<usize>,
}

struct Player {
    source: String,
    control: LottieControl,
}

impl UiMedia {
    pub fn reduced_motion(&self) -> bool {
        self.0.reduced_motion.get()
    }

    pub(crate) fn set_reduced_motion(&self, reduced: bool) {
        self.0.reduced_motion.set(reduced);
    }

    pub fn discard_frame(&self) {
        self.0.images.borrow_mut().clear();
        self.0.next.set(0);
        self.0.players.borrow_mut().clear();
    }

    pub(crate) fn begin(&self, scale: f32) {
        self.0.scale.set(scale);
        self.0.images.borrow_mut().clear();
        self.0.next.set(0);
    }

    pub(crate) fn finish(&self) {
        self.0.players.borrow_mut().truncate(self.0.next.get());
    }

    pub fn icon(&self, src: &str) -> Result<OwnedIcon, String> {
        let mut icons = self.0.icons.borrow_mut();
        if let Some((_, icon)) = icons.iter().find(|(s, _)| s == src) {
            return Ok(icon.clone());
        }
        let icon = OwnedIcon::from_restricted_svg("sidebar", src).map_err(|e| e.to_string())?;
        if icons.len() >= 128 {
            icons.remove(0);
        }
        icons.push((src.to_owned(), icon.clone()));
        Ok(icon)
    }

    pub fn image(&self, bytes: Arc<[u8]>, svg_size: Option<f32>) -> Result<Image, String> {
        let cache = self.0.cache.get_or_init(|| {
            ImageCache::new(Arc::new(|| {})).with_default_limits(
                ImageLimits::new()
                    .with_max_side(4096)
                    .with_max_pixels(4_194_304)
                    .with_max_alloc(32 << 20)
                    .with_first_frame_only(true),
            )
        });
        let image = match svg_size {
            Some(size) => cache.svg(bytes, size, self.0.scale.get().max(1.0)),
            None => cache.load(bytes),
        };
        if let Some(err) = image.error() {
            return Err(err.to_string());
        }
        if !image.is_ready() {
            self.0.images.borrow_mut().push(image.clone());
        }
        Ok(image)
    }

    pub fn player(&self, src: &str) -> Result<LottieControl, String> {
        let mut players = self.0.players.borrow_mut();
        let index = self.0.next.get();
        if let Some(i) = players[index..].iter().position(|p| p.source == src) {
            players.swap(index, index + i);
        } else {
            let animation = LottieAnimation::from_json_str(src).map_err(|err| err.to_string())?;
            players.insert(
                index,
                Player {
                    source: src.to_owned(),
                    control: LottieControl::new(animation),
                },
            );
        }
        self.0.next.set(index + 1);
        Ok(players[index].control.clone())
    }

    pub(crate) fn step(&self, now: f64) -> bool {
        for player in self.0.players.borrow().iter() {
            player.control.step(now, self.reduced_motion(), true);
        }
        let mut images = self.0.images.borrow_mut();
        let before = images.len();
        images.retain(|i| !i.is_ready() && i.error().is_none());
        images.len() != before
    }

    pub(crate) fn active(&self) -> bool {
        !self.0.images.borrow().is_empty()
            || !self.reduced_motion()
                && self
                    .0
                    .players
                    .borrow()
                    .iter()
                    .any(|p| p.control.is_playing() && !p.control.is_completed())
    }
}
