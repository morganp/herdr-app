# Remote files (design)

Status: lifecycle, reconnect, mount health, rename and symlink correctness. Cargo feature `remote-files`,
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
| `health.rs` | Mount health: the probe child, the decision table, recovery steps, anti-flap. |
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

## Rename, replace and symlinks

Measured on OpenSSH 10.0p2 (the test machine). The version reply of its sftp-server lists
`posix-rename@openssh.com` (1), `statvfs`, `fstatvfs`, `hardlink`, `fsync`, `lsetstat`, `limits`,
`expand-path`, `copy-data` and others.

- **Overwrite rename.** SFTP v3 `rename` fails when the target exists, so a safe save (write a
  temp file, rename it over the original) needs `posix-rename@openssh.com`, which is `rename(2)`:
  atomic, replaces the target. It is used when the version reply lists it. Without it
  (a server that is not OpenSSH) a rename onto an existing name is refused with `EEXIST`: it is
  never done as delete then rename, because that has a window in which the file does not exist
  and a crash there loses it. A rename to a free name still works there.
- **NFS rename rules.** A refused rename is looked at afterwards and gets the POSIX errno:
  file over directory `EISDIR`, directory over file `ENOTDIR`, directory over a non-empty
  directory `ENOTEMPTY`, a directory into itself `EINVAL`, a missing source `ENOENT`. A directory over an empty directory and a
  file over a file succeed; renaming onto itself succeeds and changes nothing; across directories works.
- **Ids.** The moved file keeps its id and handle (they now name the new path). The replaced
  target's id is ended (a line with an empty path in the `.ids` table, never handed out again):
  its handle is `STALE`, never the new file's bytes. An application that holds the replaced file open
  keeps reading its own cached pages and its writes are lost silently; a fresh read of that handle
  gets `ESTALE`. POSIX would keep the old inode alive; SFTP cannot (the path is the identity).
  The NFS client does no "silly rename" (no `.nfsXXXX` files appear).
- **`renamex_np` and friends.** `RENAME_EXCL` onto an existing name gives `EEXIST` (the client
  checks); `RENAME_EXCL` to a free name, `RENAME_SWAP` and `exchangedata` give `ENOTSUP`: the NFS client does not
  forward them (NFSv3 has no such procedure). `NSFileManager.replaceItemAt` (what NSDocument and
  FSReplaceObject use) works through a temp directory on the volume or beside the file; given a
  replacement on another volume it fails with `EXDEV` (the same as for any volume).
- **Symlinks.** OpenSSH's sftp-server reads the symlink request as (target, link path), the reverse of the
  draft. Checked against the real server: sending (link path, target) made it create a link
  named after the target in the server's home directory. The backend sends the OpenSSH order.
  Relative, absolute, dangling, to-directory and looping links, `readlink`, `lstat` (type
  `NF3LNK`, size is the length of the text) against `stat`, and removing a link (never the
  target) pass. **The NFS client follows links on the Mac:** a relative link works as on the
  machine; an absolute link such as `/home/me/x` resolves on the Mac's own `/home/me/x`
  (so it dangles) and not on the machine. That is expected; the link text is stored unchanged.
- **AppleDouble.** On a filesystem without extended attributes the macOS kernel stores them,
  including the `com.apple.provenance` mark it adds to files made by most processes, as a `._name`
  file next to the file: every new file left a 4 KiB `._` file on the machine. Creating a name that
  starts with `._` is refused with `NOTSUPP` (existing `._` files can be read, moved and removed),
  so setting an extended attribute fails (`xattr -w` gives `EPERM`) and nothing is left behind.
  Extended attributes (tags, quarantine) are not kept on remote files. `mount_nfs` has no option for this
  (`nouserxattr` is accepted and ignored).

`scripts/remote_fs_saves.py` runs eleven patterns on a live mount and checks the machine's
bytes and directory afterwards over ssh: symlinks (relative, absolute, dangling, to-directory, loop, lstat vs stat, unlink), vim (swap,
backup rename, backupcopy=yes), NSDocument and `NSFileManager.replaceItemAt` (both temp locations),
`mv -f` and the directory type rules, `cp -X`, git (O_EXCL lock, rename over the index, 0444 objects),
a rename with other fds open (also over a file whose fd is open), 50 rapid safe saves (no stale reads;
latency per save, write + fsync + rename over: median 59 ms, p95 143 ms, max 155 ms), a directory
rename with open files below it, a 1 GiB sparse file renamed over another, away and back (57 ms and
48 ms; size, both markers and sparse disk use unchanged; +3 KB on the wire, 0 payload bytes), and
Quick Look thumbnails (`qlmanage -t`) of a PDF and a text file through the mount. All 11 pass.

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

## Mount health

A mount can hang while our process is alive (the kernel's NFS client wedged, a stuck socket, a
deadlocked server task). The supervisor only notices a dead link, so each mounted machine has a
health loop (`health.rs`), started when the mount is made and ended with it. Nothing runs for a
machine that is not mounted.

### What is probed

- **The mount, from outside.** Every 12 s (`PROBE_EVERY`; 3 s while something looks wrong,
  `SUSPECT_EVERY`; 30 s when failed) a child `/usr/bin/stat -f %i <mount>/.herdr-health-<pid>-<n>`
  runs on a name that never exists. A new name each time, so the kernel client has to ask the
  server (a name it has seen is answered from its cache). The server answers "no such file" for
  that prefix at once, without the machine, so the probe exercises the kernel client, the socket
  and the NFS layer, and costs about 13 ms and one child process. ENOENT is the healthy answer;
  a timeout or any other error (stale handle, EIO) is bad.
- **The server, directly.** The supervisor state, and a getattr of the root through the code the
  NFS layer uses (`RemoteNfs::self_check`: no kernel, no attribute cache, bounded by 5 s).
- **Never from a thread of ours.** Touching a hung NFS mount blocks in uninterruptible I/O, so the
  app never calls a filesystem API on the mount path. The probe child gets 3 s (`PROBE_TIMEOUT`),
  then SIGKILL, then 1.5 s to go away. A child that does not is kept and reaped later; with 3
  of them (`MAX_STUCK_CHILDREN`) no new one is started, so they cannot pile up. Measured on macOS 27
  against a wedged mount: SIGKILL always worked at once (soft mount), 0 stuck children in every run.

### Decision table

| Server | Mount probe | Health | Action |
|---|---|---|---|
| supervisor reconnecting | anything | degraded, "connecting" | none; never counted towards a wedge |
| connected, self check fails | anything | degraded, "server not answering" | none; the supervisor owns it |
| healthy | ok | ok | none; counters reset |
| healthy | bad, fewer than 3 in a row (`WEDGED_AFTER`) | degraded | none (hysteresis) |
| healthy | 3 bad in a row | recovering | step 1: restart the listener |
| healthy | 2 more bad (`CONFIRM_AFTER_ACTION`) | recovering | step 2: `unmount(MNT_FORCE)` of our private path and a new mount with a fresh armed MOUNT |
| healthy | 2 more bad | failed | none; left alone for 120 s (`FAILED_BACKOFF`), then the steps start over |

Step 1 binds the listener again on the same socket and ends every connection of the old one
(vendor patch N2), so the kernel client reconnects; handles stay valid. Step 2 goes through the
mount command's lock, so it cannot overlap a user's mount or unmount. It touches only our own
`<home>/remote/<machine>` path, never any other mount. A failed remount leaves the machine
unmounted and `failed` with the reason; the next `remote.mount` or `remote.path` makes a fresh one.

Anti-flap: bad probes are counted only while the server is healthy, one good probe clears the count,
and there are at most 4 recovery steps per 10 minutes (`MAX_RECOVERIES`, `WINDOW`); a mount that
wedges again and again ends up `failed` with "too many recoveries" instead of flapping. An ok probe
clears `failed` at once.

`umount -f` is not used for step 2: `/sbin/umount` stats the mount point first, which blocks on the very
mount that hangs (it passed 20 s in a test); the `unmount(2)` call with `MNT_FORCE` took under a
second on a wedged mount. It runs on a thread that is abandoned after 20 s.

### In `remote.status`

`health` is `ok`, `degraded`, `recovering`, `failed`, or null when not mounted. `health_detail`:
`reason`, `server` (healthy, reconnecting, unhealthy), `last_probe` (`ago_ms`, `result`),
`last_latency_ms`, `last_action` (`action`, `result`: "done, waiting to see if it helped",
"recovered", "failed: ...", `ago_ms`), `recoveries` (steps taken since the mount), `probes`,
`bad_probes`, `probe_lookups_served` (probe lookups the server answered: proof that the probe
reached it), `probe_children_killed`, `probe_children_stuck`.

### Measured (`scripts/remote_fs_health.py`, live mount on the test machine)

The wedge is injected in the holder process (`RemoteFiles::inject_wedge`: every call from the kernel
stalls, as for a stuck server task); a `cat` of a file the Mac has not looked up is issued while it is wedged.
Times are from the injection, one run each, probes every 12 s:

| Scenario | First bad probe seen | Step 1 (restart listener) | Step 2 (force unmount, remount) | Healthy again | The blocked read |
|---|---|---|---|---|---|
| stall until the listener restarts | 11.9 s | 26 s | not needed | 28.2 s | finished at 28.2 s, exit 0 |
| stall survives a restart | 10.1 s | 24 s (did not help) | about 38 s | 40.6 s | finished at 40.6 s, exit 0 |
| ssh child killed over and over for 8 s | none | none | none | state `connected` again after 11.6 s (5 connections) | not wedged |

Detection to first action is about 24 s (12 s probe interval, then three bad probes 6 s apart
because each takes the 3 s timeout plus the 3 s wait); a read that started during the wedge
simply waits and completes once the step is done. Recovery is about 2 s per step. A fresh read
after recovery takes 13 ms. 3, 5 and 5 probe children were killed in the runs; every SIGKILL took effect at once, none stayed behind
(`probe_children_stuck` 0, no `stat` left in `ps`). A probe costs about 13 ms, once per 12 s. A reconnect
does not touch the mount probe: the probe is answered by our own server, so health stays `ok` unless a probe
lands in the outage, when it is `degraded` with "connecting" and no step runs (unit-tested; the live
run saw no probe in the window).
Running two wedge scenarios on one mount within 10 minutes exercises the anti-flap limit: the
second one was refused further steps and the machine went to `failed` ("too many recoveries").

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
| Mount hangs, server alive | Found by the health probe, recovered in two steps (see Mount health). |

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
