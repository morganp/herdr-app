//! What a browser pane reports about its page, and the pure rules around it.
//! Platform free so the rules are tested everywhere; the web view that fills
//! it in lives in `browser.rs` (the `browser` feature, macOS).
#![cfg_attr(not(all(feature = "browser", target_os = "macos")), allow(dead_code))]

use serde_json::{Value, json};

/// A page's live state, as read from the web view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrowserState {
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    /// Estimated load progress in steps of 0.05, 0 when not loading.
    pub progress: f64,
}

impl BrowserState {
    /// Rounds a raw 0..1 progress to a step so a load does not republish on every tick.
    pub fn step_progress(raw: f64, loading: bool) -> f64 {
        if loading { ((raw.clamp(0.0, 1.0) * 20.0).round() / 20.0).max(0.0) } else { 0.0 }
    }

    /// The `browser` object of the pane snapshot mods read.
    pub fn json(&self) -> Value {
        json!({
            "url": self.url, "title": self.title, "loading": self.loading,
            "can_go_back": self.can_go_back, "can_go_forward": self.can_go_forward,
            "progress": self.progress,
        })
    }
}

/// The url to store in a pane's props when the page moved to `current`: `None`
/// when it is empty (nothing committed yet), already what the props say, or
/// `about:blank` while a load is under way and the props hold a real address
/// (a web view shows blank between pages). Fragment-only changes are stored:
/// they are part of the address and settle after one save, as any equal url does.
pub fn url_to_store(props: &Value, current: &str, loading: bool) -> Option<String> {
    let current = current.trim();
    let stored = props.get("url").and_then(Value::as_str).map(str::trim).filter(|u| !u.is_empty());
    if current.is_empty() || stored == Some(current) {
        return None;
    }
    if loading && current == "about:blank" && stored.is_some() {
        return None;
    }
    Some(current.to_owned())
}

/// What an unnamed tab with a browser pane is called: the page title (first
/// line), else the address' host, else "Browser".
pub fn tab_label(title: &str, url: &str) -> String {
    let title = title.lines().map(str::trim).find(|l| !l.is_empty());
    if let Some(title) = title {
        return title.to_owned();
    }
    let rest = url.trim().split_once("://").map_or("", |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    if host.is_empty() { "Browser".to_owned() } else { host.to_owned() }
}

/// Which pane a click into a web page should make Herdr's focused pane.
///
/// `previous` and `now` are the browser pane whose web view held the keyboard
/// at the last and the current frame; `model` is the pane Herdr focuses. Only
/// a web view that *gained* the keyboard counts: one that has held it since
/// before (while the model moved elsewhere and focus has not caught up yet)
/// must not pull the model back, or the two would take turns forever.
pub fn page_focus_gain(previous: Option<&str>, now: Option<&str>, model: Option<&str>) -> Option<String> {
    let now = now?;
    (previous != Some(now) && model != Some(now)).then(|| now.to_owned())
}

/// Keys the page keeps. Herdr reserves its own bindings so they fire before
/// the page (see `browser.rs`); these must therefore never be bound in the
/// `global` section of the shipped keys, or Herdr would take them from the page.
#[cfg(test)]
pub const PAGE_KEYS: &[&str] = &[
    "cmd-c", "cmd-v", "cmd-x", "cmd-a", "cmd-z", "cmd-shift-z", "cmd-f", "cmd-g",
    "left", "right", "up", "down", "space", "enter", "tab", "shift-tab", "backspace",
    "pageup", "pagedown", "home", "end", "cmd-left", "cmd-right", "cmd-up", "cmd-down",
    "alt-left", "alt-right", "cmd-backspace", "alt-backspace", "escape",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_equality_drives_republishing() {
        let a = BrowserState { url: "https://a.test/".into(), title: "A".into(), ..Default::default() };
        let mut b = a.clone();
        assert_eq!(a, b);
        b.loading = true;
        assert_ne!(a, b);
    }

    #[test]
    fn progress_moves_in_steps_and_only_while_loading() {
        assert_eq!(BrowserState::step_progress(0.512, true), 0.5);
        assert_eq!(BrowserState::step_progress(0.53, true), 0.55);
        assert_eq!(BrowserState::step_progress(1.7, true), 1.0);
        assert_eq!(BrowserState::step_progress(0.9, false), 0.0);
    }

    #[test]
    fn json_names_what_mods_read() {
        let s = BrowserState { url: "u".into(), title: "t".into(), loading: true, can_go_back: true, can_go_forward: false, progress: 0.5 };
        assert_eq!(s.json(), json!({ "url": "u", "title": "t", "loading": true, "can_go_back": true, "can_go_forward": false, "progress": 0.5 }));
    }

    #[test]
    fn props_url_follows_the_page_only_when_it_differs() {
        let props = json!({ "url": "https://a.test/" });
        assert_eq!(url_to_store(&props, "https://a.test/", false), None);
        assert_eq!(url_to_store(&props, " ", false), None);
        assert_eq!(url_to_store(&props, "https://a.test/next", false), Some("https://a.test/next".into()));
        assert_eq!(url_to_store(&Value::Null, "https://b.test/", false), Some("https://b.test/".into()));
    }

    #[test]
    fn blank_pages_and_repeats_are_not_stored() {
        let props = json!({ "url": "https://a.test/x" });
        // Between pages a web view reports about:blank: keep the real address.
        assert_eq!(url_to_store(&props, "about:blank", true), None);
        // A person who goes to about:blank on purpose gets it once it has loaded.
        assert_eq!(url_to_store(&props, "about:blank", false), Some("about:blank".into()));
        // Nothing stored yet: blank may be the first value.
        assert_eq!(url_to_store(&json!({}), "about:blank", true), Some("about:blank".into()));
        assert_eq!(url_to_store(&json!({ "url": "" }), "", true), None);
        // A fragment change is a change, once; the same address again is not.
        assert_eq!(url_to_store(&props, "https://a.test/x#top", false), Some("https://a.test/x#top".into()));
        assert_eq!(url_to_store(&json!({ "url": "https://a.test/x#top" }), "https://a.test/x#top", true), None);
        // Whitespace around the stored value does not make it look changed.
        assert_eq!(url_to_store(&json!({ "url": " https://a.test/x " }), "https://a.test/x", false), None);
    }

    #[test]
    fn tab_label_prefers_title_then_host_then_browser() {
        assert_eq!(tab_label("  Rust docs \nmore", "https://doc.rust-lang.org/std"), "Rust docs");
        assert_eq!(tab_label("", "https://user:pw@example.com:8080/a?b#c"), "example.com:8080");
        assert_eq!(tab_label("  ", "http://localhost:3000"), "localhost:3000");
        assert_eq!(tab_label("", "https://a.test#frag"), "a.test");
        assert_eq!(tab_label("", "about:blank"), "Browser");
        assert_eq!(tab_label("", ""), "Browser");
    }

    #[test]
    fn only_a_page_that_gains_the_keyboard_takes_the_focus() {
        // Clicked into a page that Herdr had not focused.
        assert_eq!(page_focus_gain(None, Some("b"), Some("t")), Some("b".into()));
        assert_eq!(page_focus_gain(Some("a"), Some("b"), Some("a")), Some("b".into()));
        // Already focused, or nothing holds the keyboard.
        assert_eq!(page_focus_gain(None, Some("b"), Some("b")), None);
        assert_eq!(page_focus_gain(Some("a"), None, Some("a")), None);
        // Held since before: the model moved on and focus has not caught up.
        assert_eq!(page_focus_gain(Some("b"), Some("b"), Some("t")), None);
    }
}
