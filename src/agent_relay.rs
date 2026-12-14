//! Lets agents on a machine Herdr reaches over ssh drive this window (`agent_relay`
//! in settings.json): `herdr-app do ...` there works as it does here.
//!
//! For each such machine, while it is connected:
//! - a socket in `<app home>/relay/` passes each request to the window's control
//!   socket, after fitting it to the machine (its terminal ids, its file paths);
//! - `ssh -N -R` forwards `~/.herdr-app/app.sock` there to that socket;
//! - `hc exec` installs `~/.herdr-app/bin/herdr-app` there (a Python stand-in that
//!   talks to the forwarded socket), linked from `~/.local/bin/herdr-app` when that
//!   name is free, with the window manual it prints for `herdr-app --skill`.
//!
//! The stock herdr-core skill already tells agents to run `herdr-app --skill`, so
//! agents there find the window's commands without anything else installed.
//! Machines added with `--via` (no ssh) are skipped.

#[cfg(not(unix))]
pub fn start() {}

#[cfg(not(unix))]
pub fn quit() {}

#[cfg(unix)]
pub use real::{quit, start, status};

/// Each `agent_relay` machine's relay, for `herdr-app status`: empty when the setting is.
#[cfg(not(unix))]
pub fn status() -> serde_json::Value {
    let wanted = crate::settings::agent_relay_setting();
    serde_json::Value::Object(wanted.into_iter().map(|m| (m, serde_json::json!({ "state": "unsupported", "error": "the agent relay needs macOS or Linux" }))).collect())
}

/// A machine as `hc machine ls --json` lists it, when it can carry a relay.
#[derive(Clone, Debug, PartialEq)]
pub struct Machine {
    pub id: String,
    pub name: String,
    pub target: String,
}

/// The connected ssh machines among `listing` that `wanted` names (by name or id).
pub fn relayed(listing: &serde_json::Value, wanted: &[String]) -> Vec<Machine> {
    listing["machines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["state"] == "connected" && m["via"] != true)
        .filter_map(|m| {
            let machine = Machine { id: m["id"].as_str()?.to_owned(), name: m["name"].as_str()?.to_owned(), target: m["target"].as_str().or(m["host"].as_str())?.to_owned() };
            wanted.iter().any(|w| *w == machine.name || *w == machine.id).then_some(machine)
        })
        .collect()
}

/// Why `wanted` (a name or id in `agent_relay`) has no relay, from `hc machine ls --json`.
pub fn not_relayed(listing: &serde_json::Value, wanted: &str) -> String {
    let found = listing["machines"].as_array().into_iter().flatten().find(|m| m["name"] == wanted || m["id"] == wanted);
    match found {
        None => format!("no machine called {wanted} (see hc machine ls)"),
        Some(m) if m["via"] == true => "not an ssh machine (added with --via): it cannot carry a relay".to_owned(),
        Some(m) => format!("the machine is {}", m["state"].as_str().unwrap_or("not connected")),
    }
}

/// A picture the window saves here that belongs at `remote` on the machine.
#[derive(Debug, PartialEq)]
pub struct Copy {
    pub local: std::path::PathBuf,
    pub remote: String,
}

/// Fits a request from `machine` to this window: a bare terminal id is one of the
/// machine's (`t9` there is `pve/t9` here), and a screenshot is saved at `local`
/// and copied to the path the agent gave (default: `remote_default`).
pub fn fit_request(cmd: &mut serde_json::Value, machine: &str, local: std::path::PathBuf, remote_default: &str) -> Option<Copy> {
    use serde_json::Value;
    if let Some(args) = cmd.get_mut("args").and_then(Value::as_object_mut)
        && let Some(Value::String(terminal)) = args.get_mut("terminal")
        && !terminal.is_empty()
        && !terminal.contains('/')
    {
        *terminal = format!("{machine}/{terminal}");
    }
    if let Some(path) = cmd.get_mut("shot") {
        let remote = path.as_str().filter(|p| p.starts_with('/')).unwrap_or(remote_default).to_owned();
        *path = Value::String(local.display().to_string());
        return Some(Copy { local, remote });
    }
    if cmd.get("do").and_then(Value::as_str) == Some("browser.screenshot") {
        if !cmd.get("args").is_some_and(Value::is_object) {
            cmd["args"] = serde_json::json!({});
        }
        let args = cmd["args"].as_object_mut()?;
        let remote = args.get("path").and_then(Value::as_str).filter(|p| p.starts_with('/')).unwrap_or(remote_default).to_owned();
        args.insert("path".into(), Value::String(local.display().to_string()));
        return Some(Copy { local, remote });
    }
    None
}

/// What the agent reads: the manual with a note on where it is.
pub fn remote_skill(machine: &str) -> String {
    format!(
        "> You are on the machine `{machine}`. `herdr-app` here relays to the Herdr window on the\n\
         > person's computer (Herdr's `agent_relay` setting). Commands act on that window; your\n\
         > terminal ids (`$HC_TERMINAL_ID`) are matched to it, and `browser.screenshot --path` and\n\
         > `herdr-app shot` write the picture here. Other paths in arguments (a layout file, a\n\
         > folder for this computer) mean files on the person's computer.\n\n{}",
        include_str!("SKILL.md")
    )
}

#[cfg(unix)]
mod real {
    use super::*;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    const POLL: Duration = Duration::from_secs(5);
    const MAX_BACKOFF: Duration = Duration::from_secs(60);
    const CLIENT: &str = include_str!("agent_relay_client.py");

    struct Relay {
        machine: Machine,
        listener: Option<Listener>,
        ssh: Option<Child>,
        retry_at: Instant,
        backoff: Duration,
        /// Why the last attempt failed or the last ssh ended.
        error: Option<String>,
    }

    struct Listener {
        path: PathBuf,
        stop: Arc<AtomicBool>,
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = UnixStream::connect(&self.path); // wakes the accept loop
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn relays() -> &'static Mutex<BTreeMap<String, Relay>> {
        static RELAYS: OnceLock<Mutex<BTreeMap<String, Relay>>> = OnceLock::new();
        RELAYS.get_or_init(Default::default)
    }

    static QUITTING: AtomicBool = AtomicBool::new(false);

    /// What `status()` reports: written by the relay thread, read by the window, kept
    /// apart from the relays so a slow connect never holds the window up.
    fn states() -> &'static Mutex<serde_json::Map<String, Value>> {
        static STATES: OnceLock<Mutex<serde_json::Map<String, Value>>> = OnceLock::new();
        STATES.get_or_init(Default::default)
    }

    fn set_state(name: &str, state: Value) {
        states().lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(name.to_owned(), state);
    }

    /// Each `agent_relay` machine: `{state: "up" | "connecting" | "failed" | "waiting", error?, machine?}`.
    pub fn status() -> Value {
        let wanted = crate::settings::agent_relay_setting();
        let known = states().lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        Value::Object(wanted.into_iter().map(|w| {
            let state = known.get(&w).cloned().unwrap_or_else(|| json!({ "state": "connecting" }));
            (w, state)
        }).collect())
    }

    fn dir() -> PathBuf {
        crate::mods::app_dir().join("relay")
    }

    pub fn start() {
        let _ = std::thread::Builder::new().name("herdr-agent-relay".into()).spawn(|| {
            // An ssh a crashed run left forwards to a socket nobody serves: end it.
            let _ = Command::new("pkill").args(["-f", "--", &format!("-R .*:{}/", dir().display())]).stdin(Stdio::null()).stderr(Stdio::null()).status();
            while !QUITTING.load(Ordering::SeqCst) {
                tick();
                std::thread::sleep(POLL);
            }
        });
    }

    /// Ends every forward. The machines keep their files; a stale socket there
    /// answers "no Herdr window reachable" and is replaced on the next connect.
    pub fn quit() {
        QUITTING.store(true, Ordering::SeqCst);
        // A connect in progress holds the lock for seconds: quitting does not wait for it
        // (the next start ends an ssh left behind).
        let Ok(mut all) = relays().try_lock() else { return };
        for (_, mut relay) in std::mem::take(&mut *all) {
            stop_ssh(&mut relay);
        }
    }

    fn tick() {
        if QUITTING.load(Ordering::SeqCst) {
            return;
        }
        let wanted = crate::settings::agent_relay_setting();
        let mut all = relays().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if wanted.is_empty() && all.is_empty() {
            states().lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
            return;
        }
        let listing = if wanted.is_empty() { Ok(json!({ "machines": [] })) } else { list_machines() };
        let machines = match &listing {
            Ok(listing) => relayed(listing, &wanted),
            Err(e) => {
                tracing::warn!("agent relay: {e}");
                // Unknown: keep what runs, start nothing.
                all.values().map(|r| r.machine.clone()).collect()
            }
        };
        all.retain(|name, relay| {
            let keep = machines.iter().any(|m| m == &relay.machine);
            if !keep {
                tracing::info!("agent relay: stopping {name}");
                stop_ssh(relay);
                // Best effort: agents there then hear "no Herdr window reachable" at once.
                let machine = relay.machine.clone();
                std::thread::spawn(move || drop(remote(&machine, r#"rm -f "$HOME/.herdr-app/app.sock""#, &[], None)));
            }
            keep
        });
        // The entries `status()` shows, one per name in the setting.
        let mut shown = serde_json::Map::new();
        for w in &wanted {
            let state = match (machines.iter().find(|m| m.name == *w || m.id == *w), &listing) {
                (Some(m), _) => json!({ "state": "connecting", "machine": m.name }),
                (None, Ok(listing)) => json!({ "state": "waiting", "error": not_relayed(listing, w) }),
                (None, Err(e)) => json!({ "state": "waiting", "error": e }),
            };
            shown.insert(w.clone(), state);
        }
        *states().lock().unwrap_or_else(std::sync::PoisonError::into_inner) = shown.clone();
        for machine in machines {
            let keys: Vec<String> = wanted.iter().filter(|w| **w == machine.name || **w == machine.id).cloned().collect();
            let relay = all.entry(machine.name.clone()).or_insert_with(|| Relay { machine, listener: None, ssh: None, retry_at: Instant::now(), backoff: POLL, error: None });
            if relay.ssh.is_none() && Instant::now() >= relay.retry_at {
                for k in &keys {
                    set_state(k, json!({ "state": "connecting", "machine": relay.machine.name }));
                }
            }
            keep_up(relay);
            let state = match (&relay.ssh, &relay.error) {
                (Some(_), _) => json!({ "state": "up", "machine": relay.machine.name }),
                (None, Some(e)) => json!({ "state": "failed", "machine": relay.machine.name, "error": e, "retry_in_s": relay.retry_at.saturating_duration_since(Instant::now()).as_secs() }),
                (None, None) => json!({ "state": "connecting", "machine": relay.machine.name }),
            };
            for k in &keys {
                set_state(k, state.clone());
            }
        }
    }

    fn list_machines() -> Result<Value, String> {
        let out = Command::new(crate::core_bin::path()).args(["machine", "ls", "--json"]).stdin(Stdio::null()).output().map_err(|e| format!("cannot run hc: {e}"))?;
        if !out.status.success() {
            return Err(format!("hc machine ls failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        serde_json::from_slice(&out.stdout).map_err(|e| format!("hc machine ls: {e}"))
    }

    fn stop_ssh(relay: &mut Relay) {
        if let Some(mut child) = relay.ssh.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        relay.listener = None;
    }

    fn keep_up(relay: &mut Relay) {
        if let Some(child) = relay.ssh.as_mut() {
            match child.try_wait() {
                Ok(None) => return,
                Ok(Some(status)) => {
                    let why = std::fs::read_to_string(log_path(&relay.machine)).unwrap_or_default();
                    let why = why.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned();
                    tracing::warn!("agent relay: ssh to {} ended ({status}): {why}", relay.machine.name);
                    relay.error = Some(if why.is_empty() { format!("ssh ended ({status})") } else { format!("ssh ended: {why}") });
                }
                Err(e) => {
                    tracing::warn!("agent relay: ssh to {}: {e}", relay.machine.name);
                    relay.error = Some(format!("ssh: {e}"));
                }
            }
            relay.ssh = None;
            relay.retry_at = Instant::now() + relay.backoff;
            relay.backoff = (relay.backoff * 2).min(MAX_BACKOFF);
        }
        if Instant::now() < relay.retry_at {
            return;
        }
        match connect(relay) {
            Ok(child) => {
                tracing::info!("agent relay: {} can drive this window", relay.machine.name);
                relay.ssh = Some(child);
                relay.backoff = POLL;
                relay.error = None;
            }
            Err(e) => {
                tracing::warn!("agent relay: {}: {e}", relay.machine.name);
                relay.error = Some(e);
                relay.retry_at = Instant::now() + relay.backoff;
                relay.backoff = (relay.backoff * 2).min(MAX_BACKOFF);
            }
        }
    }

    fn log_path(machine: &Machine) -> PathBuf {
        dir().join(format!("{}.log", safe(&machine.name)))
    }

    /// A machine name as a file name.
    fn safe(name: &str) -> String {
        name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
    }

    fn connect(relay: &mut Relay) -> Result<Child, String> {
        let machine = relay.machine.clone();
        let dir = dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        if relay.listener.is_none() {
            relay.listener = Some(listen(&machine, dir.join(format!("{}.sock", safe(&machine.name))))?);
        }
        let home = prepare(&machine)?;
        install(&machine)?;
        let local = &relay.listener.as_ref().expect("listening").path;
        let log = std::fs::File::create(log_path(&machine)).map_err(|e| format!("cannot write the relay log: {e}"))?;
        Command::new("ssh")
            .args(["-N", "-T", "-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3", "-o", "LogLevel=ERROR", "-R"])
            .arg(format!("{home}/.herdr-app/app.sock:{}", local.display()))
            .arg(&machine.target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .map_err(|e| format!("cannot start ssh: {e}"))
    }

    /// Runs `script` there with `sh`, feeding it `input`; its output, or why it failed.
    fn remote(machine: &Machine, script: &str, args: &[&str], input: Option<&[u8]>) -> Result<String, String> {
        let mut cmd = Command::new(crate::core_bin::path());
        cmd.args(["exec", "--on", &machine.name]);
        if input.is_some() {
            cmd.arg("-i");
        }
        cmd.args(["sh", "-c", script, "herdr-relay"]).args(args);
        let mut child = cmd.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("cannot run hc: {e}"))?;
        if let Some(input) = input {
            let mut stdin = child.stdin.take().expect("piped");
            stdin.write_all(input).map_err(|e| format!("hc exec: {e}"))?;
        }
        let out = child.wait_with_output().map_err(|e| format!("hc exec: {e}"))?;
        if !out.status.success() {
            return Err(format!("{} (on {})", String::from_utf8_lossy(&out.stderr).trim(), machine.name));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    /// Makes `~/.herdr-app` there (private) without a stale socket in it; its home folder.
    fn prepare(machine: &Machine) -> Result<String, String> {
        const SCRIPT: &str = r#"umask 077; d="$HOME/.herdr-app"; mkdir -p "$d/bin" && chmod 700 "$d" && rm -f "$d/app.sock" || exit 1
command -v python3 >/dev/null 2>&1 || { echo "python3 is missing there: the herdr-app stand-in needs it" >&2; exit 3; }
printf '%s\n' "$HOME""#;
        let home = remote(machine, SCRIPT, &[], None)?;
        if !home.starts_with('/') || home.contains(':') {
            return Err(format!("unexpected home folder {home:?}"));
        }
        Ok(home)
    }

    fn install(machine: &Machine) -> Result<(), String> {
        const WRITE: &str = r#"umask 077; t="$HOME/.herdr-app/$1"; cat > "$t.new" && chmod "$2" "$t.new" && mv -f "$t.new" "$t""#;
        let commands = serde_json::to_string_pretty(&crate::commands::listing()).unwrap_or_default() + "\n";
        for (name, mode, body) in [("bin/herdr-app", "700", CLIENT.to_owned()), ("SKILL.md", "600", remote_skill(&machine.name)), ("AGENTS.md", "600", include_str!("../defaults/AGENTS.md").to_owned()), ("commands.json", "600", commands)] {
            remote(machine, WRITE, &[name, mode], Some(body.as_bytes()))?;
        }
        // On the PATH agents use, unless something else already has the name.
        const LINK: &str = r#"s="$HOME/.herdr-app/bin/herdr-app"; t="$HOME/.local/bin/herdr-app"; mkdir -p "$HOME/.local/bin"
if [ ! -e "$t" ] && [ ! -L "$t" ] || [ "$(readlink "$t")" = "$s" ]; then ln -sfn "$s" "$t"; echo linked; else echo taken; fi"#;
        if remote(machine, LINK, &[], None)? == "taken" {
            tracing::warn!("agent relay: {}: ~/.local/bin/herdr-app is something else; agents there need ~/.herdr-app/bin/herdr-app", machine.name);
        }
        Ok(())
    }

    fn listen(machine: &Machine, path: PathBuf) -> Result<Listener, String> {
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).map_err(|e| format!("cannot serve {}: {e}", path.display()))?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        let stop = Arc::new(AtomicBool::new(false));
        let (flag, machine) = (stop.clone(), machine.clone());
        std::thread::Builder::new()
            .name(format!("herdr-agent-relay-{}", machine.name))
            .spawn(move || {
                for stream in listener.incoming() {
                    if flag.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else { continue };
                    let machine = machine.clone();
                    std::thread::spawn(move || serve(stream, &machine));
                }
            })
            .map_err(|e| format!("cannot start the relay: {e}"))?;
        Ok(Listener { path, stop })
    }

    fn serve(stream: UnixStream, machine: &Machine) {
        let mut line = String::new();
        if BufReader::new(&stream).read_line(&mut line).is_err() {
            return;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(mut cmd) => {
                static SHOTS: AtomicU64 = AtomicU64::new(0);
                let local = std::env::temp_dir().join(format!("herdr-relay-{}-{}-{}.png", safe(&machine.name), std::process::id(), SHOTS.fetch_add(1, Ordering::SeqCst)));
                let copy = fit_request(&mut cmd, &machine.name, local, "~/.herdr-app/shot.png");
                let mut reply = ask_window(&cmd);
                if let Some(copy) = copy {
                    deliver(machine, &copy, &mut reply);
                }
                reply
            }
            Err(e) => json!({ "error": format!("bad request: {e}") }),
        };
        let _ = (&stream).write_all(format!("{reply}\n").as_bytes());
    }

    fn ask_window(cmd: &Value) -> Value {
        let Ok(mut stream) = UnixStream::connect(crate::control::socket()) else { return json!({ "error": "the Herdr window is not serving its control socket" }) };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(80)));
        let mut line = String::new();
        if stream.write_all(format!("{cmd}\n").as_bytes()).is_err() || BufReader::new(&stream).read_line(&mut line).is_err() {
            return json!({ "error": "the window hung up" });
        }
        serde_json::from_str(&line).unwrap_or_else(|_| json!({ "error": "the window gave a bad answer" }))
    }

    /// Copies a picture the window saved to where the agent asked for it there.
    fn deliver(machine: &Machine, copy: &Copy, reply: &mut Value) {
        if reply.get("error").is_some() {
            let _ = std::fs::remove_file(&copy.local);
            return;
        }
        let sent = std::fs::read(&copy.local).map_err(|e| format!("cannot read the picture: {e}")).and_then(|png| {
            const WRITE: &str = r#"p="$1"; case "$p" in "~/"*) p="$HOME/${p#\~/}";; esac; umask 077; cat > "$p.herdr-new" && mv -f "$p.herdr-new" "$p" && printf '%s\n' "$p""#;
            remote(machine, WRITE, &[&copy.remote], Some(&png))
        });
        let _ = std::fs::remove_file(&copy.local);
        match sent {
            Ok(path) => reply["path"] = Value::String(path),
            Err(e) => *reply = json!({ "error": format!("the picture was taken but could not be copied to {}: {e}", copy.remote) }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    #[test]
    fn only_connected_ssh_machines_that_are_named_relay() {
        let listing = json!({"machines": [
            {"id": "dc85", "name": "pve", "state": "connected", "target": "herdr-remote", "via": false},
            {"id": "aa11", "name": "box", "state": "disconnected", "target": "box"},
            {"id": "bb22", "name": "wsl", "state": "connected", "host": "wsl", "via": true},
            {"id": "cc33", "name": "vps", "state": "connected", "host": "vps.example"},
        ]});
        let names = |wanted: &[&str]| relayed(&listing, &wanted.iter().map(|w| w.to_string()).collect::<Vec<_>>()).into_iter().map(|m| (m.name, m.target)).collect::<Vec<_>>();
        assert_eq!(names(&["pve", "box", "wsl"]), [("pve".to_owned(), "herdr-remote".to_owned())]);
        assert_eq!(names(&["cc33"]), [("vps".to_owned(), "vps.example".to_owned())]);
        assert!(names(&[]).is_empty());
    }

    #[test]
    fn a_machine_without_a_relay_says_why() {
        let listing = json!({"machines": [
            {"id": "aa11", "name": "box", "state": "disconnected", "target": "box"},
            {"id": "bb22", "name": "wsl", "state": "connected", "via": true},
        ]});
        assert_eq!(not_relayed(&listing, "box"), "the machine is disconnected");
        assert_eq!(not_relayed(&listing, "bb22"), "not an ssh machine (added with --via): it cannot carry a relay");
        assert_eq!(not_relayed(&listing, "nope"), "no machine called nope (see hc machine ls)");
    }

    #[test]
    fn requests_are_fitted_to_the_machine() {
        let local = PathBuf::from("/tmp/x.png");
        let mut open = json!({"do": "browser.open", "args": {"url": "example.com", "terminal": "t9"}});
        assert_eq!(fit_request(&mut open, "pve", local.clone(), "~/.herdr-app/shot.png"), None);
        assert_eq!(open["args"]["terminal"], "pve/t9");
        let mut qualified = json!({"do": "terminal.keep", "args": {"terminal": "vps/t2"}});
        fit_request(&mut qualified, "pve", local.clone(), "d");
        assert_eq!(qualified["args"]["terminal"], "vps/t2");

        let mut shot = json!({"do": "browser.screenshot", "args": {"pane": "p1", "path": "/home/m/page.png"}});
        assert_eq!(fit_request(&mut shot, "pve", local.clone(), "d"), Some(Copy { local: local.clone(), remote: "/home/m/page.png".into() }));
        assert_eq!(shot["args"]["path"], "/tmp/x.png");
        let mut bare = json!({"do": "browser.screenshot", "args": null});
        assert_eq!(fit_request(&mut bare, "pve", local.clone(), "~/.herdr-app/shot.png").unwrap().remote, "~/.herdr-app/shot.png");
        assert_eq!(bare["args"]["path"], "/tmp/x.png");

        let mut window = json!({"shot": "/home/m/w.png"});
        assert_eq!(fit_request(&mut window, "pve", local.clone(), "d").unwrap().remote, "/home/m/w.png");
        assert_eq!(window["shot"], "/tmp/x.png");
        let mut status = json!({"status": true});
        assert_eq!(fit_request(&mut status, "pve", local, "d"), None);
        assert_eq!(status, json!({"status": true}));
    }

    #[test]
    fn the_remote_manual_says_where_it_is() {
        let skill = remote_skill("pve");
        assert!(skill.starts_with("> You are on the machine `pve`."));
        assert!(skill.contains("browser.inspect"));
    }
}
