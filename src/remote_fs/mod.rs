//! Files on saved machines as local paths: a loopback NFSv3 server whose store
//! is SFTP over the system `ssh`, mounted privately (no root, hidden from Finder).
//! See docs/remote-files.md. This module uses nothing else of the app, so tests
//! and `examples/remote_fs_check.rs` can include it alone.

mod backend;
mod backoff;
#[cfg(test)]
mod fake;
mod inodes;
mod mount;
mod nfs;
mod sftp;
mod state;
mod supervisor;

use backend::Connector;
use nfsserve::tcp::{NFSTcp, NFSTcpListener};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use supervisor::{Config, Supervisor};
use tokio::runtime::Runtime;
use tokio::sync::Notify;

/// How long a first connection may take before `mount` gives up with ssh's message.
const CONNECT_WAIT: Duration = Duration::from_secs(25);
/// How long a lost listener port is retried before the mount moves to a new port.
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
    port: AtomicU16,
    mounted: AtomicBool,
    restart: Notify,
    server: Mutex<Option<tokio::task::JoinHandle<()>>>,
    since: Instant,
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
        mount::clean_stale(&self.base, &owned)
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
        let ids = inodes::Inodes::open(&machine.id, Some(self.base.join(".state").join(format!("{}.ids", machine.id))), &machine.root).map_err(|e| format!("cannot open the file id table: {e}"))?;
        let fs = nfs::RemoteNfs::new(sup.clone(), Arc::new(ids));
        let listener = NFSTcpListener::bind("127.0.0.1:0", fs.clone()).await.map_err(|e| format!("cannot listen on loopback: {e}"))?;
        let port = listener.get_listen_port();
        let active = Arc::new(Active {
            machine: machine.clone(),
            dir: dir.clone(),
            sup: sup.clone(),
            counters,
            port: AtomicU16::new(port),
            mounted: AtomicBool::new(false),
            restart: Notify::new(),
            server: Mutex::new(None),
            since: Instant::now(),
        });
        *active.server.lock().unwrap() = Some(tokio::spawn(serve(active.clone(), listener, fs)));
        *entry.active.lock().unwrap() = Some(active.clone());
        let target = dir.clone();
        let mounted = tokio::task::spawn_blocking(move || mount::mount(&target, port)).await.map_err(|e| e.to_string())?;
        if let Err(e) = mounted {
            self.teardown(&entry, &active).await;
            return Err(e);
        }
        active.mounted.store(true, Ordering::SeqCst);
        tracing::info!("remote files: {} mounted at {} (port {port})", machine.name, dir.display());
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
        if let Some(task) = active.server.lock().unwrap().take() {
            task.abort();
        }
        let _ = std::fs::remove_dir(&active.dir);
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
                    "port": a.port.load(Ordering::SeqCst),
                    "up_secs": a.since.elapsed().as_secs(),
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

    /// Restarts the listener of a machine on the same port (the recovery path; `examples/remote_fs_check.rs` uses it).
    #[allow(dead_code)]
    pub fn restart_server(&self, machine_id: &str) -> bool {
        let active = self.entries.lock().unwrap().get(machine_id).and_then(|e| e.active.lock().unwrap().clone());
        active.map(|a| a.restart.notify_one()).is_some()
    }

    /// The listener port of a machine (`examples/remote_fs_check.rs` uses it).
    #[allow(dead_code)]
    pub fn port(&self, machine_id: &str) -> Option<u16> {
        let active = self.entries.lock().unwrap().get(machine_id).and_then(|e| e.active.lock().unwrap().clone());
        active.map(|a| a.port.load(Ordering::SeqCst))
    }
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

/// Serves NFS on the mount's port. When the listener dies it is bound again on the
/// same port (the mount and its handles stay valid); when that fails, the mount moves to a new port.
async fn serve(active: Arc<Active>, mut listener: NFSTcpListener<nfs::RemoteNfs>, fs: nfs::RemoteNfs) {
    loop {
        tokio::select! {
            r = listener.handle_forever() => tracing::warn!("remote files: NFS listener ended: {r:?}"),
            _ = active.restart.notified() => tracing::info!("remote files: restarting the NFS listener"),
        }
        drop(listener);
        let port = active.port.load(Ordering::SeqCst);
        let mut again = None;
        for _ in 0..REBIND_TRIES {
            match NFSTcpListener::bind(&format!("127.0.0.1:{port}"), fs.clone()).await {
                Ok(l) => {
                    again = Some(l);
                    break;
                }
                Err(e) => tracing::warn!("remote files: cannot rebind port {port}: {e}"),
            }
            tokio::time::sleep(REBIND_EVERY).await;
        }
        listener = match again {
            Some(l) => l,
            None => match move_to_new_port(&active, &fs).await {
                Some(l) => l,
                None => {
                    active.sup.stop();
                    return;
                }
            },
        };
    }
}

async fn move_to_new_port(active: &Arc<Active>, fs: &nfs::RemoteNfs) -> Option<NFSTcpListener<nfs::RemoteNfs>> {
    let listener = NFSTcpListener::bind("127.0.0.1:0", fs.clone()).await.ok()?;
    let port = listener.get_listen_port();
    let dir = active.dir.clone();
    let remounted = tokio::task::spawn_blocking(move || {
        mount::unmount(&dir)?;
        mount::mount(&dir, port)
    })
    .await
    .ok()?;
    match remounted {
        Ok(()) => {
            active.port.store(port, Ordering::SeqCst);
            tracing::warn!("remote files: {} moved to port {port}", active.machine.name);
            Some(listener)
        }
        Err(e) => {
            tracing::error!("remote files: cannot mount again: {e}");
            active.mounted.store(false, Ordering::SeqCst);
            None
        }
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
