//! Who may talk to the NFS server, and the secret that makes file handles unguessable.
//! See docs/remote-files.md, "Threat model". The policy is plain data and functions so
//! tests can drive it with fakes.

use nfsserve::guard::{Guard, PeerCred};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const SECRET_LEN: usize = 32;
/// How long after `arm_mount` the one MOUNT is accepted. `mount_nfs` takes well under a second.
const MOUNT_WINDOW: Duration = Duration::from_secs(20);
/// The only directory a client may mount: the export's root.
const EXPORT: &[u8] = b"/";
const NFS_PROGRAM: u32 = 100003;
const MOUNT_PROGRAM: u32 = 100005;

/// Random bytes from the OS, never from a seeded generator.
pub struct Secret([u8; SECRET_LEN]);

impl Secret {
    pub fn random() -> std::io::Result<Secret> {
        let mut bytes = [0u8; SECRET_LEN];
        // SAFETY: the buffer is valid for SECRET_LEN (<= 256) bytes.
        let rc = unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Secret(bytes))
    }

    #[cfg(test)]
    pub fn from_bytes(bytes: [u8; SECRET_LEN]) -> Secret {
        Secret(bytes)
    }

    /// The secret saved at `path` (64 hex digits, mode 0600), or a new one saved there. Anything
    /// unreadable or of the wrong shape is replaced: the handles it protected then stop working,
    /// which is the safe direction.
    pub fn load_or_create(path: &Path) -> std::io::Result<Secret> {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Some(secret) = Secret::parse(text.trim())
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            return Ok(secret);
        }
        let secret = Secret::random()?;
        secret.save(path)?;
        Ok(secret)
    }

    fn parse(hex: &str) -> Option<Secret> {
        if hex.len() != SECRET_LEN * 2 || !hex.is_ascii() {
            return None;
        }
        let mut bytes = [0u8; SECRET_LEN];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Secret(bytes))
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let hex: String = self.0.iter().map(|b| format!("{b:02x}")).collect();
        let tmp = path.with_extension("key.tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        file.write_all(hex.as_bytes())?;
        drop(file);
        std::fs::rename(&tmp, path)
    }

    /// Forgets the saved secret: the next mount gets a new one.
    pub fn remove(path: &Path) {
        let _ = std::fs::remove_file(path);
    }

    /// HMAC-SHA256 of the parts (each length prefixed, so no two part lists give the same input).
    pub fn mac(&self, parts: &[&[u8]]) -> [u8; 32] {
        let mut data = Vec::new();
        for part in parts {
            data.extend_from_slice(&(part.len() as u32).to_le_bytes());
            data.extend_from_slice(part);
        }
        hmac_sha256(&self.0, &data)
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(data);
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// Equal without stopping at the first difference.
pub fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The server's policy, shared by the listener (per connection) and the RPC layer (per call).
pub struct Access {
    uid: u32,
    window: Duration,
    armed: Mutex<Option<Instant>>,
}

impl Access {
    pub fn new(uid: u32) -> Access {
        Access { uid, window: MOUNT_WINDOW, armed: Mutex::new(None) }
    }

    /// Allows exactly one MOUNT of the export, for a short while. Call right before `mount_nfs`.
    pub fn arm_mount(&self) {
        *self.armed.lock().unwrap() = Some(Instant::now() + self.window);
    }

    /// Call when the mount command has returned, whatever it said.
    pub fn disarm_mount(&self) {
        *self.armed.lock().unwrap() = None;
    }

    #[cfg(test)]
    pub fn mount_armed(&self) -> bool {
        self.armed.lock().unwrap().is_some_and(|until| Instant::now() < until)
    }

    /// The macOS NFS client lives in the kernel: its connections report pid 0 and uid 0. A
    /// process (any user, this one included) that connects itself has its own pid.
    pub fn is_kernel_client(peer: &PeerCred) -> bool {
        peer.pid == Some(0) && peer.uid == 0
    }

    /// The uid of the process doing a file operation, as the kernel client sends it. Ours, and
    /// root (which can reach everything of ours anyway and keeps `sudo ls` and system daemons working).
    pub fn uid_allowed(&self, uid: Option<u32>) -> bool {
        matches!(uid, Some(u) if u == self.uid || u == 0)
    }
}

impl Guard for Access {
    fn accept(&self, peer: &PeerCred) -> bool {
        Access::is_kernel_client(peer)
    }

    fn allow_call(&self, program: u32, _procedure: u32, uid: Option<u32>) -> bool {
        match program {
            // The mount protocol: only the path is checked, in `allow_mount`.
            MOUNT_PROGRAM => true,
            NFS_PROGRAM => self.uid_allowed(uid),
            _ => false,
        }
    }

    fn allow_mount(&self, path: &[u8]) -> bool {
        // Any attempt takes the arm, a wrong path included: one try per `arm_mount`.
        let mut armed = self.armed.lock().unwrap();
        let ok = armed.is_some_and(|until| Instant::now() < until);
        *armed = None;
        ok && path == EXPORT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("herdr-access-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("m.key")
    }

    #[test]
    fn hmac_matches_the_rfc_4231_vectors() {
        let tag = hmac_sha256(&[0x0b; 20], b"Hi There");
        assert_eq!(tag.iter().map(|b| format!("{b:02x}")).collect::<String>(), "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7");
        let tag = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(tag.iter().map(|b| format!("{b:02x}")).collect::<String>(), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        // A key longer than the block is hashed first (test case 6).
        let tag = hmac_sha256(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First");
        assert_eq!(tag.iter().map(|b| format!("{b:02x}")).collect::<String>(), "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    }

    #[test]
    fn macs_depend_on_the_secret_and_on_every_part() {
        let a = Secret::from_bytes([1; 32]);
        let b = Secret::from_bytes([2; 32]);
        assert_eq!(a.mac(&[b"x", b"yz"]), a.mac(&[b"x", b"yz"]));
        assert_ne!(a.mac(&[b"x", b"yz"]), b.mac(&[b"x", b"yz"]));
        // Moving a byte between parts changes the input.
        assert_ne!(a.mac(&[b"xy", b"z"]), a.mac(&[b"x", b"yz"]));
        assert!(same_bytes(&[1, 2, 3], &[1, 2, 3]));
        assert!(!same_bytes(&[1, 2, 3], &[1, 2, 4]));
        assert!(!same_bytes(&[1, 2], &[1, 2, 3]));
    }

    #[test]
    fn random_secrets_differ() {
        assert_ne!(Secret::random().unwrap().0, Secret::random().unwrap().0);
    }

    #[test]
    fn a_secret_is_saved_private_reloaded_and_forgotten() {
        use std::os::unix::fs::PermissionsExt;
        let path = scratch("persist");
        let first = Secret::load_or_create(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let again = Secret::load_or_create(&path).unwrap();
        assert_eq!(first.0, again.0);
        Secret::remove(&path);
        assert!(!path.exists());
        let fresh = Secret::load_or_create(&path).unwrap();
        assert_ne!(first.0, fresh.0);
        // A damaged file is replaced, not trusted.
        std::fs::write(&path, "not a secret").unwrap();
        let replaced = Secret::load_or_create(&path).unwrap();
        assert_ne!(fresh.0, replaced.0);
        assert_eq!(Secret::load_or_create(&path).unwrap().0, replaced.0);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn only_the_kernel_client_may_connect() {
        let access = Access::new(501);
        assert!(access.accept(&PeerCred { uid: 0, pid: Some(0) }));
        // A process of ours, another user's process, root's process, an unknown peer.
        assert!(!access.accept(&PeerCred { uid: 501, pid: Some(4242) }));
        assert!(!access.accept(&PeerCred { uid: 502, pid: Some(4242) }));
        assert!(!access.accept(&PeerCred { uid: 0, pid: Some(4242) }));
        assert!(!access.accept(&PeerCred { uid: 0, pid: None }));
        assert!(!access.accept(&PeerCred { uid: 501, pid: Some(0) }));
    }

    #[test]
    fn calls_are_limited_to_our_uid_and_root() {
        let access = Access::new(501);
        assert!(access.allow_call(NFS_PROGRAM, 6, Some(501)));
        assert!(access.allow_call(NFS_PROGRAM, 6, Some(0)));
        assert!(!access.allow_call(NFS_PROGRAM, 6, Some(502)));
        assert!(!access.allow_call(NFS_PROGRAM, 7, None));
        // Other programs (portmap, NFS ACL, anything) are refused; the mount protocol is judged by path.
        assert!(!access.allow_call(100000, 3, Some(501)));
        assert!(access.allow_call(MOUNT_PROGRAM, 1, None));
    }

    #[test]
    fn the_export_can_be_mounted_once_and_only_when_armed() {
        let access = Access::new(501);
        assert!(!access.allow_mount(b"/"), "not armed");
        access.arm_mount();
        assert!(access.mount_armed());
        assert!(!access.allow_mount(b"/etc"), "only the export");
        // A refused path used up the arm: an attacker cannot probe first and mount after.
        assert!(!access.mount_armed());
        access.arm_mount();
        assert!(access.allow_mount(b"/"));
        assert!(!access.allow_mount(b"/"), "once");
        access.arm_mount();
        access.disarm_mount();
        assert!(!access.allow_mount(b"/"));
    }

    #[test]
    fn an_arm_expires() {
        let mut access = Access::new(501);
        access.window = Duration::from_millis(0);
        access.arm_mount();
        std::thread::sleep(Duration::from_millis(5));
        assert!(!access.allow_mount(b"/"));
    }
}
