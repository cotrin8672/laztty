use super::{
    Host, ShortcutState, Wake,
    pointer::PointerInput,
    split_motion::{PanePixels, SplitFrame},
};
use crate::{
    config::Action,
    watch::PathWatcher,
    webview::{FocusEvent, Page, Placement, WebView},
};
use anyhow::Result;
use laztty_core::{InlineAnchor, Modifiers, MouseButton, WebviewPlacement};
use laztty_render::GridPlacement;
use laztty_session::{PaneId, PanePlacement, PaneRect};
use laztty_surface::CellSize;
use std::rc::Rc;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_CONTROL as CTRL_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_LEFT_BUTTON as LEFT_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_MIDDLE_BUTTON as MIDDLE_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_RIGHT_BUTTON as RIGHT_MASK,
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_SHIFT as SHIFT_MASK,
};
use windows::Win32::Foundation::RECT;
use windows_sys::Win32::{
    Foundation::POINT,
    UI::{
        Controls::WM_MOUSELEAVE,
        Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus},
        WindowsAndMessaging::{
            IsChild, WHEEL_DELTA, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
            WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
        },
    },
};
use winit::{
    event::{ElementState, MouseScrollDelta},
    window::CursorIcon,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WebViewTarget {
    Configured,
    Form,
    Socket(Rc<str>),
}

pub(super) struct PaneWebView {
    pub(super) owner: PaneId,
    pub(super) interactive: bool,
    assets: Option<PathWatcher>,
    pub(super) view: Option<WebView>,
    buttons: u32,
}

impl PaneWebView {
    pub(super) fn new(owner: PaneId) -> Self {
        Self {
            owner,
            interactive: true,
            assets: None,
            view: None,
            buttons: 0,
        }
    }

    fn cancel_buttons(&mut self) -> Result<()> {
        let mut buttons = std::mem::take(&mut self.buttons);
        if let Some(view) = &self.view {
            for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                let (mask, _, up) = button_message(button);
                if buttons & mask != 0 {
                    buttons &= !mask;
                    // End the drag outside the viewport to avoid a click on capture loss.
                    view.mouse(up, buttons, 0, -1, -1)?;
                }
            }
        }
        Ok(())
    }
}

pub(super) struct WebViewCells {
    target: WebViewTarget,
    owner: PaneId,
    origin: (i32, i32),
    displacement: u32,
    size: CellSize,
}

impl WebViewCells {
    fn placement(
        &self,
        rect: PaneRect,
        split: Option<&SplitFrame>,
        body: GridPlacement,
        cell_size: (u32, u32),
        overlay_top: u32,
    ) -> Option<Placement> {
        let pane = PanePlacement {
            id: self.owner,
            rect,
        };
        let pixels = PanePixels::displayed(split, pane, body, cell_size);
        placement(
            self.origin,
            self.size,
            cell_size,
            GridPlacement {
                origin: pixels.origin,
                ..body
            },
            pixels.clip?,
            self.displacement,
            overlay_top,
        )
    }
}

impl Host {
    fn pane_webview(&self, target: &WebViewTarget) -> Option<&PaneWebView> {
        match target {
            WebViewTarget::Configured => self.webview.as_ref(),
            WebViewTarget::Form => self.cli_form.as_ref().map(|form| &form.pane),
            WebViewTarget::Socket(id) => {
                self.socket_webviews.instances.get(id).map(|web| &web.pane)
            }
        }
    }

    fn pane_webview_mut(&mut self, target: &WebViewTarget) -> Option<&mut PaneWebView> {
        match target {
            WebViewTarget::Configured => self.webview.as_mut(),
            WebViewTarget::Form => self.cli_form.as_mut().map(|form| &mut form.pane),
            WebViewTarget::Socket(id) => self
                .socket_webviews
                .instances
                .get_mut(id)
                .map(|web| &mut web.pane),
        }
    }

    pub(super) fn webview_for(&self, target: &WebViewTarget) -> Option<&WebView> {
        self.pane_webview(target)?.view.as_ref()
    }

    pub(super) fn configure_webview(&mut self) {
        self.forget_webview(&WebViewTarget::Configured);
        self.webview = None;
        self.webview_error = None;
        self.web_assets_deadline = None;
        let Some(config) = &self.options.webview else {
            return;
        };
        let proxy = self.output_proxy.clone();
        let assets = PathWatcher::web_assets(&config.html, move || {
            let _ = proxy.send_event(Wake::WebAssetsChanged);
        })
        .map_err(|error| eprintln!("laztty: watch WebView2 assets: {error:#}"))
        .ok();
        self.webview = Some(PaneWebView {
            assets,
            ..PaneWebView::new(self.session.active_id())
        });
        self.load_webview();
    }

    pub(super) fn reload_webview(&mut self) {
        if let Some(watcher) = self.webview.as_mut().and_then(|web| web.assets.as_mut())
            && let Err(error) = watcher.refresh()
        {
            eprintln!("laztty: watch WebView2 assets: {error:#}");
        }
        self.load_webview();
    }

    fn load_webview(&mut self) {
        let (Some(web), Some(config)) = (&mut self.webview, &self.options.webview) else {
            return;
        };
        let result = (|| -> Result<()> {
            if let Some(view) = &mut web.view {
                return view.reload();
            }
            let page = Page::new(&config.html)?;
            let overlay = self.renderer.add_composition_overlay()?;
            let proxy = self.output_proxy.clone();
            let view = WebView::start(self.hwnd, overlay, page, move || {
                let _ = proxy.send_event(Wake::WebView);
            })?;
            ShortcutState::bind_webview(&self.shortcuts, &view);
            web.view = Some(view);
            Ok(())
        })();
        if let Err(error) = result {
            self.webview_failed(&WebViewTarget::Configured, error);
            return;
        }
        if self.webview_error.take().is_some() {
            self.invalidate();
        }
        self.place_webview((self.size.0, self.size.1));
    }

    fn socket_controllers(&self) -> impl Iterator<Item = WebViewTarget> + '_ {
        self.socket_webviews
            .instances
            .iter()
            .filter(|(_, web)| web.pane.view.is_some())
            .map(|(id, _)| WebViewTarget::Socket(id.clone()))
    }

    pub(super) fn poll_webview(&mut self) -> Result<()> {
        self.poll_webview_target(&WebViewTarget::Form)?;
        let targets: Vec<_> = std::iter::once(WebViewTarget::Configured)
            .chain(self.socket_controllers())
            .collect();
        for target in targets {
            if self.exit {
                return Ok(());
            }
            self.poll_webview_target(&target)?;
        }
        if !self.exit {
            self.apply_socket_focus();
        }
        Ok(())
    }

    fn poll_webview_target(&mut self, target: &WebViewTarget) -> Result<()> {
        let Some(view) = self
            .pane_webview_mut(target)
            .and_then(|web| web.view.as_mut())
        else {
            return Ok(());
        };
        let placement = view.placement();
        let events = match view.poll() {
            Ok(events) => events,
            Err(error) => {
                self.webview_failed(target, error);
                return Ok(());
            }
        };
        let submission = match target {
            WebViewTarget::Form => view.pop_submission(),
            _ => None,
        };
        let shortcuts = view.take_shortcuts();
        if placement != view.placement() {
            self.invalidate();
        }
        self.update_webview_focus(target, events);
        if let WebViewTarget::Socket(id) = target {
            self.poll_socket_page(id);
        }
        self.run_webview_shortcuts(target, shortcuts)?;
        if let Some(result) = submission {
            self.submit_cli_form(result);
        }
        Ok(())
    }

    fn run_webview_shortcuts(
        &mut self,
        target: &WebViewTarget,
        shortcuts: Vec<(Action, u16, bool)>,
    ) -> Result<()> {
        let changed = !shortcuts.is_empty();
        for (action, _, _) in shortcuts {
            // An earlier shortcut in this batch can change the focus target.
            if self.exit || !self.webview_accepts_keyboard(target) {
                break;
            }
            self.perform(action)?;
        }
        if changed {
            self.refresh_webview_shortcuts();
        }
        Ok(())
    }

    pub(super) fn refresh_webview_shortcuts(&self) {
        let keys = self.shortcuts.borrow().printable_shortcuts();
        for target in &self.webview_order {
            if let Some(view) = self.webview_for(target) {
                view.set_modal_shortcuts(&keys);
            }
        }
    }

    fn update_webview_focus(&mut self, target: &WebViewTarget, events: Vec<FocusEvent>) {
        for event in events {
            match event {
                FocusEvent::GotFocus
                    if self.webview_focus.is_none()
                        && self.webview_focused()
                        && self
                            .webview_for(target)
                            .is_some_and(WebView::has_native_focus) =>
                {
                    if self.pane_webview(target).is_some_and(|web| web.interactive)
                        && self
                            .webview_for(target)
                            .and_then(WebView::placement)
                            .is_some()
                    {
                        self.set_webview_focus_target(Some(target));
                        self.notify_socket_focus(target, true);
                    } else {
                        self.restore_terminal_focus();
                    }
                }
                FocusEvent::LostFocus
                    if self.webview_focus.as_ref() == Some(target)
                        && unsafe { GetFocus() } == self.hwnd =>
                {
                    self.restore_terminal_focus();
                }
                FocusEvent::MoveFocusRequested if self.webview_focus.as_ref() == Some(target) => {
                    self.restore_terminal_focus();
                }
                _ => (),
            }
        }
    }

    pub(super) fn webview_parent_moved(&mut self) {
        let targets: Vec<_> = [WebViewTarget::Configured, WebViewTarget::Form]
            .into_iter()
            .chain(self.socket_controllers())
            .collect();
        for target in targets {
            if let Some(view) = self.webview_for(&target)
                && let Err(error) = view.parent_moved()
            {
                self.webview_failed(&target, error);
            }
        }
    }

    pub(super) fn place_webview(&mut self, client: (u32, u32)) {
        // The next paint stages the terminal and its HWND-backed overlays in
        // one composition transaction, including the last frame of a split.
        if self.split_transition.is_some() && client.0 > 0 && client.1 > 0 {
            self.invalidate();
            return;
        }
        let mut cells = Vec::new();
        for pane in self.session.visible() {
            let Some(session) = self.session.session(pane.id) else {
                continue;
            };
            let displacement = self.scroll_pixels(pane.id);
            let anchors = session.webview_placements_with_overscan(displacement != 0);
            let form_anchor = self
                .cli_form
                .as_ref()
                .filter(|form| form.pane.owner == pane.id)
                .and_then(|_| self.form_anchor());
            self.append_webview_cells(pane.id, &anchors, form_anchor, displacement, &mut cells);
        }
        self.place_webview_in_cells(client, cells, None);
        self.invalidate();
    }

    pub(super) fn append_webview_cells(
        &self,
        pane: PaneId,
        anchors: &[WebviewPlacement],
        form_anchor: Option<InlineAnchor>,
        displacement: u32,
        cells: &mut Vec<WebViewCells>,
    ) {
        for anchor in anchors {
            if let Some((id, web)) = self
                .socket_webviews
                .instances
                .get_key_value(anchor.id.as_str())
                && web.pane.owner == pane
            {
                cells.push(WebViewCells {
                    target: WebViewTarget::Socket(id.clone()),
                    owner: pane,
                    origin: (i32::from(anchor.col), anchor.row),
                    displacement,
                    size: CellSize {
                        rows: anchor.rows,
                        cols: anchor.cols,
                    },
                });
            }
        }
        if let Some(form) = self
            .cli_form
            .as_ref()
            .filter(|form| form.pane.owner == pane)
            && form.pane.view.is_some()
            && let Some(InlineAnchor::Positioned { row, col }) = form_anchor
        {
            cells.push(WebViewCells {
                target: WebViewTarget::Form,
                owner: pane,
                origin: (i32::from(col), row),
                displacement,
                size: form.size,
            });
        }
    }

    pub(super) fn place_webview_in_cells(
        &mut self,
        client: (u32, u32),
        mut cells: Vec<WebViewCells>,
        split: Option<&SplitFrame>,
    ) {
        if self
            .webview
            .as_ref()
            .is_some_and(|web| self.session.session(web.owner).is_none())
        {
            self.forget_webview(&WebViewTarget::Configured);
            self.webview = None;
            self.webview_error = None;
            self.web_assets_deadline = None;
        }
        if self.window.is_minimized() == Some(true)
            || self.command_palette.is_some()
            || self.search.is_some()
            || self.copy_mode
        {
            cells.clear();
        } else if let (Some(web), Some(config), None) =
            (&self.webview, &self.options.webview, &self.config_error)
            && web.view.is_some()
        {
            cells.push(WebViewCells {
                target: WebViewTarget::Configured,
                owner: web.owner,
                origin: (i32::from(config.column), i32::from(config.row)),
                displacement: 0,
                size: CellSize {
                    rows: config.rows.get(),
                    cols: config.columns.get(),
                },
            });
        }
        if let Some(index) = cells
            .iter()
            .position(|cells| cells.target == WebViewTarget::Form)
        {
            let form = cells.remove(index);
            cells.push(form);
        }
        let body = self.body_grid(client);
        let cell_size = self.renderer.cell_size();
        let overlay_top = self.renderer.chrome_aperture_top();
        let placements: Vec<_> = cells
            .into_iter()
            .filter_map(|cells| {
                let rect = cells.placement(
                    self.session.visible_rect(cells.owner)?,
                    split,
                    body,
                    cell_size,
                    overlay_top,
                )?;
                Some((cells.target, cells.owner, rect))
            })
            .collect();

        for target in self.webview_order.clone() {
            if !placements.iter().any(|(visible, _, _)| *visible == target) {
                self.clear_webview_focus(&target);
                self.clear_webview_pointer(&target);
                if let Err(error) = self.place_webview_target(&target, None) {
                    self.webview_failed(&target, error);
                }
            }
        }
        let mut order = Vec::with_capacity(placements.len());
        for (target, owner, rect) in placements {
            if let WebViewTarget::Socket(id) = &target {
                if let Err(error) = self.start_socket_webview(id) {
                    self.webview_failed(&target, error);
                    continue;
                }
                // A captured press follows its pane through every displayed
                // split frame, including the last step to the settled bounds.
                let pane_moving = split
                    .or(self.presented_split.as_ref())
                    .is_some_and(|frame| frame.pane(owner).is_some());
                if !(pane_moving && self.webview_capture.as_ref() == Some(&target))
                    && self.webview_for(&target).and_then(WebView::placement) != Some(rect)
                {
                    self.clear_webview_pointer(&target);
                }
            }
            if let Err(error) = self.place_webview_target(&target, Some(rect)) {
                self.webview_failed(&target, error);
            } else if self.webview_for(&target).is_some() {
                order.push(target);
            }
        }
        self.set_webview_order(order);
        self.update_socket_compositing();
        if self.window.is_minimized() == Some(true) {
            match self.renderer.commit_composition() {
                Ok(()) => self.publish_webview_hits(),
                Err(error) => eprintln!("laztty: hide WebView2 visuals: {error}"),
            }
        }
    }

    fn place_webview_target(
        &mut self,
        target: &WebViewTarget,
        rect: Option<Placement>,
    ) -> Result<()> {
        if let Some(view) = self
            .pane_webview_mut(target)
            .and_then(|web| web.view.as_mut())
        {
            view.place(rect)?;
        }
        Ok(())
    }

    fn set_webview_order(&mut self, order: Vec<WebViewTarget>) {
        if self.webview_order == order {
            return;
        }
        let mut ordered = Vec::with_capacity(order.len());
        for target in order {
            if let Some((view, sibling)) = self
                .webview_for(&target)
                .zip(ordered.last().and_then(|below| self.webview_for(below)))
                && let Err(error) = view.place_above(sibling)
            {
                self.webview_failed(&target, error);
                continue;
            }
            ordered.push(target);
        }
        self.webview_order = ordered;
    }

    pub(super) fn webview_focused(&self) -> bool {
        unsafe {
            let focus = GetFocus();
            focus != self.hwnd
                && (IsChild(self.hwnd, focus) != 0
                    || (self.webview_focus.is_some() && GetActiveWindow() == self.hwnd))
        }
    }

    pub(super) fn webview_accepts_keyboard(&self, target: &WebViewTarget) -> bool {
        self.webview_focus.as_ref() == Some(target)
            && self.webview_focused()
            && self
                .webview_for(target)
                .is_some_and(|view| view.has_native_focus() && view.placement().is_some())
    }

    fn set_webview_focus_target(&mut self, target: Option<&WebViewTarget>) {
        if self.webview_focus.as_ref() == target {
            return;
        }
        if let Some(previous) = self.webview_focus.take()
            && let Some(view) = self.webview_for(&previous)
        {
            self.shortcuts.borrow_mut().leader_deadline = None;
            view.set_input_focus(false);
        }
        self.webview_focus = target.cloned();
        if let Some(view) = target.and_then(|target| self.webview_for(target)) {
            view.set_input_focus(true);
        }
    }

    pub(super) fn restore_terminal_focus(&mut self) {
        let previous = self.webview_focus.clone();
        let pending = self
            .socket_webviews
            .requested_focus
            .take()
            .and_then(|mount| {
                self.socket_webviews
                    .mounts
                    .get(&mount)
                    .cloned()
                    .map(WebViewTarget::Socket)
            });
        self.restore_terminal_focus_native();
        if let Some(target) = previous.or(pending) {
            self.notify_socket_focus(&target, false);
        }
    }

    pub(super) fn restore_terminal_focus_native(&mut self) {
        let had_focus = self.webview_focused();
        self.set_webview_focus_target(None);
        if had_focus {
            // From this window's browser child to the terminal HWND. Do not
            // activate a background window if the user switched applications.
            unsafe { SetFocus(self.hwnd) };
        }
    }

    fn clear_webview_focus(&mut self, target: &WebViewTarget) {
        if self.webview_focus.as_ref() == Some(target) {
            self.restore_terminal_focus();
        }
    }

    fn focus_webview(&mut self, target: &WebViewTarget) -> Result<()> {
        let previous = self.webview_focus.clone();
        self.focus_webview_native(target)?;
        if self.webview_focus != previous {
            if let Some(previous) = previous
                && self.socket_focus_pane(&previous) != self.socket_focus_pane(target)
            {
                self.notify_socket_focus(&previous, false);
            }
            self.notify_socket_focus(target, true);
        }
        Ok(())
    }

    fn socket_focus_pane(&self, target: &WebViewTarget) -> Option<PaneId> {
        if let WebViewTarget::Socket(id) = target {
            self.socket_webviews
                .instances
                .get(id)
                .map(|web| web.pane.owner)
        } else {
            None
        }
    }

    pub(super) fn focus_webview_native(&mut self, target: &WebViewTarget) -> Result<()> {
        if (self.webview_focus.as_ref() != Some(target) || !self.webview_focused())
            && let Some(view) = self
                .webview_for(target)
                .filter(|view| view.placement().is_some())
        {
            let keys = self.shortcuts.borrow().printable_shortcuts();
            view.set_modal_shortcuts(&keys);
            view.focus()?;
            self.release_kitty_keys()?;
            self.set_webview_focus_target(Some(target));
            self.keyboard.reset_focus();
        }
        Ok(())
    }

    fn locate_webview(&self, target: &WebViewTarget, point: POINT) -> Option<(POINT, bool)> {
        let web = self.pane_webview(target)?;
        if !web.interactive {
            return None;
        }
        let rect = self
            .presented_webviews
            .iter()
            .find(|(id, _)| id == target)?
            .1;
        Some(pointer_in_viewport(rect, point))
    }

    pub(super) fn publish_webview_hits(&mut self) {
        // SetBounds/SetClip have already been staged. The order and bounds
        // become the hit-test scene only after the raster's successful commit.
        let mut presented = std::mem::take(&mut self.presented_webviews);
        presented.clear();
        presented.extend(self.webview_order.iter().filter_map(|target| {
            let rect = self.webview_for(target)?.placement()?;
            Some((target.clone(), rect))
        }));
        self.presented_webviews = presented;
    }

    fn webview_hit(&self, point: POINT) -> Option<(WebViewTarget, POINT, bool)> {
        if let Some(target) = &self.webview_capture
            && let Some((local, inside)) = self.locate_webview(target, point)
        {
            return Some((target.clone(), local, inside));
        }
        self.webview_hit_at(point)
            .map(|(target, local)| (target, local, true))
    }

    fn webview_hit_at(&self, point: POINT) -> Option<(WebViewTarget, POINT)> {
        if self.chrome.covers(point) {
            return None;
        }
        self.presented_webviews
            .iter()
            .rev()
            .find_map(|(target, rect)| {
                let web = self.pane_webview(target)?;
                let (local, inside) = pointer_in_viewport(*rect, point);
                (web.interactive && inside).then(|| (target.clone(), local))
            })
    }

    fn prepare_webview_hit_geometry(&mut self) -> Result<bool> {
        // Split input uses the last displayed frame. Advancing the clock here
        // can move the divider across the pointer after the physical click.
        if self.split_transition.is_some() {
            return Ok(true);
        }
        if self.scroll_pending || self.renderer.composition_pending() {
            self.paint()?;
        }
        Ok(!self.scroll_pending && !self.renderer.composition_pending())
    }

    pub(super) fn webview_wheel(&mut self, delta: MouseScrollDelta, point: POINT) -> Result<bool> {
        if self.webview_focus.is_none() {
            return Ok(false);
        }
        if !self.prepare_webview_hit_geometry()? {
            return Ok(true);
        }
        let Some((target, local)) = self.webview_hit_at(point) else {
            return Ok(false);
        };
        if !self.webview_accepts_keyboard(&target) {
            return Ok(false);
        }
        let Some(web) = self.pane_webview(&target) else {
            return Ok(false);
        };
        let Some(view) = &web.view else {
            return Ok(false);
        };
        let keys = mouse_keys(web.buttons, self.modifiers);
        let (horizontal, vertical) = wheel_deltas(delta);
        for (message, data) in [(WM_MOUSEHWHEEL, horizontal), (WM_MOUSEWHEEL, vertical)] {
            if data != 0
                && let Err(error) = view.mouse(message, keys, data as u32, local.x, local.y)
            {
                self.webview_failed(&target, error);
                break;
            }
        }
        Ok(true)
    }

    pub(super) fn webview_pointer(&mut self, input: PointerInput, point: POINT) -> Result<bool> {
        let pressed = matches!(input, PointerInput::Button(ElementState::Pressed, _));
        if pressed {
            if !self.webview_order.is_empty() {
                self.flush_keyboard(true)?;
            }
            if self.exit || !self.prepare_webview_hit_geometry()? {
                return Ok(true);
            }
        } else if self.split_transition.is_none()
            && (self.scroll_pending || self.renderer.composition_pending())
            && self.webview_capture.is_none()
        {
            return Ok(false);
        }
        let Some((target, mut local, mut inside)) = self.webview_hit(point) else {
            self.webview_pointer_left();
            if pressed {
                self.restore_terminal_focus();
            }
            return Ok(false);
        };
        // A failed present can leave the previous frame visible while its
        // controller has already been hidden. Consume this hit without
        // synthesizing a press in the controller or the pane underneath.
        if self
            .webview_for(&target)
            .and_then(WebView::placement)
            .is_none()
        {
            self.clear_webview_pointer(&target);
            return Ok(true);
        }
        if pressed
            && inside
            && target != WebViewTarget::Configured
            && let Some(owner) = self.pane_webview(&target).map(|web| web.owner)
            && owner != self.session.active_id()
        {
            self.activate_pane(owner)?;
            let Some((current, new_local, new_inside)) = self.webview_hit(point) else {
                return Ok(true);
            };
            if current != target {
                return Ok(true);
            }
            local = new_local;
            inside = new_inside;
        }
        let hover = inside.then_some(&target);
        if self.webview_hover.as_ref() != hover {
            self.webview_pointer_left();
            self.webview_hover = hover.cloned();
            if inside {
                self.hover_cell = None;
                self.hover_pane = None;
                self.link_cursor = false;
                self.window.set_cursor(CursorIcon::Default);
                self.invalidate();
            }
        }

        let result = self.send_webview_pointer(&target, input, local, pressed);
        match result {
            Ok(handled) => Ok(handled),
            Err(error) => {
                self.webview_failed(&target, error);
                Ok(true)
            }
        }
    }

    fn send_webview_pointer(
        &mut self,
        target: &WebViewTarget,
        input: PointerInput,
        point: POINT,
        pressed: bool,
    ) -> Result<bool> {
        if pressed {
            self.focus_webview(target)?;
        }
        let modifiers = self.modifiers;
        let Some(web) = self.pane_webview_mut(target) else {
            return Ok(false);
        };
        let Some(view) = &web.view else {
            return Ok(false);
        };
        let (message, data) = match input {
            PointerInput::Move => (WM_MOUSEMOVE, 0),
            PointerInput::Button(ElementState::Pressed, button) => {
                let (mask, down, _) = button_message(button);
                web.buttons |= mask;
                (down, 0)
            }
            PointerInput::Button(ElementState::Released, button) => {
                let (mask, _, up) = button_message(button);
                if web.buttons & mask == 0 {
                    return Ok(false);
                }
                web.buttons &= !mask;
                (up, 0)
            }
            PointerInput::Wheel(_) => return Ok(false),
        };
        let buttons = web.buttons;
        let keys = mouse_keys(buttons, modifiers);
        let sent = view.mouse(message, keys, data, point.x, point.y);
        self.webview_capture = (buttons != 0).then(|| target.clone());
        sent.map(|()| true)
    }

    pub(super) fn webview_pointer_left(&mut self) {
        if let Some(target) = self.webview_hover.take()
            && let Some(view) = self.webview_for(&target)
            && let Err(error) = view.mouse(WM_MOUSELEAVE, 0, 0, 0, 0)
        {
            self.webview_failed(&target, error);
        }
    }

    pub(super) fn webview_capture_lost(&mut self) {
        if let Some(target) = self.webview_capture.clone() {
            self.clear_webview_pointer(&target);
        }
    }

    fn clear_webview_pointer(&mut self, target: &WebViewTarget) {
        if self.webview_capture.as_ref() == Some(target) {
            self.webview_capture = None;
            if let Some(web) = self.pane_webview_mut(target)
                && let Err(error) = web.cancel_buttons()
            {
                eprintln!("laztty: cancel WebView2 mouse input: {error:#}");
            }
        }
        if self.webview_hover.as_ref() == Some(target) {
            self.webview_hover = None;
            if let Some(view) = self.webview_for(target)
                && let Err(error) = view.mouse(WM_MOUSELEAVE, 0, 0, 0, 0)
            {
                eprintln!("laztty: leave WebView2: {error:#}");
            }
        }
    }

    pub(super) fn forget_webview(&mut self, target: &WebViewTarget) {
        self.presented_webviews.retain(|(id, _)| id != target);
        self.clear_webview_focus(target);
        self.clear_webview_pointer(target);
        self.webview_order.retain(|current| current != target);
    }

    fn webview_failed(&mut self, target: &WebViewTarget, error: anyhow::Error) {
        match target {
            WebViewTarget::Configured => {
                self.forget_webview(target);
                if let Some(web) = &mut self.webview {
                    web.view = None;
                    web.buttons = 0;
                }
                let message = format!("WebView2: {error:#}").replace(['\r', '\n'], " ");
                eprintln!("laztty: {message}");
                self.webview_error = Some(message);
                self.invalidate();
            }
            WebViewTarget::Form => self.form_failed(error),
            WebViewTarget::Socket(id) => self.socket_webview_failed(id, error),
        }
    }
}

fn mouse_keys(buttons: u32, modifiers: Modifiers) -> u32 {
    buttons
        | (u32::from(modifiers.shift) * SHIFT_MASK.0 as u32)
        | (u32::from(modifiers.ctrl) * CTRL_MASK.0 as u32)
}

fn wheel_deltas(delta: MouseScrollDelta) -> (i32, i32) {
    let (x, y) = match delta {
        MouseScrollDelta::LineDelta(x, y) => {
            let notch = f64::from(WHEEL_DELTA);
            (f64::from(x) * notch, f64::from(y) * notch)
        }
        MouseScrollDelta::PixelDelta(pixels) => (pixels.x, pixels.y),
    };
    // Winit reverses WM_MOUSEHWHEEL to report positive travel to the left.
    ((-x).round() as i32, y.round() as i32)
}

fn button_message(button: MouseButton) -> (u32, u32, u32) {
    match button {
        MouseButton::Left => (LEFT_MASK.0 as u32, WM_LBUTTONDOWN, WM_LBUTTONUP),
        MouseButton::Middle => (MIDDLE_MASK.0 as u32, WM_MBUTTONDOWN, WM_MBUTTONUP),
        MouseButton::Right => (RIGHT_MASK.0 as u32, WM_RBUTTONDOWN, WM_RBUTTONUP),
    }
}

fn pointer_in_viewport(placement: Placement, point: POINT) -> (POINT, bool) {
    let point = POINT {
        x: point.x.saturating_sub(placement.bounds.left),
        y: point.y.saturating_sub(placement.bounds.top),
    };
    let inside = (placement.clip.left..placement.clip.right).contains(&point.x)
        && (placement.clip.top..placement.clip.bottom).contains(&point.y);
    (point, inside)
}

fn placement(
    (column, row): (i32, i32),
    size: CellSize,
    cell_size: (u32, u32),
    grid: GridPlacement,
    [pane_left, pane_top, pane_width, pane_height]: [u32; 4],
    displacement: u32,
    overlay_top: u32,
) -> Option<Placement> {
    let pane_right = i64::from(pane_left) + i64::from(pane_width);
    let pane_bottom = i64::from(pane_top) + i64::from(pane_height);
    let (left, top) = grid.cell_pixel((column, row), cell_size);
    let top = top.checked_add(i64::from(displacement))?;
    let right = left.checked_add(i64::from(size.cols) * i64::from(cell_size.0))?;
    let bottom = top.checked_add(i64::from(size.rows) * i64::from(cell_size.1))?;
    let clip_left = left.max(i64::from(pane_left));
    let clip_top = top.max(i64::from(pane_top)).max(i64::from(overlay_top));
    let clip_right = right.min(pane_right);
    let clip_bottom = bottom.min(pane_bottom);
    if clip_right <= clip_left || clip_bottom <= clip_top {
        return None;
    }
    Some(Placement {
        bounds: RECT {
            left: i32::try_from(left).ok()?,
            top: i32::try_from(top).ok()?,
            right: i32::try_from(right).ok()?,
            bottom: i32::try_from(bottom).ok()?,
        },
        clip: RECT {
            left: i32::try_from(clip_left - left).ok()?,
            top: i32::try_from(clip_top - top).ok()?,
            right: i32::try_from(clip_right - left).ok()?,
            bottom: i32::try_from(clip_bottom - top).ok()?,
        },
    })
}

#[cfg(test)]
mod tests;
