//! A web browser pane: a macOS `WKWebView` hosted by GPUI's `NativeView`.
//!
//! Only built with the `browser` feature, on macOS. GPUI embeds the web view
//! under its own Metal layer, cuts a hole where the view is painted, and hides
//! it on frames that don't paint it, so overlays draw above the page.

use gpui::{App, Context, Entity, FocusHandle, Focusable, IntoElement, NativeView, Render, Window, div, prelude::*};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::msg_send;
use objc2::MainThreadMarker;
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest};
use objc2_web_kit::{WKWebView, WKWebViewConfiguration};
use crate::browser_state::BrowserState;
use crate::commands::BrowserAction;
use serde_json::Value;
use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::NonNull;

/// Where a browser pane goes when its props carry no `url`.
const DEFAULT_URL: &str = "https://herdr.dev";

/// The URL a `{ "mod": "browser", "props": { "url": ... } }` block opens.
pub fn url_from_props(props: &Value) -> &str {
    props.get("url").and_then(Value::as_str).map(str::trim).filter(|u| !u.is_empty()).unwrap_or(DEFAULT_URL)
}

pub struct BrowserView {
    native: NativeView,
    // Keeps the web view alive next to the NativeView, which retains it too.
    web: Retained<WKWebView>,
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
            WKWebView::initWithFrame_configuration(mtm.alloc::<WKWebView>(), frame, &config)
        };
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
        let browser = Self { native, web, radius: Cell::new(0.0) };
        browser.navigate(url);
        Some(cx.new(|_| browser))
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
