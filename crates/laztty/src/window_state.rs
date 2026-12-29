//! Shared window chrome, motion reset, timer, and pointer-routing helpers.
use crate::{
    chrome::{ChromeHit, WindowChrome},
    host::{motion::SplitTransition, split_motion::SplitFrame},
    input_state::{Blink, take_due},
};
use laztty_render::Renderer;
use laztty_terminal_api::{Modifiers, MouseButton};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::POINT;
use winit::window::{CursorIcon, Window};

pub(crate) fn title_bar_enabled(window: &Window) -> bool {
    !window.is_decorated() && window.fullscreen().is_none()
}

pub(crate) fn reset_minimized_motion(
    chrome: &mut WindowChrome,
    blink: &mut Blink,
    split_transition: &mut Option<SplitTransition>,
    presented_split: &mut Option<SplitFrame>,
    renderer: &mut Renderer,
) {
    chrome.reset();
    blink.stop();
    *split_transition = None;
    *presented_split = None;
    renderer.reset_cursor_animation();
    renderer.place_ui(None);
}

pub(crate) fn apply_setting_change(
    animations_enabled: &mut bool,
    disable_motion: bool,
    split_transition: &mut Option<SplitTransition>,
    renderer: &mut Renderer,
) -> bool {
    *animations_enabled = crate::host::motion::client_animations_enabled(disable_motion);
    renderer.set_ui_reduced_motion(!*animations_enabled);
    if *animations_enabled {
        return true;
    }
    *split_transition = None;
    renderer.reset_cursor_animation();
    false
}

pub(crate) fn chrome_pointer_moved(
    chrome: &mut WindowChrome,
    point: Option<POINT>,
    blocked: bool,
    now: Instant,
) -> bool {
    chrome.pointer_moved(point.filter(|_| !blocked), now)
}

pub(crate) fn chrome_caption_hit(
    window: &Window,
    chrome: &WindowChrome,
    blocked: bool,
    point: POINT,
) -> bool {
    window.fullscreen().is_none()
        && !blocked
        && !chrome.pressing()
        && chrome.caption_contains(point)
}

pub(crate) fn chrome_maximize_hit(
    window: &Window,
    chrome: &WindowChrome,
    blocked: bool,
    point: POINT,
) -> bool {
    window.fullscreen().is_none()
        && !blocked
        && !chrome.pressing()
        && chrome.maximize_contains(point)
}

pub(crate) fn chrome_cursor_icon(hit: Option<ChromeHit>, covered: bool) -> Option<CursorIcon> {
    if let Some(hit) = hit {
        return Some(match hit {
            ChromeHit::Button(_) => CursorIcon::Default,
        });
    }
    covered.then_some(CursorIcon::Default)
}

pub(crate) fn report_mouse_press(
    mouse_reporting: bool,
    report_unmodified_aux: bool,
    mods: Modifiers,
    button: MouseButton,
) -> bool {
    mouse_reporting
        && !mods.shift
        && (report_unmodified_aux || button == MouseButton::Left || mods.ctrl || mods.alt)
}

pub(crate) fn tick_common_timers(
    now: Instant,
    chrome: &mut WindowChrome,
    blink: &mut Blink,
    leader_deadline: &mut Option<Instant>,
    split_transition: &mut Option<SplitTransition>,
    renderer: &mut Renderer,
    cursor_in_client: impl FnOnce() -> Option<POINT>,
) -> bool {
    let ui_due = renderer
        .ui_deadline()
        .is_some_and(|deadline| now >= deadline);
    let state_due = tick_state_timers(
        now,
        chrome,
        blink,
        leader_deadline,
        split_transition.as_mut().map(|motion| &mut motion.deadline),
        |at| renderer.cursor_animation_due(at),
        cursor_in_client,
    );
    ui_due || state_due
}

fn tick_state_timers(
    now: Instant,
    chrome: &mut WindowChrome,
    blink: &mut Blink,
    leader_deadline: &mut Option<Instant>,
    split_deadline: Option<&mut Option<Instant>>,
    cursor_animation_due: impl FnOnce(Instant) -> bool,
    cursor_in_client: impl FnOnce() -> Option<POINT>,
) -> bool {
    let cursor_due = cursor_animation_due(now);
    let split_due = split_deadline.is_some_and(|deadline| take_due(deadline, now));
    let blink_changed = blink.tick(now);
    let leader_expired = take_due(leader_deadline, now);
    let chrome_due = chrome.tick(now, cursor_in_client);
    cursor_due || split_due || blink_changed || leader_expired || chrome_due
}

pub(crate) fn min_common_deadline(
    now: Instant,
    interval: Duration,
    chrome: &WindowChrome,
    blink: &Blink,
    leader_deadline: Option<Instant>,
    split_transition: Option<&SplitTransition>,
    renderer: &Renderer,
) -> Option<Instant> {
    min_state_deadline(
        now,
        interval,
        chrome,
        blink,
        leader_deadline,
        [
            split_transition.and_then(|motion| motion.deadline),
            renderer.cursor_animation_deadline(),
            renderer.ui_deadline(),
        ],
    )
}

fn min_state_deadline(
    now: Instant,
    interval: Duration,
    chrome: &WindowChrome,
    blink: &Blink,
    leader_deadline: Option<Instant>,
    extra_deadlines: [Option<Instant>; 3],
) -> Option<Instant> {
    [
        chrome.deadline(now, interval),
        blink.next_deadline(),
        leader_deadline,
    ]
    .into_iter()
    .chain(extra_deadlines)
    .flatten()
    .min()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chrome::WindowButton;

    #[test]
    fn chrome_cursor_icon_maps_hits_and_covered_overlay() {
        assert_eq!(
            chrome_cursor_icon(Some(ChromeHit::Button(WindowButton::Close)), true),
            Some(CursorIcon::Default)
        );
        assert_eq!(chrome_cursor_icon(None, true), Some(CursorIcon::Default));
        assert_eq!(chrome_cursor_icon(None, false), None);
    }

    #[test]
    fn report_mouse_press_enforces_shift_mode_and_auxiliary_rules() {
        let plain = Modifiers::default();
        let shift = Modifiers {
            shift: true,
            ..plain
        };
        let ctrl = Modifiers {
            ctrl: true,
            ..plain
        };
        let alt = Modifiers { alt: true, ..plain };

        assert!(!report_mouse_press(false, true, plain, MouseButton::Left));
        assert!(!report_mouse_press(true, true, shift, MouseButton::Left));
        assert!(report_mouse_press(true, false, plain, MouseButton::Left));
        assert!(!report_mouse_press(true, false, plain, MouseButton::Right));
        assert!(!report_mouse_press(true, false, plain, MouseButton::Middle));
        assert!(report_mouse_press(true, true, plain, MouseButton::Right));
        assert!(report_mouse_press(true, false, ctrl, MouseButton::Right));
        assert!(report_mouse_press(true, false, alt, MouseButton::Middle));
    }

    #[test]
    fn tick_and_deadline_track_all_timers_without_short_circuiting() {
        let mut chrome = WindowChrome::default();
        let start = Instant::now();
        let mut blink = Blink::default();
        blink.sync(start, Some((0, 0)), 50);
        let mut leader_deadline = Some(start + Duration::from_millis(25));
        let mut split_deadline = Some(start + Duration::from_millis(40));
        let cursor_deadline = Some(start + Duration::from_millis(10));
        let ui_deadline = Some(start + Duration::from_millis(5));
        assert_eq!(
            min_state_deadline(
                start,
                Duration::from_millis(16),
                &chrome,
                &blink,
                leader_deadline,
                [split_deadline, cursor_deadline, ui_deadline],
            ),
            ui_deadline
        );
        let due_at = start + Duration::from_millis(100);
        assert!(tick_state_timers(
            due_at,
            &mut chrome,
            &mut blink,
            &mut leader_deadline,
            Some(&mut split_deadline),
            |_| true,
            || None,
        ));
        assert!(!blink.visible);
        assert_eq!(leader_deadline, None);
        assert_eq!(split_deadline, None);
    }

    fn animated_renderer() -> Renderer {
        use laztty_render::{Color, Spring, UiPlacement, UiPointer, UiState};
        let mut renderer = Renderer::new_offscreen(200, 120, 96, 0.0, 12.0).unwrap();
        renderer.set_ui(Some(UiState::new((), |_, _| {
            let motion = Spring::new(0.2, 0.0);
            laztty_render::col()
                .w(100.0)
                .h(60.0)
                .fill(Color::srgb_u8(20, 30, 40))
                .hover(Color::srgb_u8(120, 160, 220))
                .hover_motion(motion, motion)
        })));
        renderer.place_ui(Some(UiPlacement {
            rect: [0, 0, 200, 120],
            scale: 1.0,
        }));
        assert!(
            renderer
                .ui_pointer(UiPointer::Move { x: 10.0, y: 10.0 })
                .consumed
        );
        renderer
    }

    #[test]
    fn ui_deadline_is_due_at_its_reported_time() {
        let mut renderer = animated_renderer();
        let deadline = renderer.ui_deadline().expect("hover transition animating");
        let mut chrome = WindowChrome::default();
        let mut blink = Blink::default();
        let mut leader_deadline = None;
        let mut split_transition = None;
        assert!(!tick_common_timers(
            deadline - Duration::from_nanos(1),
            &mut chrome,
            &mut blink,
            &mut leader_deadline,
            &mut split_transition,
            &mut renderer,
            || None,
        ));
        assert!(tick_common_timers(
            deadline,
            &mut chrome,
            &mut blink,
            &mut leader_deadline,
            &mut split_transition,
            &mut renderer,
            || None,
        ));
    }

    #[test]
    fn ui_due_still_advances_blink_and_leader_deadlines() {
        let mut renderer = animated_renderer();
        let deadline = renderer.ui_deadline().expect("hover transition animating");
        let start = deadline
            .checked_sub(Duration::from_millis(20))
            .expect("deadline has room before it");
        let mut chrome = WindowChrome::default();
        let mut blink = Blink::default();
        blink.sync(start, Some((1, 2)), 10);
        let mut leader_deadline = Some(start + Duration::from_millis(5));
        let mut split_transition = None;
        assert!(tick_common_timers(
            deadline + Duration::from_millis(1),
            &mut chrome,
            &mut blink,
            &mut leader_deadline,
            &mut split_transition,
            &mut renderer,
            || None,
        ));
        assert!(
            !blink.visible,
            "blink must advance even while the UI deadline is due"
        );
        assert_eq!(
            leader_deadline, None,
            "leader deadline must advance even while the UI deadline is due"
        );
    }
}
