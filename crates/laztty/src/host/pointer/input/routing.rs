use super::PointerInput;
use crate::chrome::ChromeHit;
use crate::host::{dividers::SplitDrag, pointer_capture::PointerCapture};
use anyhow::Result;
use laztty_core::MouseButton;
use laztty_session::{PaneId, PanePlacement};
use winit::event::ElementState::{Pressed, Released};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Drag {
    Move,
    Finish,
    Ignore,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Capture {
    Split(SplitDrag, Drag),
    Sidebar(i64, Drag),
    Edge(i64),
    ReleaseChrome,
    Continue,
}

pub(super) fn capture(
    input: PointerInput,
    pointer: &PointerCapture,
    sidebar_grab: impl FnOnce() -> Option<i64>,
) -> Capture {
    let drag = match input {
        PointerInput::Move => Drag::Move,
        PointerInput::Button(Released, MouseButton::Left) => Drag::Finish,
        _ => Drag::Ignore,
    };
    if let Some(split) = pointer.split_drag() {
        return Capture::Split(split, drag);
    }
    if let Some(grab) = pointer.sidebar_drag() {
        return Capture::Sidebar(grab, drag);
    }
    if !pointer.has_terminal_gesture()
        && !matches!(input, PointerInput::Wheel(_))
        && let Some(grab) = sidebar_grab()
    {
        return Capture::Edge(grab);
    }
    if drag == Drag::Finish {
        Capture::ReleaseChrome
    } else {
        Capture::Continue
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Surface {
    Terminal,
    Chrome(ChromeHit),
    Covered,
    WebView,
    Body,
}

pub(super) struct Layers {
    pub hit: Option<ChromeHit>,
    pub covered: bool,
    pub webview_capture: bool,
}

pub(super) fn layers(
    pointer: &PointerCapture,
    hit_test: impl FnOnce() -> Layers,
) -> Option<Layers> {
    (!pointer.has_terminal_gesture()).then(hit_test)
}

// A WebView press can flush a paint or switch panes. Only hit-test the body
// after a miss, keeping the chrome coverage from before dispatch.
pub(super) fn surface(
    input: PointerInput,
    layers: Option<Layers>,
    webview: impl FnOnce() -> Result<bool>,
) -> Result<Surface> {
    let Some(Layers {
        hit,
        covered,
        webview_capture,
    }) = layers
    else {
        return Ok(Surface::Terminal);
    };
    if let Some(hit) = hit {
        return Ok(Surface::Chrome(hit));
    }
    if (!covered || webview_capture) && !matches!(input, PointerInput::Wheel(_)) && webview()? {
        return Ok(Surface::WebView);
    }
    Ok(if covered {
        Surface::Covered
    } else {
        Surface::Body
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Body {
    Split(SplitDrag),
    Activate(PaneId),
    Wheel(PanePlacement, u16, i32),
    Hover(PaneId, (u16, i32)),
    Terminal(Option<(u16, i32)>),
    Outside,
}

pub(super) fn body(
    input: PointerInput,
    split: Option<SplitDrag>,
    pane: impl FnOnce() -> Option<(PanePlacement, (u16, i32))>,
    active: impl FnOnce() -> PaneId,
) -> Body {
    if let Some(split) = split {
        return Body::Split(split);
    }
    let Some((pane, local)) = pane() else {
        return Body::Outside;
    };
    if matches!(input, PointerInput::Button(Pressed, _)) {
        return Body::Activate(pane.id);
    }
    if pane.id == active() {
        return Body::Terminal(Some(local));
    }
    match input {
        PointerInput::Wheel(ticks) => Body::Wheel(pane, local.0, ticks),
        PointerInput::Move => Body::Hover(pane.id, local),
        PointerInput::Button(..) => Body::Terminal(None),
    }
}

#[cfg(test)]
mod tests;
