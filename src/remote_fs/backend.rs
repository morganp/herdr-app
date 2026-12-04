//! What the NFS server needs from a machine's filesystem, independent of SFTP.
//! The supervisor hands out the live `Backend`; tests use an in-memory one.

use async_trait::async_trait;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Why an operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FsError {
    /// The link to the machine is broken (ssh gone, timeout, transport error).
    /// The operation's outcome is unknown. The supervisor reconnects.
    Link(String),
    /// The machine answered with an error.
    Errno(Errno),
}

/// Not every variant is raised by the SFTP backend (it cannot tell them apart); the in-memory one does.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Errno {
    NoEnt,
    Access,
    Exist,
    NotEmpty,
    NotDir,
    IsDir,
    Inval,
    NoSys,
    Io,
    Stale,
}

pub type Res<T> = Result<T, FsError>;

impl FsError {
    pub fn io() -> FsError {
        FsError::Errno(Errno::Io)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attr {
    pub kind: Kind,
    pub size: u64,
    pub mode: u32,
    pub atime: u32,
    pub mtime: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetAttr {
    pub size: Option<u64>,
    pub mode: Option<u32>,
    pub atime: Option<u32>,
    pub mtime: Option<u32>,
}

/// Path based operations on one machine's files. Paths are absolute remote
/// paths below the export root; implementations keep their own per-connection
/// state (open SFTP handles) and lose it with the connection.
#[async_trait]
pub trait Backend: Send + Sync {
    /// Attributes of the path itself (a symlink is not followed).
    async fn lstat(&self, path: &str) -> Res<Attr>;
    async fn setattr(&self, path: &str, set: SetAttr) -> Res<()>;
    /// Up to `count` bytes at `offset`; the flag is true when the end of the file was reached.
    async fn read(&self, path: &str, offset: u64, count: u32) -> Res<(Vec<u8>, bool)>;
    /// Writes at an offset, so a repeat of the same call leaves the same file.
    async fn write(&self, path: &str, offset: u64, data: &[u8]) -> Res<()>;
    /// Creates a regular file. `exclusive` fails with `Exist` when there is one; otherwise it is emptied.
    async fn create(&self, path: &str, mode: u32, exclusive: bool) -> Res<()>;
    async fn mkdir(&self, path: &str, mode: u32) -> Res<()>;
    /// Removes a file, symlink or empty directory.
    async fn remove(&self, path: &str) -> Res<()>;
    /// Renames, replacing an existing target (POSIX rename).
    async fn rename(&self, from: &str, to: &str) -> Res<()>;
    async fn readdir(&self, path: &str) -> Res<Vec<(String, Attr)>>;
    async fn symlink(&self, path: &str, target: &str) -> Res<()>;
    async fn readlink(&self, path: &str) -> Res<String>;
}

/// One established connection.
pub struct Connection {
    pub backend: Arc<dyn Backend>,
    /// Completes when the link is gone (the ssh child exited, a keepalive failed).
    pub lost: Pin<Box<dyn Future<Output = String> + Send>>,
    /// Ends the connection (kills the ssh child). Called once.
    pub close: Box<dyn FnOnce() + Send>,
}

/// Makes connections to one machine.
#[async_trait]
pub trait Connector: Send + Sync {
    async fn connect(&self) -> Result<Connection, String>;
}
