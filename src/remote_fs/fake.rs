//! An in-memory machine for tests: files, a connector whose link can be cut,
//! and counters. No network, no ssh.

use super::backend::*;
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

#[derive(Clone, Debug)]
enum Node {
    File { data: Vec<u8>, mode: u32, mtime: u32 },
    Dir { mode: u32, mtime: u32 },
    Link(String),
}

#[derive(Default)]
struct Inner {
    nodes: BTreeMap<String, Node>,
    writes: BTreeMap<String, usize>,
    fail_links: u32,
}

#[derive(Clone)]
pub struct FakeFs(Arc<Mutex<Inner>>);

fn parent(path: &str) -> String {
    match path.rsplit_once('/') {
        Some(("", _)) | None => "/".into(),
        Some((dir, _)) => dir.into(),
    }
}

impl FakeFs {
    pub fn new() -> FakeFs {
        let fs = FakeFs(Arc::new(Mutex::new(Inner::default())));
        fs.0.lock().unwrap().nodes.insert("/".into(), Node::Dir { mode: 0o755, mtime: 1_700_000_000 });
        fs
    }

    /// The next `n` backend calls fail with a link error.
    pub fn fail_links(&self, n: u32) {
        self.0.lock().unwrap().fail_links = n;
    }

    pub fn put(&self, path: &str, data: &[u8]) {
        let mut g = self.0.lock().unwrap();
        g.nodes.insert(path.into(), Node::File { data: data.to_vec(), mode: 0o644, mtime: 1_700_000_000 });
    }

    pub fn mkdirs(&self, path: &str) {
        self.0.lock().unwrap().nodes.insert(path.into(), Node::Dir { mode: 0o755, mtime: 1_700_000_000 });
    }

    pub fn contents(&self, path: &str) -> Vec<u8> {
        match self.0.lock().unwrap().nodes.get(path) {
            Some(Node::File { data, .. }) => data.clone(),
            _ => Vec::new(),
        }
    }

    pub fn exists(&self, path: &str) -> bool {
        self.0.lock().unwrap().nodes.contains_key(path)
    }

    pub fn writes(&self, path: &str) -> usize {
        self.0.lock().unwrap().writes.get(path).copied().unwrap_or(0)
    }
}

fn attr(node: &Node) -> Attr {
    match node {
        Node::File { data, mode, mtime } => Attr { kind: Kind::File, size: data.len() as u64, mode: *mode, atime: *mtime, mtime: *mtime },
        Node::Dir { mode, mtime } => Attr { kind: Kind::Dir, size: 4096, mode: *mode, atime: *mtime, mtime: *mtime },
        Node::Link(target) => Attr { kind: Kind::Symlink, size: target.len() as u64, mode: 0o777, atime: 0, mtime: 0 },
    }
}

pub struct FakeBackend {
    fs: FakeFs,
    alive: Arc<AtomicBool>,
}

impl FakeBackend {
    fn gate(&self) -> Res<std::sync::MutexGuard<'_, Inner>> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(FsError::Link("connection is gone".into()));
        }
        let mut g = self.fs.0.lock().unwrap();
        if g.fail_links > 0 {
            g.fail_links -= 1;
            return Err(FsError::Link("injected".into()));
        }
        Ok(g)
    }
}

#[async_trait]
impl Backend for FakeBackend {
    async fn lstat(&self, path: &str) -> Res<Attr> {
        let g = self.gate()?;
        g.nodes.get(path).map(attr).ok_or(FsError::Errno(Errno::NoEnt))
    }

    async fn setattr(&self, path: &str, set: SetAttr) -> Res<()> {
        let mut g = self.gate()?;
        match g.nodes.get_mut(path) {
            Some(Node::File { data, mode, mtime }) => {
                if let Some(size) = set.size {
                    data.resize(size as usize, 0);
                }
                if let Some(m) = set.mode {
                    *mode = m;
                }
                if let Some(t) = set.mtime {
                    *mtime = t;
                }
                Ok(())
            }
            Some(_) => Ok(()),
            None => Err(FsError::Errno(Errno::NoEnt)),
        }
    }

    async fn read(&self, path: &str, offset: u64, count: u32) -> Res<(Vec<u8>, bool)> {
        let g = self.gate()?;
        match g.nodes.get(path) {
            Some(Node::File { data, .. }) => {
                let start = (offset as usize).min(data.len());
                let end = (start + count as usize).min(data.len());
                Ok((data[start..end].to_vec(), end == data.len()))
            }
            Some(_) => Err(FsError::Errno(Errno::IsDir)),
            None => Err(FsError::Errno(Errno::NoEnt)),
        }
    }

    async fn write(&self, path: &str, offset: u64, bytes: &[u8]) -> Res<()> {
        let mut g = self.gate()?;
        let node = g.nodes.entry(path.to_string()).or_insert(Node::File { data: Vec::new(), mode: 0o644, mtime: 0 });
        let Node::File { data, .. } = node else { return Err(FsError::Errno(Errno::IsDir)) };
        let end = offset as usize + bytes.len();
        if data.len() < end {
            data.resize(end, 0);
        }
        data[offset as usize..end].copy_from_slice(bytes);
        *g.writes.entry(path.to_string()).or_default() += 1;
        Ok(())
    }

    async fn create(&self, path: &str, mode: u32, exclusive: bool) -> Res<()> {
        let mut g = self.gate()?;
        if !matches!(g.nodes.get(&parent(path)), Some(Node::Dir { .. })) {
            return Err(FsError::Errno(Errno::NoEnt));
        }
        if g.nodes.contains_key(path) && exclusive {
            return Err(FsError::Errno(Errno::Exist));
        }
        g.nodes.insert(path.into(), Node::File { data: Vec::new(), mode, mtime: 1_700_000_001 });
        Ok(())
    }

    async fn mkdir(&self, path: &str, mode: u32) -> Res<()> {
        let mut g = self.gate()?;
        if g.nodes.contains_key(path) {
            return Err(FsError::Errno(Errno::Exist));
        }
        g.nodes.insert(path.into(), Node::Dir { mode, mtime: 1_700_000_001 });
        Ok(())
    }

    async fn remove(&self, path: &str) -> Res<()> {
        let mut g = self.gate()?;
        let prefix = format!("{path}/");
        if g.nodes.keys().any(|k| k.starts_with(&prefix)) {
            return Err(FsError::Errno(Errno::NotEmpty));
        }
        g.nodes.remove(path).map(|_| ()).ok_or(FsError::Errno(Errno::NoEnt))
    }

    async fn rename(&self, from: &str, to: &str) -> Res<()> {
        let mut g = self.gate()?;
        let Some(source) = g.nodes.get(from).cloned() else { return Err(FsError::Errno(Errno::NoEnt)) };
        if from == to {
            return Ok(());
        }
        let below = |dir: &str, k: &String| k.starts_with(&format!("{dir}/"));
        if matches!(source, Node::Dir { .. }) && to.starts_with(&format!("{from}/")) {
            return Err(FsError::Errno(Errno::Inval));
        }
        if !matches!(g.nodes.get(&parent(to)), Some(Node::Dir { .. })) {
            return Err(FsError::Errno(Errno::NoEnt));
        }
        // POSIX: a target is replaced, with the type rules.
        match (&source, g.nodes.get(to)) {
            (Node::Dir { .. }, Some(Node::Dir { .. })) if g.nodes.keys().any(|k| below(to, k)) => return Err(FsError::Errno(Errno::NotEmpty)),
            (Node::Dir { .. }, Some(Node::File { .. } | Node::Link(_))) => return Err(FsError::Errno(Errno::NotDir)),
            (Node::File { .. } | Node::Link(_), Some(Node::Dir { .. })) => return Err(FsError::Errno(Errno::IsDir)),
            _ => {}
        }
        g.nodes.remove(to);
        let moved: Vec<String> = g.nodes.keys().filter(|k| *k == from || below(from, k)).cloned().collect();
        for old in moved {
            let node = g.nodes.remove(&old).unwrap();
            g.nodes.insert(format!("{to}{}", &old[from.len()..]), node);
        }
        Ok(())
    }

    async fn readdir(&self, path: &str) -> Res<Vec<(String, Attr)>> {
        let g = self.gate()?;
        if !matches!(g.nodes.get(path), Some(Node::Dir { .. })) {
            return Err(FsError::Errno(Errno::NotDir));
        }
        let prefix = if path == "/" { "/".to_string() } else { format!("{path}/") };
        Ok(g.nodes
            .iter()
            .filter(|(k, _)| k.len() > prefix.len() && k.starts_with(&prefix) && !k[prefix.len()..].contains('/'))
            .map(|(k, v)| (k[prefix.len()..].to_string(), attr(v)))
            .collect())
    }

    async fn symlink(&self, path: &str, target: &str) -> Res<()> {
        let mut g = self.gate()?;
        g.nodes.insert(path.into(), Node::Link(target.into()));
        Ok(())
    }

    async fn readlink(&self, path: &str) -> Res<String> {
        let g = self.gate()?;
        match g.nodes.get(path) {
            Some(Node::Link(t)) => Ok(t.clone()),
            Some(_) => Err(FsError::Errno(Errno::Inval)),
            None => Err(FsError::Errno(Errno::NoEnt)),
        }
    }
}

/// Connects to a `FakeFs`. The link can be cut and connects can be refused.
pub struct FakeConnector {
    fs: FakeFs,
    refuse: AtomicBool,
    attempts: AtomicU32,
    closed: Arc<AtomicUsize>,
    current: Mutex<Option<(Arc<AtomicBool>, oneshot::Sender<String>)>>,
}

impl FakeConnector {
    pub fn new(fs: FakeFs) -> Arc<FakeConnector> {
        Arc::new(FakeConnector { fs, refuse: AtomicBool::new(false), attempts: AtomicU32::new(0), closed: Arc::new(AtomicUsize::new(0)), current: Mutex::new(None) })
    }

    pub fn refuse_connects(&self, refuse: bool) {
        self.refuse.store(refuse, Ordering::SeqCst);
    }

    /// Cuts the current link as if the ssh child had died.
    pub fn drop_link(&self, why: &str) {
        if let Some((alive, lost)) = self.current.lock().unwrap().take() {
            alive.store(false, Ordering::SeqCst);
            let _ = lost.send(why.into());
        }
    }

    pub fn attempts(&self) -> u32 {
        self.attempts.load(Ordering::SeqCst)
    }

    pub fn closed(&self) -> usize {
        self.closed.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Connector for FakeConnector {
    async fn connect(&self) -> Result<Connection, String> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.refuse.load(Ordering::SeqCst) {
            return Err("fake: connection refused".into());
        }
        let alive = Arc::new(AtomicBool::new(true));
        let (tx, rx) = oneshot::channel();
        *self.current.lock().unwrap() = Some((alive.clone(), tx));
        let closed = self.closed.clone();
        let flag = alive.clone();
        Ok(Connection {
            backend: Arc::new(FakeBackend { fs: self.fs.clone(), alive }),
            lost: Box::pin(async move { rx.await.unwrap_or_default() }),
            close: Box::new(move || {
                flag.store(false, Ordering::SeqCst);
                closed.fetch_add(1, Ordering::SeqCst);
            }),
        })
    }
}
