//! The NFSv3 file system served to the mount: every call becomes path based
//! operations on the machine's `Backend`, run through the supervisor so they
//! wait for a reconnect.

use super::backend::{Attr, Errno, Kind, SetAttr};
use super::inodes::{self, BadHandle, ROOT, join};
use super::supervisor::{Idem, Supervisor};
use async_trait::async_trait;
use nfsserve::nfs::*;
use nfsserve::vfs::{DirEntry, NFSFileSystem, ReadDirResult, VFSCapabilities};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long attributes are served without asking the machine again.
const ATTR_TTL: Duration = Duration::from_millis(1000);
const ATTR_MAX: usize = 20_000;
/// A directory listing is kept this long so pages of one listing do not each read the directory.
const LISTING_TTL: Duration = Duration::from_millis(2000);

pub fn status(e: Errno) -> nfsstat3 {
    match e {
        Errno::NoEnt => nfsstat3::NFS3ERR_NOENT,
        Errno::Access => nfsstat3::NFS3ERR_ACCES,
        Errno::Exist => nfsstat3::NFS3ERR_EXIST,
        Errno::NotEmpty => nfsstat3::NFS3ERR_NOTEMPTY,
        Errno::NotDir => nfsstat3::NFS3ERR_NOTDIR,
        Errno::IsDir => nfsstat3::NFS3ERR_ISDIR,
        Errno::Inval => nfsstat3::NFS3ERR_INVAL,
        Errno::NoSys => nfsstat3::NFS3ERR_NOTSUPP,
        Errno::Io => nfsstat3::NFS3ERR_IO,
        Errno::Stale => nfsstat3::NFS3ERR_STALE,
    }
}

type Listing = Option<(String, Instant, Arc<Vec<(String, Attr)>>)>;

/// Cheap to clone: a restarted listener serves the same state.
#[derive(Clone)]
pub struct RemoteNfs {
    sup: Arc<Supervisor>,
    ids: Arc<inodes::Inodes>,
    uid: u32,
    gid: u32,
    attrs: Arc<Mutex<HashMap<u64, (Instant, fattr3)>>>,
    listing: Arc<Mutex<Listing>>,
    /// Test hook: while not `WEDGE_NONE`, every call from the kernel stalls (a stuck server task).
    wedge: Arc<AtomicU8>,
    /// Health probe lookups answered (see `health::PROBE_NAME_PREFIX`).
    probes: Arc<AtomicU64>,
}

pub const WEDGE_NONE: u8 = 0;
/// Calls stall until the listener is restarted.
pub const WEDGE_UNTIL_RESTART: u8 = 1;
/// Calls stall until the mount is made again (a restart does not help).
pub const WEDGE_UNTIL_REMOUNT: u8 = 2;

fn now_secs() -> u32 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32)
}

/// The names the macOS kernel makes to keep extended attributes (and the provenance mark it adds to
/// new files) on a filesystem that has none: `._name`, an AppleDouble file next to the file. The
/// machine has no use for them and they would litter it, so they are not created: the xattr call
/// gets "not supported", which apps treat as "this volume has no extended attributes".
fn is_appledouble(name: &str) -> bool {
    name.starts_with("._")
}

/// A name for something new (a file, directory, link, or the target of a rename).
fn new_name_of(name: &filename3) -> Result<&str, nfsstat3> {
    let name = name_of(name)?;
    if is_appledouble(name) { Err(nfsstat3::NFS3ERR_NOTSUPP) } else { Ok(name) }
}

fn name_of(name: &filename3) -> Result<&str, nfsstat3> {
    let name = std::str::from_utf8(name).map_err(|_| nfsstat3::NFS3ERR_INVAL)?;
    if name.is_empty() || name.contains('/') || name.contains('\0') {
        return Err(nfsstat3::NFS3ERR_INVAL);
    }
    Ok(name)
}

/// The directory above `dir`, never above the export root.
fn parent_of(dir: &str, root: &str) -> String {
    if dir == root {
        return root.to_string();
    }
    match dir.rsplit_once('/') {
        Some(("", _)) => "/".to_string(),
        Some((parent, _)) if parent.len() >= root.len() => parent.to_string(),
        _ => root.to_string(),
    }
}

impl RemoteNfs {
    pub fn new(sup: Arc<Supervisor>, ids: Arc<inodes::Inodes>) -> RemoteNfs {
        // SAFETY: getuid and getgid cannot fail.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        RemoteNfs { sup, ids, uid, gid, attrs: Arc::default(), listing: Arc::default(), wedge: Arc::default(), probes: Arc::default() }
    }

    fn fattr(&self, id: u64, a: &Attr) -> fattr3 {
        let ftype = match a.kind {
            Kind::Dir => ftype3::NF3DIR,
            Kind::Symlink => ftype3::NF3LNK,
            Kind::File => ftype3::NF3REG,
        };
        let time = |s: u32| nfstime3 { seconds: s, nseconds: 0 };
        fattr3 {
            ftype,
            mode: a.mode,
            nlink: if a.kind == Kind::Dir { 2 } else { 1 },
            uid: self.uid,
            gid: self.gid,
            size: a.size,
            used: a.size,
            rdev: specdata3::default(),
            fsid: 0,
            fileid: id,
            atime: time(a.atime),
            mtime: time(a.mtime),
            ctime: time(a.mtime),
        }
    }

    fn path(&self, id: u64) -> Result<String, nfsstat3> {
        self.ids.path_of(id).ok_or(nfsstat3::NFS3ERR_STALE)
    }

    fn remember(&self, f: &fattr3) {
        let mut g = self.attrs.lock().unwrap();
        if g.len() >= ATTR_MAX {
            g.clear();
        }
        g.insert(f.fileid, (Instant::now(), f.clone()));
    }

    fn forget(&self, id: u64) {
        self.attrs.lock().unwrap().remove(&id);
    }

    fn drop_listing(&self) {
        *self.listing.lock().unwrap() = None;
    }

    /// An id-addressed call on a path that is gone: the handle is stale, not "no such name".
    fn stale(e: Errno) -> nfsstat3 {
        if e == Errno::NoEnt { nfsstat3::NFS3ERR_STALE } else { status(e) }
    }

    async fn stat(&self, id: u64, path: &str) -> Result<fattr3, Errno> {
        let attr = self.sup.run(Idem::Repeat, |b| async move { b.lstat(path).await }).await?;
        let f = self.fattr(id, &attr);
        self.remember(&f);
        Ok(f)
    }

    async fn entries(&self, path: &str) -> Result<Arc<Vec<(String, Attr)>>, Errno> {
        if let Some((p, at, list)) = &*self.listing.lock().unwrap()
            && p == path
            && at.elapsed() < LISTING_TTL
        {
            return Ok(list.clone());
        }
        let mut list = self.sup.run(Idem::Repeat, |b| async move { b.readdir(path).await }).await?;
        list.sort_by(|a, b| a.0.cmp(&b.0));
        let list = Arc::new(list);
        *self.listing.lock().unwrap() = Some((path.to_string(), Instant::now(), list.clone()));
        Ok(list)
    }

    /// Holds a call from the kernel while the test hook says the server is stuck.
    async fn gate(&self) {
        while self.wedge.load(Ordering::Relaxed) != WEDGE_NONE {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub fn set_wedge(&self, kind: u8) {
        self.wedge.store(kind, Ordering::Relaxed);
    }

    /// Ends a wedge of kind `kind` (a restart ends the first kind, a remount both).
    pub fn release_wedge(&self, kind: u8) {
        let _ = self.wedge.compare_exchange(kind, WEDGE_NONE, Ordering::Relaxed, Ordering::Relaxed);
    }

    pub fn clear_wedge(&self) {
        self.wedge.store(WEDGE_NONE, Ordering::Relaxed);
    }

    /// How many health probe lookups the server has answered.
    pub fn probes_served(&self) -> u64 {
        self.probes.load(Ordering::Relaxed)
    }

    /// The server side of the health check: a getattr of the root through the code the NFS
    /// layer uses (supervisor, backend), without the kernel and without the attribute cache.
    pub async fn self_check(&self) -> Result<(), String> {
        self.forget(ROOT);
        let root = self.ids.root().to_string();
        self.stat(ROOT, &root).await.map(|_| ()).map_err(|e| format!("{e:?}"))
    }

    fn after_change(&self, ids: &[u64]) {
        for id in ids {
            self.forget(*id);
        }
        self.drop_listing();
    }
}

#[async_trait]
impl NFSFileSystem for RemoteNfs {
    fn capabilities(&self) -> VFSCapabilities {
        VFSCapabilities::ReadWrite
    }

    fn root_dir(&self) -> fileid3 {
        ROOT
    }

    fn id_to_fh(&self, id: fileid3) -> nfs_fh3 {
        nfs_fh3 { data: self.ids.handle(id) }
    }

    fn fh_to_id(&self, fh: &nfs_fh3) -> Result<fileid3, nfsstat3> {
        self.ids.id_of_handle(&fh.data).map_err(|BadHandle::Bad| nfsstat3::NFS3ERR_BADHANDLE)
    }

    fn serverid(&self) -> cookieverf3 {
        // Stable: a listing started before a server restart can continue after it.
        self.ids.verifier()
    }

    async fn lookup(&self, dirid: fileid3, name: &filename3) -> Result<fileid3, nfsstat3> {
        self.gate().await;
        if dirid == ROOT && name.starts_with(super::health::PROBE_NAME_PREFIX.as_bytes()) {
            // The health probe's name: never exists, answered here without the machine.
            self.probes.fetch_add(1, Ordering::Relaxed);
            return Err(nfsstat3::NFS3ERR_NOENT);
        }
        let dir = self.path(dirid)?;
        let raw: &[u8] = name;
        let path = if raw == b"." {
            dir
        } else if raw == b".." {
            parent_of(&dir, self.ids.root())
        } else {
            join(&dir, name_of(name)?)
        };
        let id = self.ids.id_for(&path);
        self.stat(id, &path).await.map_err(status)?;
        Ok(id)
    }

    async fn getattr(&self, id: fileid3) -> Result<fattr3, nfsstat3> {
        self.gate().await;
        if let Some((at, f)) = self.attrs.lock().unwrap().get(&id)
            && at.elapsed() < ATTR_TTL
        {
            return Ok(f.clone());
        }
        let path = self.path(id)?;
        self.stat(id, &path).await.map_err(Self::stale)
    }

    async fn setattr(&self, id: fileid3, s: sattr3) -> Result<fattr3, nfsstat3> {
        self.gate().await;
        let path = self.path(id)?;
        let now = now_secs();
        let set = SetAttr {
            size: if let set_size3::size(n) = s.size { Some(n) } else { None },
            mode: if let set_mode3::mode(m) = s.mode { Some(m & 0o7777) } else { None },
            atime: match s.atime {
                set_atime::SET_TO_CLIENT_TIME(t) => Some(t.seconds),
                set_atime::SET_TO_SERVER_TIME => Some(now),
                _ => None,
            },
            mtime: match s.mtime {
                set_mtime::SET_TO_CLIENT_TIME(t) => Some(t.seconds),
                set_mtime::SET_TO_SERVER_TIME => Some(now),
                _ => None,
            },
        };
        if set != SetAttr::default() {
            let set = &set;
            let path = &path;
            self.sup.run(Idem::Repeat, |b| async move { b.setattr(path, set.clone()).await }).await.map_err(Self::stale)?;
        }
        self.forget(id);
        self.stat(id, &path).await.map_err(Self::stale)
    }

    async fn read(&self, id: fileid3, offset: u64, count: u32) -> Result<(Vec<u8>, bool), nfsstat3> {
        self.gate().await;
        let path = self.path(id)?;
        let path = &path;
        self.sup.run(Idem::Repeat, |b| async move { b.read(path, offset, count).await }).await.map_err(Self::stale)
    }

    async fn write(&self, id: fileid3, offset: u64, data: &[u8]) -> Result<fattr3, nfsstat3> {
        self.gate().await;
        let path = self.path(id)?;
        let p = &path;
        // At an offset, so running it again after a reconnect leaves the same file.
        self.sup.run(Idem::Repeat, |b| async move { b.write(p, offset, data).await }).await.map_err(Self::stale)?;
        let cached = self.attrs.lock().unwrap().get(&id).map(|(_, f)| f.clone());
        match cached {
            Some(mut f) => {
                f.size = f.size.max(offset + data.len() as u64);
                f.used = f.size;
                f.mtime = nfstime3 { seconds: now_secs(), nseconds: 0 };
                f.ctime = f.mtime;
                self.remember(&f);
                Ok(f)
            }
            None => self.stat(id, &path).await.map_err(Self::stale),
        }
    }

    async fn create(&self, dirid: fileid3, name: &filename3, attr: sattr3) -> Result<(fileid3, fattr3), nfsstat3> {
        self.gate().await;
        let path = join(&self.path(dirid)?, new_name_of(name)?);
        let mode = if let set_mode3::mode(m) = attr.mode { m & 0o7777 } else { 0o644 };
        let p = &path;
        self.sup.run(Idem::Once, |b| async move { b.create(p, mode, false).await }).await.map_err(status)?;
        let id = self.ids.id_for(&path);
        self.after_change(&[id, dirid]);
        let f = self.stat(id, &path).await.map_err(status)?;
        Ok((id, f))
    }

    async fn create_exclusive(&self, dirid: fileid3, name: &filename3) -> Result<fileid3, nfsstat3> {
        self.gate().await;
        let path = join(&self.path(dirid)?, new_name_of(name)?);
        let p = &path;
        self.sup.run(Idem::Once, |b| async move { b.create(p, 0o644, true).await }).await.map_err(status)?;
        let id = self.ids.id_for(&path);
        self.after_change(&[id, dirid]);
        Ok(id)
    }

    async fn mkdir(&self, dirid: fileid3, name: &filename3) -> Result<(fileid3, fattr3), nfsstat3> {
        self.gate().await;
        let path = join(&self.path(dirid)?, new_name_of(name)?);
        let p = &path;
        self.sup.run(Idem::Once, |b| async move { b.mkdir(p, 0o755).await }).await.map_err(status)?;
        let id = self.ids.id_for(&path);
        self.after_change(&[id, dirid]);
        let f = self.stat(id, &path).await.map_err(status)?;
        Ok((id, f))
    }

    async fn remove(&self, dirid: fileid3, name: &filename3) -> Result<(), nfsstat3> {
        self.gate().await;
        let path = join(&self.path(dirid)?, name_of(name)?);
        let p = &path;
        self.sup.run(Idem::Once, |b| async move { b.remove(p).await }).await.map_err(status)?;
        let id = self.ids.id_for(&path);
        self.after_change(&[id, dirid]);
        Ok(())
    }

    async fn rename(&self, from_dir: fileid3, from: &filename3, to_dir: fileid3, to: &filename3) -> Result<(), nfsstat3> {
        self.gate().await;
        let moves_appledouble = is_appledouble(name_of(from)?);
        let from = join(&self.path(from_dir)?, name_of(from)?);
        // An existing `._x` may still be moved; nothing new of that name is made.
        let to = join(&self.path(to_dir)?, if moves_appledouble { name_of(to)? } else { new_name_of(to)? });
        let (f, t) = (&from, &to);
        self.sup.run(Idem::Once, |b| async move { b.rename(f, t).await }).await.map_err(status)?;
        if from == to {
            return Ok(());
        }
        // A file or directory that the rename replaced is over: its ids are dead (STALE for a
        // client that still holds the handle). Then the ids that were open under the old name follow.
        let replaced = self.ids.end(&to);
        self.ids.renamed(&from, &to);
        self.attrs.lock().unwrap().clear();
        self.after_change(&[from_dir, to_dir]);
        self.after_change(&replaced);
        Ok(())
    }

    async fn readdir(&self, dirid: fileid3, start_after: fileid3, max: usize) -> Result<ReadDirResult, nfsstat3> {
        self.gate().await;
        let dir = self.path(dirid)?;
        let all = self.entries(&dir).await.map_err(Self::stale)?;
        let ids: Vec<u64> = all.iter().map(|(name, _)| self.ids.id_for(&join(&dir, name))).collect();
        let from = if start_after == 0 {
            0
        } else {
            match ids.iter().position(|id| *id == start_after) {
                Some(i) => i + 1,
                None => return Ok(ReadDirResult { entries: vec![], end: true }),
            }
        };
        let mut entries = Vec::new();
        let mut end = true;
        for (i, (name, attr)) in all.iter().enumerate().skip(from) {
            if entries.len() >= max {
                end = false;
                break;
            }
            let f = self.fattr(ids[i], attr);
            self.remember(&f);
            entries.push(DirEntry { fileid: ids[i], name: name.as_bytes().into(), attr: f });
        }
        Ok(ReadDirResult { entries, end })
    }

    async fn symlink(&self, dirid: fileid3, name: &filename3, target: &nfspath3, _attr: &sattr3) -> Result<(fileid3, fattr3), nfsstat3> {
        self.gate().await;
        let path = join(&self.path(dirid)?, new_name_of(name)?);
        let target = std::str::from_utf8(target).map_err(|_| nfsstat3::NFS3ERR_INVAL)?.to_string();
        let (p, t) = (&path, &target);
        self.sup.run(Idem::Once, |b| async move { b.symlink(p, t).await }).await.map_err(status)?;
        let id = self.ids.id_for(&path);
        self.after_change(&[id, dirid]);
        let f = self.stat(id, &path).await.map_err(status)?;
        Ok((id, f))
    }

    async fn readlink(&self, id: fileid3) -> Result<nfspath3, nfsstat3> {
        self.gate().await;
        let path = self.path(id)?;
        let p = &path;
        let target = self.sup.run(Idem::Repeat, |b| async move { b.readlink(p).await }).await.map_err(Self::stale)?;
        Ok(target.into_bytes().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_fs::access::Secret;
    use crate::remote_fs::backoff::Backoff;
    use crate::remote_fs::fake::{FakeConnector, FakeFs};
    use crate::remote_fs::supervisor::Config;

    fn quick() -> Config {
        Config { wait: Duration::from_millis(1500), backoff: Backoff { base: Duration::from_millis(20), cap: Duration::from_millis(100), jitter: 0.0 }, stable_after: Duration::from_secs(60), min_gap: Duration::from_millis(10) }
    }

    async fn serve(fs: &FakeFs, state: Option<std::path::PathBuf>) -> (Arc<FakeConnector>, Arc<Supervisor>, RemoteNfs) {
        let connector = FakeConnector::new(fs.clone());
        let sup = Supervisor::start(connector.clone(), quick());
        assert!(sup.wait_connected(Duration::from_secs(2)).await);
        let ids = Arc::new(inodes::Inodes::open("m1", state, "/", Secret::from_bytes([9; 32])).unwrap());
        let nfs = RemoteNfs::new(sup.clone(), ids);
        (connector, sup, nfs)
    }

    fn n(s: &str) -> filename3 {
        s.as_bytes().into()
    }

    #[tokio::test]
    async fn files_are_looked_up_read_and_written_in_place() {
        let fs = FakeFs::new();
        fs.mkdirs("/data");
        fs.put("/data/big.bin", &vec![7u8; 100_000]);
        let (_c, sup, nfs) = serve(&fs, None).await;
        let dir = nfs.lookup(ROOT, &n("data")).await.unwrap();
        let file = nfs.lookup(dir, &n("big.bin")).await.unwrap();
        assert_eq!(nfs.getattr(file).await.unwrap().size, 100_000);
        let (bytes, eof) = nfs.read(file, 50_000, 4096).await.unwrap();
        assert_eq!((bytes.len(), eof), (4096, false));
        let attr = nfs.write(file, 700, b"HERDR").await.unwrap();
        assert_eq!(attr.size, 100_000);
        assert_eq!(&fs.contents("/data/big.bin")[698..708], &[7, 7, b'H', b'E', b'R', b'D', b'R', 7, 7, 7]);
        let (tail, eof) = nfs.read(file, 99_000, 4096).await.unwrap();
        assert_eq!((tail.len(), eof), (1000, true));
        assert!(matches!(nfs.lookup(dir, &n("nope")).await, Err(nfsstat3::NFS3ERR_NOENT)));
        sup.stop();
    }

    #[tokio::test]
    async fn handles_stay_valid_across_a_server_restart() {
        let fs = FakeFs::new();
        fs.put("/f.txt", b"abc");
        let state = std::env::temp_dir().join(format!("herdr-nfs-restart-{}", std::process::id())).join("m1.ids");
        let (_c, sup, nfs) = serve(&fs, Some(state.clone())).await;
        let id = nfs.lookup(ROOT, &n("f.txt")).await.unwrap();
        let handle = nfs.id_to_fh(id);
        sup.stop();
        // A new server, new supervisor, same state file.
        let (_c2, sup2, again) = serve(&fs, Some(state.clone())).await;
        let id2 = again.fh_to_id(&handle).unwrap();
        assert_eq!(id2, id);
        assert_eq!(again.read(id2, 0, 10).await.unwrap().0, b"abc");
        assert_eq!(again.serverid(), nfs.serverid());
        sup2.stop();
        let _ = std::fs::remove_dir_all(state.parent().unwrap());
    }

    #[test]
    fn parents_stop_at_the_root() {
        assert_eq!(parent_of("/a/b", "/"), "/a");
        assert_eq!(parent_of("/a", "/"), "/");
        assert_eq!(parent_of("/", "/"), "/");
        assert_eq!(parent_of("/tmp/x/y", "/tmp/x"), "/tmp/x");
        assert_eq!(parent_of("/tmp/x", "/tmp/x"), "/tmp/x");
    }

    #[tokio::test]
    async fn an_open_file_survives_a_rename_and_a_reconnect() {
        let fs = FakeFs::new();
        fs.put("/doc.txt", b"0123456789");
        let (connector, sup, nfs) = serve(&fs, None).await;
        let id = nfs.lookup(ROOT, &n("doc.txt")).await.unwrap();
        connector.drop_link("kill ssh");
        nfs.write(id, 2, b"XX").await.unwrap();
        assert_eq!(fs.contents("/doc.txt"), b"01XX456789");
        nfs.rename(ROOT, &n("doc.txt"), ROOT, &n("doc2.txt")).await.unwrap();
        // The old handle still reaches the file under its new name.
        assert_eq!(nfs.read(id, 0, 4).await.unwrap().0, b"01XX");
        assert!(matches!(nfs.lookup(ROOT, &n("doc.txt")).await, Err(nfsstat3::NFS3ERR_NOENT)));
        sup.stop();
    }

    #[tokio::test]
    async fn rename_over_replaces_the_target_and_kills_its_handle() {
        let fs = FakeFs::new();
        fs.put("/doc.txt", b"old bytes");
        fs.put("/doc.tmp", b"new bytes!");
        let (_c, sup, nfs) = serve(&fs, None).await;
        let old = nfs.lookup(ROOT, &n("doc.txt")).await.unwrap();
        let new = nfs.lookup(ROOT, &n("doc.tmp")).await.unwrap();
        let (old_fh, new_fh) = (nfs.id_to_fh(old), nfs.id_to_fh(new));
        nfs.rename(ROOT, &n("doc.tmp"), ROOT, &n("doc.txt")).await.unwrap();
        assert_eq!(fs.contents("/doc.txt"), b"new bytes!");
        assert!(!fs.exists("/doc.tmp"));
        // The replaced file's handle is stale (never the new file's bytes); the moved file's follows it.
        assert!(matches!(nfs.getattr(old).await, Err(nfsstat3::NFS3ERR_STALE)));
        assert!(matches!(nfs.read(old, 0, 4).await, Err(nfsstat3::NFS3ERR_STALE)));
        assert!(matches!(nfs.write(old, 0, b"x").await, Err(nfsstat3::NFS3ERR_STALE)));
        assert!(matches!(nfs.fh_to_id(&old_fh), Ok(i) if i == old));
        assert_eq!(nfs.read(nfs.fh_to_id(&new_fh).unwrap(), 0, 3).await.unwrap().0, b"new");
        assert_eq!(nfs.lookup(ROOT, &n("doc.txt")).await.unwrap(), new);
        // Over itself: nothing changes and nothing dies.
        nfs.rename(ROOT, &n("doc.txt"), ROOT, &n("doc.txt")).await.unwrap();
        assert_eq!(nfs.read(new, 0, 3).await.unwrap().0, b"new");
        sup.stop();
    }

    #[tokio::test]
    async fn rename_follows_the_posix_type_rules() {
        let fs = FakeFs::new();
        fs.put("/f", b"f");
        fs.mkdirs("/d");
        fs.mkdirs("/full");
        fs.put("/full/x", b"x");
        fs.mkdirs("/empty");
        fs.mkdirs("/e2");
        fs.mkdirs("/sub");
        let (_c, sup, nfs) = serve(&fs, None).await;
        let r = |from: &'static str, to: &'static str| {
            let nfs = nfs.clone();
            async move { nfs.rename(ROOT, &n(from), ROOT, &n(to)).await }
        };
        assert!(matches!(r("f", "d").await, Err(nfsstat3::NFS3ERR_ISDIR)));
        assert!(matches!(r("d", "f").await, Err(nfsstat3::NFS3ERR_NOTDIR)));
        assert!(matches!(r("d", "full").await, Err(nfsstat3::NFS3ERR_NOTEMPTY)));
        assert!(matches!(r("nope", "f").await, Err(nfsstat3::NFS3ERR_NOENT)));
        // A directory goes over an empty one.
        let dir_id = nfs.lookup(ROOT, &n("d")).await.unwrap();
        assert!(matches!(r("d", "empty").await, Ok(())));
        assert!(!fs.exists("/d") && fs.exists("/empty"));
        assert_eq!(nfs.lookup(ROOT, &n("empty")).await.unwrap(), dir_id);
        // Across directories, over a file.
        fs.put("/sub/g", b"gg");
        let sub = nfs.lookup(ROOT, &n("sub")).await.unwrap();
        assert!(matches!(nfs.rename(sub, &n("g"), ROOT, &n("f")).await, Ok(())));
        assert_eq!(fs.contents("/f"), b"gg");
        // Into itself.
        assert!(matches!(nfs.rename(ROOT, &n("sub"), sub, &n("inside")).await, Err(nfsstat3::NFS3ERR_INVAL)));
        let _ = r;
        sup.stop();
    }

    #[tokio::test]
    async fn appledouble_files_are_not_created() {
        let fs = FakeFs::new();
        fs.put("/f", b"f");
        let (_c, sup, nfs) = serve(&fs, None).await;
        assert!(matches!(nfs.create(ROOT, &n("._f"), sattr3::default()).await, Err(nfsstat3::NFS3ERR_NOTSUPP)));
        assert!(matches!(nfs.create_exclusive(ROOT, &n("._f")).await, Err(nfsstat3::NFS3ERR_NOTSUPP)));
        assert!(matches!(nfs.mkdir(ROOT, &n("._d")).await, Err(nfsstat3::NFS3ERR_NOTSUPP)));
        assert!(matches!(nfs.rename(ROOT, &n("f"), ROOT, &n("._g")).await, Err(nfsstat3::NFS3ERR_NOTSUPP)));
        assert!(!fs.exists("/._f") && !fs.exists("/._g") && fs.exists("/f"));
        // One that is already there is an ordinary file.
        fs.put("/._old", b"x");
        assert!(matches!(nfs.rename(ROOT, &n("._old"), ROOT, &n("._older")).await, Ok(())));
        assert!(fs.exists("/._older"));
        sup.stop();
    }

    #[tokio::test]
    async fn create_remove_readdir_and_symlinks() {
        let fs = FakeFs::new();
        let (_c, sup, nfs) = serve(&fs, None).await;
        let (id, _) = nfs.create(ROOT, &n("a.txt"), sattr3::default()).await.unwrap();
        nfs.write(id, 0, b"hi").await.unwrap();
        nfs.mkdir(ROOT, &n("sub")).await.unwrap();
        assert!(matches!(nfs.create_exclusive(ROOT, &n("a.txt")).await, Err(nfsstat3::NFS3ERR_EXIST)));
        let list = nfs.readdir(ROOT, 0, 100).await.unwrap();
        let names: Vec<String> = list.entries.iter().map(|e| String::from_utf8_lossy(&e.name).to_string()).collect();
        assert_eq!(names, vec!["a.txt", "sub"]);
        assert!(list.end);
        let first = nfs.readdir(ROOT, 0, 1).await.unwrap();
        assert!(!first.end);
        let rest = nfs.readdir(ROOT, first.entries[0].fileid, 10).await.unwrap();
        assert_eq!(rest.entries.len(), 1);
        let (link, attr) = nfs.symlink(ROOT, &n("l"), &n("a.txt"), &sattr3::default()).await.unwrap();
        assert_eq!(attr.ftype as u32, ftype3::NF3LNK as u32);
        assert_eq!(nfs.readlink(link).await.unwrap().0, b"a.txt");
        nfs.remove(ROOT, &n("a.txt")).await.unwrap();
        assert!(!fs.exists("/a.txt"));
        assert!(matches!(nfs.getattr(id).await, Err(nfsstat3::NFS3ERR_STALE)));
        assert!(matches!(nfs.lookup(ROOT, &n("bad/name")).await, Err(nfsstat3::NFS3ERR_INVAL)));
        sup.stop();
    }

    #[tokio::test]
    async fn a_create_cut_off_by_the_link_reports_an_error_and_is_not_repeated() {
        let fs = FakeFs::new();
        let (_c, sup, nfs) = serve(&fs, None).await;
        fs.fail_links(1);
        assert!(matches!(nfs.create(ROOT, &n("x"), sattr3::default()).await.map(|_| ()), Err(nfsstat3::NFS3ERR_IO)));
        assert!(!fs.exists("/x"));
        // The next call waits for the reconnect and works.
        assert!(nfs.create(ROOT, &n("x"), sattr3::default()).await.is_ok());
        sup.stop();
    }

    /// A raw ONC RPC client over the socket, as any other process could write it.
    mod wire {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        pub struct Client(pub tokio::net::UnixStream, pub u32);

        fn opaque(b: &[u8]) -> Vec<u8> {
            let mut v = (b.len() as u32).to_be_bytes().to_vec();
            v.extend_from_slice(b);
            v.resize(v.len() + (4 - b.len() % 4) % 4, 0);
            v
        }

        pub enum Reply {
            /// The connection ended.
            Closed,
            /// The call was refused by the RPC layer (MSG_DENIED).
            Denied,
            /// Accepted: the procedure's result bytes.
            Ok(Vec<u8>),
        }

        impl Reply {
            /// The first word of an accepted result (the nfsstat3 or mountstat3).
            pub fn status(&self) -> Option<u32> {
                match self {
                    Reply::Ok(body) => Some(u32::from_be_bytes(body[..4].try_into().unwrap())),
                    _ => None,
                }
            }
        }

        impl Client {
            pub async fn call(&mut self, prog: u32, proc_: u32, uid: u32, args: &[u8]) -> Reply {
                let mut cred = 0u32.to_be_bytes().to_vec();
                cred.extend(opaque(b"test"));
                for w in [uid, 20, 0] {
                    cred.extend(w.to_be_bytes());
                }
                let mut msg = Vec::new();
                self.1 += 1;
                for w in [self.1, 0, 2, prog, 3, proc_, 1] {
                    msg.extend(w.to_be_bytes());
                }
                msg.extend(opaque(&cred));
                msg.extend([0u8; 8]);
                msg.extend_from_slice(args);
                let mut framed = (0x8000_0000u32 | msg.len() as u32).to_be_bytes().to_vec();
                framed.extend(msg);
                if self.0.write_all(&framed).await.is_err() {
                    return Reply::Closed;
                }
                let mut header = [0u8; 4];
                if self.0.read_exact(&mut header).await.is_err() {
                    return Reply::Closed;
                }
                let mut data = vec![0u8; (u32::from_be_bytes(header) & 0x7fff_ffff) as usize];
                if self.0.read_exact(&mut data).await.is_err() {
                    return Reply::Closed;
                }
                if u32::from_be_bytes(data[8..12].try_into().unwrap()) != 0 {
                    return Reply::Denied;
                }
                let verf = u32::from_be_bytes(data[16..20].try_into().unwrap()) as usize;
                let at = 20 + verf + (4 - verf % 4) % 4;
                Reply::Ok(data[at + 4..].to_vec())
            }
        }

        pub fn fh(handle: &[u8]) -> Vec<u8> {
            opaque(handle)
        }

        pub fn path(p: &str) -> Vec<u8> {
            opaque(p.as_bytes())
        }
    }

    /// Lets every peer connect, so the layers below the accept check can be tried by a plain client.
    struct AnyPeer(Arc<crate::remote_fs::access::Access>);

    impl nfsserve::guard::Guard for AnyPeer {
        fn accept(&self, _: &nfsserve::guard::PeerCred) -> bool {
            true
        }
        fn allow_call(&self, program: u32, procedure: u32, uid: Option<u32>) -> bool {
            self.0.allow_call(program, procedure, uid)
        }
        fn allow_mount(&self, path: &[u8]) -> bool {
            self.0.allow_mount(path)
        }
    }

    async fn listen(nfs: &RemoteNfs, name: &str, relaxed: bool) -> (std::path::PathBuf, Arc<crate::remote_fs::access::Access>, tokio::task::JoinHandle<()>) {
        let sock = std::env::temp_dir().join(format!("hrf-{name}-{}.sock", std::process::id()));
        // SAFETY: getuid cannot fail.
        let access = Arc::new(crate::remote_fs::access::Access::new(unsafe { libc::getuid() }));
        let mut l = nfsserve::unix::NFSUnixListener::bind(&sock, nfs.clone()).unwrap();
        if relaxed {
            l.set_guard(Arc::new(AnyPeer(access.clone())));
        } else {
            l.set_guard(access.clone());
        }
        (sock, access, tokio::spawn(async move { let _ = l.handle_forever().await; }))
    }

    #[tokio::test]
    async fn a_plain_process_cannot_even_start_a_conversation() {
        let fs = FakeFs::new();
        fs.put("/f.txt", b"abc");
        let (_c, sup, nfs) = serve(&fs, None).await;
        let (sock, access, task) = listen(&nfs, "gate", false).await;
        let mut c = wire::Client(tokio::net::UnixStream::connect(&sock).await.unwrap(), 100);
        // Its own pid is not the kernel's: closed before a byte is read, MOUNT or not.
        access.arm_mount();
        assert!(matches!(c.call(100005, 1, 501, &wire::path("/")).await, wire::Reply::Closed));
        assert!(access.mount_armed(), "the refused peer did not use up the one MOUNT");
        task.abort();
        sup.stop();
        let _ = std::fs::remove_file(&sock);
    }

    #[tokio::test]
    async fn below_the_accept_check_the_mount_handles_and_uids_still_refuse() {
        let fs = FakeFs::new();
        fs.put("/f.txt", b"abc");
        let (_c, sup, nfs) = serve(&fs, None).await;
        let (sock, access, task) = listen(&nfs, "layers", true).await;
        // SAFETY: getuid cannot fail.
        let me = unsafe { libc::getuid() };
        let mut c = wire::Client(tokio::net::UnixStream::connect(&sock).await.unwrap(), 100);
        let mount = |p: &str| wire::path(p);
        // MOUNT: nothing without the arm, one try per arm, only the export.
        assert_eq!(c.call(100005, 1, me, &mount("/")).await.status(), Some(13));
        access.arm_mount();
        assert_eq!(c.call(100005, 1, me, &mount("/etc")).await.status(), Some(13));
        assert_eq!(c.call(100005, 1, me, &mount("/")).await.status(), Some(13), "the wrong path used up the arm");
        access.arm_mount();
        let ok = c.call(100005, 1, me, &mount("/")).await;
        assert_eq!(ok.status(), Some(0));
        let wire::Reply::Ok(body) = ok else { unreachable!() };
        let handle = body[8..8 + u32::from_be_bytes(body[4..8].try_into().unwrap()) as usize].to_vec();
        assert_eq!(c.call(100005, 1, me, &mount("/")).await.status(), Some(13), "a second MOUNT");
        // With the real handle, our uid, the NFS program answers (GETATTR = 1).
        assert_eq!(c.call(100003, 1, me, &wire::fh(&handle)).await.status(), Some(0));
        // Another uid is denied by the RPC layer, even with the real handle.
        assert!(matches!(c.call(100003, 1, me + 1, &wire::fh(&handle)).await, wire::Reply::Denied));
        assert!(matches!(c.call(100003, 6, me + 1, &wire::fh(&handle)).await, wire::Reply::Denied));
        // Root is let through.
        assert_eq!(c.call(100003, 1, 0, &wire::fh(&handle)).await.status(), Some(0));
        // The handle of the previous scheme and a made up one are BADHANDLE (10001).
        let mut old = b"HRF1".to_vec();
        old.extend_from_slice(&[0x11; 8]);
        old.extend_from_slice(&1u64.to_le_bytes());
        assert_eq!(c.call(100003, 1, me, &wire::fh(&old)).await.status(), Some(10001));
        assert_eq!(c.call(100003, 1, me, &wire::fh(&[0u8; 28])).await.status(), Some(10001));
        // Other RPC programs are refused.
        assert!(matches!(c.call(100000, 3, me, &[]).await, wire::Reply::Denied));
        task.abort();
        sup.stop();
        let _ = std::fs::remove_file(&sock);
    }
}
