//! One-shot GPU cleanup on CEF's UI thread. Hidden documents remain in PAGES.
use super::{EXIT, LIVE, PAGES, page::Page};
use cef::*;
use laztty_webview_protocol::Size;
use std::cell::RefCell;

const IDLE_MS: i64 = 3000;
const DRAW_MS: i64 = 350;

// Both callbacks must belong to the current idle period, even if another
// document opened and closed before the original deadline.
#[derive(Default)]
struct Idle<T> {
    generation: u64,
    waiting_for_close: bool,
    page: Option<T>,
}

impl<T> Idle<T> {
    fn reset(&mut self) -> Option<T> {
        self.generation = self.generation.wrapping_add(1);
        self.waiting_for_close = false;
        self.page.take()
    }

    fn ready(&mut self, live: usize) -> bool {
        self.waiting_for_close = live != 0;
        !self.waiting_for_close
    }

    fn resume(&mut self) -> Option<u64> {
        std::mem::take(&mut self.waiting_for_close).then_some(self.generation)
    }
}

thread_local! {
    static IDLE: RefCell<Idle<Page>> = const { RefCell::new(Idle { generation: 0, waiting_for_close: false, page: None }) };
}

pub(super) fn cancel() {
    if let Some(page) = IDLE.with_borrow_mut(Idle::reset) {
        page.close();
    }
}

pub(super) fn schedule() {
    cancel();
    let generation = IDLE.with_borrow(|idle| idle.generation);
    post_delayed_task(
        ThreadId::UI,
        Some(&mut Cleanup::new(generation, false)),
        IDLE_MS,
    );
}

// A slow renderer may still be closing at the deadline. Resume once,
// outside OnBeforeClose, rather than polling or losing this cleanup.
pub(super) fn last_browser_closed() {
    if let Some(generation) = IDLE.with_borrow_mut(Idle::resume) {
        post_task(ThreadId::UI, Some(&mut Cleanup::new(generation, false)));
    }
}

wrap_task! {
    struct Cleanup { generation: u64, finish: bool, }
    impl Task {
        fn execute(&self) {
            if IDLE.with_borrow(|idle| idle.generation) != self.generation { return }
            if EXIT.get() || !PAGES.with_borrow(|pages| pages.is_empty()) {
                cancel();
            } else if self.finish {
                if let Some(page) = IDLE.with_borrow_mut(Idle::reset) {
                    page.release_memory();
                    page.close();
                }
            } else if IDLE.with_borrow_mut(|idle| idle.ready(LIVE.get())) {
                start(self.generation);
            }
        }
    }
}

fn start(generation: u64) {
    // A tiny off-screen draw lets Chromium retire resources from the previous
    // frames. No document ID, replies, or shared handles cross the pipe.
    let Ok(page) = Page::new(
        None,
        Size {
            width: 16,
            height: 16,
        },
        b"<body style='background:blue'>".to_vec(),
        false,
        true,
    ) else {
        return;
    };
    LIVE.set(LIVE.get() + 1);
    if IDLE.with_borrow(|idle| idle.generation) != generation {
        page.close();
        return;
    }
    IDLE.with_borrow_mut(|idle| idle.page = Some(page));
    if post_delayed_task(
        ThreadId::UI,
        Some(&mut Cleanup::new(generation, true)),
        DRAW_MS,
    ) == 0
    {
        cancel();
    }
}

#[test]
fn reopening_invalidates_both_deadlines() {
    let mut idle = Idle::<u64>::default();
    let pending = idle.generation;
    assert_eq!(idle.reset(), None);
    assert_ne!(idle.generation, pending);
    let drawing = idle.generation;
    idle.page = Some(1);
    assert_eq!(idle.reset(), Some(1));
    idle.page = Some(2);
    assert_ne!(idle.generation, drawing);
    assert_eq!(idle.reset(), Some(2));
}

#[test]
fn delayed_browser_close_resumes_once_unless_cancelled() {
    let mut idle = Idle::<u64>::default();
    assert!(!idle.ready(1));
    assert_eq!(idle.resume(), Some(idle.generation));
    assert_eq!(idle.resume(), None);
    assert!(idle.ready(0));
    assert_eq!(idle.resume(), None);
    assert!(!idle.ready(2));
    idle.reset();
    assert_eq!(idle.resume(), None);
}
