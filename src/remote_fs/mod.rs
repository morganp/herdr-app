//! Files on saved machines as local paths: an NFSv3 server whose store is SFTP over the
//! system `ssh`, mounted privately (no root, hidden from Finder).
//! See docs/remote-files.md. This module uses nothing else of the app, so tests
//! and `examples/remote_fs_check.rs` can include it alone.
//!
//! The server listens on a unix socket, not a TCP port, and only the kernel's NFS client
//! may talk to it (`access.rs`):
//!
//! - the socket sits in our `0700` directory, so no other user's process can connect itself
//!   (the kernel client connects with root's rights, so the directory alone does not stop a
//!   `mount_nfs` of the same path: the MOUNT rule below does);
//! - every connection is checked before a byte is read: only the kernel client (peer pid 0,
//!   uid 0) is served, so a process that connects itself, of any user, is closed at once;
//! - MOUNT answers once per `arm_mount`, for the export only, so nobody can mount a second time;
//! - file handles carry a MAC under a per-mount secret (`inodes.rs`), so none can be made up;
//! - NFS calls whose AUTH_SYS uid is not ours (or root's) are refused.
//!
//! Same-uid processes are not fully excluded; the threat model in the doc says what stays open.

mod access;
mod backend;
mod backoff;
mod health;
#[cfg(test)]
mod fake;
mod inodes;
mod mount;
mod nfs;
mod sftp;
mod state;
mod supervisor;

use backend::Connector;
use nfsserve::unix::NFSUnixListener;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use supervisor::{Config, Supervisor};
use tokio::runtime::Runtime;
use tokio::sync::Notify;

/// How long a first connection may take before `mount` gives up with ssh's message.
const CONNECT_WAIT: Duration = Duration::from_secs(25);
/// How long a lost listener socket is bound again before the server gives up.
const REBIND_TRIES: u32 = 20;
const REBIND_EVERY: Duration = Duration::from_millis(250);

/// A machine as `hc machine ls` describes it.
#[derive(Clone, Debug)]
pub struct Machine {
    pub id: String,
    pub name: String,
    /// What ssh is given.
    pub target: String,
    /// The remote directory served as the mount's root.
    pub root: String,
}

struct Active {
    machine: Machine,
    dir: PathBuf,
    sup: Arc<Supervisor>,
    counters: Arc<sftp::Counters>,
    /// The unix socket the kernel's NFS client connects to.
    socket: PathBuf,
    /// Where the handle secret is saved.
    secret_path: PathBuf,
    mounted: AtomicBool,
    restart: Notify,
    /// Listener (re)binds done by `serve`; a recovery step waits for this to move.
    restarts: std::sync::atomic::AtomicU64,
    server: Mutex<Option<tokio::task::JoinHandle<()>>>,
    since: Instant,
    fs: nfs::RemoteNfs,
    access: Arc<access::Access>,
    /// What `remote.status` shows as `health`.
    health: health::Cell,
    probe: health::StatProbe,
    monitor: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// The mounted machine as the health loop sees it.
struct MountEnv {
    entry: Arc<Entry>,
    active: Arc<Active>,
}

impl MountEnv {
    /// Restarts the listener and waits until it is bound again.
    async fn restart_listener(&self) -> Result<(), String> {
        let before = self.active.restarts.load(Ordering::SeqCst);
        self.active.restart.notify_one();
        let until = Instant::now() + Duration::from_secs(10);
        while self.active.restarts.load(Ordering::SeqCst) == before {
            if Instant::now() > until {
                return Err("the listener did not come back".into());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl health::Env for MountEnv {
    fn mounted(&self) -> bool {
        self.active.mounted.load(Ordering::SeqCst) && !self.active.sup.is_stopped()
    }

    async fn server(&self) -> health::Server {
        if !matches!(self.active.sup.status().state, state::State::Connected) {
            return health::Server::Reconnecting;
        }
        match tokio::time::timeout(health::SERVER_CHECK_TIMEOUT, self.active.fs.self_check()).await {
            Ok(Ok(())) => health::Server::Healthy,
            _ => health::Server::Unhealthy,
        }
    }

    async fn probe(&self) -> health::Probe {
        self.active.probe.run().await
    }

    async fn act(&self, step: health::Step) -> Result<(), String> {
        let a = &self.active;
        match step {
            health::Step::RestartListener => {
                a.fs.release_wedge(nfs::WEDGE_UNTIL_RESTART);
                self.restart_listener().await
            }
            health::Step::Remount => {
                // Serialized with mount and unmount commands. Only our own private path is touched.
                let _gate = self.entry.gate.lock().await;
                if !a.mounted.load(Ordering::SeqCst) {
                    return Err("no longer mounted".into());
                }
                let dir = a.dir.clone();
                tokio::task::spawn_blocking(move || mount::force_unmount(&dir)).await.map_err(|e| e.to_string())??;
                a.fs.clear_wedge();
                // Fresh listener (its connections end), then one armed MOUNT for the kernel.
                self.restart_listener().await?;
                a.access.arm_mount();
                let (dir, socket) = (a.dir.clone(), a.socket.clone());
                let made = tokio::task::spawn_blocking(move || mount::mount(&dir, &socket)).await.map_err(|e| e.to_string());
                a.access.disarm_mount();
                if let Err(e) = made.and_then(|r| r) {
                    a.mounted.store(false, Ordering::SeqCst);
                    return Err(e);
                }
                Ok(())
            }
        }
    }
}

#[derive(Default)]
struct Entry {
    gate: tokio::sync::Mutex<()>,
    active: Mutex<Option<Arc<Active>>>,
}

pub struct RemoteFiles {
    base: PathBuf,
    rt: OnceLock<Runtime>,
    entries: Mutex<HashMap<String, Arc<Entry>>>,
}

#[derive(Debug)]
pub enum Error {
    /// The mount is still being made (connecting); ask again.
    Pending,
    Failed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Pending => f.write_str("still connecting; try again"),
            Error::Failed(why) => f.write_str(why),
        }
    }
}

/// The one instance of the app, rooted at `base` (`<app home>/remote`).
pub fn global(base: &Path) -> &'static RemoteFiles {
    static ONE: OnceLock<RemoteFiles> = OnceLock::new();
    ONE.get_or_init(|| RemoteFiles::new(base.to_path_buf()))
}

impl RemoteFiles {
    pub fn new(base: PathBuf) -> RemoteFiles {
        RemoteFiles { base, rt: OnceLock::new(), entries: Mutex::new(HashMap::new()) }
    }

    /// Created at the first mount, never at app start.
    fn rt(&self) -> &Runtime {
        self.rt.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("herdr-remote-fs").enable_all().build().expect("tokio runtime"))
    }

    fn entry(&self, id: &str) -> Arc<Entry> {
        self.entries.lock().unwrap().entry(id.to_string()).or_default().clone()
    }

    fn prepare_base(&self) -> std::io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.base)?;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(self.base.join(".state"))
    }

    /// At app start: unmount mounts a crashed run left, remove their empty directories.
    /// Touches only NFS mounts below our directory. Quick when there are none.
    pub fn clean_stale(&self) -> Vec<String> {
        let owned: Vec<PathBuf> = self.entries.lock().unwrap().values().filter_map(|e| e.active.lock().unwrap().as_ref().map(|a| a.dir.clone())).collect();
        let mut done = mount::clean_stale(&self.base, &owned);
        // The handles of a mount that is gone are dead: forget their secrets and sockets.
        let live: Vec<String> = self.entries.lock().unwrap().iter().filter(|(_, e)| e.active.lock().unwrap().is_some()).map(|(id, _)| id.clone()).collect();
        if let Ok(read) = std::fs::read_dir(self.base.join(".state")) {
            for item in read.flatten() {
                let name = item.file_name().to_string_lossy().to_string();
                let Some(id) = name.strip_suffix(".key") else { continue };
                if !live.iter().any(|l| l == id) {
                    access::Secret::remove(&item.path());
                    done.push(format!("forgot the handle secret of {id}"));
                }
            }
            // Socket names carry only the start of the machine id; a live one is never removed.
            let live_sockets: Vec<PathBuf> = self.entries.lock().unwrap().values().filter_map(|e| e.active.lock().unwrap().as_ref().map(|a| a.socket.clone())).collect();
            for item in std::fs::read_dir(self.base.join(".state")).into_iter().flatten().flatten() {
                if item.path().extension().is_some_and(|e| e == "sock") && !live_sockets.contains(&item.path()) {
                    let _ = std::fs::remove_file(item.path());
                }
            }
        }
        done
    }

    /// Mounts `machine` (once) and returns its private root. Waits at most `wait`; a mount that takes
    /// longer carries on in the background and this returns `Error::Pending`.
    pub fn mount_blocking(&'static self, machine: &Machine, wait: Duration) -> Result<PathBuf, Error> {
        let machine = machine.clone();
        let task = self.rt().spawn(async move { self.mount(&machine).await });
        match self.rt().block_on(async { tokio::time::timeout(wait, task).await }) {
            Ok(Ok(result)) => result.map_err(Error::Failed),
            Ok(Err(e)) => Err(Error::Failed(format!("mount task failed: {e}"))),
            Err(_) => Err(Error::Pending),
        }
    }

    pub async fn mount(&self, machine: &Machine) -> Result<PathBuf, String> {
        let entry = self.entry(&machine.id);
        let _gate = entry.gate.lock().await;
        let existing = entry.active.lock().unwrap().clone();
        if let Some(active) = existing {
            if active.mounted.load(Ordering::SeqCst) && !active.sup.is_stopped() {
                return Ok(active.dir.clone());
            }
            self.teardown(&entry, &active).await;
        }
        self.prepare_base().map_err(|e| format!("cannot create {}: {e}", self.base.display()))?;
        let dir = mount::dir_for(&self.base, &machine.name);
        // Something of ours is mounted here and nobody owns it: a previous run's.
        if mount::is_mounted(&dir) {
            let unowned = dir.clone();
            let _ = tokio::task::spawn_blocking(move || mount::unmount(&unowned)).await;
        }
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        let counters = Arc::new(sftp::Counters::default());
        let connector: Arc<dyn Connector> = Arc::new(sftp::SftpConnector::new(&machine.target, counters.clone()));
        let sup = Supervisor::start(connector, Config::DEFAULT);
        if !sup.wait_connected(CONNECT_WAIT).await {
            let why = sup.status().last_error.unwrap_or_else(|| "no answer".into());
            sup.stop();
            let _ = std::fs::remove_dir(&dir);
            return Err(format!("cannot reach {} ({}): {why}", machine.name, machine.target));
        }
        let secret_path = self.base.join(".state").join(format!("{}.key", machine.id));
        let secret = access::Secret::load_or_create(&secret_path).map_err(|e| format!("cannot keep the handle secret: {e}"))?;
        let ids = inodes::Inodes::open(&machine.id, Some(self.base.join(".state").join(format!("{}.ids", machine.id))), &machine.root, secret).map_err(|e| format!("cannot open the file id table: {e}"))?;
        let fs = nfs::RemoteNfs::new(sup.clone(), Arc::new(ids));
        let socket = mount::socket_path(&self.base, &machine.id)?;
        // SAFETY: getuid cannot fail.
        let access = Arc::new(access::Access::new(unsafe { libc::getuid() }));
        let listener = bind(&socket, &fs, &access).map_err(|e| format!("cannot listen on {}: {e}", socket.display()))?;
        let active = Arc::new(Active {
            machine: machine.clone(),
            dir: dir.clone(),
            sup: sup.clone(),
            counters,
            socket: socket.clone(),
            secret_path,
            mounted: AtomicBool::new(false),
            restart: Notify::new(),
            restarts: std::sync::atomic::AtomicU64::new(0),
            server: Mutex::new(None),
            since: Instant::now(),
            fs: fs.clone(),
            access: access.clone(),
            health: Arc::default(),
            probe: health::StatProbe::new(dir.clone(), health::PROBE_TIMEOUT),
            monitor: Mutex::new(None),
        });
        *active.server.lock().unwrap() = Some(tokio::spawn(serve(active.clone(), listener, fs, access.clone())));
        *entry.active.lock().unwrap() = Some(active.clone());
        let target = dir.clone();
        // The one MOUNT the server will answer: the kernel's, for this command.
        access.arm_mount();
        let sock = socket.clone();
        let mounted = tokio::task::spawn_blocking(move || mount::mount(&target, &sock)).await.map_err(|e| e.to_string());
        access.disarm_mount();
        let mounted = mounted?;
        if let Err(e) = mounted {
            self.teardown(&entry, &active).await;
            return Err(e);
        }
        active.mounted.store(true, Ordering::SeqCst);
        let env = MountEnv { entry: entry.clone(), active: active.clone() };
        let report = active.health.clone();
        *active.monitor.lock().unwrap() = Some(tokio::spawn(async move { health::run(&env, health::Config::DEFAULT, report).await }));
        tracing::info!("remote files: {} mounted at {} (socket {})", machine.name, dir.display(), socket.display());
        Ok(dir)
    }

    async fn teardown(&self, entry: &Entry, active: &Arc<Active>) {
        let dir = active.dir.clone();
        let result = tokio::task::spawn_blocking(move || mount::unmount(&dir)).await;
        if let Ok(Err(e)) = result {
            tracing::warn!("remote files: {e}");
        }
        active.mounted.store(false, Ordering::SeqCst);
        active.sup.stop();
        if let Some(task) = active.monitor.lock().unwrap().take() {
            task.abort();
        }
        if let Some(task) = active.server.lock().unwrap().take() {
            task.abort();
        }
        let _ = std::fs::remove_dir(&active.dir);
        // An explicit unmount: the next mount gets new handles.
        let _ = std::fs::remove_file(&active.socket);
        access::Secret::remove(&active.secret_path);
        let mut slot = entry.active.lock().unwrap();
        if slot.as_ref().is_some_and(|a| Arc::ptr_eq(a, active)) {
            *slot = None;
        }
    }

    pub fn unmount_blocking(&'static self, machine_id: &str) -> Result<bool, Error> {
        let entry = self.entries.lock().unwrap().get(machine_id).cloned();
        let Some(entry) = entry else { return Ok(false) };
        self.rt().block_on(async {
            let _gate = entry.gate.lock().await;
            let active = entry.active.lock().unwrap().clone();
            match active {
                Some(active) => {
                    self.teardown(&entry, &active).await;
                    Ok(true)
                }
                None => Ok(false),
            }
        })
    }

    /// The private path of `remote` (an absolute path on the machine), mounting first when needed.
    pub fn path_blocking(&'static self, machine: &Machine, remote: &str, wait: Duration) -> Result<PathBuf, Error> {
        let rel = relative_to_root(&machine.root, remote).map_err(Error::Failed)?;
        let root = self.mount_blocking(machine, wait)?;
        Ok(root.join(rel))
    }

    /// Unmounts the machines that are no longer in `known` (removed with `hc machine rm`).
    pub fn retain_blocking(&'static self, known: &[String]) -> Vec<String> {
        let gone: Vec<String> = self.entries.lock().unwrap().iter().filter(|(id, e)| !known.contains(id) && e.active.lock().unwrap().is_some()).map(|(id, _)| id.clone()).collect();
        for id in &gone {
            let _ = self.unmount_blocking(id);
        }
        gone
    }

    /// One object per machine we have a mount or a connection for.
    pub fn status(&self) -> Value {
        let entries = self.entries.lock().unwrap();
        let mut list: Vec<Value> = entries
            .values()
            .filter_map(|e| e.active.lock().unwrap().clone())
            .map(|a| {
                let s = a.sup.status();
                let [read, written, rx, tx] = a.counters.snapshot();
                json!({
                    "machine": a.machine.name,
                    "id": a.machine.id,
                    "state": s.state.name(),
                    "attempt": match &s.state { state::State::Connecting { attempt } | state::State::Failed { attempt, .. } => *attempt, _ => 0 },
                    "error": s.last_error,
                    "connections": s.connections,
                    "mounted": a.mounted.load(Ordering::SeqCst),
                    "path": a.dir,
                    "socket": a.socket,
                    "up_secs": a.since.elapsed().as_secs(),
                    "health": if a.mounted.load(Ordering::SeqCst) { json!(a.health.lock().unwrap().health.name()) } else { Value::Null },
                    "health_detail": health_json(&a),
                    "bytes": { "read": read, "written": written, "wire_rx": rx, "wire_tx": tx },
                })
            })
            .collect();
        list.sort_by_key(|v| v["machine"].as_str().unwrap_or_default().to_string());
        json!({ "machines": list })
    }

    /// Unmounts everything. For the app's quit; the runtime's threads end with the process.
    pub fn shutdown(&'static self) {
        let ids: Vec<String> = self.entries.lock().unwrap().keys().cloned().collect();
        for id in ids {
            let _ = self.unmount_blocking(&id);
        }
    }

    /// Restarts the listener of a machine on the same socket (the recovery path; `examples/remote_fs_check.rs` uses it).
    #[allow(dead_code)]
    pub fn restart_server(&self, machine_id: &str) -> bool {
        let active = self.entries.lock().unwrap().get(machine_id).and_then(|e| e.active.lock().unwrap().clone());
        active.map(|a| a.restart.notify_one()).is_some()
    }

    /// Test hook for the health check (`examples/remote_fs_check.rs`): from now on every call from
    /// the kernel stalls, as if the server task were stuck. `until_remount` makes a listener restart
    /// not enough. Ended by the recovery step, or by `clear_wedge`.
    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn inject_wedge(&self, machine_id: &str, until_remount: bool) -> bool {
        let active = self.entries.lock().unwrap().get(machine_id).and_then(|e| e.active.lock().unwrap().clone());
        active.map(|a| a.fs.set_wedge(if until_remount { nfs::WEDGE_UNTIL_REMOUNT } else { nfs::WEDGE_UNTIL_RESTART })).is_some()
    }

    #[doc(hidden)]
    #[allow(dead_code)]
    pub fn clear_wedge(&self, machine_id: &str) {
        let active = self.entries.lock().unwrap().get(machine_id).and_then(|e| e.active.lock().unwrap().clone());
        if let Some(a) = active {
            a.fs.clear_wedge();
        }
    }

    /// The listener socket of a machine (`examples/remote_fs_check.rs` uses it).
    #[allow(dead_code)]
    pub fn socket(&self, machine_id: &str) -> Option<PathBuf> {
        let active = self.entries.lock().unwrap().get(machine_id).and_then(|e| e.active.lock().unwrap().clone());
        active.map(|a| a.socket.clone())
    }
}

fn health_json(a: &Active) -> Value {
    let r = a.health.lock().unwrap().clone();
    let ago = |t: std::time::SystemTime| t.elapsed().map_or(0, |d| d.as_millis() as u64);
    let probe = r.last_probe.as_ref().map(|(at, p)| {
        let result = match p {
            health::Probe::Ok(_) => "ok".to_string(),
            health::Probe::Timeout => "timeout".to_string(),
            health::Probe::Error(e) => format!("error: {e}"),
        };
        json!({ "ago_ms": ago(*at), "result": result })
    });
    json!({
        "reason": r.reason,
        "server": r.server.map(|s| match s { health::Server::Healthy => "healthy", health::Server::Reconnecting => "reconnecting", health::Server::Unhealthy => "unhealthy" }),
        "last_probe": probe,
        "last_latency_ms": r.last_latency.map(|d| d.as_secs_f64() * 1000.0),
        "last_action": r.last_action.as_ref().map(|(at, step, result)| json!({ "action": step.name(), "result": result, "ago_ms": ago(*at) })),
        "recoveries": r.recoveries,
        "probes": r.probes,
        "bad_probes": r.bad_probes,
        "probe_lookups_served": a.fs.probes_served(),
        "probe_children_killed": a.probe.killed.load(Ordering::Relaxed),
        "probe_children_stuck": a.probe.stuck(),
    })
}

/// `remote` below `root`, as a relative path with no `..`.
fn relative_to_root(root: &str, remote: &str) -> Result<PathBuf, String> {
    if !remote.starts_with('/') {
        return Err(format!("{remote:?} is not an absolute path on the machine"));
    }
    let mut clean = PathBuf::from("/");
    for part in Path::new(remote).components() {
        match part {
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => return Err(format!("{remote:?} has \"..\"")),
            Component::Normal(n) => clean.push(n),
            Component::Prefix(_) => return Err("not a path".into()),
        }
    }
    let rel = clean.strip_prefix(root).map_err(|_| format!("{remote:?} is outside {root}"))?;
    Ok(rel.to_path_buf())
}

/// Binds the socket and attaches the policy.
fn bind(socket: &Path, fs: &nfs::RemoteNfs, access: &Arc<access::Access>) -> std::io::Result<NFSUnixListener<nfs::RemoteNfs>> {
    let mut listener = NFSUnixListener::bind(socket, fs.clone())?;
    listener.set_guard(access.clone());
    Ok(listener)
}

/// Serves NFS on the mount's socket. When the listener dies it is bound again on the same
/// path (the mount and its handles stay valid: the kernel client connects to the path again).
async fn serve(active: Arc<Active>, mut listener: NFSUnixListener<nfs::RemoteNfs>, fs: nfs::RemoteNfs, access: Arc<access::Access>) {
    loop {
        tokio::select! {
            r = listener.handle_forever() => tracing::warn!("remote files: NFS listener ended: {r:?}"),
            _ = active.restart.notified() => tracing::info!("remote files: restarting the NFS listener"),
        }
        drop(listener);
        fs.release_wedge(nfs::WEDGE_UNTIL_RESTART);
        let mut again = None;
        for _ in 0..REBIND_TRIES {
            match bind(&active.socket, &fs, &access) {
                Ok(l) => {
                    again = Some(l);
                    break;
                }
                Err(e) => tracing::warn!("remote files: cannot bind {}: {e}", active.socket.display()),
            }
            tokio::time::sleep(REBIND_EVERY).await;
        }
        listener = match again {
            Some(l) => {
                active.restarts.fetch_add(1, Ordering::SeqCst);
                l
            }
            None => {
                tracing::error!("remote files: {} lost its socket", active.machine.name);
                active.mounted.store(false, Ordering::SeqCst);
                active.sup.stop();
                return;
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_paths_map_below_the_root_without_escaping() {
        assert_eq!(relative_to_root("/", "/home/me/a.bin").unwrap(), PathBuf::from("home/me/a.bin"));
        assert_eq!(relative_to_root("/", "/").unwrap(), PathBuf::from(""));
        assert_eq!(relative_to_root("/tmp/x", "/tmp/x/a/b").unwrap(), PathBuf::from("a/b"));
        assert_eq!(relative_to_root("/", "/a//b/./c").unwrap(), PathBuf::from("a/b/c"));
        assert!(relative_to_root("/", "/a/../etc").is_err());
        assert!(relative_to_root("/", "relative").is_err());
        assert!(relative_to_root("/tmp/x", "/tmp/other").is_err());
        assert!(relative_to_root("/tmp/x", "/tmp/xylophone").is_err());
    }

    #[test]
    fn status_of_nothing_is_an_empty_list() {
        let files = RemoteFiles::new(std::env::temp_dir().join("herdr-rf-status"));
        assert_eq!(files.status(), json!({ "machines": [] }));
        assert!(!files.restart_server("none"));
    }
}
