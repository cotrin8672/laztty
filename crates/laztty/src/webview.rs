use std::{
    cell::{Cell, RefCell},
    ffi::OsStr,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};

use anyhow::{Context, Result, anyhow, ensure};
use laztty_render::CompositionOverlay;
use laztty_surface::MAX_EVENT;
use serde_json::Value;
use url::{Origin, Url};
use webview2_com::{self as wv, Microsoft::Web::WebView2::Win32::*};
use windows::{
    Win32::{
        Foundation::{E_POINTER, HWND, POINT, RECT},
        Graphics::Direct2D::Common::D2D_RECT_F,
        System::Com::{COINIT_APARTMENTTHREADED, CoCreateGuid, CoInitializeEx, CoUninitialize},
    },
    core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR},
};

#[derive(Clone, Debug)]
pub(crate) struct Page {
    directory: PathBuf,
    file_name: String,
}

impl Page {
    pub(crate) fn new(path: &Path) -> Result<Self> {
        let path = std::path::absolute(path)
            .with_context(|| format!("resolve WebView2 HTML file {}", path.display()))?;
        ensure!(
            path.extension().and_then(OsStr::to_str).is_some_and(|ext| {
                ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm")
            }),
            "WebView2 requires a local .html or .htm file: {}",
            path.display()
        );
        let metadata = path
            .metadata()
            .with_context(|| format!("open WebView2 HTML file {}", path.display()))?;
        ensure!(
            metadata.is_file(),
            "expected an HTML file: {}",
            path.display()
        );
        let directory = path.parent().context("HTML file has no parent directory")?;
        let file_name = path
            .file_name()
            .and_then(OsStr::to_str)
            .context("HTML file name must be valid Unicode")?;
        Ok(Self {
            directory: directory.to_path_buf(),
            file_name: file_name.to_owned(),
        })
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    fn url(&self, host: &str) -> Result<Url> {
        let mut url = Url::parse(&format!("https://{host}/"))?;
        url.path_segments_mut()
            .map_err(|_| anyhow!("invalid WebView2 asset origin"))?
            .push(&self.file_name);
        Ok(url)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    /// The entire viewport, in physical pixels relative to the terminal HWND.
    pub bounds: RECT,
    /// The visible part of the viewport, in physical pixels relative to the visual.
    pub clip: RECT,
}

impl Placement {
    fn has_visible_area(self) -> bool {
        self.clip.left < self.clip.right && self.clip.top < self.clip.bottom
    }
}

#[derive(Clone, Copy)]
pub(crate) enum FocusEvent {
    GotFocus,
    LostFocus,
    MoveFocusRequested,
}

struct Apartment;

impl Apartment {
    fn new() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }
            .context("initialize WebView2 COM apartment")?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct Controller {
    composition: ICoreWebView2CompositionController,
    base: ICoreWebView2Controller,
}

impl Controller {
    fn new(composition: ICoreWebView2CompositionController) -> windows::core::Result<Self> {
        Ok(Self {
            base: composition.cast()?,
            composition,
        })
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        unsafe {
            let _ = self.composition.SetRootVisualTarget(None);
            let _ = self.base.Close();
        }
    }
}

struct Live {
    controller: Controller,
    view: ICoreWebView2,
}

enum Step {
    Environment(windows::core::Result<ICoreWebView2Environment>),
    Controller(windows::core::Result<Controller>),
    Navigation(windows::core::Result<Option<COREWEBVIEW2_WEB_ERROR_STATUS>>),
}

#[derive(Default)]
struct FormInbox {
    received: Cell<bool>,
    submission: Cell<Option<Result<Value>>>,
}

struct Inbox {
    next: Cell<Option<Step>>,
    focus_events: RefCell<Vec<FocusEvent>>,
    form: Option<FormInbox>,
    wake: Box<dyn Fn()>,
}

impl Inbox {
    fn post(&self, step: Step) {
        // Environment and controller creation each await the preceding step.
        // Once attached, only the most recent navigation result matters.
        self.next.set(Some(step));
        (self.wake)();
    }

    fn post_focus(&self, event: FocusEvent) {
        self.focus_events.borrow_mut().push(event);
        (self.wake)();
    }
}

pub(crate) struct WebView {
    // Weak callback references stop waking the host once the inbox drops.
    inbox: Rc<Inbox>,
    live: Option<Live>,
    _environment: Option<ICoreWebView2Environment>,
    overlay: CompositionOverlay,
    hwnd: HWND,
    page: Page,
    origin_host: String,
    entry_url: Url,
    placement: Option<Placement>,
    ready: bool,
    // COM objects and the visual are released before uninitializing the STA.
    _apartment: Apartment,
}

impl WebView {
    pub(crate) fn start(
        hwnd: windows_sys::Win32::Foundation::HWND,
        overlay: CompositionOverlay,
        page: Page,
        wake: impl Fn() + 'static,
    ) -> Result<Self> {
        Self::start_with_submission(hwnd, overlay, page, wake, None)
    }

    pub(crate) fn start_form(
        hwnd: windows_sys::Win32::Foundation::HWND,
        overlay: CompositionOverlay,
        page: Page,
        wake: impl Fn() + 'static,
    ) -> Result<Self> {
        Self::start_with_submission(hwnd, overlay, page, wake, Some(FormInbox::default()))
    }

    fn start_with_submission(
        hwnd: windows_sys::Win32::Foundation::HWND,
        overlay: CompositionOverlay,
        page: Page,
        wake: impl Fn() + 'static,
        form: Option<FormInbox>,
    ) -> Result<Self> {
        let profile =
            PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is missing")?)
                .join("laztty")
                .join("webview");
        std::fs::create_dir_all(&profile).context("create the WebView2 user data directory")?;
        let apartment = Apartment::new()?;
        // Virtual host mappings can be shared by WebViews in one browser process.
        let origin_host = format!(
            "page-{:032x}.laztty.invalid",
            unsafe { CoCreateGuid()? }.to_u128()
        );
        let entry_url = page.url(&origin_host)?;
        let webview = Self {
            inbox: Rc::new(Inbox {
                next: Cell::new(None),
                focus_events: RefCell::new(Vec::new()),
                form,
                wake: Box::new(wake),
            }),
            live: None,
            _environment: None,
            overlay,
            hwnd: HWND(hwnd),
            page,
            origin_host,
            entry_url,
            placement: None,
            ready: false,
            _apartment: apartment,
        };
        let inbox = Rc::downgrade(&webview.inbox);
        let completion = wv::CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |status, environment| {
                if let Some(inbox) = inbox.upgrade() {
                    inbox.post(Step::Environment(
                        status.and_then(|_| environment.ok_or_else(|| E_POINTER.into())),
                    ));
                }
                Ok(())
            },
        ));
        unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                &HSTRING::from(profile.as_path()),
                None,
                &completion,
            )
        }
        .context("start the WebView2 Runtime")?;
        Ok(webview)
    }

    pub(crate) fn poll(&mut self) -> Result<Vec<FocusEvent>> {
        while let Some(step) = self.inbox.next.take() {
            match step {
                Step::Environment(environment) => {
                    self.begin_controller(environment.context("create the WebView2 environment")?)?;
                }
                Step::Controller(controller) => {
                    self.attach(controller.context("create the WebView2 composition controller")?)?;
                }
                Step::Navigation(status) => {
                    if let Some(status) = status.context("read WebView2 navigation result")? {
                        anyhow::bail!(
                            "WebView2 could not load {} (status {})",
                            self.page.directory().join(&self.page.file_name).display(),
                            status.0
                        );
                    }
                    if !self.ready {
                        self.apply_placement(self.placement, true)?;
                        self.ready = true;
                    }
                }
            }
        }
        Ok(self.inbox.focus_events.take())
    }

    pub(crate) fn pop_submission(&self) -> Option<Result<Value>> {
        self.inbox.form.as_ref()?.submission.take()
    }

    fn begin_controller(&mut self, environment: ICoreWebView2Environment) -> Result<()> {
        let inbox = Rc::downgrade(&self.inbox);
        let completion = wv::CreateCoreWebView2CompositionControllerCompletedHandler::create(
            Box::new(move |status, composition| {
                let controller = status
                    .and_then(|_| composition.ok_or_else(|| E_POINTER.into()))
                    .and_then(Controller::new);
                // The controller closes on drop even if the window has already closed.
                if let Some(inbox) = inbox.upgrade() {
                    inbox.post(Step::Controller(controller));
                }
                Ok(())
            }),
        );
        let environment3: ICoreWebView2Environment3 = environment.cast()?;
        unsafe { environment3.CreateCoreWebView2CompositionController(self.hwnd, &completion) }
            .context("start the WebView2 composition controller")?;
        self._environment = Some(environment);
        Ok(())
    }

    fn attach(&mut self, controller: Controller) -> Result<()> {
        let view = unsafe { controller.base.CoreWebView2()? };
        unsafe {
            controller.base.SetIsVisible(false)?;
            controller
                .composition
                .SetRootVisualTarget(self.overlay.visual())?;
        }
        self.configure_page(&view)
            .context("configure the local WebView2 page")?;
        self.configure_focus(&controller.base)
            .context("register WebView2 focus events")?;
        self.live = Some(Live { controller, view });
        self.apply_placement(self.placement, false)?;
        self.reload()
    }

    fn configure_page(&self, view: &ICoreWebView2) -> windows::core::Result<()> {
        let local_origin = self.entry_url.origin();
        let navigation_origin = local_origin.clone();
        let accepts_submission = self.inbox.form.is_some();
        let navigation = wv::NavigationStartingEventHandler::create(Box::new(move |_, args| {
            let args = args.ok_or(E_POINTER)?;
            let mut uri = PWSTR::null();
            unsafe { args.Uri(&mut uri)? };
            let uri = wv::CoTaskMemPWSTR::from(uri).to_string();
            if !allows_local_page(&uri, &navigation_origin) {
                unsafe { args.SetCancel(true)? };
            }
            Ok(())
        }));
        let popups = wv::NewWindowRequestedEventHandler::create(Box::new(|_, args| unsafe {
            args.ok_or(E_POINTER)?.SetHandled(true)
        }));
        let completion = navigation_completion(Rc::downgrade(&self.inbox));
        let mut token = 0;
        let view3: ICoreWebView2_3 = view.cast()?;
        unsafe {
            let settings = view.Settings()?;
            settings.SetAreDefaultScriptDialogsEnabled(false)?;
            settings.SetAreHostObjectsAllowed(false)?;
            settings.SetIsWebMessageEnabled(accepts_submission)?;
            settings.SetIsBuiltInErrorPageEnabled(false)?;
            view.add_NavigationStarting(&navigation, &mut token)?;
            view.add_FrameNavigationStarting(&navigation, &mut token)?;
            view.add_NewWindowRequested(&popups, &mut token)?;
            view.add_NavigationCompleted(&completion, &mut token)?;
            if accepts_submission {
                let submission = form_submission_handler(Rc::downgrade(&self.inbox), local_origin);
                view.add_WebMessageReceived(&submission, &mut token)?;
            }
            view3.SetVirtualHostNameToFolderMapping(
                &HSTRING::from(self.origin_host.as_str()),
                &HSTRING::from(self.page.directory()),
                COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_DENY,
            )?;
        }
        Ok(())
    }

    fn configure_focus(&self, controller: &ICoreWebView2Controller) -> windows::core::Result<()> {
        let inbox = Rc::downgrade(&self.inbox);
        let got_focus = focus_handler(inbox.clone(), FocusEvent::GotFocus);
        let lost_focus = focus_handler(inbox.clone(), FocusEvent::LostFocus);
        let move_focus = wv::MoveFocusRequestedEventHandler::create(Box::new(move |_, args| {
            if let Some(inbox) = inbox.upgrade() {
                unsafe { args.ok_or(E_POINTER)?.SetHandled(true)? };
                // Return the focus after the COM callback has completed.
                inbox.post_focus(FocusEvent::MoveFocusRequested);
            }
            Ok(())
        }));
        // Close releases these handlers with the controller.
        let mut token = 0;
        unsafe {
            controller.add_GotFocus(&got_focus, &mut token)?;
            controller.add_LostFocus(&lost_focus, &mut token)?;
            controller.add_MoveFocusRequested(&move_focus, &mut token)?;
        }
        Ok(())
    }

    pub(crate) fn placement(&self) -> Option<Placement> {
        self.placement
            .filter(|placement| self.ready && placement.has_visible_area())
    }

    pub(crate) fn focus(&self) -> Result<()> {
        if let Some(live) = &self.live
            && self.placement().is_some()
        {
            unsafe {
                live.controller
                    .base
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
            }
            .context("move native focus into WebView2")?;
        }
        Ok(())
    }

    /// Receives Win32 mouse flags and a point relative to the full, unclipped viewport.
    pub(crate) fn mouse(&self, kind: u32, keys: u32, data: u32, x: i32, y: i32) -> Result<()> {
        if let Some(live) = &self.live
            && self.placement().is_some()
        {
            unsafe {
                live.controller.composition.SendMouseInput(
                    COREWEBVIEW2_MOUSE_EVENT_KIND(kind as i32),
                    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS(keys as i32),
                    data,
                    POINT { x, y },
                )
            }
            .context("send mouse input to WebView2")?;
        }
        Ok(())
    }

    pub(crate) fn place(&mut self, placement: Option<Placement>) -> Result<()> {
        if self.placement != placement {
            self.apply_placement(placement, self.ready)?;
            self.placement = placement;
        }
        Ok(())
    }

    fn apply_placement(&self, placement: Option<Placement>, ready: bool) -> Result<()> {
        let Some(live) = &self.live else {
            return Ok(());
        };
        if let Some(Placement { bounds, clip }) = placement {
            let visual = self.overlay.visual();
            unsafe {
                // The unclipped bounds keep the layout viewport fixed during clipping.
                live.controller.base.SetBounds(bounds)?;
                visual.SetOffsetX2(bounds.left as f32)?;
                visual.SetOffsetY2(bounds.top as f32)?;
                visual.SetClip2(&D2D_RECT_F {
                    left: clip.left as f32,
                    top: clip.top as f32,
                    right: clip.right as f32,
                    bottom: clip.bottom as f32,
                })?;
            }
        }
        let visible = placement.is_some_and(Placement::has_visible_area);
        unsafe { live.controller.base.SetIsVisible(ready && visible)? };
        self.overlay.commit().context("commit the WebView2 visual")
    }

    pub(crate) fn parent_moved(&self) -> Result<()> {
        if let Some(live) = &self.live {
            unsafe { live.controller.base.NotifyParentWindowPositionChanged() }
                .context("update the WebView2 parent position")?;
        }
        Ok(())
    }

    pub(crate) fn reload(&self) -> Result<()> {
        if let Some(live) = &self.live {
            unsafe {
                if self.ready {
                    live.view.Reload()
                } else {
                    live.view.Navigate(&HSTRING::from(self.entry_url.as_str()))
                }
            }
            .context("load the local WebView2 page")?;
        }
        Ok(())
    }
}

fn allows_local_page(uri: &str, origin: &Origin) -> bool {
    Url::parse(uri).is_ok_and(|url| url.scheme() == "https" && url.origin() == *origin)
}

fn form_submission_handler(
    inbox: Weak<Inbox>,
    origin: Origin,
) -> ICoreWebView2WebMessageReceivedEventHandler {
    wv::WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
        let Some(inbox) = inbox.upgrade() else {
            return Ok(());
        };
        let Some(form) = inbox.form.as_ref().filter(|form| !form.received.get()) else {
            return Ok(());
        };
        let args = args.ok_or(E_POINTER)?;
        let mut source = PWSTR::null();
        unsafe { args.Source(&mut source)? };
        let source = wv::CoTaskMemPWSTR::from(source).to_string();
        if allows_local_page(&source, &origin) {
            form.received.set(true);
            form.submission.set(Some(read_form_submission(&args)));
            (inbox.wake)();
        }
        Ok(())
    }))
}

fn read_form_submission(args: &ICoreWebView2WebMessageReceivedEventArgs) -> Result<Value> {
    let mut json = PWSTR::null();
    let status = unsafe { args.WebMessageAsJson(&mut json) };
    let json = wv::CoTaskMemPWSTR::from(json);
    status.context("read WebView2 form submission")?;
    let raw = json.as_ref();
    let raw = raw.as_pcwstr();
    ensure!(!raw.is_null(), "WebView2 form submitted no JSON");
    decode_form_submission(unsafe { raw.as_wide() })
}

fn decode_form_submission(wide: &[u16]) -> Result<Value> {
    // UTF-8 is at least as long as UTF-16 measured in code units.
    ensure!(
        wide.len() <= MAX_EVENT,
        "form JSON exceeds {MAX_EVENT} bytes"
    );
    let json = String::from_utf16(wide).context("form JSON contains invalid Unicode")?;
    ensure!(
        json.len() <= MAX_EVENT,
        "form JSON exceeds {MAX_EVENT} bytes"
    );
    serde_json::from_str(&json).context("invalid form submission JSON")
}

fn focus_handler(inbox: Weak<Inbox>, event: FocusEvent) -> ICoreWebView2FocusChangedEventHandler {
    wv::FocusChangedEventHandler::create(Box::new(move |_, _| {
        if let Some(inbox) = inbox.upgrade() {
            inbox.post_focus(event);
        }
        Ok(())
    }))
}

fn navigation_completion(inbox: Weak<Inbox>) -> ICoreWebView2NavigationCompletedEventHandler {
    wv::NavigationCompletedEventHandler::create(Box::new(move |_, args| {
        if let Some(inbox) = inbox.upgrade() {
            let status = (|| {
                let args = args.ok_or(E_POINTER)?;
                let mut success = BOOL::default();
                unsafe { args.IsSuccess(&mut success)? };
                if success.as_bool() {
                    return Ok(None);
                }
                let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
                unsafe { args.WebErrorStatus(&mut status)? };
                Ok(Some(status))
            })();
            if !matches!(
                status,
                Ok(Some(COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED))
            ) {
                inbox.post(Step::Navigation(status));
            }
        }
        Ok(())
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_message_origin_matches_local_navigation() {
        let origin = Url::parse("https://page.laztty.invalid/form.html")
            .unwrap()
            .origin();
        assert!(allows_local_page(
            "https://page.laztty.invalid/form.html#result",
            &origin
        ));
        assert!(!allows_local_page(
            "https://page.laztty.invalid@other.invalid/form.html",
            &origin
        ));
        assert!(!allows_local_page(
            "blob:https://page.laztty.invalid/result",
            &origin
        ));
    }

    #[test]
    fn form_submission_decodes_japanese_json() {
        let json: Vec<u16> = r#"{"message":"日本語🗾"}"#.encode_utf16().collect();
        assert_eq!(
            decode_form_submission(&json).unwrap(),
            serde_json::json!({"message": "日本語🗾"})
        );
    }

    #[test]
    fn form_submission_rejects_invalid_json_and_oversized_utf8() {
        let invalid: Vec<u16> = "not JSON".encode_utf16().collect();
        assert!(decode_form_submission(&invalid).is_err());

        let oversized = format!("\"{}\"", "字".repeat(MAX_EVENT / 3 + 1));
        let oversized: Vec<u16> = oversized.encode_utf16().collect();
        assert!(oversized.len() < MAX_EVENT);
        assert!(decode_form_submission(&oversized).is_err());
    }

    #[test]
    fn local_page_url_escapes_the_file_name_as_one_segment() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("入力 #100%.HTML");
        std::fs::write(&file, "<!doctype html>").unwrap();
        let page = Page::new(&file).unwrap();
        assert_eq!(page.directory(), folder.path());
        assert_eq!(
            page.url("page.laztty.invalid").unwrap().as_str(),
            "https://page.laztty.invalid/%E5%85%A5%E5%8A%9B%20%23100%25.HTML"
        );
    }
}
