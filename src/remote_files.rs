//! The `remote.*` commands: the app's side of remote files (see docs/remote-files.md).
//! The mechanism is `remote_fs`, built with the `remote-files` feature on macOS.

use serde_json::{Value, json};
use std::time::Duration;

/// How long a command from the window thread waits for a mount; control-socket callers wait longer.
pub const WINDOW_WAIT: Duration = Duration::from_secs(1);
pub const CONTROL_WAIT: Duration = Duration::from_secs(4);

pub fn is_remote_command(name: &str) -> bool {
    matches!(name, "remote.mount" | "remote.path" | "remote.status" | "remote.unmount")
}

#[cfg(not(all(feature = "remote-files", target_os = "macos")))]
pub fn run(_name: &str, _args: &Value, _wait: Duration) -> Value {
    json!({ "error": "remote files are not available in this build (needs the remote-files feature, macOS)" })
}

/// At app start: unmount what a crashed run left. Nothing is mounted or connected here.
#[cfg(not(all(feature = "remote-files", target_os = "macos")))]
pub fn start() {}

#[cfg(not(all(feature = "remote-files", target_os = "macos")))]
pub fn quit() {}

#[cfg(all(feature = "remote-files", target_os = "macos"))]
mod real {
    use super::*;
    use crate::remote_fs::{Error, Machine, RemoteFiles};

    fn files() -> &'static RemoteFiles {
        crate::remote_fs::global(&crate::mods::app_dir().join("remote"))
    }

    /// The machines `hc machine ls` knows, as the mount needs them.
    fn machines() -> Result<Vec<Machine>, String> {
        let out = std::process::Command::new(crate::core_bin::path()).args(["machine", "ls", "--json"]).stdin(std::process::Stdio::null()).output().map_err(|e| format!("cannot run hc: {e}"))?;
        if !out.status.success() {
            return Err(format!("hc machine ls failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
        parse_machines(&out.stdout)
    }

    pub fn parse_machines(json_text: &[u8]) -> Result<Vec<Machine>, String> {
        let v: Value = serde_json::from_slice(json_text).map_err(|e| format!("hc machine ls: {e}"))?;
        Ok(v["machines"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| {
                Some(Machine { id: m["id"].as_str()?.to_string(), name: m["name"].as_str()?.to_string(), target: m["target"].as_str().or(m["host"].as_str())?.to_string(), root: "/".to_string() })
            })
            .collect())
    }

    fn find(name: &str) -> Result<Machine, String> {
        let all = machines()?;
        let known: Vec<String> = all.iter().map(|m| m.id.clone()).collect();
        // A machine forgotten with `hc machine rm` loses its mount.
        files().retain_blocking(&known);
        all.into_iter().find(|m| m.name == name || m.id == name).ok_or_else(|| format!("Herdr has no machine called {name}. See hc machine ls."))
    }

    fn explain(e: Error, name: &str) -> Value {
        match e {
            Error::Pending => json!({ "error": format!("{name} is still connecting; call again"), "state": "connecting" }),
            Error::Failed(why) => json!({ "error": why }),
        }
    }

    pub fn run(name: &str, args: &Value, wait: Duration) -> Value {
        let arg = |k: &str| args.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
        let machine_arg = || arg("machine").ok_or_else(|| format!("{name} needs machine"));
        match name {
            "remote.status" => {
                let mut status = files().status();
                if let Ok(all) = machines() {
                    let known: Vec<String> = all.iter().map(|m| m.id.clone()).collect();
                    files().retain_blocking(&known);
                    status = files().status();
                    let listed: Vec<String> = status["machines"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(String::from)).collect();
                    for m in all.iter().filter(|m| !listed.contains(&m.id)) {
                        status["machines"].as_array_mut().unwrap().push(json!({ "machine": m.name, "id": m.id, "state": "idle", "mounted": false }));
                    }
                }
                status
            }
            "remote.mount" => match machine_arg().and_then(find) {
                Ok(m) => match files().mount_blocking(&m, wait) {
                    Ok(path) => json!({ "machine": m.name, "path": path }),
                    Err(e) => explain(e, &m.name),
                },
                Err(e) => json!({ "error": e }),
            },
            "remote.path" => {
                let Some(remote) = arg("path") else { return json!({ "error": "remote.path needs path" }) };
                match machine_arg().and_then(find) {
                    Ok(m) => match files().path_blocking(&m, remote, wait) {
                        Ok(path) => json!({ "machine": m.name, "path": path }),
                        Err(e) => explain(e, &m.name),
                    },
                    Err(e) => json!({ "error": e }),
                }
            }
            "remote.unmount" => match machine_arg().and_then(find) {
                Ok(m) => match files().unmount_blocking(&m.id) {
                    Ok(was) => json!({ "machine": m.name, "unmounted": was }),
                    Err(e) => explain(e, &m.name),
                },
                Err(e) => json!({ "error": e }),
            },
            _ => json!({ "error": format!("unknown command {name:?}") }),
        }
    }

    pub fn start() {
        let base = crate::mods::app_dir().join("remote");
        if base.is_dir() {
            let _ = std::thread::Builder::new().name("herdr-remote-clean".into()).spawn(|| {
                for line in files().clean_stale() {
                    tracing::warn!("remote files: {line}");
                }
            });
        }
    }

    pub fn quit() {
        files().shutdown();
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn machines_come_from_hc_machine_ls() {
            let text = br#"{"machines":[{"host":"pve","id":"dc85","name":"pve","state":"connected","target":"herdr-remote","temporary":false},{"id":"x","name":"nohost"}]}"#;
            let all = parse_machines(text).unwrap();
            assert_eq!(all.len(), 1);
            assert_eq!((all[0].name.as_str(), all[0].target.as_str(), all[0].root.as_str()), ("pve", "herdr-remote", "/"));
            assert!(parse_machines(b"not json").is_err());
            assert!(parse_machines(b"{}").unwrap().is_empty());
        }
    }
}

#[cfg(all(feature = "remote-files", target_os = "macos"))]
pub use real::{quit, run, start};
