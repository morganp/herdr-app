# Remote files (design)

Status: first step (lifecycle and reconnect). Cargo feature `remote-files`,
macOS only, off by default, like `browser`.

Goal: files on a saved machine (`hc machine ls`) are reachable by native macOS
apps as ordinary paths, with no visible mount and no whole-file copies, so a
multi-GB binary can be opened and edited in place. Only the bytes an app
touches cross the network.

## How it works

```
native app -> private NFS mount (unix socket) -> NFSv3 server in herdr-app
           -> supervisor -> SFTP over `ssh <target> -s sftp` -> the machine
```

- The app hosts an NFSv3 server (crate `nfsserve`, our copy in `vendor/nfsserve`)
  on a unix socket in the `0700` state directory. There is no TCP port. Its backing store is SFTP spoken over the stdio of the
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
| `inodes.rs` | Persistent ids and NFS file handles (a MAC under the mount's secret). |
| `access.rs` | The handle secret and the policy of the server: which peers, which uids, which MOUNT. |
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
  1 is the root). Ids are not secret and not a defence: see the threat model.
- NFS file handle = `"HRF2"`, the file id, and a 128-bit tag: the first 16 bytes
  of HMAC-SHA256 under the mount's secret over `"handle"`, the machine id and the
  id. 28 bytes of the 64 NFSv3 allows. A handle with a wrong tag, size or magic is
  `BADHANDLE`. No server start time, unlike the library default, so a restarted
  listener accepts the handles of the old one.
- The secret is 32 bytes from the OS (`getentropy`), kept in
  `$HERDR_APP_HOME/remote/.state/<machine id>.key` (mode `0600`, 64 hex digits),
  created at the first mount and reused while the file exists. It is removed on an
  explicit unmount, on machine removal, on quit, and by stale-mount cleanup, so the
  next mount has new handles. A damaged file is replaced.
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
  hung mount), bind the socket, create the mount point, arm the one MOUNT, run
  `/sbin/mount_nfs -o vers=3,proto=ticotsord,port=S,mountport=S,nolocks,nobrowse,soft,timeo=...,retrans=... '<S>:/' <dir>`
  (`S` is the socket path; the host written as `<path>` is how `mount_nfs` is told
  the server is a local socket, and the kernel then speaks both the mount and the NFS
  protocol on it). The socket is `remote/.state/<12 characters of the machine id>.sock`;
  when that path would be over 100 bytes or contain `,` `:` `<` `>` or ` on `, it is
  `$TMPDIR/herdr-rf-<uid>/<name>.sock` (a `0700` directory of ours, checked).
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
  restarted on the same socket path (a stale socket file is replaced; rebind
  retried for a few seconds). Handles stay valid and the kernel client connects to
  the path again without a new MOUNT, so the mount continues. If the socket cannot
  be bound again the server stops and the mount reports errors until it is
  unmounted.
- Every external command (`mount_nfs`, `umount`) has a timeout.

## Security

### Threat model

The server acts as our ssh identity on the machine, so anyone who can speak NFS to it
can read and write that machine's files. NFSv3 `AUTH_SYS` is unauthenticated (the client
says which uid it is), `nfsserve` offers no peer credentials, and the MOUNT protocol
hands the root handle to whoever asks. What has to be kept from it, in order:

1. Other local OS users on a shared Mac, and system daemons running as other uids.
   Must be blocked.
2. Other processes of the same user (a sandboxed or compromised app). They can already
   read `~/.ssh` and talk to the ssh agent, so full isolation is not possible; the aim is
   to be no worse than the agent and to raise the bar where it is cheap.
3. An attacker who can sniff or guess loopback ports. Ports are ephemeral but visible
   (`netstat`, `lsof`), so a port number is not a secret. Hence no TCP port at all.

### What was measured (macOS 27, Darwin 27.2)

- `mount_nfs` can mount over a unix socket: `-o proto=ticotsord,port=S,mountport=S`
  with the host written `<S>`. It works without root on a directory we own, hidden
  (`nobrowse`), and the mount survives a listener restart.
- The kernel's NFS client connects with root's rights: it connected to a socket
  whose file and directory had mode `000`. So file permissions keep other users'
  processes from connecting themselves, but not from asking the kernel to do it with
  their own `mount_nfs` of the same path (the path is public in `mount` output).
- Connections from the kernel's NFS client report peer pid 0 and uid 0 on the
  socket (`LOCAL_PEERPID`, `LOCAL_PEERCRED`, tokio `peer_cred`); a process that
  connects has its own pid and uid. On TCP the same client shows as `kernel_task:0`
  in `netstat -anv`, but a TCP peer has no credentials the server can read, so the
  unix socket was chosen instead of gating TCP by pid.

### The rule

Implemented in `src/remote_fs/access.rs` and enforced inside `vendor/nfsserve`
(`guard.rs`, `unix.rs`):

1. **Transport.** One unix socket per mount, in our `0700` directory, mode `0600`,
   never TCP. Other users' processes cannot connect to it.
2. **Accept.** Before a byte is read, the connection's peer credentials are read from
   the kernel. Only peer pid 0 and uid 0 (the kernel NFS client) is served; any other
   peer (any user, this user included, root's processes too) is closed. The cost is
   one `getsockopt` per connection (about 30 microseconds for a refused connection,
   measured), never per operation.
3. **MOUNT.** `arm_mount` is called right before our `mount_nfs`, and allows exactly one
   MOUNT, within 20 s, of exactly the export `/`. Any MOUNT attempt, right or wrong,
   uses the arm up. Everything else answers `MNT3ERR_ACCES`. So a second `mount_nfs` of
   the same socket (by this or another user) fails with "Permission denied", unless it
   wins the race during our own mount, a window of a few hundred milliseconds. It is
   armed again only by our own remount, never by a client.
4. **Handles.** A file handle needs the per-mount secret (see above). Without a handle
   from our MOUNT, a client cannot name any file, and knowing the machine id and the
   remote path (the old scheme's only inputs) gives nothing.
5. **uid.** An NFS call is served only when its `AUTH_SYS` uid is the uid of the app, or
   0. Another uid (or another credential flavor) gets an RPC `AUTH_ERROR`. The kernel
   client sends the uid of the process doing the file operation, so other users'
   processes that reach the mount are refused. Root is allowed on purpose: root can
   already read the app's memory, key file and ssh agent, and refusing it would break
   `sudo ls`, backup tools and system daemons for no gain. Other RPC programs (portmap,
   NFS ACL) are refused. NULL procedures are always answered.

### What is blocked, by test and by construction

By test (`scripts/remote_fs_attack.py`, run as an ordinary process against the live
server; `src/remote_fs/nfs.rs` tests): a plain client cannot connect (closed at accept);
with the accept check relaxed in a test, MOUNT is refused unarmed, once only, for any
other path; the root handle, a guessed old-scheme handle and a handle with a zero or
copied tag are `BADHANDLE`; another uid gets `AUTH_ERROR`; a second `mount_nfs` fails.
The MAC, the secret file (mode, reload, replacement) and the policy have unit tests with
fakes (`access.rs`, `inodes.rs`).

By construction only (it needs a second OS user, so it was not run, and no `sudo` was
used): another user's process cannot connect to the socket (`0700` directory, `0600`
socket, and the accept check closes it anyway); another user's `mount_nfs` of our
socket path gets the same refusal as our own second mount; and calls with that user's uid
are refused by the uid check.

### What remains exposed

- A process of the same user can still use what the user can use: it can read the ssh
  key and agent, `mount_nfs` of our socket path during the few hundred milliseconds of
  our own mount (a race it can win only by timing, and then it gets a handle), and it can
  read our files through the mount path itself (the `0700` directory is no barrier to the
  same uid). It cannot talk to the server directly, which is a little better than the
  agent. Not solved, not solvable without a sandbox.
- Root can do anything, as above.
- Another user's `mount_nfs` that wins the same race during our mount gets the root
  handle for its own mount point, and its file operations carry its own uid, which the
  uid check refuses; a root user could present uid 0, but root is out of scope.
- The `.ids` table is readable by the same uid (paths on the machine, not secrets).
- The ssh identity itself is as exposed as it was: `BatchMode=yes`, so a key or agent
  must work, and the server never prompts.
- Windows and Linux do not have this feature (macOS only).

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
