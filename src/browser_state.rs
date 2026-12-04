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
/// when it is empty (nothing committed yet) or already what the props say.
pub fn url_to_store(props: &Value, current: &str) -> Option<String> {
    let current = current.trim();
    if current.is_empty() || props.get("url").and_then(Value::as_str) == Some(current) {
        return None;
    }
    Some(current.to_owned())
}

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
        assert_eq!(url_to_store(&props, "https://a.test/"), None);
        assert_eq!(url_to_store(&props, " "), None);
        assert_eq!(url_to_store(&props, "https://a.test/next"), Some("https://a.test/next".into()));
        assert_eq!(url_to_store(&Value::Null, "https://b.test/"), Some("https://b.test/".into()));
    }
}
