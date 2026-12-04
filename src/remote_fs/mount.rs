//! Mounting, unmounting and finding stale mounts. Everything here is blocking
//! (short external commands with a timeout); async callers use `spawn_blocking`.
//! Only paths below our own `remote/` directory are ever unmounted or removed.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MOUNT: &str = "/sbin/mount";
const MOUNT_NFS: &str = "/sbin/mount_nfs";
const UMOUNT: &str = "/sbin/umount";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);

/// Longer than the supervisor's wait, so an NFS client does not give up on a request
/// that the server is still holding for a reconnect (`timeo` is in tenths of a second).
pub const NFS_TIMEO_TENTHS: u32 = 400;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountEntry {
    pub from: String,
    pub path: PathBuf,
    pub fstype: String,
}

/// Parses `mount` output: `127.0.0.1:/ on /some/path (nfs, nodev, mounted by me)`.
pub fn parse_mounts(text: &str) -> Vec<MountEntry> {
    text.lines()
        .filter_map(|line| {
            let (from, rest) = line.split_once(" on ")?;
            let (path, options) = rest.rsplit_once(" (")?;
            let fstype = options.trim_end_matches(')').split(',').next()?.trim();
            Some(MountEntry { from: from.to_string(), path: PathBuf::from(path), fstype: fstype.to_string() })
        })
        .collect()
}

/// Mounts of ours: NFS, strictly below `base`.
pub fn ours<'a>(entries: &'a [MountEntry], base: &Path) -> Vec<&'a MountEntry> {
    let real = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    entries.iter().filter(|e| e.fstype == "nfs" && e.path != base && e.path != real && (e.path.starts_with(base) || e.path.starts_with(&real))).collect()
}

/// Result of a command that finished in time.
struct Done {
    ok: bool,
    stderr: String,
}

fn run(program: &str, args: &[&str], timeout: Duration) -> Result<Done, String> {
    let mut child = Command::new(program).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| format!("cannot run {program}: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stderr = String::new();
                if let Some(mut e) = child.stderr.take() {
                    let _ = e.read_to_string(&mut stderr);
                }
                return Ok(Done { ok: status.success(), stderr: stderr.trim().to_string() });
            }
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} did not finish in {} s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("{program}: {e}")),
        }
    }
}

pub fn list() -> Vec<MountEntry> {
    let Ok(out) = Command::new(MOUNT).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return Vec::new() };
    parse_mounts(&String::from_utf8_lossy(&out.stdout))
}

pub fn is_mounted(dir: &Path) -> bool {
    let real = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    list().iter().any(|e| e.path == dir || e.path == real)
}

/// The NFS client in the kernel connects to a unix socket (`proto=ticotsord`); both the NFS and
/// the mount protocol use it, so no TCP port exists. The host part of the specification is
/// `<socket path>`, which is how `mount_nfs` is told the host is a local socket.
pub fn options(socket: &str) -> String {
    format!("vers=3,proto=ticotsord,port={socket},mountport={socket},nolocks,nobrowse,soft,dumbtimer,timeo={NFS_TIMEO_TENTHS},retrans=3")
}

/// What `mount` lists as the source of a mount of `socket`.
pub fn spec(socket: &str) -> String {
    format!("<{socket}>:/")
}

/// `mount_nfs` as the normal user on a directory the user owns; `nobrowse` keeps it out of Finder and /Volumes.
pub fn mount(dir: &Path, socket: &Path) -> Result<(), String> {
    let dir_s = dir.to_str().ok_or("the mount path is not UTF-8")?;
    let socket = socket.to_str().ok_or("the socket path is not UTF-8")?;
    let opts = options(socket);
    let done = run(MOUNT_NFS, &["-o", &opts, &spec(socket), dir_s], COMMAND_TIMEOUT)?;
    if done.ok { Ok(()) } else { Err(format!("mount_nfs failed: {}", done.stderr)) }
}

/// Whether `dir` is a mount point, without touching `dir` itself (a hung NFS mount blocks
/// `canonicalize`): only its parent is resolved.
fn is_mounted_untouched(dir: &Path) -> bool {
    let real = match (dir.parent().and_then(|p| p.canonicalize().ok()), dir.file_name()) {
        (Some(parent), Some(name)) => parent.join(name),
        _ => dir.to_path_buf(),
    };
    list().iter().any(|e| e.path == dir || e.path == real)
}

/// For a mount that stopped answering: the `unmount(2)` call with `MNT_FORCE`, on a thread that
/// is abandoned after the timeout. The `/sbin/umount` tool is not used here: it looks at the mount
/// point first (a `stat` that blocks on the very mount that hangs), measured to run past 20 s on
/// a wedged mount, while the call itself took under a second. `dir` must be one of our mount
/// points (callers check). Nothing inside `dir` is touched.
pub fn force_unmount(dir: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    if !is_mounted_untouched(dir) {
        return Ok(());
    }
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).map_err(|_| "the mount path has a NUL")?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("herdr-force-umount".into())
        .spawn(move || {
            // SAFETY: `path` is a NUL terminated string that lives for the call.
            let rc = unsafe { libc::unmount(path.as_ptr(), libc::MNT_FORCE) };
            let _ = tx.send(if rc == 0 { Ok(()) } else { Err(std::io::Error::last_os_error().to_string()) });
        })
        .map_err(|e| format!("cannot start a thread: {e}"))?;
    match rx.recv_timeout(COMMAND_TIMEOUT) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(format!("forced unmount failed: {e}")),
        Err(_) => return Err(format!("forced unmount did not finish in {} s", COMMAND_TIMEOUT.as_secs())),
    }
    if is_mounted_untouched(dir) { Err("still mounted after a forced unmount".into()) } else { Ok(()) }
}

/// A `sockaddr_un` holds 103 bytes of path, and the path travels inside a comma separated
/// option and a `<...>:/` specification.
pub fn socket_path_fits(path: &Path) -> bool {
    let Some(text) = path.to_str() else { return false };
    text.len() <= 100 && !text.contains([',', ':', '<', '>', '\n']) && !text.contains(" on ")
}

/// Where the socket of a machine lives: next to the state files (inside our `0700` directory)
/// when the path fits, else in a private directory of the user's temporary files.
pub fn socket_path(base: &Path, machine_id: &str) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let name = format!("{}.sock", machine_id.chars().filter(char::is_ascii_alphanumeric).take(12).collect::<String>());
    let near = base.join(".state").join(&name);
    if socket_path_fits(&near) {
        return Ok(near);
    }
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    let dir = std::env::temp_dir().join(format!("herdr-rf-{uid}"));
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(format!("{} is not a private directory of ours", dir.display()));
    }
    let far = dir.join(&name);
    if socket_path_fits(&far) { Ok(far) } else { Err(format!("no short enough path for the NFS socket ({})", far.display())) }
}

/// `umount`, then `umount -f`. `dir` must be one of our mount points (callers check).
pub fn unmount(dir: &Path) -> Result<(), String> {
    if !is_mounted(dir) {
        return Ok(());
    }
    let dir_s = dir.to_str().ok_or("the mount path is not UTF-8")?;
    let first = run(UMOUNT, &[dir_s], COMMAND_TIMEOUT);
    if first.as_ref().is_ok_and(|d| d.ok) && !is_mounted(dir) {
        return Ok(());
    }
    let forced = run(UMOUNT, &["-f", dir_s], COMMAND_TIMEOUT)?;
    if !is_mounted(dir) {
        Ok(())
    } else {
        Err(format!("umount -f failed: {}", forced.stderr))
    }
}

/// The private directory of a machine below `base`.
pub fn dir_for(base: &Path, name: &str) -> PathBuf {
    let clean: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
    let clean = if clean.is_empty() || clean.starts_with('.') { format!("m{clean}") } else { clean };
    base.join(clean)
}

/// Unmounts our mounts that this process does not own (`keep`), then removes empty
/// directories below `base` that nothing is mounted on. Returns what it did.
pub fn clean_stale(base: &Path, keep: &[PathBuf]) -> Vec<String> {
    let mut done = Vec::new();
    let entries = list();
    for entry in ours(&entries, base) {
        if keep.iter().any(|k| *k == entry.path || k.canonicalize().is_ok_and(|c| c == entry.path)) {
            continue;
        }
        match unmount(&entry.path) {
            Ok(()) => done.push(format!("unmounted stale {}", entry.path.display())),
            Err(e) => done.push(format!("cannot unmount stale {}: {e}", entry.path.display())),
        }
    }
    let mounted = list();
    if let Ok(read) = std::fs::read_dir(base) {
        for item in read.flatten() {
            let path = item.path();
            let name = item.file_name();
            if name.to_string_lossy().starts_with('.') || keep.contains(&path) || !path.is_dir() && !path.is_symlink() {
                continue;
            }
            let real = path.canonicalize().unwrap_or_else(|_| path.clone());
            if mounted.iter().any(|e| e.path == path || e.path == real) {
                continue;
            }
            // rmdir only: it fails on a directory with anything in it.
            if std::fs::remove_dir(&path).is_ok() {
                done.push(format!("removed {}", path.display()));
            }
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "/dev/disk3s1s1 on / (apfs, sealed, local, read-only, journaled)\n\
127.0.0.1:/ on /Users/me/.config/herdr-app/remote/pve (nfs, nodev, nosuid, nobrowse, mounted by me)\n\
127.0.0.1:/ on /Users/me/.config/herdr-app/remote/with space (nfs, nodev, nosuid, nobrowse, mounted by me)\n\
server:/share on /Users/me/.config/herdr-app/remote-other/x (nfs, nodev)\n\
server:/share on /Volumes/nas (nfs, nodev, nosuid, mounted by me)\n\
map auto_home on /System/Volumes/Data/home (autofs, automounted, nobrowse)\n\
//me@nas/x on /Users/me/.config/herdr-app/remote/smb (smbfs, nodev, nosuid)\n";

    #[test]
    fn parses_mount_lines_including_spaces_in_paths() {
        let all = parse_mounts(SAMPLE);
        assert_eq!(all.len(), 7);
        assert_eq!(all[0].fstype, "apfs");
        assert_eq!(all[2].path, PathBuf::from("/Users/me/.config/herdr-app/remote/with space"));
        assert_eq!(all[2].fstype, "nfs");
        assert_eq!(all[1].from, "127.0.0.1:/");
    }

    #[test]
    fn only_nfs_mounts_below_our_directory_are_ours() {
        let all = parse_mounts(SAMPLE);
        let base = Path::new("/Users/me/.config/herdr-app/remote");
        let mine: Vec<&Path> = ours(&all, base).iter().map(|e| e.path.as_path()).collect();
        assert_eq!(mine, vec![Path::new("/Users/me/.config/herdr-app/remote/pve"), Path::new("/Users/me/.config/herdr-app/remote/with space")]);
        // A sibling that only shares the prefix, other file systems, and the base itself are not ours.
        assert!(ours(&all, Path::new("/Volumes")).iter().all(|e| e.path.starts_with("/Volumes")));
        assert!(ours(&parse_mounts("127.0.0.1:/ on /a/remote (nfs)\n"), Path::new("/a/remote")).is_empty());
    }

    #[test]
    fn mount_options_hide_the_mount_and_use_a_unix_socket() {
        let o = options("/h/remote/.state/ab.sock");
        for want in ["vers=3", "proto=ticotsord", "port=/h/remote/.state/ab.sock", "mountport=/h/remote/.state/ab.sock", "nobrowse", "nolocks", "soft"] {
            assert!(o.split(',').any(|x| x == want), "{o} lacks {want}");
        }
        assert!(!o.contains("tcp") && !o.contains("127.0.0.1"));
        assert_eq!(spec("/h/s.sock"), "</h/s.sock>:/");
        assert!(NFS_TIMEO_TENTHS as u64 > super::super::supervisor::WAIT.as_secs() * 10);
    }

    #[test]
    fn socket_paths_must_fit_and_survive_the_option_syntax() {
        assert!(socket_path_fits(Path::new("/Users/me/Library/Application Support/herdr-app/remote/.state/dc85a9c0a807.sock")));
        assert!(!socket_path_fits(Path::new(&format!("/{}/s.sock", "x".repeat(100)))));
        assert!(!socket_path_fits(Path::new("/a,b/s.sock")));
        assert!(!socket_path_fits(Path::new("/a:b/s.sock")));
        assert!(!socket_path_fits(Path::new("/a <b>/s.sock")));
        assert!(!socket_path_fits(Path::new("/a on b/s.sock")));
        let base = Path::new("/b/remote");
        assert_eq!(socket_path(base, "dc85a9c0a807feae6cc99c23924f7ab1").unwrap(), base.join(".state/dc85a9c0a807.sock"));
        // Too long next to the state files: a private directory in the temporary files instead.
        let long = PathBuf::from(format!("/{}", "x".repeat(90))).join("remote");
        let far = socket_path(&long, "dc85a9c0a807feae6cc99c23924f7ab1").unwrap();
        assert!(far.starts_with(std::env::temp_dir()) && socket_path_fits(&far), "{far:?}");
    }

    #[test]
    fn machine_directories_are_plain_names_below_base() {
        let base = Path::new("/b/remote");
        assert_eq!(dir_for(base, "pve"), base.join("pve"));
        assert_eq!(dir_for(base, "../etc"), base.join("m.._etc"));
        assert_eq!(dir_for(base, "a b/c"), base.join("a_b_c"));
        assert_eq!(dir_for(base, ""), base.join("m"));
        assert!(dir_for(base, "..").starts_with(base));
    }

    #[test]
    fn stale_cleanup_removes_empty_directories_and_spares_others() {
        let base = std::env::temp_dir().join(format!("herdr-mount-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("gone")).unwrap();
        std::fs::create_dir_all(base.join("full")).unwrap();
        std::fs::write(base.join("full").join("keep.txt"), b"x").unwrap();
        std::fs::create_dir_all(base.join(".state")).unwrap();
        std::fs::create_dir_all(base.join("owned")).unwrap();
        let did = clean_stale(&base, &[base.join("owned")]);
        assert!(!base.join("gone").exists(), "{did:?}");
        assert!(base.join("full/keep.txt").exists());
        assert!(base.join(".state").exists());
        assert!(base.join("owned").exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
