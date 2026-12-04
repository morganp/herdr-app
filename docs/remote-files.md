# Remote files (design)

Status: first step (lifecycle and reconnect). Cargo feature `remote-files`,
macOS only, off by default, like `browser`.

Goal: files on a saved machine (`hc machine ls`) are reachable by native macOS
apps as ordinary paths, with no visible mount and no whole-file copies, so a
multi-GB binary can be opened and edited in place. Only the bytes an app
touches cross the network.

## How it works

```
native app -> private NFS mount (127.0.0.1) -> NFSv3 server in herdr-app
           -> supervisor -> SFTP over `ssh <target> -s sftp` -> the machine
```

- The app hosts an NFSv3 server (crate `nfsserve`) on `127.0.0.1`, an
  ephemeral port. Its backing store is SFTP spoken over the stdio of the
  system `ssh`, so ssh config, keys, agent and ControlMaster are reused
  (`russh-sftp` `RawSftpSession` is only the protocol codec).
- `mount_nfs` runs as the normal user (no root) with `nobrowse`, so the mount
  is absent from Finder and `/Volumes`. The mount point is
  `$HERDR_APP_HOME/remote/<machine>/`, inside a `0700` directory.
- The export is the remote `/`. `remote.path` maps a remote path to the same
  path below the mount point.

## Modules (`src/remote_fs/`)

| File | Role |
|---|---|
| `mod.rs` | `RemoteFiles`: the manager the commands call (mount, path, status, unmount, shutdown, stale cleanup). Owns the tokio runtime. |
| `state.rs` | Pure state machine: Disconnected, Connecting, Connected, Failed. |
| `backoff.rs` | Pure exponential backoff with cap and jitter. |
| `backend.rs` | `Backend` (path based filesystem operations), `Connector`, `FsError`. |
| `supervisor.rs` | Owns the connection of one machine, reconnects, makes operations wait. |
| `inodes.rs` | Persistent ids and NFS file handles. |
| `nfs.rs` | `NFSFileSystem` implemented on a `Supervisor`. |
| `sftp.rs` | The real `Backend` and `Connector` (ssh child plus SFTP session). |
| `mount.rs` | `mount_nfs`, `umount`, parsing `mount` output, stale cleanup. |

`src/remote_files_cmd.rs` is the only glue to the rest of the app: machine
lookup (`hc machine ls`), the four commands, and the quit hook. `remote_fs`
does not use any other app module, so tests and the integration check can
include it alone.

## Threading

The app has no async runtime (std threads and GPUI executors). `remote_fs`
owns one lazily created multi-thread tokio runtime (2 workers, threads named
`herdr-remote-fs`), created at the first `remote.mount`, never at app start.
Commands call a blocking facade that waits on the runtime with a timeout. Calls
on the control socket (`herdr-app do`) are answered on the socket's own thread
and wait up to 4 s; calls from the window thread (keys, mods) wait 1 s, so a slow
first connection never freezes painting for long. A mount that takes longer keeps
going in the background and the command reports `connecting`; calling it again
returns the result. Filesystem work itself always runs on the runtime.

## Connection supervisor (one per machine)

States:

```
Disconnected --start--> Connecting --ok--> Connected
     ^                      |                 |
     |                      +--error--> Failed -+--(backoff elapsed)--> Connecting
     +------------------ link lost ------------+
```

- `Connected` to link lost (ssh child exited, an SFTP request timed out or got
  a transport error, keepalive failed) goes to `Disconnected`, then
  `Connecting` after the backoff. A failed connect is `Failed`, retried after
  the backoff. Backoff: 0.5 s doubling to 30 s, +-25 % jitter; the attempt
  count resets once a connection stayed up for 30 s.
- Dead link detection: ssh `ServerAliveInterval=5`, `ServerAliveCountMax=3`,
  `ConnectTimeout=10`, `BatchMode=yes`; an SFTP request timeout of 15 s; an
  SFTP keepalive (`realpath .`) every 10 s that must answer within 10 s.
- A waiting operation also rings the supervisor every second, which cuts a long
  backoff short (attempts are never closer than 1 s), so recovery after an outage
  takes about a second, not the backoff.
- Operations wait. `Supervisor::run` takes the operation and whether it is
  idempotent. With no live connection it waits up to `WAIT` (30 s) for one,
  then fails with EIO. If the link breaks during the operation:
  - idempotent (reads, stat, readdir, readlink, write at an offset, setattr):
    run again on the next connection within the same bound;
  - not idempotent (create, mkdir, remove, rename, symlink): EIO, because the
    outcome is unknown. The caller sees a clear error and can check.
- Open-file state survives because NFS is stateless: the server keeps no
  per-open state that matters. SFTP handles are a per-connection cache keyed
  by path and are reopened on demand after a reconnect.

## Handles that survive reconnect and restart

- File id = 64-bit FNV-1a of `machine id + "\0" + remote path` (never 0 or 1;
  1 is the root).
- NFS file handle = `"HRF1"`, hash of the machine id (the export), file id.
  No server start time, unlike the library default, so a restarted server
  accepts the handles of the old one.
- The id to path table is appended to
  `$HERDR_APP_HOME/remote/.state/<machine id>.ids` (`id<TAB>path`) the first
  time an id is seen and loaded at start. A rename re-points the old id to the
  new path, so an open file keeps working. A handle whose path is gone is
  `STALE` (`NOENT` for names).
- SFTP v3 has no remote `dev:ino`, so the path is the identity. A file
  replaced under the same path looks like the same file; attribute changes
  reach the NFS client through its attribute cache.

## Mount manager

- Lazy: nothing happens at app start except cleaning stale mounts (below).
- `remote.mount`: resolve the machine, start the supervisor, wait for the
  first connection (so an unreachable machine fails with ssh's message, not a
  hung mount), bind `127.0.0.1:0`, create the mount point, run
  `/sbin/mount_nfs -o vers=3,tcp,port=P,mountport=P,nolocks,nobrowse,noresvport,soft,timeo=...,retrans=... 127.0.0.1:/ <dir>`.
- Unmount on `remote.unmount`, on machine removal (`hc machine rm`, noticed
  when the machine is gone from `hc machine ls` during any remote command or
  status), and on quit: `umount`, then `umount -f` (only for our own paths),
  then remove the directory (`rmdir`, never recursive).
- Stale mounts after a crash: at app start list `/sbin/mount`, keep entries
  of type `nfs` whose mount point is below our `remote/` directory, `umount`,
  then `umount -f`, then `rmdir`. Any other mount is ignored. The same check
  runs before a mount when the target directory is already mounted by nobody
  we own.
- Server dies while mounted: the listener task is watched. If it ends it is
  restarted on the same port (rebind retried for a few seconds). Handles stay
  valid, so the mount continues. If the port cannot be rebound the mount is
  force unmounted and mounted again on a new port.
- Every external command (`mount_nfs`, `umount`) has a timeout.

## Security

- Bound to `127.0.0.1` only, on an ephemeral port. `remote/` is `0700`, so other
  users cannot reach the mount through the filesystem.
- NFSv3 AUTH_SYS has no authentication, and `nfsserve` exposes neither the
  peer's uid nor an accept hook. A local process that finds the port can talk
  NFS to the server and act with the identity of the ssh login. Not solved
  here. Options for later: a patched `nfsserve` that checks the AUTH_SYS uid
  and the peer's socket owner, or an authenticating local proxy.
- ssh runs with `BatchMode=yes`: no prompts, so a key or agent must work.

## Failure modes

| Failure | Behavior |
|---|---|
| Network drop shorter than 30 s | Operations wait, then proceed. |
| Drop longer than 30 s | The server answers EIO after 30 s. The macOS NFS client asks again, so an application usually only sees a long wait; after about 70 s it gives up with ETIMEDOUT (errno 60), measured, not EIO. The next operation waits again and recovers once the link is back. |
| ssh child killed | Detected at once (child exit), reconnect with backoff. |
| Half-open link | ssh keepalive, request timeout or SFTP keepalive marks it lost within about 15 to 30 s. |
| Write interrupted | Re-sent at the same offset (idempotent). |
| create/rename/remove interrupted | EIO (unknown outcome). |
| herdr-app killed | Mount left hung; the next start unmounts and removes it. |
| NFS client gives up first | `soft` mount: `timeo=400,retrans=3,dumbtimer`. With a lower `retrans` the client gave up after 13 to 16 s, before the server's bound. |
| Machine removed | Unmounted; operations after that fail. |

## Durability and caching

Writes are acknowledged to the NFS client after the SFTP write returned (the
`nfsserve` crate replies FILE_SYNC and has no COMMIT), so data is in the remote
machine's page cache, not fsynced to its disk. The server keeps attributes for
1 s and a directory listing for 2 s; SFTP handles are cached per path and
reopened after 5 s idle (so a file replaced on the machine is not read through
the old inode for long).

## Not in this step

UI, `open` integration, Quick Look, caching policy tuning, locking, extended
attributes, hard links, remote change notifications. See the end of the
report in `todo.md`.
