// HERDR: callers can be refused before and during RPC handling.
//! A `Guard` decides which peers may connect and which calls they may make.
//!
//! Upstream has no such hook: anything that can reach the listener may speak NFS.
//! The unix socket listener asks the guard about every connection before it reads
//! a byte, and the RPC layer asks it about every call.

/// Who is on the other end of a unix socket (from the kernel, not from the client).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerCred {
    pub uid: u32,
    /// `None` when the platform cannot tell. The macOS NFS client (kernel) reports 0.
    pub pid: Option<i32>,
}

pub trait Guard: Send + Sync + 'static {
    /// Called once per accepted connection, before anything is read. `false` closes it.
    fn accept(&self, peer: &PeerCred) -> bool;

    /// Called for every RPC call other than the NULL procedures. `uid` is the AUTH_SYS uid
    /// of the call, `None` for other flavors. `false` answers with AUTH_ERROR.
    fn allow_call(&self, program: u32, procedure: u32, uid: Option<u32>) -> bool;

    /// Called for MOUNT MNT with the requested directory. `false` answers MNT3ERR_ACCES.
    fn allow_mount(&self, path: &[u8]) -> bool;
}
