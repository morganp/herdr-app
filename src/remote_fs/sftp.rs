//! The real backend: SFTP spoken over the stdio of the system `ssh <target> -s sftp`.
//! ssh does the authentication, so config, keys, agent and ControlMaster apply as usual.

use super::backend::*;
use async_trait::async_trait;
use russh_sftp::client::RawSftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::extensions;
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpHandle, StatusCode};
use std::collections::HashMap;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader, ReadBuf};
use tokio::process::Command;
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinSet;

/// OpenSSH's sftp-server serves 32 KiB per request everywhere.
const CHUNK: usize = 32 * 1024;
/// Reads of one NFS request are sent as up to this many SFTP reads at once.
const PARALLEL: usize = 8;
const REQUEST_TIMEOUT_SECS: u64 = 15;
const KEEPALIVE_EVERY: Duration = Duration::from_secs(10);
const KEEPALIVE_WITHIN: Duration = Duration::from_secs(10);
const INIT_WITHIN: Duration = Duration::from_secs(25);
/// Open SFTP handles are cached per path; one idle this long is reopened, so a file
/// replaced on the machine (an editor's safe save) is not read through the old inode.
const HANDLE_IDLE: Duration = Duration::from_secs(5);
const HANDLE_CACHE: usize = 32;

/// Bytes moved, for `remote.status` and measurements. Shared by every connection of a machine.
#[derive(Default)]
pub struct Counters {
    /// File payload received.
    pub read: AtomicU64,
    /// File payload sent.
    pub written: AtomicU64,
    /// Everything received from / sent to ssh (all SFTP traffic, with framing).
    pub wire_rx: Arc<AtomicU64>,
    pub wire_tx: Arc<AtomicU64>,
}

impl Counters {
    pub fn snapshot(&self) -> [u64; 4] {
        [self.read.load(Relaxed), self.written.load(Relaxed), self.wire_rx.load(Relaxed), self.wire_tx.load(Relaxed)]
    }
}

struct Counting<S> {
    inner: S,
    rx: Arc<AtomicU64>,
    tx: Arc<AtomicU64>,
}

impl<S: AsyncRead + Unpin> AsyncRead for Counting<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &r {
            self.rx.fetch_add((buf.filled().len() - before) as u64, Relaxed);
        }
        r
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counting<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, b: &[u8]) -> Poll<std::io::Result<usize>> {
        let r = Pin::new(&mut self.inner).poll_write(cx, b);
        if let Poll::Ready(Ok(n)) = &r {
            self.tx.fetch_add(*n as u64, Relaxed);
        }
        r
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub struct SftpConnector {
    /// What `ssh` is given: a host name from ssh config, or `user@host`.
    target: String,
    counters: Arc<Counters>,
}

impl SftpConnector {
    pub fn new(target: &str, counters: Arc<Counters>) -> SftpConnector {
        SftpConnector { target: target.to_string(), counters }
    }
}

#[async_trait]
impl Connector for SftpConnector {
    async fn connect(&self) -> Result<Connection, String> {
        let mut child = Command::new("ssh")
            .args(["-T", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3", "-o", "LogLevel=ERROR", "-s"])
            .arg(&self.target)
            .arg("sftp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start ssh: {e}"))?;
        let tail = Arc::new(std::sync::Mutex::new(String::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail = tail.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if !line.trim().is_empty() {
                        *tail.lock().unwrap() = line;
                    }
                }
            });
        }
        let stream = Counting {
            inner: tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap()),
            rx: self.counters.wire_rx.clone(),
            tx: self.counters.wire_tx.clone(),
        };
        let sftp = RawSftpSession::new(stream);
        sftp.set_timeout(REQUEST_TIMEOUT_SECS);
        let why = |tail: &std::sync::Mutex<String>, fallback: String| {
            let last = tail.lock().unwrap().clone();
            if last.is_empty() { fallback } else { format!("ssh {}: {last}", self.target) }
        };
        let init = tokio::select! {
            r = tokio::time::timeout(INIT_WITHIN, sftp.init()) => match r {
                Ok(Ok(version)) => Ok(version),
                Ok(Err(e)) => Err(format!("sftp did not start: {e}")),
                Err(_) => Err("ssh did not answer in time".to_string()),
            },
            status = child.wait() => Err(format!("ssh exited at start: {}", status.map_or_else(|e| e.to_string(), |s| s.to_string()))),
        };
        let version = match init {
            Ok(version) => version,
            Err(e) => {
                let _ = child.start_kill();
                // Let the stderr reader see the last line ssh printed.
                tokio::time::sleep(Duration::from_millis(100)).await;
                return Err(why(&tail, e));
            }
        };
        // OpenSSH's sftp-server lists its extensions in the version reply; the overwrite rename is one.
        let posix_rename = version.extensions.contains_key(extensions::POSIX_RENAME);
        let backend = Arc::new(SftpBackend { sftp: Arc::new(sftp), handles: Mutex::new(HashMap::new()), counters: self.counters.clone(), posix_rename });
        let (lost_tx, lost_rx) = oneshot::channel::<String>();
        let watched = backend.clone();
        let target = self.target.clone();
        let watcher = tokio::spawn(async move {
            let reason = loop {
                tokio::select! {
                    status = child.wait() => break format!("ssh {target} ended: {}", status.map_or_else(|e| e.to_string(), |s| s.to_string())),
                    _ = tokio::time::sleep(KEEPALIVE_EVERY) => {
                        let alive = tokio::time::timeout(KEEPALIVE_WITHIN, watched.sftp.realpath(".")).await;
                        if !matches!(alive, Ok(Ok(_))) {
                            break format!("ssh {target}: keepalive failed");
                        }
                    }
                }
            };
            let _ = child.start_kill();
            let _ = lost_tx.send(reason);
        });
        let abort = watcher.abort_handle();
        let closing = backend.clone();
        Ok(Connection {
            backend,
            lost: Box::pin(async move { lost_rx.await.unwrap_or_else(|_| "watcher ended".into()) }),
            close: Box::new(move || {
                abort.abort();
                closing.sftp.close_session().ok();
            }),
        })
    }
}

struct Cached {
    handle: SftpHandle,
    writable: bool,
    used: Instant,
}

pub struct SftpBackend {
    sftp: Arc<RawSftpSession>,
    /// The server offers `posix-rename@openssh.com` (an atomic rename that replaces the target).
    posix_rename: bool,
    handles: Mutex<HashMap<String, Cached>>,
    counters: Arc<Counters>,
}

fn link_error(e: &SftpError) -> Option<FsError> {
    match e {
        SftpError::IO(_) | SftpError::Timeout => Some(FsError::Link(e.to_string())),
        SftpError::Status(s) if matches!(s.status_code, StatusCode::NoConnection | StatusCode::ConnectionLost) => Some(FsError::Link(e.to_string())),
        _ => None,
    }
}

fn map_err(e: SftpError) -> FsError {
    if let Some(link) = link_error(&e) {
        return link;
    }
    if let SftpError::Status(s) = &e {
        return FsError::Errno(match s.status_code {
            StatusCode::NoSuchFile => Errno::NoEnt,
            StatusCode::PermissionDenied => Errno::Access,
            StatusCode::OpUnsupported => Errno::NoSys,
            _ => Errno::Io,
        });
    }
    tracing::warn!("remote files: sftp error: {e}");
    FsError::io()
}

fn is_eof(e: &SftpError) -> bool {
    matches!(e, SftpError::Status(s) if s.status_code == StatusCode::Eof)
}

fn failure(e: &SftpError) -> bool {
    matches!(e, SftpError::Status(s) if s.status_code == StatusCode::Failure)
}

fn attr_of(a: &FileAttributes) -> Attr {
    let kind = if a.is_dir() {
        Kind::Dir
    } else if a.is_symlink() {
        Kind::Symlink
    } else {
        Kind::File
    };
    Attr { kind, size: a.size.unwrap_or(0), mode: a.permissions.unwrap_or(0o644) & 0o7777, atime: a.atime.unwrap_or(0), mtime: a.mtime.unwrap_or(0) }
}

/// The errno of a refused rename, from what is at the target. `target` is (is a directory,
/// is empty when both are directories). Without `posix_rename` an existing target is `Exist`:
/// a plain SFTP rename never replaces it, and the client is told so instead of getting a
/// delete followed by a rename.
fn classify_rename(source_is_dir: bool, target: Option<(bool, Option<bool>)>, posix_rename: bool) -> Option<Errno> {
    let (target_is_dir, empty) = target?;
    if !posix_rename {
        return Some(Errno::Exist);
    }
    match (source_is_dir, target_is_dir) {
        (true, false) => Some(Errno::NotDir),
        (false, true) => Some(Errno::IsDir),
        (true, true) if empty == Some(false) => Some(Errno::NotEmpty),
        _ => None,
    }
}

impl SftpBackend {
    async fn lstat_raw(&self, path: &str) -> Result<FileAttributes, SftpError> {
        Ok(self.sftp.lstat(path).await?.attrs)
    }

    async fn forget(&self, path: &str) {
        let below = format!("{path}/");
        let mut map = self.handles.lock().await;
        let gone: Vec<String> = map.keys().filter(|k| *k == path || k.starts_with(&below)).cloned().collect();
        for key in gone {
            if let Some(c) = map.remove(&key) {
                let _ = self.sftp.close(c.handle).await;
            }
        }
    }

    /// SFTP answers every refused rename with "failure". Looks at the target to say which errno
    /// a POSIX `rename` would have given; None when it cannot tell.
    async fn why_rename_failed(&self, source: &FileAttributes, to: &str) -> Option<FsError> {
        let target = self.lstat_raw(to).await.ok()?;
        let target_empty = if target.is_dir() && source.is_dir() { self.readdir(to).await.ok().map(|l| l.is_empty()) } else { None };
        let errno = classify_rename(source.is_dir(), Some((target.is_dir(), target_empty)), self.posix_rename)?;
        Some(FsError::Errno(errno))
    }

    /// An open handle for `path`, cached. Opens read-write when allowed, else read-only.
    async fn handle(&self, path: &str, want_write: bool) -> Res<SftpHandle> {
        let mut map = self.handles.lock().await;
        if let Some(c) = map.get_mut(path) {
            if c.used.elapsed() < HANDLE_IDLE && (c.writable || !want_write) {
                c.used = Instant::now();
                return Ok(c.handle.clone());
            }
            if let Some(old) = map.remove(path) {
                let _ = self.sftp.close(old.handle).await;
            }
        }
        if map.len() >= HANDLE_CACHE
            && let Some(oldest) = map.iter().min_by_key(|(_, c)| c.used).map(|(k, _)| k.clone())
            && let Some(old) = map.remove(&oldest)
        {
            let _ = self.sftp.close(old.handle).await;
        }
        let (opened, writable) = match self.sftp.open(path, OpenFlags::READ | OpenFlags::WRITE, FileAttributes::empty()).await {
            Ok(h) => (h, true),
            Err(SftpError::Status(s)) if s.status_code == StatusCode::PermissionDenied && !want_write => {
                (self.sftp.open(path, OpenFlags::READ, FileAttributes::empty()).await.map_err(map_err)?, false)
            }
            Err(e) => return Err(map_err(e)),
        };
        map.insert(path.to_string(), Cached { handle: opened.handle.clone(), writable, used: Instant::now() });
        Ok(opened.handle)
    }
}

#[async_trait]
impl Backend for SftpBackend {
    async fn lstat(&self, path: &str) -> Res<Attr> {
        self.lstat_raw(path).await.map(|a| attr_of(&a)).map_err(map_err)
    }

    async fn setattr(&self, path: &str, set: SetAttr) -> Res<()> {
        let mut a = FileAttributes::empty();
        a.size = set.size;
        a.permissions = set.mode.map(|m| m & 0o7777);
        if set.atime.is_some() || set.mtime.is_some() {
            // SFTP v3 sets both times together; the missing one keeps its value.
            let current = self.lstat_raw(path).await.map_err(map_err)?;
            a.atime = set.atime.or(current.atime);
            a.mtime = set.mtime.or(current.mtime);
        }
        self.sftp.setstat(path, a).await.map_err(map_err).map(|_| ())
    }

    async fn read(&self, path: &str, offset: u64, count: u32) -> Res<(Vec<u8>, bool)> {
        let handle = self.handle(path, false).await?;
        let wanted = count as usize;
        let mut out = Vec::with_capacity(wanted);
        let mut eof = false;
        let mut at = 0usize;
        while at < wanted && !eof {
            let mut set = JoinSet::new();
            let mut sizes = Vec::new();
            for _ in 0..PARALLEL {
                if at >= wanted {
                    break;
                }
                let want = (wanted - at).min(CHUNK);
                let (sftp, h) = (self.sftp.clone(), handle.clone());
                let index = sizes.len();
                let position = offset + at as u64;
                set.spawn(async move { (index, sftp.read(h, position, want as u32).await) });
                sizes.push(want);
                at += want;
            }
            let mut results: Vec<Option<Result<Vec<u8>, SftpError>>> = (0..sizes.len()).map(|_| None).collect();
            while let Some(joined) = set.join_next().await {
                let (index, result) = joined.map_err(|_| FsError::io())?;
                results[index] = Some(result.map(|d| d.data));
            }
            for (want, result) in sizes.iter().zip(results) {
                match result.expect("every read answered") {
                    Ok(data) => {
                        let short = data.len() < *want;
                        out.extend_from_slice(&data);
                        if short || data.is_empty() {
                            eof = true;
                            break;
                        }
                    }
                    Err(e) if is_eof(&e) => {
                        eof = true;
                        break;
                    }
                    Err(e) => return Err(map_err(e)),
                }
            }
        }
        self.counters.read.fetch_add(out.len() as u64, Relaxed);
        Ok((out, eof))
    }

    async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Res<()> {
        let handle = self.handle(path, true).await?;
        for (i, piece) in data.chunks(CHUNK).enumerate() {
            self.sftp.write(handle.clone(), offset + (i * CHUNK) as u64, piece.to_vec()).await.map_err(map_err)?;
        }
        self.counters.written.fetch_add(data.len() as u64, Relaxed);
        Ok(())
    }

    async fn create(&self, path: &str, mode: u32, exclusive: bool) -> Res<()> {
        self.forget(path).await;
        let mut a = FileAttributes::empty();
        a.permissions = Some(mode & 0o7777);
        let flags = OpenFlags::READ | OpenFlags::WRITE | OpenFlags::CREATE | if exclusive { OpenFlags::EXCLUDE } else { OpenFlags::TRUNCATE };
        match self.sftp.open(path, flags, a).await {
            Ok(h) => {
                self.handles.lock().await.insert(path.to_string(), Cached { handle: h.handle, writable: true, used: Instant::now() });
                Ok(())
            }
            Err(e) if exclusive && failure(&e) => Err(FsError::Errno(Errno::Exist)),
            Err(e) => Err(map_err(e)),
        }
    }

    async fn mkdir(&self, path: &str, mode: u32) -> Res<()> {
        let mut a = FileAttributes::empty();
        a.permissions = Some(mode & 0o7777);
        match self.sftp.mkdir(path, a).await {
            Ok(_) => Ok(()),
            Err(e) if failure(&e) => match self.lstat_raw(path).await {
                Ok(_) => Err(FsError::Errno(Errno::Exist)),
                Err(_) => Err(map_err(e)),
            },
            Err(e) => Err(map_err(e)),
        }
    }

    async fn remove(&self, path: &str) -> Res<()> {
        let attrs = self.lstat_raw(path).await.map_err(map_err)?;
        self.forget(path).await;
        if attrs.is_dir() {
            match self.sftp.rmdir(path).await {
                Ok(_) => Ok(()),
                Err(e) if failure(&e) => Err(FsError::Errno(Errno::NotEmpty)),
                Err(e) => Err(map_err(e)),
            }
        } else {
            self.sftp.remove(path).await.map_err(map_err).map(|_| ())
        }
    }

    async fn rename(&self, from: &str, to: &str) -> Res<()> {
        let source = self.lstat_raw(from).await.map_err(map_err)?;
        if from == to {
            // POSIX: renaming a file onto itself succeeds and changes nothing.
            return Ok(());
        }
        if source.is_dir() && to.starts_with(&format!("{from}/")) {
            return Err(FsError::Errno(Errno::Inval));
        }
        self.forget(from).await;
        self.forget(to).await;
        let done = if self.posix_rename {
            self.sftp.posix_rename(from, to).await
        } else {
            // No overwrite without the extension. A plain SFTP rename fails when the target exists;
            // it is never emulated with delete-then-rename (that has a window with no file at all).
            self.sftp.rename(from, to).await
        };
        match done {
            Ok(_) => Ok(()),
            Err(e) if failure(&e) => Err(self.why_rename_failed(&source, to).await.unwrap_or_else(|| map_err(e))),
            Err(e) => Err(map_err(e)),
        }
    }

    async fn readdir(&self, path: &str) -> Res<Vec<(String, Attr)>> {
        let handle = self.sftp.opendir(path).await.map_err(map_err)?.handle;
        let mut entries = Vec::new();
        let result = loop {
            match self.sftp.readdir(handle.clone()).await {
                Ok(names) => {
                    for f in names.files {
                        let name = f.filename.to_string();
                        if name != "." && name != ".." {
                            entries.push((name, attr_of(&f.attrs)));
                        }
                    }
                }
                Err(e) if is_eof(&e) => break Ok(()),
                Err(e) => break Err(map_err(e)),
            }
        };
        let _ = self.sftp.close(handle).await;
        result.map(|()| entries)
    }

    async fn symlink(&self, path: &str, target: &str) -> Res<()> {
        // OpenSSH's sftp-server reads the target first and the link path second, the reverse of
        // the draft (and of this crate's field names): `symlink(oldpath, newpath)`. The crate
        // sends its first argument first, so the target goes there. Checked against OpenSSH 10.0.
        self.sftp.symlink(target, path).await.map_err(map_err).map(|_| ())
    }

    async fn readlink(&self, path: &str) -> Res<String> {
        let names = self.sftp.readlink(path).await.map_err(map_err)?;
        names.files.first().map(|f| f.filename.to_string()).ok_or(FsError::Errno(Errno::Io))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_rename_gets_the_errno_posix_would_give() {
        // File over directory, directory over file, directory over a full directory.
        assert_eq!(classify_rename(false, Some((true, None)), true), Some(Errno::IsDir));
        assert_eq!(classify_rename(true, Some((false, None)), true), Some(Errno::NotDir));
        assert_eq!(classify_rename(true, Some((true, Some(false))), true), Some(Errno::NotEmpty));
        // Directory over an empty directory is allowed by POSIX: a refusal then has another cause.
        assert_eq!(classify_rename(true, Some((true, Some(true))), true), None);
        assert_eq!(classify_rename(false, None, true), None);
    }

    #[test]
    fn without_the_extension_an_existing_target_is_exist() {
        assert_eq!(classify_rename(false, Some((false, None)), false), Some(Errno::Exist));
        assert_eq!(classify_rename(true, Some((true, Some(true))), false), Some(Errno::Exist));
        assert_eq!(classify_rename(false, None, false), None);
    }
}
