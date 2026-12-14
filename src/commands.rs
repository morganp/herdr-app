//! Every command the app runs, defined once. Keys, menus, mods and
//! `herdr-app do` all run these; key checks, `herdr-app commands` and the docs come
//! from this list. Mods' own commands are `<mod>.<command>`.

use serde_json::{Value, json};

pub struct Arg {
    pub name: &'static str,
    pub required: bool,
}

pub struct Command {
    pub name: &'static str,
    pub args: &'static [Arg],
    pub about: &'static str,
}

const fn req(name: &'static str) -> Arg {
    Arg { name, required: true }
}

const fn opt(name: &'static str) -> Arg {
    Arg { name, required: false }
}

const fn cmd(name: &'static str, args: &'static [Arg], about: &'static str) -> Command {
    Command { name, args, about }
}

pub const COMMANDS: &[Command] = &[
    // What exists.
    cmd("space.new", &[opt("name"), opt("folder"), opt("tab"), opt("argv"), opt("task"), opt("machine"), opt("focus")],
        "Make a space: its name (default: none, so it's called after where its first terminal is), the folder its terminals start in (default: the focused terminal's), its first tab's name (default: none, so it's called by its number), optionally an agent (argv) and its first message (task), and the machine it lives on (`hc machine ls`; default the focused space's machine for keys and clicks, this computer for scripts; empty string: this computer; its terminals start in that machine's home unless folder). It is shown at once; focus false keeps the shown space and tab (with no space shown, the new space is shown)."),
    cmd("space.close", &[opt("id"), opt("confirmed")], "Close a space and end its terminals (asks first unless confirmed)."),
    cmd("space.rename", &[opt("id"), opt("name")], "Rename a space (asks the person when no name; an empty name: called after where its first terminal is again)."),
    cmd("space.move", &[req("id"), req("index")], "Move a space to a position (1 = first)."),
    cmd("tab.new", &[opt("name"), opt("space"), opt("folder"), opt("argv"), opt("task"), opt("mod"), opt("props"), opt("focus")],
        "Make a tab in a space (default: the selected one; name default: none, so it's called by its number) with a terminal in folder (default: the focused terminal's), optionally an agent (argv) and its first message (task); or with a mod as its only pane (`mod`, its `props`: a file, a board). It is shown at once; focus false adds it last in its space and keeps the shown space and the target space's selected tab. With no space open, a person's new tab starts a space (as space.new)."),
    cmd("tab.close", &[opt("id"), opt("confirmed")], "Close a tab and end its terminals."),
    cmd("tab.rename", &[opt("id"), opt("name")], "Rename a tab (asks the person when no name; an empty name: called by its number again)."),
    cmd("tab.move", &[opt("id"), opt("index"), opt("by")], "Move a tab (the active one if no id) to a position in its space (1 = first), or `by` places left (-) or right (+), wrapping."),
    cmd("pane.split", &[req("direction"), opt("pane"), opt("argv"), opt("mod"), opt("props")], "Split a pane (default: the focused one) \"right\" or \"down\" with a new terminal, or with a mod (`mod`, its `props`) beside it."),
    cmd("pane.close", &[opt("pane")], "Close a pane and end its terminal."),
    cmd("terminal.open", &[opt("argv"), opt("folder"), opt("place"), opt("name")], "Start a terminal: as a new tab (place \"tab\", default), or \"right\"/\"down\" of the focused pane."),
    cmd("browser.open", &[req("url"), opt("place"), opt("pane"), opt("terminal"), opt("space")], "Open a web page in a browser pane: as a new tab (place \"tab\"), or \"right\"/\"down\" of a pane (default \"right\"). The pane is `pane`, else the one showing `terminal`; herdr-app do fills in `$HC_TERMINAL_ID`, so the page opens in the space of the terminal that asked, else the focused pane. A new tab goes in `space`, else that pane's space. A url without a scheme gets https://. Needs a build with the browser feature (macOS)."),
    cmd("browser.back", &[opt("pane")], "Go back in a browser pane's history (default: the focused pane, which must be a browser pane). Needs a build with the browser feature (macOS)."),
    cmd("browser.forward", &[opt("pane")], "Go forward in a browser pane's history (default: the focused pane). Needs a build with the browser feature (macOS)."),
    cmd("browser.reload", &[opt("pane")], "Reload a browser pane's page (default: the focused pane). Needs a build with the browser feature (macOS)."),
    cmd("browser.stop", &[opt("pane")], "Stop a browser pane's page from loading (default: the focused pane). Needs a build with the browser feature (macOS)."),
    cmd("browser.navigate", &[opt("url"), opt("pane")], "Load a web address in a browser pane (default: the focused pane). A url without a scheme gets https://. Without a url, a person is asked for one, starting from the current address. Needs a build with the browser feature (macOS)."),
    cmd("browser.text", &[opt("pane"), opt("max")], "Read the visible text of a browser pane's page (default: the focused pane), returned as `text` with `url` and `title`. `max` caps the characters returned (default 100000, `truncated` says if it cut). Needs a build with the browser feature (macOS)."),
    cmd("browser.screenshot", &[opt("pane"), opt("path")], "Save a picture of what a browser pane's page shows (default: the focused pane) as a PNG at `path` (default: a file in the temp folder) and return `path`, `width` and `height`, so an agent can look at it. Needs a build with the browser feature (macOS)."),
    cmd("browser.click", &[opt("text"), opt("selector"), opt("pane")], "Click something on a browser pane's page (default: the focused pane): the button, link or other element showing `text` (as `browser.text` reads it; an exact match wins over a partial one, the first on the page wins among several), or the first element matching the CSS `selector`. Give one of the two. It is scrolled into view first. Returns the `element` clicked and how many `matches` there were. Needs a build with the browser feature (macOS)."),
    cmd("browser.type", &[opt("text"), opt("selector"), opt("clear"), opt("submit"), opt("pane")], "Type `text` into a field or editor on a browser pane's page (default: the focused pane): the one matching the CSS `selector`, or without it the one that has the focus on the page (after `browser.click` on it). The text goes in at the cursor; `clear: true` replaces what the field holds (alone, it empties the field), `submit: true` presses Enter afterwards. Returns the `element` typed into. Needs a build with the browser feature (macOS)."),
    cmd("browser.inspect", &[opt("pane"), opt("max")], "List what can be clicked or typed into on a browser pane's page (default: the focused pane): visible buttons, links, fields and other controls in the page, its open shadow roots and same-origin frames. Each element has a `label`, `tag`, `type` and `role` where known, `disabled` and `editable`, and a CSS `selector` when that selector picks out only this element for `browser.click` and `browser.type` (left out when it would be ambiguous). Field values are never read. `max` caps the elements (default 200, `truncated` and `count` say if it cut); `blocked_frames` names cross-origin frames it could not read. Changes nothing on the page. Needs a build with the browser feature (macOS)."),
    cmd("remote.mount", &[req("machine")], "Make a machine's files reachable as local paths for native apps (`hc machine ls`), mounting them privately on first use: no Finder or /Volumes entry, no copies; only the bytes an app touches cross the network. Returns the private root path. Calling it again returns the same path. Needs a build with the remote-files feature (macOS)."),
    cmd("remote.path", &[req("machine"), req("path")], "The local path of a file on a machine (an absolute path there), mounting the machine first when needed. Hand it to a native app. Needs a build with the remote-files feature (macOS)."),
    cmd("remote.status", &[], "State of every machine's remote files: disconnected, connecting, connected or failed (with the last error), whether it is mounted, its private path, and the bytes moved. A mounted machine also has `health` (ok, degraded, recovering or failed) with `health_detail`: the reason, the last probe's time, result and latency, the last recovery action and its result, and the recovery count; a wedged mount is probed and recovered by itself. Machines never used are idle. Needs a build with the remote-files feature (macOS)."),
    cmd("remote.unmount", &[req("machine")], "Unmount a machine's remote files and disconnect. They also unmount when Herdr quits and when the machine is removed. Needs a build with the remote-files feature (macOS)."),
    cmd("terminal.keep", &[req("terminal"), opt("place")], "Give a running terminal without a pane (a sub-agent) a pane: a new tab, or \"right\"/\"down\"."),
    cmd("terminal.park", &[req("terminal")], "Take a terminal's pane away and disable core keep; it keeps running (a sub-agent shows under its parent again)."),
    cmd("terminal.right_click", &[req("to"), opt("terminal")], "Where right-clicks in a terminal (default: the focused one) go when its program takes the mouse: \"program\" or \"menu\" (Herdr's, the default). Shift+right-click is always the menu."),
    cmd("terminal.pin", &[req("terminal"), req("pinned")], "Pin an agent to the top of the agent lists (pinned true) or unpin it (false). Pins are kept with the terminal, so every Herdr client shows them, and end with it."),
    cmd("terminal.kill", &[req("terminal")], "End a terminal and its sub-agents. Spare branches whose first sub-agent has a pane or a herdr.space label. Core still applies parent-lifetime rules."),
    // What you see.
    cmd("space.select", &[opt("index"), opt("id")], "Show a space (by position or id)."),
    cmd("space.next", &[], "Show the next space."),
    cmd("space.prev", &[], "Show the previous space."),
    cmd("tab.select", &[opt("index"), opt("id")], "Show a tab (by position in the space, or id)."),
    cmd("tab.settle", &[opt("id")], "Put a tab away on this screen (default: the shown one): out of the lists, still running. It comes back when shown or when an agent in it needs you."),
    cmd("tab.unsettle", &[opt("id")], "Bring a settled tab back to the lists."),
    cmd("tab.next", &[], "Show the next tab."),
    cmd("tab.prev", &[], "Show the previous tab."),
    cmd("pane.zoom", &[opt("pane")], "Show only this pane of its tab, or all again."),
    cmd("pane.rename", &[opt("pane"), opt("name")], "Name a pane (default: the focused one; asks the person when no name; an empty name: unnamed again)."),
    cmd("pane.focus", &[opt("pane"), opt("terminal")], "Focus a pane (or the pane showing a terminal)."),
    cmd("pane.go", &[req("direction")], "Focus the pane or focusable mod to the \"left\", \"right\", \"up\" or \"down\"."),
    cmd("pane.resize", &[req("direction"), opt("pane"), opt("px")], "Move the border of a pane (default: the focused one) \"left\", \"right\", \"up\" or \"down\" by px (default 40), like dragging the divider."),
    cmd("pane.swap", &[opt("direction"), opt("pane"), opt("target")], "Swap a pane (default: the focused one) with its neighbor in a direction, or with another pane of its tab (target). Give exactly one of direction or target."),
    cmd("terminal.peek", &[req("terminal")], "Peek at a running terminal over the tab, with keep-as-tab and close controls."),
    cmd("terminal.show", &[opt("terminal"), opt("pane")], "Show a terminal in a pane for now, in place of its own (no terminal: back)."),
    cmd("terminal.select_all", &[opt("terminal")], "Select a terminal's whole screen and scrollback (default: the focused one), ready to copy. On the alternate screen, select only that screen."),
    cmd("terminal.select", &[opt("terminal"), opt("at"), opt("to"), opt("mode")], "Start a terminal selection (default: the focused one), replacing the old selection. at defaults to \"cursor\" or takes {row, col}: zero-based cells, rows from the top of the history including the active screen. mode is \"cell\" (default), \"word\" or \"line\" (like double/triple click). With to: {row, col}, the endpoints are exact and the view follows to. Line mode with to selects whole screen rows. Mods read the inclusive endpoints from focused().selection or terminals(); selection.end is the moving end."),
    cmd("terminal.adjust_selection", &[opt("terminal"), req("direction")], "Move the selection's moving end: left, right, up, down, page_up, page_down, home, end, line_start or line_end. The view follows the moving end. Fails if there is no selection. Defaults to the focused terminal."),
    cmd("terminal.clear_selection", &[opt("terminal")], "Clear a terminal's selection (default: the focused one)."),
    cmd("terminal.copy", &[], "Copy the focused terminal's selection. With nothing selected, that key goes to the program."),
    cmd("terminal.scroll", &[opt("lines"), opt("pages"), opt("to"), opt("terminal")], "Scroll a terminal's view of its history (default: the focused one). Give exactly one of: lines (a whole number; negative goes up, toward history), pages (a number, fractions allowed; one page is the terminal's rows), to: \"top\" (oldest history) or \"bottom\" (the live screen). This scrolls Herdr's view, not the program."),
    cmd("terminal.send_key", &[req("keys"), opt("terminal")], "Send one key in keys.json syntax, such as ctrl-b, to a terminal (default: the focused one). It uses the program's current keyboard mode and goes through the same connection as typing. The terminal must have a view."),
    cmd("terminal.paste", &[], "Paste into the focused terminal (copied files as if dropped; an image alone as terminal.paste_image pastes it)."),
    cmd("terminal.paste_image", &[], "Ctrl+V: the clipboard's image as a file on the focused terminal's machine, when that's another one; on Windows, paste clipboard text; otherwise Ctrl+V goes to the terminal."),
    cmd("terminal.search", &[], "Search the focused terminal's screen and scrollback; the find bar and query stay with that terminal."),
    cmd("agent.focus", &[req("terminal")], "Show an agent (sub-agents too)."),
    cmd("agent.next", &[], "Show the next agent, in the order the agents list shows them."),
    cmd("agent.prev", &[], "Show the previous agent."),
    cmd("agent.select", &[req("index")], "Show an agent by position (1 = first), in the same navigation order as `agent.next`."),
    cmd("layout.switch", &[opt("name")], "Show a layout (layouts/<name>.json), or the next one."),
    cmd("layout.clone", &[req("name"), opt("as")], "Duplicate and show a layout, using the requested destination or the next available copy name."),
    cmd("mod.clone", &[req("name"), opt("as")], "Duplicate a mod as <name>-copy (or as)."),
    cmd("layout.set", &[req("layout")], "Replace a personal layout tree; shipped layouts accept only click/look fields (not structure)."),
    cmd("layout.toggle", &[req("id")], "Hide or show a layout node."),
    cmd("layout.show", &[req("id")], "Show a layout node."),
    cmd("layout.hide", &[req("id")], "Hide a layout node."),
    cmd("layout.resize", &[req("id"), opt("px"), opt("weight")], "Size a layout node."),
    cmd("layout.select", &[req("stack"), req("child")], "Show one child of a stack."),
    cmd("layout.reset", &[opt("name")], "Reset a shipped layout and its clicks (the old file is kept aside)."),
    cmd("mod.open", &[req("name")], "Toggle a mod as the overlay its mod.json describes; calling again closes it."),
    cmd("overlay.close", &[opt("id")], "Close an overlay (default: the top dialog or popup)."),
    // The app.
    cmd("app.help", &[], "Toggle the keys dialog."),
    cmd("app.welcome", &[], "Show the welcome again."),
    cmd("app.whats_new", &[], "Show what this release brought (it opens once by itself after an update)."),
    cmd("app.feedback", &[opt("message"), opt("from")], "Draft feedback for the person to review and send (from: person or agent)."),
    cmd("app.palette", &[], "Toggle the command palette: every command by name, with its key; calling again closes it."),
    cmd("app.settings", &[opt("section")], "Open Settings. Sections are look, machines, alerts, updates, privacy, and keyboard (macOS only)."),
    cmd("app.check_updates", &[], "Look for a newer Herdr and herdr-core now, even when automatic checks are off."),
    cmd("app.download_update", &[], "Download an available Herdr update and stage it for restart."),
    cmd("app.test_notification", &[], "Send a test system notification now (macOS asks for permission the first time)."),
    cmd("app.update_core", &[], "Update herdr-core to its latest release of this generation; terminals keep running."),
    cmd("app.reset", &[], "The escape hatch: set the shown layout and keys aside, back to the default screen."),
    cmd("app.theme", &[req("name")], "Use a theme (a preset or themes/<name>.json)."),
    cmd("app.zoom_in", &[], "Make everything bigger."),
    cmd("app.zoom_out", &[], "Make everything smaller."),
    cmd("app.zoom_reset", &[], "Back to normal size."),
    cmd("app.update", &[], "Restart into the update Herdr downloaded (your terminals keep running)."),
    cmd("app.restart", &[], "Restart Herdr without requiring a downloaded update (your terminals keep running)."),
    cmd("app.quit", &[], "Quit (macOS)."),
    cmd("app.hide", &[], "Hide the app (macOS)."),
    cmd("app.hide_others", &[], "Hide other apps (macOS)."),
    cmd("app.show_all", &[], "Show all apps (macOS)."),
    cmd("window.close", &[], "Close the window (on Linux, quits)."),
    cmd("window.minimize", &[], "Minimize the window."),
    cmd("window.maximize", &[], "Maximize the window, or back."),
];

pub fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}

/// A key's `name:value` shorthand: the value fills the first argument (a
/// number fills `index` when there is one).
pub fn shorthand(c: &Command, value: &str) -> Value {
    let index = value.parse::<u64>().ok().filter(|_| c.args.iter().any(|a| a.name == "index"));
    match (index, c.args.first()) {
        (Some(i), _) => json!({ "index": i }),
        (None, Some(a)) => json!({ a.name: value }),
        (None, None) => Value::Null,
    }
}

/// Reject misspelled arguments before a command can use its current-target default.
/// Null is the argument-free form used by keys and mods.
pub fn validate_args(c: &Command, args: &Value) -> Result<(), String> {
    let valid = if c.args.is_empty() { "none".into() } else { c.args.iter().map(|a| a.name).collect::<Vec<_>>().join(", ") };
    match args {
        Value::Null => Ok(()),
        Value::Object(args) => {
            let unknown: Vec<_> = args.keys().filter(|key| !c.args.iter().any(|a| a.name == key.as_str())).map(String::as_str).collect();
            if !unknown.is_empty() {
                return Err(format!("{}: unknown argument(s): {}; valid arguments: {valid}", c.name, unknown.join(", ")));
            }
            for (key, value) in args {
                if matches!(key.as_str(), "id" | "pane" | "space" | "terminal" | "target") && !value.is_string() && !value.is_null() {
                    return Err(format!("{}: argument {key} must be a string (or null to omit it)", c.name));
                }
            }
            Ok(())
        }
        _ => Err(format!("{}: arguments must be an object; valid arguments: {valid}", c.name)),
    }
}

/// The first required argument that's missing (an empty string counts as missing).
pub fn missing(c: &Command, args: &Value) -> Option<&'static str> {
    c.args.iter().filter(|a| a.required).map(|a| a.name).find(|k| match args.get(k) {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        _ => false,
    })
}

/// The arguments `browser.click`, `browser.type` and `browser.inspect` hand to the page script
/// (`browser_act.js`), checked: `{act, text?, selector?, clear?, submit?}` or `{act, max}`.
pub fn browser_act_args(name: &str, a: &Value) -> Result<Value, String> {
    if name == "browser.inspect" {
        let max = match a.get("max") {
            None | Some(Value::Null) => 200,
            Some(v) => v.as_u64().filter(|m| (1..=2000).contains(m)).ok_or("browser.inspect max is a number of elements from 1 to 2000")?,
        };
        return Ok(json!({ "act": "inspect", "max": max }));
    }
    // `--text 42` arrives as a number: what is typed or looked for is always text.
    let string = |key: &str| match a.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(v @ (Value::Number(_) | Value::Bool(_))) => Ok(Some(v.to_string())),
        Some(_) => Err(format!("{name} {key} must be text")),
    };
    let flag = |key: &str| match a.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("{name} {key} is true or false")),
    };
    let text = string("text")?;
    let selector = string("selector")?.filter(|s| !s.trim().is_empty());
    if name == "browser.click" {
        let text = text.filter(|t| !t.trim().is_empty());
        match (&text, &selector) {
            (Some(_), Some(_)) => Err("browser.click takes text or selector, not both".into()),
            (None, None) => Err("browser.click needs text (what the element shows) or selector (CSS)".into()),
            _ => Ok(json!({ "act": "click", "text": text, "selector": selector })),
        }
    } else {
        let (clear, submit) = (flag("clear")?, flag("submit")?);
        let text = text.unwrap_or_default();
        if text.is_empty() && !clear && !submit {
            return Err("browser.type needs text (or clear or submit)".into());
        }
        Ok(json!({ "act": "type", "text": text, "selector": selector, "clear": clear, "submit": submit }))
    }
}

/// The address a browser pane opens: trimmed, `https://` added when it has no scheme.
pub fn browser_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("a browser address needs a url".into());
    }
    if url.chars().any(char::is_whitespace) {
        return Err(format!("browser url {url:?} has spaces"));
    }
    let lower = url.to_ascii_lowercase();
    let has_scheme = lower.contains("://") || ["about:", "data:", "file:", "mailto:"].iter().any(|s| lower.starts_with(s));
    Ok(if has_scheme { url.to_owned() } else { format!("https://{url}") })
}

/// What a `browser.*` navigation command asks of a pane's web view.
#[derive(Debug, PartialEq)]
pub enum BrowserAction {
    Back,
    Forward,
    Reload,
    Stop,
    Navigate(String),
}

/// Reads a `browser.back|forward|reload|stop|navigate` command's arguments.
pub fn browser_action(name: &str, args: &Value) -> Result<BrowserAction, String> {
    match name {
        "browser.back" => Ok(BrowserAction::Back),
        "browser.forward" => Ok(BrowserAction::Forward),
        "browser.reload" => Ok(BrowserAction::Reload),
        "browser.stop" => Ok(BrowserAction::Stop),
        "browser.navigate" => match args.get("url").and_then(Value::as_str) {
            Some(url) if !url.trim().is_empty() => browser_url(url).map(BrowserAction::Navigate),
            _ => Err("browser.navigate needs a url".into()),
        },
        other => Err(format!("{other} is not a browser navigation command")),
    }
}

/// Where `browser.open` puts the page: a new tab, or a split of the focused pane (default right).
pub fn browser_place(place: Option<&str>) -> Result<&'static str, String> {
    match place {
        None | Some("right") => Ok("right"),
        Some("down") => Ok("down"),
        Some("tab") => Ok("tab"),
        Some(other) => Err(format!("browser.open place is \"tab\", \"right\" or \"down\", not {other:?}")),
    }
}

/// The list as data, for `herdr-app commands` and mods.
pub fn listing() -> Value {
    Value::Array(
        COMMANDS
            .iter()
            .map(|c| {
                let args: Vec<Value> = c.args.iter().map(|a| json!({ "name": a.name, "required": a.required })).collect();
                json!({ "name": c.name, "args": args, "about": c.about })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The guide agents read (written to the home folder) names every command.
    #[test]
    fn the_guide_names_every_command() {
        let guide = include_str!("../defaults/AGENTS.md");
        let missing: Vec<&str> = COMMANDS.iter().map(|c| c.name).filter(|n| !guide.contains(&format!("`{n}"))).collect();
        assert!(missing.is_empty(), "defaults/AGENTS.md (## Commands) doesn't name: {missing:?}");
    }

    #[test]
    fn unknown_arguments_are_rejected_for_every_command() {
        for c in COMMANDS {
            let error = validate_args(c, &json!({ "typo": "target" })).unwrap_err();
            assert!(error.contains(c.name), "{error}");
            assert!(error.contains("unknown argument(s): typo"), "{error}");
            assert!(error.contains("valid arguments:"), "{error}");
            assert!(validate_args(c, &Value::Null).is_ok());
            assert!(validate_args(c, &json!({})).is_ok());
            assert!(validate_args(c, &json!(["target"])).is_err());
            let args: serde_json::Map<String, Value> = c.args.iter().map(|a| (a.name.into(), json!("target"))).collect();
            assert!(validate_args(c, &Value::Object(args)).is_ok());
        }
        let close = find("space.close").unwrap();
        assert_eq!(validate_args(close, &json!({"space": "X", "confirmed": true})),
            Err("space.close: unknown argument(s): space; valid arguments: id, confirmed".into()));
        assert!(validate_args(close, &json!({"id": "X", "confirmed": true})).is_ok());
    }

    #[test]
    fn malformed_targets_cannot_fall_back_to_the_current_work() {
        for (name, arg) in [("tab.close", "id"), ("pane.close", "pane"), ("space.close", "id"), ("tab.new", "space"), ("terminal.show", "terminal"), ("pane.swap", "pane"), ("pane.swap", "target")] {
            let c = find(name).unwrap();
            for value in [json!(123), json!(false), json!([]), json!({"id": "target"})] {
                let error = validate_args(c, &json!({arg: value})).unwrap_err();
                assert!(error.contains(name) && error.contains(arg), "{error}");
            }
            // Null keeps its existing omitted-argument meaning for optional targets.
            for value in [Value::Null, json!("target")] {
                assert!(validate_args(c, &json!({arg: value})).is_ok());
            }
        }
    }

    #[test]
    fn names_are_unique_and_shorthand_fills_the_first_argument() {
        let mut names: Vec<&str> = COMMANDS.iter().map(|c| c.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), COMMANDS.len());
        assert_eq!(shorthand(find("tab.select").unwrap(), "3"), json!({ "index": 3 }));
        assert_eq!(shorthand(find("agent.select").unwrap(), "3"), json!({ "index": 3 }));
        assert_eq!(shorthand(find("pane.split").unwrap(), "right"), json!({ "direction": "right" }));
        let move_ = find("space.move").unwrap();
        assert_eq!(missing(move_, &json!({ "id": " ", "index": 1 })), Some("id"));
        assert_eq!(missing(move_, &json!({ "id": "sp1", "index": 1 })), None);
        // Names are optional: none is Herdr's automatic one.
        assert_eq!(missing(find("space.new").unwrap(), &json!({})), None);
    }

    #[test]
    fn browser_open_normalizes_its_url_and_place() {
        assert_eq!(browser_url("  example.com/a "), Ok("https://example.com/a".into()));
        assert_eq!(browser_url("localhost:3000"), Ok("https://localhost:3000".into()));
        assert_eq!(browser_url("http://localhost:3000"), Ok("http://localhost:3000".into()));
        assert_eq!(browser_url("about:blank"), Ok("about:blank".into()));
        assert!(browser_url("   ").is_err());
        assert!(browser_url("a b").is_err());
        assert_eq!(browser_place(None), Ok("right"));
        assert_eq!(browser_place(Some("tab")), Ok("tab"));
        assert_eq!(browser_place(Some("down")), Ok("down"));
        assert!(browser_place(Some("left")).is_err());
        let open = find("browser.open").unwrap();
        assert_eq!(missing(open, &json!({})), Some("url"));
        assert_eq!(missing(open, &json!({ "url": "example.com" })), None);
        assert_eq!(shorthand(open, "example.com"), json!({ "url": "example.com" }));
    }

    #[test]
    fn browser_capture_commands_are_listed() {
        let text = find("browser.text").unwrap();
        assert_eq!(text.args.iter().map(|a| a.name).collect::<Vec<_>>(), ["pane", "max"]);
        assert!(text.args.iter().all(|a| !a.required));
        let shot = find("browser.screenshot").unwrap();
        assert_eq!(shot.args.iter().map(|a| a.name).collect::<Vec<_>>(), ["pane", "path"]);
        assert!(shot.args.iter().all(|a| !a.required));
    }

    #[test]
    fn browser_act_commands_check_their_arguments() {
        let click = find("browser.click").unwrap();
        assert_eq!(shorthand(click, "Sign in"), json!({ "text": "Sign in" }));
        assert_eq!(validate_args(click, &json!({ "text": "OK", "pane": "p1" })), Ok(()));
        assert!(validate_args(click, &json!({ "x": 1 })).is_err());
        assert_eq!(browser_act_args("browser.click", &json!({ "text": "OK" })), Ok(json!({ "act": "click", "text": "OK", "selector": null })));
        assert_eq!(browser_act_args("browser.click", &json!({ "selector": "#go" })), Ok(json!({ "act": "click", "text": null, "selector": "#go" })));
        assert_eq!(browser_act_args("browser.click", &json!({ "text": 7 })), Ok(json!({ "act": "click", "text": "7", "selector": null })));
        assert!(browser_act_args("browser.click", &json!({})).is_err());
        assert!(browser_act_args("browser.click", &json!({ "text": "  " })).is_err());
        assert!(browser_act_args("browser.click", &json!({ "text": "OK", "selector": "#go" })).is_err());
        assert!(browser_act_args("browser.click", &json!({ "selector": ["a"] })).is_err());

        let kind = find("browser.type").unwrap();
        assert_eq!(shorthand(kind, "hello"), json!({ "text": "hello" }));
        assert_eq!(
            browser_act_args("browser.type", &json!({ "text": "hi\nthere", "selector": "textarea", "clear": true })),
            Ok(json!({ "act": "type", "text": "hi\nthere", "selector": "textarea", "clear": true, "submit": false }))
        );
        assert_eq!(browser_act_args("browser.type", &json!({ "text": 42, "submit": true })), Ok(json!({ "act": "type", "text": "42", "selector": null, "clear": false, "submit": true })));
        assert_eq!(browser_act_args("browser.type", &json!({ "clear": true })), Ok(json!({ "act": "type", "text": "", "selector": null, "clear": true, "submit": false })));
        assert!(browser_act_args("browser.type", &json!({})).is_err());
        assert!(browser_act_args("browser.type", &json!({ "text": "x", "clear": "yes" })).is_err());

        let inspect = find("browser.inspect").unwrap();
        assert_eq!(inspect.args.iter().map(|a| a.name).collect::<Vec<_>>(), ["pane", "max"]);
        assert!(inspect.args.iter().all(|a| !a.required));
        assert_eq!(browser_act_args("browser.inspect", &json!({})), Ok(json!({ "act": "inspect", "max": 200 })));
        assert_eq!(browser_act_args("browser.inspect", &json!({ "max": 5, "pane": "p1" })), Ok(json!({ "act": "inspect", "max": 5 })));
        assert!(browser_act_args("browser.inspect", &json!({ "max": 0 })).is_err());
        assert!(browser_act_args("browser.inspect", &json!({ "max": "lots" })).is_err());
    }

    #[test]
    fn browser_navigation_commands_parse_their_arguments() {
        for name in ["browser.back", "browser.forward", "browser.reload", "browser.stop", "browser.navigate"] {
            let c = find(name).unwrap();
            assert_eq!(validate_args(c, &json!({ "pane": "p1" })), Ok(()));
            assert!(validate_args(c, &json!({ "pane": 3 })).is_err());
            assert!(validate_args(c, &json!({ "tab": "t1" })).is_err());
            assert_eq!(missing(c, &json!({})), None);
        }
        assert_eq!(browser_action("browser.back", &json!({})), Ok(BrowserAction::Back));
        assert_eq!(browser_action("browser.forward", &Value::Null), Ok(BrowserAction::Forward));
        assert_eq!(browser_action("browser.reload", &json!({})), Ok(BrowserAction::Reload));
        assert_eq!(browser_action("browser.stop", &json!({})), Ok(BrowserAction::Stop));
        assert_eq!(browser_action("browser.navigate", &json!({ "url": " example.com/x " })), Ok(BrowserAction::Navigate("https://example.com/x".into())));
        assert!(browser_action("browser.navigate", &json!({})).is_err());
        assert!(browser_action("browser.navigate", &json!({ "url": "  " })).is_err());
        assert!(browser_action("browser.navigate", &json!({ "url": "a b" })).is_err());
        assert!(browser_action("browser.open", &json!({})).is_err());
    }
}
