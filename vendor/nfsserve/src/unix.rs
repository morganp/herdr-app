// HERDR: serve NFS on a unix socket (macOS `mount_nfs -o proto=ticotsord`).
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::net::UnixListener;
use tracing::{debug, info};

use crate::context::RPCContext;
use crate::guard::{Guard, PeerCred};
use crate::tcp::process_socket;
use crate::transaction_tracker::TransactionTracker;
use crate::vfs::NFSFileSystem;

/// Like `NFSTcpListener`, on a unix domain socket, with an optional `Guard`.
pub struct NFSUnixListener<T: NFSFileSystem + Send + Sync + 'static> {
    listener: UnixListener,
    path: PathBuf,
    arcfs: Arc<T>,
    guard: Option<Arc<dyn Guard>>,
    export_name: Arc<String>,
    transaction_tracker: Arc<TransactionTracker>,
    connections: AtomicU64,
    // HERDR: the connections of this listener; dropping the listener ends them, so a restart
    // makes the kernel's client connect again instead of staying on a wedged connection.
    tasks: std::sync::Mutex<tokio::task::JoinSet<()>>,
}

impl<T: NFSFileSystem + Send + Sync + 'static> NFSUnixListener<T> {
    /// Binds `path`, replacing a stale socket file there (and only a socket file).
    pub fn bind(path: &Path, fs: T) -> io::Result<NFSUnixListener<T>> {
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if !meta.file_type().is_socket() {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, "not a socket"));
            }
            std::fs::remove_file(path)?;
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        info!("Listening on {:?}", path);
        Ok(NFSUnixListener {
            listener,
            path: path.to_path_buf(),
            arcfs: Arc::new(fs),
            guard: None,
            export_name: Arc::from("/".to_string()),
            transaction_tracker: Arc::new(TransactionTracker::new(Duration::from_secs(60))),
            connections: AtomicU64::new(0),
            tasks: std::sync::Mutex::new(tokio::task::JoinSet::new()),
        })
    }

    pub fn set_guard(&mut self, guard: Arc<dyn Guard>) {
        self.guard = Some(guard);
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loops forever handling all incoming connections.
    pub async fn handle_forever(&self) -> io::Result<()> {
        loop {
            let (socket, _) = self.listener.accept().await?;
            if let Some(guard) = &self.guard {
                let peer = match socket.peer_cred() {
                    Ok(c) => PeerCred { uid: c.uid(), pid: c.pid() },
                    Err(e) => {
                        debug!("Refusing a connection without credentials: {:?}", e);
                        continue;
                    }
                };
                if !guard.accept(&peer) {
                    debug!("Refusing a connection from {:?}", peer);
                    continue;
                }
            }
            let n = self.connections.fetch_add(1, Ordering::Relaxed);
            let context = RPCContext {
                local_port: 0,
                // Retransmission detection is per client address.
                client_addr: format!("unix:{n}"),
                auth: crate::rpc::auth_unix::default(),
                vfs: self.arcfs.clone(),
                mount_signal: None,
                export_name: self.export_name.clone(),
                transaction_tracker: self.transaction_tracker.clone(),
                guard: self.guard.clone(),
            };
            let mut tasks = self.tasks.lock().unwrap();
            while tasks.try_join_next().is_some() {}
            tasks.spawn(async move {
                let _ = process_socket(socket, context).await;
            });
        }
    }
}
