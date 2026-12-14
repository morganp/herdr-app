//! A web browser pane: a macOS `WKWebView` hosted by GPUI's `NativeView`.
//!
//! Only built with the `browser` feature, on macOS. GPUI embeds the web view
//! under its own Metal layer, cuts a hole where the view is painted, and hides
//! it on frames that don't paint it, so overlays draw above the page.

use gpui::{App, Context, Entity, FocusHandle, Focusable, IntoElement, NativeView, Render, Window, div, prelude::*};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2::MainThreadMarker;
use block2::RcBlock;
use objc2_foundation::{NSError, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest};
use objc2_web_kit::{WKNavigationAction, WKSnapshotConfiguration, WKUIDelegate, WKWebView, WKWebViewConfiguration, WKWindowFeatures};
use crate::browser_state::BrowserState;
use crate::commands::BrowserAction;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::NonNull;

/// Where a browser pane goes when its props carry no `url`.
const DEFAULT_URL: &str = "https://herdr.dev";

/// Appended to the web view's user agent. A bare WKWebView sends no `Version/x
/// Safari/x` suffix, and sites such as Google sign-in treat that as an embedded
/// browser and refuse it. This makes the page see an ordinary Safari.
const USER_AGENT_APP: &str = "Version/17.0 Safari/605.1.15";

/// The URL a `{ "mod": "browser", "props": { "url": ... } }` block opens.
pub fn url_from_props(props: &Value) -> &str {
    props.get("url").and_then(Value::as_str).map(str::trim).filter(|u| !u.is_empty()).unwrap_or(DEFAULT_URL)
}

/// What a page asked for beyond itself, read by the window with `take_events`.
pub enum PageEvent {
    /// `window.open` (a sign-in popup, a `target=_blank` link): WebKit made this
    /// web view for it and the page keeps a link to it as `window.opener`, so
    /// the window must show this very view, not load its address elsewhere.
    Popup(Retained<WKWebView>),
    /// `window.close()`: the page is done and its pane should go.
    Close,
}

type Events = Rc<RefCell<Vec<PageEvent>>>;

define_class!(
    // SAFETY: NSObject has no subclassing requirements and this class has no Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Events]
    struct PageDelegate;

    unsafe impl NSObjectProtocol for PageDelegate {}

    unsafe impl WKUIDelegate for PageDelegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn webView_createWebViewWithConfiguration_forNavigationAction_windowFeatures(
            &self,
            _web_view: &WKWebView,
            configuration: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            // SAFETY: a plain property read on the action WebKit passed in.
            let target = unsafe { action.request().URL() }.and_then(|u| u.absoluteString()).map(|s| s.to_string());
            tracing::info!("browser pane: page asked for a popup: {target:?}");
            let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 600.0));
            // SAFETY: WebKit calls this on the main thread; the configuration is the one
            // it asks us to build the new view with (it carries the opener's settings).
            let popup = unsafe { WKWebView::initWithFrame_configuration(self.mtm().alloc::<WKWebView>(), frame, configuration) };
            self.ivars().borrow_mut().push(PageEvent::Popup(popup.clone()));
            Some(popup)
        }

        #[unsafe(method(webViewDidClose:))]
        fn webViewDidClose(&self, _web_view: &WKWebView) {
            tracing::info!("browser pane: page closed its popup");
            self.ivars().borrow_mut().push(PageEvent::Close);
        }
    }
);

impl PageDelegate {
    fn new(mtm: MainThreadMarker, events: Events) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(events);
        // SAFETY: NSObject's init on a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }
}

/// PNG bytes and pixel size of an `NSImage`.
///
/// # Safety
/// `image` is a live `NSImage`; main thread.
unsafe fn png_of(image: &AnyObject) -> Result<(Vec<u8>, (u32, u32)), String> {
    // TIFF -> bitmap rep -> PNG: the plain AppKit route, without more crate features.
    let tiff: Option<Retained<AnyObject>> = msg_send![image, TIFFRepresentation];
    let tiff = tiff.ok_or("the capture has no pixels")?;
    let rep: Option<Retained<AnyObject>> = msg_send![objc2::class!(NSBitmapImageRep), imageRepWithData: &*tiff];
    let rep = rep.ok_or("the capture is not a bitmap")?;
    let (w, h): (isize, isize) = (msg_send![&*rep, pixelsWide], msg_send![&*rep, pixelsHigh]);
    const PNG: usize = 4; // NSBitmapImageFileTypePNG
    let props: Retained<AnyObject> = msg_send![objc2::class!(NSDictionary), dictionary];
    let data: Option<Retained<AnyObject>> = msg_send![&*rep, representationUsingType: PNG, properties: &*props];
    let data = data.ok_or("the capture could not be encoded as PNG")?;
    let (ptr, len): (*const c_void, usize) = (msg_send![&*data, bytes], msg_send![&*data, length]);
    // SAFETY: NSData keeps `len` bytes at `ptr` alive while `data` is held.
    let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }.to_vec();
    Ok((bytes, (w.max(0) as u32, h.max(0) as u32)))
}

pub struct BrowserView {
    native: NativeView,
    // Keeps the web view alive next to the NativeView, which retains it too.
    web: Retained<WKWebView>,
    /// Receives the page's popup and close requests. WebKit holds its delegate weakly.
    _delegate: Retained<PageDelegate>,
    events: Events,
    /// The corner radius (points) last given to the web view's layer.
    radius: Cell<f32>,
}

impl BrowserView {
    /// Creates the web view and starts loading `url`. `None` when the window
    /// cannot host native views or this is not the main thread.
    pub fn new(url: &str, window: &mut Window, cx: &mut App) -> Option<Entity<Self>> {
        let mtm = MainThreadMarker::new()?;
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(800.0, 600.0));
        // SAFETY: called on the main thread with a freshly made configuration.
        let web = unsafe {
            let config = WKWebViewConfiguration::new(mtm);
            config.setApplicationNameForUserAgent(Some(&NSString::from_str(USER_AGENT_APP)));
            WKWebView::initWithFrame_configuration(mtm.alloc::<WKWebView>(), frame, &config)
        };
        Self::host(mtm, web, Some(url), window, cx)
    }

    /// Hosts a web view WebKit made for a page's `window.open`. It keeps the
    /// page it was opened with, so nothing is loaded.
    pub fn adopt(web: Retained<WKWebView>, window: &mut Window, cx: &mut App) -> Option<Entity<Self>> {
        Self::host(MainThreadMarker::new()?, web, None, window, cx)
    }

    fn host(mtm: MainThreadMarker, web: Retained<WKWebView>, url: Option<&str>, window: &mut Window, cx: &mut App) -> Option<Entity<Self>> {
        let events = Events::default();
        let delegate = PageDelegate::new(mtm, events.clone());
        // SAFETY: the web view is live and this is the main thread; WebKit keeps the delegate weakly.
        unsafe { web.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        // Debug builds only: lets Safari's Develop menu attach to the page (macOS 13.3 and
        // later), to read its console and network errors. A release build keeps the page
        // closed to other tools. Older systems do not have the setter.
        // SAFETY: the selector is checked before it is sent.
        unsafe {
            let can: bool = msg_send![&*web, respondsToSelector: objc2::sel!(setInspectable:)];
            if cfg!(debug_assertions) && can {
                let _: () = msg_send![&*web, setInspectable: true];
            }
        }
        let view = NonNull::new(Retained::as_ptr(&web).cast_mut().cast::<c_void>())?;
        // SAFETY: `view` is a live NSView (WKWebView) that is in no hierarchy yet.
        // GPUI retains it and owns its frame, visibility and superview from here.
        let native = unsafe { NativeView::new(view, window, cx) }
            .map_err(|e| tracing::error!("browser pane: no native view: {e:#}"))
            .ok()?;
        // Herdr's own bindings fire before the page, whatever it does with the key:
        // every action type a keys.json binding becomes (reservation is per type,
        // so editing keys such as Cmd+C stay with the page by not being bound
        // in the sections that apply to a browser pane; see `browser_state::PAGE_KEYS`).
        native.reserve_action::<herdr_shell::action::ShellAction>();
        native.reserve_action::<crate::keys::CommandBinding>();
        native.reserve_action::<crate::macos::Quit>();
        native.reserve_action::<crate::macos::Hide>();
        native.reserve_action::<crate::macos::HideOthers>();
        native.reserve_action::<crate::macos::ShowAll>();
        native.reserve_action::<crate::macos::Settings>();
        let browser = Self { native, web, _delegate: delegate, events, radius: Cell::new(0.0) };
        if let Some(url) = url {
            browser.navigate(url);
        }
        Some(cx.new(|_| browser))
    }

    /// Popups and close requests the page made since the last call.
    pub fn take_events(&self) -> Vec<PageEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }

    /// What the page shows now: read from the web view on the main thread.
    pub fn state(&self) -> BrowserState {
        // SAFETY: plain property reads on a live web view, on the main thread.
        unsafe {
            let loading = self.web.isLoading();
            BrowserState {
                url: self.web.URL().and_then(|u| u.absoluteString()).map(|s| s.to_string()).unwrap_or_default(),
                title: self.web.title().map(|s| s.to_string()).unwrap_or_default(),
                loading,
                can_go_back: self.web.canGoBack(),
                can_go_forward: self.web.canGoForward(),
                progress: BrowserState::step_progress(self.web.estimatedProgress(), loading),
            }
        }
    }

    /// Back, forward, reload, stop or load an address.
    pub fn apply(&self, action: &BrowserAction) {
        // SAFETY: the web view is live; the returned navigations are not needed.
        unsafe {
            match action {
                BrowserAction::Back => drop(self.web.goBack()),
                BrowserAction::Forward => drop(self.web.goForward()),
                BrowserAction::Reload => drop(self.web.reload()),
                BrowserAction::Stop => self.web.stopLoading(),
                BrowserAction::Navigate(url) => self.navigate(url),
            }
        }
    }

    /// Reads the page's visible text (`document.body.innerText`) and hands it to `done`
    /// on the main thread once the page has answered. `done` gets an error when the
    /// page has no text (a PDF, a blank page) or the script failed.
    pub fn read_text(&self, done: impl FnOnce(Result<String, String>) + 'static) {
        // The page's own text first, then what sits in open shadow roots and same-origin frames
        // (cookie banners, sign-in forms), each on its own line.
        const SCRIPT: &str = "(function(){const out=[document.body?document.body.innerText:''];const walk=(root)=>{for(const el of root.querySelectorAll('*')){if(el.shadowRoot){for(const c of el.shadowRoot.children){if(c.innerText)out.push(c.innerText)}walk(el.shadowRoot)}if(el.tagName==='IFRAME'||el.tagName==='FRAME'){try{const d=el.contentDocument;if(d&&d.body){if(d.body.innerText)out.push(d.body.innerText);walk(d)}}catch(e){}}}};walk(document);return out.filter(Boolean).join('\\n')})()";
        self.eval(SCRIPT, "the page has no text", "the page refused to give its text", done);
    }

    /// `browser.click`, `browser.type` and `browser.inspect`: runs `browser_act.js` in the page with `args`
    /// (`act` is "click", "type" or "inspect") and hands `done` what it did, or why it could not.
    pub fn act(&self, args: &Value, done: impl FnOnce(Result<Value, String>) + 'static) {
        let script = format!("({})({args})", include_str!("browser_act.js"));
        self.eval(&script, "the page did not answer", "the page refused the script", move |answer| {
            done(answer.and_then(|json| {
                let mut value: Value = serde_json::from_str(&json).map_err(|e| format!("the page gave a bad answer: {e}"))?;
                match value.get_mut("error").map(Value::take) {
                    Some(Value::String(error)) => Err(error),
                    _ => Ok(value),
                }
            }));
        });
    }

    /// Runs `script` in the page and hands its string result to `done` on the main thread.
    /// `empty` is the error for a result that is not a string, `refused` the prefix when the script failed.
    fn eval(&self, script: &str, empty: &'static str, refused: &'static str, done: impl FnOnce(Result<String, String>) + 'static) {
        let done = RefCell::new(Some(done));
        let handler = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
            let Some(done) = done.borrow_mut().take() else { return };
            // SAFETY: WebKit passes either null or live objects for the length of this call.
            let result = unsafe {
                if let Some(error) = error.as_ref() {
                    Err(format!("{refused}: {}", error.localizedDescription()))
                } else if let Some(value) = value.as_ref() {
                    let is_string: bool = msg_send![value, isKindOfClass: objc2::class!(NSString)];
                    if is_string {
                        let text: &NSString = &*(value as *const AnyObject).cast::<NSString>();
                        Ok(text.to_string())
                    } else {
                        Err(empty.to_owned())
                    }
                } else {
                    Err(empty.to_owned())
                }
            };
            done(result);
        });
        let script = NSString::from_str(script);
        // SAFETY: the web view is live, this is the main thread, and the block is copied by WebKit.
        unsafe { self.web.evaluateJavaScript_completionHandler(&script, Some(&handler)) };
    }

    /// Takes a picture of what the page shows now and writes it to `path` as a PNG;
    /// `done` hears the pixel size or why it failed, on the main thread.
    pub fn snapshot(&self, path: PathBuf, done: impl FnOnce(Result<(u32, u32), String>) + 'static) {
        let done = RefCell::new(Some(done));
        let handler = RcBlock::new(move |image: *mut objc2_app_kit::NSImage, error: *mut NSError| {
            let Some(done) = done.borrow_mut().take() else { return };
            // SAFETY: WebKit passes either null or live objects for the length of this call.
            let result = unsafe {
                match (image.as_ref(), error.as_ref()) {
                    (_, Some(error)) => Err(format!("the page could not be captured: {}", error.localizedDescription())),
                    (None, None) => Err("the page could not be captured".to_owned()),
                    (Some(image), None) => png_of(image).and_then(|(png, size)| std::fs::write(&path, png).map(|()| size).map_err(|e| format!("cannot write {}: {e}", path.display()))),
                }
            };
            done(result);
        });
        // SAFETY: the web view is live and this is the main thread; a default configuration
        // captures the visible part of the page at its on-screen size.
        unsafe {
            let config = WKSnapshotConfiguration::new(MainThreadMarker::new().expect("main thread"));
            self.web.takeSnapshotWithConfiguration_completionHandler(Some(&config), &handler);
        }
    }

    /// Rounds the page's corners to match the pane frame, as GPUI cannot clip
    /// a native view to anything but a rectangle.
    pub fn set_corner_radius(&self, radius: f32) {
        if self.radius.replace(radius) == radius {
            return;
        }
        // SAFETY: the web view is live and this runs on the main thread; the layer
        // is a CALayer, which takes these two properties.
        unsafe {
            let _: () = msg_send![&*self.web, setWantsLayer: true];
            let layer: Option<Retained<AnyObject>> = msg_send![&*self.web, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&*layer, setCornerRadius: f64::from(radius)];
                let _: () = msg_send![&*layer, setMasksToBounds: radius > 0.0];
            }
        }
    }

    /// Loads `url`. Unparsable URLs are ignored.
    pub fn navigate(&self, url: &str) {
        let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else {
            tracing::warn!("browser pane: bad url {url:?}");
            return;
        };
        let request = NSURLRequest::requestWithURL(&url);
        // SAFETY: the request is valid; the returned navigation is not needed.
        unsafe { self.web.loadRequest(&request) };
    }
}

impl Drop for BrowserView {
    /// A closed pane must go quiet at once: dropping `native` detaches the view
    /// from the window, but the page keeps loading and playing until WebKit
    /// lets go of it. Stop the load and replace the page with a blank one,
    /// which ends its scripts and media.
    fn drop(&mut self) {
        // SAFETY: the web view is live; views are dropped on the main thread.
        unsafe { self.web.stopLoading() };
        self.navigate("about:blank");
    }
}

impl Focusable for BrowserView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.native.focus_handle(cx)
    }
}

impl Render for BrowserView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // The `mod:browser` section of keys.json applies while the page has the keyboard.
        div().size_full().key_context(crate::window::key_context("Mod", "mod", "browser")).child(self.native.clone())
    }
}
