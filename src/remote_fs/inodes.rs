//! File ids and NFS file handles that outlive a reconnect, a server restart and an app restart.
//!
//! A file id is a hash of the machine's id and the remote path, so the same path
//! always has the same id. The reverse (id to path) is a table appended to a file
//! the first time an id is handed out. A rename re-points the old id at the new
//! path so a file that is open keeps working. The path is the identity: SFTP v3
//! offers no remote `dev:ino` to check against.
//!
//! A rename that replaces a file ends the replaced file: its id is dead (a line with an empty
//! path in the table), so a client that still holds its handle gets `STALE`, never the bytes of
//! the file that now has that name. A dead id is not handed out again.
//!
//! An NFS file handle is the id plus a MAC of it under a secret that only this app
//! knows (saved with the mount's state, see `access.rs`), so a handle cannot be made
//! up from a machine id and a path. It carries no server start time: the same secret
//! makes a restarted server accept the handles of the old one.

use super::access::{Secret, same_bytes};
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Mutex;

/// The id of the export's root directory.
pub const ROOT: u64 = 1;
const MAGIC: &[u8; 4] = b"HRF2";
/// Bytes of the MAC kept in a handle (128 bits).
const TAG: usize = 16;
/// Magic, id, tag.
const HANDLE_LEN: usize = 4 + 8 + TAG;

#[derive(Debug, PartialEq, Eq)]
pub enum BadHandle {
    /// Not one of ours (wrong size, magic or export).
    Bad,
}

fn fnv(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in *part {
            h ^= u64::from(*byte);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

pub struct Inodes {
    machine_id: String,
    secret: Secret,
    root: String,
    inner: Mutex<Inner>,
}

struct Inner {
    by_id: HashMap<u64, String>,
    by_path: HashMap<String, u64>,
    /// Ids that ended (replaced by a rename). Never reused.
    dead: HashSet<u64>,
    file: Option<File>,
}

impl Inodes {
    /// `state` is the table's file (created when missing); None keeps it in memory.
    pub fn open(machine_id: &str, state: Option<PathBuf>, root: &str, secret: Secret) -> std::io::Result<Inodes> {
        let mut by_id = HashMap::new();
        let mut by_path = HashMap::new();
        let mut dead = HashSet::new();
        let mut lines = 0usize;
        let mut file = None;
        if let Some(path) = &state {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            if let Ok(existing) = File::open(path) {
                for line in BufReader::new(existing).lines().map_while(Result::ok) {
                    lines += 1;
                    let Some((id, p)) = line.split_once('\t') else { continue };
                    let Ok(id) = u64::from_str_radix(id, 16) else { continue };
                    if p.is_empty() {
                        by_id.remove(&id);
                        dead.insert(id);
                    } else {
                        by_id.insert(id, p.to_string());
                    }
                }
                for (id, p) in &by_id {
                    by_path.entry(p.clone()).or_insert(*id);
                }
            }
            if lines > (by_id.len() + dead.len()) * 2 + 100 {
                let tmp = path.with_extension("tmp");
                let mut out = File::create(&tmp)?;
                for (id, p) in &by_id {
                    writeln!(out, "{id:016x}\t{p}")?;
                }
                for id in &dead {
                    writeln!(out, "{id:016x}\t")?;
                }
                drop(out);
                std::fs::rename(&tmp, path)?;
            }
            file = Some(OpenOptions::new().create(true).append(true).open(path)?);
        }
        by_id.insert(ROOT, root.to_string());
        by_path.insert(root.to_string(), ROOT);
        Ok(Inodes { machine_id: machine_id.to_string(), secret, root: root.to_string(), inner: Mutex::new(Inner { by_id, by_path, dead, file }) })
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    /// The id of `path`, recorded when new.
    pub fn id_for(&self, path: &str) -> u64 {
        let mut g = self.inner.lock().unwrap();
        if let Some(id) = g.by_path.get(path) {
            return *id;
        }
        let mut id = fnv(&[self.machine_id.as_bytes(), path.as_bytes()]);
        loop {
            if id <= ROOT {
                id = id.wrapping_add(2);
            }
            if g.dead.contains(&id) {
                id = id.wrapping_add(1);
                continue;
            }
            match g.by_id.get(&id) {
                None => break,
                Some(other) if other == path => break,
                Some(_) => id = id.wrapping_add(1),
            }
        }
        Self::record(&mut g, id, path);
        id
    }

    pub fn path_of(&self, id: u64) -> Option<String> {
        self.inner.lock().unwrap().by_id.get(&id).cloned()
    }

    /// Re-points every id at or below `from` to the same place below `to`.
    pub fn renamed(&self, from: &str, to: &str) {
        let mut g = self.inner.lock().unwrap();
        let below = format!("{from}/");
        let moved: Vec<(u64, String)> = g
            .by_id
            .iter()
            .filter(|(id, p)| **id != ROOT && (p.as_str() == from || p.starts_with(&below)))
            .map(|(id, p)| (*id, format!("{to}{}", &p[from.len()..])))
            .collect();
        for (id, path) in moved {
            if let Some(old) = g.by_id.get(&id).cloned() {
                g.by_path.remove(&old);
            }
            Self::record(&mut g, id, &path);
        }
    }

    /// Ends every id at or below `path` (a file or directory a rename just replaced). Their
    /// handles are `STALE` from now on. Returns the ids.
    pub fn end(&self, path: &str) -> Vec<u64> {
        let mut g = self.inner.lock().unwrap();
        let below = format!("{path}/");
        let gone: Vec<u64> = g.by_id.iter().filter(|(id, p)| **id != ROOT && (p.as_str() == path || p.starts_with(&below))).map(|(id, _)| *id).collect();
        for id in &gone {
            if let Some(old) = g.by_id.remove(id) {
                g.by_path.remove(&old);
            }
            g.dead.insert(*id);
            if let Some(file) = &mut g.file
                && let Err(e) = writeln!(file, "{id:016x}\t")
            {
                tracing::warn!("remote files: cannot save file ids: {e}");
            }
        }
        gone
    }

    fn record(g: &mut Inner, id: u64, path: &str) {
        g.by_id.insert(id, path.to_string());
        g.by_path.insert(path.to_string(), id);
        if !path.contains('\n')
            && let Some(file) = &mut g.file
            && let Err(e) = writeln!(file, "{id:016x}\t{path}")
        {
            tracing::warn!("remote files: cannot save file ids: {e}");
        }
    }

    fn tag(&self, id: u64) -> [u8; 32] {
        self.secret.mac(&[b"handle", self.machine_id.as_bytes(), &id.to_le_bytes()])
    }

    /// The NFS file handle of an id: magic, id, MAC.
    pub fn handle(&self, id: u64) -> Vec<u8> {
        let mut h = Vec::with_capacity(HANDLE_LEN);
        h.extend_from_slice(MAGIC);
        h.extend_from_slice(&id.to_le_bytes());
        h.extend_from_slice(&self.tag(id)[..TAG]);
        h
    }

    pub fn id_of_handle(&self, handle: &[u8]) -> Result<u64, BadHandle> {
        if handle.len() != HANDLE_LEN || &handle[..4] != MAGIC {
            return Err(BadHandle::Bad);
        }
        let id = u64::from_le_bytes(handle[4..12].try_into().unwrap());
        if !same_bytes(&handle[12..], &self.tag(id)[..TAG]) {
            return Err(BadHandle::Bad);
        }
        Ok(id)
    }

    /// Stable for a secret, so a listing started before a server restart can continue after it.
    pub fn verifier(&self) -> [u8; 8] {
        self.secret.mac(&[b"verifier", self.machine_id.as_bytes()])[..8].try_into().unwrap()
    }
}

/// Joins a remote directory and a name.
pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret(n: u8) -> Secret {
        Secret::from_bytes([n; 32])
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("herdr-inodes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("m.ids")
    }

    #[test]
    fn the_same_path_has_the_same_id_in_any_instance() {
        let a = Inodes::open("machine-a", None, "/", secret(1)).unwrap();
        let b = Inodes::open("machine-a", None, "/", secret(1)).unwrap();
        let other = Inodes::open("machine-b", None, "/", secret(1)).unwrap();
        let id = a.id_for("/home/me/big.bin");
        assert_eq!(id, b.id_for("/home/me/big.bin"));
        assert_ne!(id, other.id_for("/home/me/big.bin"));
        assert!(id > ROOT);
        assert_ne!(id, a.id_for("/home/me/big.bin2"));
        assert_eq!(a.id_for("/"), ROOT);
    }

    #[test]
    fn ids_resolve_after_a_restart_through_the_saved_table() {
        let file = scratch("restart");
        let first = Inodes::open("m", Some(file.clone()), "/", secret(1)).unwrap();
        let id = first.id_for("/srv/data/file.bin");
        drop(first);
        let second = Inodes::open("m", Some(file.clone()), "/", secret(1)).unwrap();
        assert_eq!(second.path_of(id).as_deref(), Some("/srv/data/file.bin"));
        assert_eq!(second.id_for("/srv/data/file.bin"), id);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_rename_keeps_old_ids_working_for_files_and_directories() {
        let file = scratch("rename");
        let t = Inodes::open("m", Some(file.clone()), "/", secret(1)).unwrap();
        let dir = t.id_for("/a");
        let child = t.id_for("/a/b.txt");
        t.renamed("/a", "/z");
        assert_eq!(t.path_of(dir).as_deref(), Some("/z"));
        assert_eq!(t.path_of(child).as_deref(), Some("/z/b.txt"));
        assert_eq!(t.id_for("/z/b.txt"), child);
        drop(t);
        let again = Inodes::open("m", Some(file.clone()), "/", secret(1)).unwrap();
        assert_eq!(again.path_of(child).as_deref(), Some("/z/b.txt"));
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn a_replaced_file_has_a_dead_id_and_the_moved_file_keeps_its_own() {
        let file = scratch("replace");
        let t = Inodes::open("m", Some(file.clone()), "/", secret(1)).unwrap();
        let moved = t.id_for("/tmp.new");
        let replaced = t.id_for("/doc.txt");
        let below = t.id_for("/doc.txt.d/x");
        assert_eq!(t.end("/doc.txt"), vec![replaced]);
        t.renamed("/tmp.new", "/doc.txt");
        // The replaced id is dead, the moved one now names the target.
        assert_eq!(t.path_of(replaced), None);
        assert_eq!(t.path_of(moved).as_deref(), Some("/doc.txt"));
        assert_eq!(t.id_for("/doc.txt"), moved);
        assert_eq!(t.path_of(below).as_deref(), Some("/doc.txt.d/x"));
        // The moved file goes away and a new file takes the name: the dead id does not come back.
        t.renamed("/doc.txt", "/other");
        let fresh = t.id_for("/doc.txt");
        assert_ne!(fresh, replaced);
        assert_eq!(t.path_of(replaced), None);
        drop(t);
        let again = Inodes::open("m", Some(file.clone()), "/", secret(1)).unwrap();
        assert_eq!(again.path_of(replaced), None);
        assert_eq!(again.path_of(moved).as_deref(), Some("/other"));
        assert_ne!(again.id_for("/never-seen-before"), replaced);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn ending_a_directory_ends_what_is_below_it() {
        let t = Inodes::open("m", None, "/", secret(1)).unwrap();
        let dir = t.id_for("/d");
        let child = t.id_for("/d/f");
        let sibling = t.id_for("/dd");
        let mut ended = t.end("/d");
        ended.sort();
        let mut want = vec![dir, child];
        want.sort();
        assert_eq!(ended, want);
        assert_eq!(t.path_of(sibling).as_deref(), Some("/dd"));
    }

    #[test]
    fn handles_round_trip_and_reject_strangers() {
        let t = Inodes::open("m", None, "/", secret(1)).unwrap();
        let other = Inodes::open("other", None, "/", secret(1)).unwrap();
        let id = t.id_for("/x");
        let h = t.handle(id);
        assert_eq!(h.len(), HANDLE_LEN);
        assert_eq!(t.id_of_handle(&h), Ok(id));
        assert_eq!(other.id_of_handle(&h), Err(BadHandle::Bad));
        assert_eq!(t.id_of_handle(&h[..10]), Err(BadHandle::Bad));
        let mut wrong = h.clone();
        wrong[0] = b'X';
        assert_eq!(t.id_of_handle(&wrong), Err(BadHandle::Bad));
        assert_eq!(t.id_of_handle(&t.handle(ROOT)), Ok(ROOT));
    }

    #[test]
    fn a_handle_needs_the_secret_and_cannot_be_made_from_the_id() {
        let t = Inodes::open("m", None, "/", secret(1)).unwrap();
        let rotated = Inodes::open("m", None, "/", secret(2)).unwrap();
        let id = t.id_for("/x");
        // The same machine and path under another secret: the old handle is dead.
        assert_eq!(rotated.id_of_handle(&t.handle(id)), Err(BadHandle::Bad));
        assert_eq!(rotated.id_of_handle(&t.handle(ROOT)), Err(BadHandle::Bad));
        // The previous scheme: magic, hash of the export, id. And the same with a zero or copied tag.
        let mut guessed = b"HRF1".to_vec();
        guessed.extend_from_slice(&fnv(&[b"export", b"m"]).to_le_bytes());
        guessed.extend_from_slice(&ROOT.to_le_bytes());
        assert_eq!(t.id_of_handle(&guessed), Err(BadHandle::Bad));
        for tag in [[0u8; TAG], [0xff; TAG]] {
            let mut forged = MAGIC.to_vec();
            forged.extend_from_slice(&ROOT.to_le_bytes());
            forged.extend_from_slice(&tag);
            assert_eq!(t.id_of_handle(&forged), Err(BadHandle::Bad));
        }
        // A real tag does not move to another id.
        let mut moved = t.handle(id);
        moved[4..12].copy_from_slice(&ROOT.to_le_bytes());
        assert_eq!(t.id_of_handle(&moved), Err(BadHandle::Bad));
        // Flipping any single bit anywhere is caught.
        let good = t.handle(id);
        for i in 0..good.len() * 8 {
            let mut bad = good.clone();
            bad[i / 8] ^= 1 << (i % 8);
            assert_eq!(t.id_of_handle(&bad), Err(BadHandle::Bad), "bit {i}");
        }
        assert_ne!(t.verifier(), rotated.verifier());
    }

    #[test]
    fn handles_are_the_same_in_a_new_instance_with_the_same_secret() {
        let a = Inodes::open("m", None, "/", secret(7)).unwrap();
        let b = Inodes::open("m", None, "/", secret(7)).unwrap();
        let id = a.id_for("/x");
        assert_eq!(a.handle(id), b.handle(id));
        assert_eq!(a.verifier(), b.verifier());
    }

    #[test]
    fn a_hash_collision_moves_to_the_next_free_id() {
        let t = Inodes::open("m", None, "/", secret(1)).unwrap();
        let first = t.id_for("/one");
        t.inner.lock().unwrap().by_id.insert(first.wrapping_add(0), "/one".into());
        // Force a collision by planting another path on the id a new path would take.
        let target = fnv(&[b"m", b"/two"]);
        t.inner.lock().unwrap().by_id.insert(target, "/squatter".into());
        let id = t.id_for("/two");
        assert_ne!(id, target);
        assert_eq!(t.path_of(id).as_deref(), Some("/two"));
        assert_eq!(t.id_for("/two"), id);
    }

    #[test]
    fn a_long_table_is_compacted_when_loaded() {
        let file = scratch("compact");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut text = String::new();
        for n in 0..400 {
            text.push_str(&format!("{:016x}\t/same\n", 1000 + (n % 2)));
        }
        std::fs::write(&file, text).unwrap();
        let _ = Inodes::open("m", Some(file.clone()), "/", secret(1)).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().lines().count() <= 3);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }
}
