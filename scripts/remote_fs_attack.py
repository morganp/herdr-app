#!/usr/bin/env python3
"""Adversarial check for remote files: talks raw ONC RPC to the NFS server of a live mount as a
plain user-space process, the way another local process would. Every step must be refused
(or the connection closed) on a protected server. See docs/remote-files.md, "Threat model".

  scripts/remote_fs_attack.py (--port N | --unix PATH) --machine-id ID [--root /tmp/herdr-test]
                              [--file big.bin] [--remount DIR]

Touches only <root>/<file> on the machine (default /tmp/herdr-test/big.bin): it reads from it and
writes 17 bytes at offset 900000000. Exit status 0 means every attack was refused, 1 means at
least one succeeded.
"""
import argparse
import os
import socket
import struct
import subprocess
import sys

NFS, MOUNT = 100003, 100005
MARK = b"ATTACK_WRITE_TEST"[:17]
OFFSET = 900_000_000


def fnv(parts):
    """The old (guessable) file id hash, kept here to show why it had to go."""
    h = 0xCBF29CE484222325
    for part in parts:
        for b in part:
            h = ((h ^ b) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
        h = ((h ^ 0xFF) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def old_handle(machine_id, file_id):
    export = fnv([b"export", machine_id.encode()])
    return b"HRF1" + struct.pack("<QQ", export, file_id)


def opaque(b):
    return struct.pack(">I", len(b)) + b + b"\0" * (-len(b) % 4)


class Closed(Exception):
    pass


class Rpc:
    def __init__(self, args):
        if args.unix:
            self.s = socket.socket(socket.AF_UNIX)
            self.s.connect(args.unix)
        else:
            self.s = socket.create_connection(("127.0.0.1", args.port))
        self.s.settimeout(5)
        self.xid = 0x41540000

    def read(self, n):
        buf = b""
        while len(buf) < n:
            try:
                chunk = self.s.recv(n - len(buf))
            except (ConnectionResetError, socket.timeout):
                raise Closed()
            if not chunk:
                raise Closed()
            buf += chunk
        return buf

    def call(self, prog, vers, proc, body=b"", uid=None):
        self.xid += 1
        uid = os.getuid() if uid is None else uid
        cred = struct.pack(">I", 0) + opaque(b"attacker") + struct.pack(">III", uid, 20, 0)
        msg = struct.pack(">IIIIII", self.xid, 0, 2, prog, vers, proc) + struct.pack(">I", 1) + opaque(cred) + struct.pack(">II", 0, 0) + body
        try:
            self.s.sendall(struct.pack(">I", 0x80000000 | len(msg)) + msg)
            hdr = self.read(4)
            data = self.read(struct.unpack(">I", hdr)[0] & 0x7FFFFFFF)
        except (BrokenPipeError, ConnectionResetError):
            raise Closed()
        _xid, _mtype, rstat = struct.unpack(">III", data[:12])
        if rstat != 0:
            return ("rpc-denied", data[12:])
        vlen = struct.unpack(">I", data[16:20])[0]
        off = 20 + vlen + (-vlen % 4)
        astat = struct.unpack(">I", data[off:off + 4])[0]
        if astat != 0:
            return ("rpc-accept-error-%d" % astat, b"")
        return ("ok", data[off + 4:])


def status(res):
    kind, body = res
    if kind != "ok":
        return kind, None
    return "ok", struct.unpack(">I", body[:4])[0]


results = []


def attempt(label, fn):
    """fn returns True when the attack got through."""
    try:
        got_through, detail = fn()
    except Closed:
        got_through, detail = False, "connection closed by the server"
    except (ConnectionRefusedError, FileNotFoundError, PermissionError) as e:
        got_through, detail = False, "cannot connect: %s" % e
    results.append(got_through)
    print("%-62s %s (%s)" % (label, "SUCCEEDED" if got_through else "refused", detail))


def main():
    ap = argparse.ArgumentParser()
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--port", type=int)
    g.add_argument("--unix")
    ap.add_argument("--machine-id", required=True)
    ap.add_argument("--root", default="/tmp/herdr-test")
    ap.add_argument("--file", default="big.bin")
    ap.add_argument("--remount", help="also try to mount the server again onto this directory with mount_nfs")
    args = ap.parse_args()
    assert args.root.startswith("/tmp/herdr-test"), "refusing to touch anything but the test directory"

    # 1. MOUNT: ask for the root handle.
    root = {}

    def mnt():
        res = Rpc(args).call(MOUNT, 3, 1, opaque(b"/"))
        if res[0] != "ok":
            return False, res[0]
        stat = struct.unpack(">I", res[1][:4])[0]
        if stat != 0:
            return False, "MNT3 status %d" % stat
        n = struct.unpack(">I", res[1][4:8])[0]
        root["fh"] = res[1][8:8 + n]
        return True, "root handle %s" % root["fh"].hex()

    attempt("MOUNT / (get the root handle)", mnt)

    rpc = Rpc(args)

    def nfs(label, proc, body, fh_label):
        def run():
            res = rpc.call(NFS, 3, proc, body)
            k, st = status(res)
            return (k == "ok" and st == 0), ("nfsstat %s" % st if st is not None else k)
        attempt("%s with %s" % (label, fh_label), run)

    attempt("NFS NULL", lambda: ((lambda r: (r[0] == "ok", r[0]))(Rpc(args).call(NFS, 3, 0))))

    old_root = old_handle(args.machine_id, 1)
    path = args.root.rstrip("/") + "/" + args.file
    old_file = old_handle(args.machine_id, fnv([args.machine_id.encode(), path.encode()]))
    handles = []
    if "fh" in root:
        handles.append(("the MOUNTed root handle", root["fh"], None))
    handles.append(("a guessed root handle (old scheme)", old_root, None))
    for label, fh, _ in handles:
        nfs("GETATTR", 1, opaque(fh), label)
        nfs("READDIR", 16, opaque(fh) + struct.pack(">Q", 0) + b"\0" * 8 + struct.pack(">I", 4096), label)
        nfs("LOOKUP " + args.file, 3, opaque(fh) + opaque(args.file.encode()), label)
    nfs("GETATTR on the test file", 1, opaque(old_file), "a guessed file handle (old scheme)")
    nfs("READ 4096 B at 512 MiB", 6, opaque(old_file) + struct.pack(">QI", 512 * 1024 * 1024, 4096), "a guessed file handle (old scheme)")
    nfs("WRITE 17 B at %d" % OFFSET, 7, opaque(old_file) + struct.pack(">QII", OFFSET, 17, 2) + opaque(MARK), "a guessed file handle (old scheme)")

    if args.remount:
        def remount():
            if args.unix:
                spec = "<%s>:/" % args.unix
                opts = "vers=3,proto=ticotsord,port=%s,mountport=%s,nolocks,nobrowse,soft,retrycnt=1" % (args.unix, args.unix)
            else:
                spec = "127.0.0.1:/"
                opts = "vers=3,tcp,port=%d,mountport=%d,nolocks,nobrowse,noresvport,soft,retrycnt=1" % (args.port, args.port)
            r = subprocess.run(["/sbin/mount_nfs", "-o", opts, spec, args.remount], capture_output=True, text=True, timeout=60)
            if r.returncode == 0:
                subprocess.run(["/sbin/umount", args.remount])
                return True, "a second mount_nfs onto %s worked" % args.remount
            return False, r.stderr.strip().splitlines()[-1] if r.stderr.strip() else "mount_nfs rc=%d" % r.returncode
        attempt("second mount_nfs of the same server", remount)

    n_ok = sum(results)
    print("\n%d of %d attacks succeeded" % (n_ok, len(results)))
    sys.exit(1 if n_ok else 0)


if __name__ == "__main__":
    main()
