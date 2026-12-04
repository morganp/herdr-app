#!/usr/bin/env python3
"""Real-world save patterns and symlinks on a live remote-files mount, each checked over ssh.

  scripts/remote_fs_saves.py --mount DIR [--target herdr-remote] [--remote-dir /tmp/herdr-test]
                             [--status /tmp/hrf-home/status.json] [--only NAME[,NAME]]

DIR is the mount point (the remote export is --remote-dir). Everything happens below
DIR/saves, which is <remote-dir>/saves on the machine and is removed at the end. The big file
test uses <remote-dir>/big.bin (made by `remote_fs_check setup`) and puts it back.
--status is a file with `remote.status` JSON (the `hold` phase of the example writes one) to
count wire bytes. Exit status 0 when nothing failed. See docs/remote-files.md.
"""
import argparse
import ctypes
import ctypes.util
import errno
import json
import os
import shutil
import statistics
import subprocess
import sys
import time

RESULTS = []
LIBC = ctypes.CDLL(ctypes.util.find_library("c"), use_errno=True)
RENAME_SWAP, RENAME_EXCL = 2, 4


class Ctx:
    mount = ""
    target = ""
    remote_dir = ""
    status = None

    @property
    def work(self):
        return os.path.join(self.mount, "saves")

    @property
    def rwork(self):
        return self.remote_dir + "/saves"


C = Ctx()


def rsh(cmd, check=True):
    """Runs a command on the machine. Only ever used with paths below remote_dir."""
    out = subprocess.run(["ssh", "-T", "-o", "BatchMode=yes", C.target, cmd], capture_output=True, text=True, timeout=60)
    if check and out.returncode != 0:
        raise AssertionError("remote command failed: %s: %s" % (cmd, out.stderr.strip()))
    return out.stdout


def rcat(path):
    out = subprocess.run(["ssh", "-T", "-o", "BatchMode=yes", C.target, "cat '%s'" % path], capture_output=True, timeout=60)
    if out.returncode != 0:
        raise AssertionError("remote cat failed: %s" % path)
    return out.stdout


def rls(path):
    return sorted(x for x in rsh("ls -A '%s'" % path).split("\n") if x)


def report(status, name, detail=""):
    RESULTS.append((status, name, detail))
    print("%-4s %s%s" % (status, name, (": " + detail) if detail else ""), flush=True)


def check(cond, what):
    if not cond:
        raise AssertionError(what)


def write_file(path, data, sync=True, mode=0o644):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, mode)
    try:
        os.write(fd, data)
        if sync:
            os.fsync(fd)
    finally:
        os.close(fd)


def read_file(path):
    with open(path, "rb") as f:
        return f.read()


def renamex(src, dst, flags):
    r = LIBC.renamex_np(src.encode(), dst.encode(), flags)
    return 0 if r == 0 else ctypes.get_errno()


def wire():
    if not C.status:
        return None
    try:
        with open(C.status) as f:
            b = json.load(f)["machines"][0]["bytes"]
        return b["wire_rx"] + b["wire_tx"], b["read"] + b["written"]
    except Exception:
        return None


def fresh(name):
    d = os.path.join(C.work, name)
    os.makedirs(d, exist_ok=True)
    return d, C.rwork + "/" + name


# ---------------------------------------------------------------- symlinks

def t_symlinks():
    d, r = fresh("sym")
    write_file(d + "/target.txt", b"target bytes\n")
    os.mkdir(d + "/dir")
    write_file(d + "/dir/inner", b"inner\n")
    os.symlink("target.txt", d + "/rel")  # relative
    os.symlink(r + "/target.txt", d + "/abs")  # absolute, a path on the machine
    os.symlink("nowhere", d + "/dangling")
    os.symlink("dir", d + "/todir")
    os.symlink("loop2", d + "/loop1")
    os.symlink("loop1", d + "/loop2")
    # What the machine holds: the link text exactly as given (the argument order of SFTP SYMLINK).
    for name, want in [("rel", "target.txt"), ("abs", r + "/target.txt"), ("dangling", "nowhere"), ("todir", "dir")]:
        got = rsh("readlink '%s/%s'" % (r, name)).strip()
        check(got == want, "%s: machine has %r, wanted %r" % (name, got, want))
    check(rsh("test -e '%s/dangling' && echo yes || echo no" % r).strip() == "no", "dangling resolves on the machine")
    # readlink through the mount
    check(os.readlink(d + "/rel") == "target.txt", "readlink rel")
    check(os.readlink(d + "/abs") == r + "/target.txt", "readlink abs")
    check(os.readlink(d + "/dangling") == "nowhere", "readlink dangling")
    # lstat vs stat
    import stat as st
    check(st.S_ISLNK(os.lstat(d + "/rel").st_mode), "lstat rel is not S_IFLNK")
    check(st.S_ISREG(os.stat(d + "/rel").st_mode), "stat rel does not follow")
    check(os.lstat(d + "/rel").st_size == len("target.txt"), "link size is the length of its text")
    check(st.S_ISLNK(os.lstat(d + "/todir").st_mode) and st.S_ISDIR(os.stat(d + "/todir").st_mode), "link to a directory")
    check(read_file(d + "/rel") == b"target bytes\n", "reading through a relative link")
    check(os.listdir(d + "/todir") == ["inner"], "listing through a link to a directory")
    check(read_file(d + "/todir/inner") == b"inner\n", "file below a link to a directory")
    for name in ("dangling", "loop1"):
        try:
            os.stat(d + "/" + name)
            raise AssertionError("stat of %s worked" % name)
        except OSError as e:
            check(e.errno in (errno.ENOENT, errno.ELOOP), "%s: errno %s" % (name, e.errno))
    try:
        os.stat(d + "/loop1")
    except OSError as e:
        loop_errno = errno.errorcode[e.errno]
    check(st.S_ISLNK(os.lstat(d + "/loop1").st_mode), "lstat of a loop member")
    # An absolute target is resolved by the Mac, not the machine.
    try:
        read_file(d + "/abs")
        abs_note = "the absolute link resolved on the Mac (a path with that name exists here)"
    except OSError as e:
        abs_note = "an absolute target resolves on the Mac side: open -> %s (expected, see docs)" % errno.errorcode[e.errno]
    # remove: the link only, never the target
    os.unlink(d + "/rel")
    os.unlink(d + "/todir")
    check(not os.path.lexists(d + "/rel") and os.path.exists(d + "/target.txt") and os.path.isdir(d + "/dir"), "unlink followed a link")
    check("rel" not in rls(r) and "target.txt" in rls(r) and "todir" not in rls(r), "machine state after unlink: %s" % rls(r))
    # rename a link over a file: the link itself moves
    os.symlink("target.txt", d + "/l2")
    os.rename(d + "/l2", d + "/target2")
    check(rsh("readlink '%s/target2'" % r).strip() == "target.txt", "rename of a link")
    return "relative, absolute, dangling, to-directory, loop (stat -> %s), lstat vs stat, unlink; %s" % (loop_errno, abs_note)


# ---------------------------------------------------------------- save patterns

def t_vim():
    d, r = fresh("vim")
    write_file(d + "/file.txt", b"version A\n")
    # backupcopy=no style: swap file while editing, original renamed to the backup, new file written.
    write_file(d + "/.file.txt.swp", b"swap data" * 100)
    os.rename(d + "/file.txt", d + "/file.txt~")
    write_file(d + "/file.txt", b"version B\n")
    os.unlink(d + "/.file.txt.swp")
    check(rcat(r + "/file.txt") == b"version B\n", "new content")
    check(rcat(r + "/file.txt~") == b"version A\n", "backup content")
    check(rls(r) == ["file.txt", "file.txt~"], "leftovers: %s" % rls(r))
    # backupcopy=yes variant: copy to the backup, then overwrite in place.
    shutil.copyfile(d + "/file.txt", d + "/file.txt~")
    write_file(d + "/file.txt", b"version C is longer than B\n")
    check(rcat(r + "/file.txt") == b"version C is longer than B\n" and rcat(r + "/file.txt~") == b"version B\n", "backupcopy=yes")
    return "swap, backup rename, new file; backupcopy=yes in place"


def t_nsdocument():
    d, r = fresh("textedit")
    write_file(d + "/doc.txt", b"original\n")
    # NSDocument: temp directory next to the document, write there, then replace.
    tmpdir = d + "/(A Document Being Saved By TextEdit)"
    os.mkdir(tmpdir)
    write_file(tmpdir + "/doc.txt", b"saved by textedit\n")
    os.rename(tmpdir + "/doc.txt", d + "/doc.txt")
    os.rmdir(tmpdir)
    check(rcat(r + "/doc.txt") == b"saved by textedit\n", "content")
    check(rls(r) == ["doc.txt"], "leftovers: %s" % rls(r))
    notes = []
    # renamex_np flags: what the NFS client forwards or rejects.
    write_file(d + "/a", b"AAA")
    write_file(d + "/b", b"BBB")
    e = renamex(d + "/a", d + "/b", RENAME_EXCL)
    notes.append("RENAME_EXCL onto existing -> %s" % (errno.errorcode.get(e, e) if e else "ok(!)"))
    check(e != 0 and rcat(r + "/b") == b"BBB", "RENAME_EXCL replaced an existing file")
    e = renamex(d + "/a", d + "/fresh", RENAME_EXCL)
    notes.append("RENAME_EXCL to a new name -> %s" % (errno.errorcode.get(e, e) if e else "ok"))
    if e == 0:
        check(rls(r).count("fresh") == 1 and "a" not in rls(r), "RENAME_EXCL did not move")
        os.rename(d + "/fresh", d + "/a")
    e = renamex(d + "/a", d + "/b", RENAME_SWAP)
    notes.append("RENAME_SWAP -> %s" % (errno.errorcode.get(e, e) if e else "ok"))
    if e == 0:
        check(rcat(r + "/a") == b"BBB" and rcat(r + "/b") == b"AAA", "RENAME_SWAP result")
    else:
        check(rcat(r + "/a") == b"AAA" and rcat(r + "/b") == b"BBB", "a refused swap changed something")
    # exchangedata (deprecated, HFS+ only)
    LIBC.exchangedata.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
    res = LIBC.exchangedata(d.encode() + b"/a", d.encode() + b"/b", 0)
    notes.append("exchangedata -> %s" % ("ok" if res == 0 else errno.errorcode.get(ctypes.get_errno(), ctypes.get_errno())))
    # What an app sees through NSFileManager (replaceItemAt, the NSDocument and FSReplaceObject path).
    swift = os.path.join(os.path.dirname(os.path.abspath(__file__)), "remote_fs_replace.swift")
    if os.path.exists(swift) and shutil.which("swiftc"):
        exe = "/tmp/hrf-replace-tool"
        if not os.path.exists(exe) or os.path.getmtime(exe) < os.path.getmtime(swift):
            subprocess.run(["swiftc", "-O", swift, "-o", exe], check=True, capture_output=True)
        for variant, flags in (("temp dir on the volume", []), ("temp item beside the original", ["--no-temp-dir"])):
            write_file(d + "/orig.txt", b"before\n")
            out = subprocess.run([exe, d + "/orig.txt", "after, replaced by NSFileManager\n"] + flags, capture_output=True, text=True, timeout=60)
            text = (out.stdout.strip() or out.stderr.strip()).replace("\n", " ")
            notes.append("NSFileManager.replaceItemAt (%s) -> %s" % (variant, text[:200]))
            check(out.returncode == 0, "replaceItemAt failed: " + text)
            check(rcat(r + "/orig.txt") == b"after, replaced by NSFileManager\n", "replaceItemAt content")
            check(rls(r) == sorted(["doc.txt", "a", "b", "orig.txt"] + (["fresh"] if "fresh" in rls(r) else [])), "replaceItemAt left %s" % rls(r))
    return "; ".join(notes)


def t_mv():
    d, r = fresh("mv")
    write_file(d + "/old", b"old\n")
    write_file(d + "/new", b"new\n" * 1000)
    subprocess.run(["/bin/mv", "-f", d + "/new", d + "/old"], check=True)
    check(rcat(r + "/old") == b"new\n" * 1000 and rls(r) == ["old"], "mv -f: %s" % rls(r))
    # mv of a directory over an empty one, over a full one, a file over a directory
    os.mkdir(d + "/src")
    write_file(d + "/src/x", b"x")
    os.mkdir(d + "/emptydst")
    os.rename(d + "/src", d + "/emptydst")
    check(rcat(r + "/emptydst/x") == b"x" and "src" not in rls(r), "dir over an empty dir")
    os.mkdir(d + "/src2")
    try:
        os.rename(d + "/src2", d + "/emptydst")
        raise AssertionError("dir over a full dir worked")
    except OSError as e:
        check(e.errno in (errno.ENOTEMPTY, errno.EEXIST), "full dir: %s" % e.errno)
        full = errno.errorcode[e.errno]
    try:
        os.rename(d + "/old", d + "/emptydst")
        raise AssertionError("file over a dir worked")
    except OSError as e:
        check(e.errno == errno.EISDIR, "file over dir: %s" % e.errno)
    try:
        os.rename(d + "/emptydst", d + "/old")
        raise AssertionError("dir over a file worked")
    except OSError as e:
        check(e.errno == errno.ENOTDIR, "dir over file: %s" % e.errno)
    os.rename(d + "/old", d + "/old")  # onto itself
    check(rcat(r + "/old") == b"new\n" * 1000, "rename onto itself changed the file")
    # cross directory
    os.mkdir(d + "/other")
    write_file(d + "/other/t", b"t")
    os.rename(d + "/other/t", d + "/old")
    check(rcat(r + "/old") == b"t", "cross directory over a file")
    return "mv -f; dir over empty ok, over full -> %s, file over dir EISDIR, dir over file ENOTDIR, onto itself ok, cross directory" % full


def t_cp():
    d, r = fresh("cp")
    src = "/tmp/hrf-cp-src"
    os.makedirs(src, exist_ok=True)
    write_file(src + "/a.bin", os.urandom(300_000))
    write_file(d + "/a.bin", b"existing")
    subprocess.run(["/bin/cp", "-X", src + "/a.bin", d + "/a.bin"], check=True)
    check(rcat(r + "/a.bin") == read_file(src + "/a.bin"), "cp -X onto an existing file")
    subprocess.run(["/bin/cp", "-X", src + "/a.bin", d + "/b.bin"], check=True)
    check(rcat(r + "/b.bin") == read_file(src + "/a.bin"), "cp -X to a new file")
    check(rls(r) == ["a.bin", "b.bin"], "leftovers (AppleDouble?): %s" % rls(r))
    shutil.rmtree(src, ignore_errors=True)
    return "onto existing, to new, no ._ files"


def t_git():
    d, r = fresh("git")
    write_file(d + "/index", b"index 1\n")
    fd = os.open(d + "/index.lock", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    try:
        os.open(d + "/index.lock", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
        raise AssertionError("a second lock was granted")
    except FileExistsError:
        pass
    os.write(fd, b"index 2\n")
    os.fsync(fd)
    os.close(fd)
    os.rename(d + "/index.lock", d + "/index")
    check(rcat(r + "/index") == b"index 2\n" and rls(r) == ["index"], "after commit: %s" % rls(r))
    # a ref update, a loose object (0444, created then renamed into place)
    os.makedirs(d + "/objects/ab", exist_ok=True)
    write_file(d + "/objects/ab/tmp_obj", b"object", mode=0o444)
    os.rename(d + "/objects/ab/tmp_obj", d + "/objects/ab/cdef")
    check(rsh("stat -c %a '" + r + "/objects/ab/cdef'").strip() == "444", "object mode")
    return "O_EXCL lock refused twice, rename over index, 0444 object moved into place"


def t_open_fd():
    d, r = fresh("openfd")
    write_file(d + "/f", b"0123456789" * 10)
    fd = os.open(d + "/f", os.O_RDWR)
    os.pwrite(fd, b"AAAA", 0)
    os.rename(d + "/f", d + "/g")
    check(os.pread(fd, 4, 0) == b"AAAA", "read through an fd after its file was renamed")
    os.pwrite(fd, b"ZZZZ", 50)
    os.fsync(fd)
    data = rcat(r + "/g")
    check(data[:4] == b"AAAA" and data[50:54] == b"ZZZZ" and "f" not in rls(r), "writes after the rename reached %s" % rls(r))
    os.close(fd)
    # An fd on the file that is REPLACED by a rename.
    write_file(d + "/victim", b"victim bytes\n")
    write_file(d + "/new", b"new bytes\n")
    vfd = os.open(d + "/victim", os.O_RDWR)
    os.rename(d + "/new", d + "/victim")
    try:
        got = os.pread(vfd, 20, 0)
        note = "an fd of the replaced file reads %r (POSIX would give the old bytes)" % got
        check(got != b"new bytes\n", "the old fd silently read the new file's bytes")
    except OSError as e:
        note = "an fd of the replaced file gets %s (POSIX would keep the old bytes alive)" % errno.errorcode[e.errno]
    try:
        os.pwrite(vfd, b"late", 0)
        note += "; a write through it succeeded"
    except OSError as e:
        note += "; a write through it gets %s" % errno.errorcode[e.errno]
    os.close(vfd)
    check(rcat(r + "/victim") == b"new bytes\n", "the replaced file's old fd changed the new file")
    time.sleep(1)
    check(rls(r) == ["g", "victim"], "leftovers after closing the old fd (silly rename?): %s" % rls(r))
    return "fd follows its renamed file; " + note


def t_rapid():
    d, r = fresh("rapid")
    write_file(d + "/doc", b"v0")
    lat = []
    stale = 0
    for i in range(1, 51):
        payload = (b"version %d " % i) * (200 + i)
        t = time.monotonic()
        write_file(d + "/.doc.tmp", payload)
        os.rename(d + "/.doc.tmp", d + "/doc")
        lat.append((time.monotonic() - t) * 1000)
        if read_file(d + "/doc") != payload:
            stale += 1
        if i % 10 == 0:
            check(rcat(r + "/doc") == payload, "machine content at save %d" % i)
    check(stale == 0, "%d stale reads right after a save" % stale)
    check(rls(r) == ["doc"], "leftovers: %s" % rls(r))
    lat.sort()
    return "50 saves, 0 stale reads, latency ms: median %.0f, p95 %.0f, max %.0f" % (statistics.median(lat), lat[int(len(lat) * 0.95) - 1], lat[-1])


def t_dir_open_files():
    d, r = fresh("dirmove")
    os.mkdir(d + "/proj")
    os.mkdir(d + "/proj/sub")
    write_file(d + "/proj/a.txt", b"a" * 100)
    write_file(d + "/proj/sub/b.txt", b"b" * 100)
    fa = os.open(d + "/proj/a.txt", os.O_RDWR)
    fb = os.open(d + "/proj/sub/b.txt", os.O_RDWR)
    os.rename(d + "/proj", d + "/proj2")
    os.pwrite(fa, b"AFTER", 10)
    os.pwrite(fb, b"AFTER", 20)
    os.fsync(fa)
    os.fsync(fb)
    check(os.pread(fa, 5, 10) == b"AFTER", "read back through the fd")
    os.close(fa)
    os.close(fb)
    check(rls(r) == ["proj2"], "machine: %s" % rls(r))
    check(rcat(r + "/proj2/a.txt")[10:15] == b"AFTER" and rcat(r + "/proj2/sub/b.txt")[20:25] == b"AFTER", "writes after the directory rename")
    return "fds below a renamed directory keep working and reach the new paths"


def t_big():
    big, big2, big3 = C.mount + "/big.bin", C.mount + "/big2.bin", C.mount + "/big3.bin"
    rbig = C.remote_dir + "/big.bin"
    size = 1 << 30
    check(os.path.getsize(big) == size, "big.bin is not 1 GiB (run `remote_fs_check setup`)")
    before_kb = int(rsh("du -k '%s' | cut -f1" % rbig).split()[0])
    rsh("rm -f '%s/big2.bin' && truncate -s 1G '%s/big2.bin'" % (C.remote_dir, C.remote_dir))
    time.sleep(1.6)
    w0 = wire()
    t = time.monotonic()
    os.rename(big, big2)  # over another 1 GiB file
    t_over = (time.monotonic() - t) * 1000
    t = time.monotonic()
    os.rename(big2, big3)  # away
    t_away = (time.monotonic() - t) * 1000
    os.rename(big3, big)  # and back
    time.sleep(1.6)  # the status file is written once a second
    w1 = wire()
    check(os.path.getsize(big) == size, "size after the renames")
    st = rsh("stat -c %%s '%s'; du -k '%s' | cut -f1; ls -A '%s'" % (rbig, rbig, C.remote_dir)).split()
    check(int(st[0]) == size, "remote size %s" % st[0])
    check(int(st[1]) == before_kb, "remote disk use changed from %d to %s KiB: data was copied" % (before_kb, st[1]))
    start = rsh("dd if='%s' bs=1 count=12 2>/dev/null" % rbig)
    mid = rsh("dd if='%s' bs=1 skip=%d count=17 2>/dev/null" % (rbig, 512 * 1024 * 1024))
    check(start == "MARKER_START" and mid == "MARKER_MID_512MiB", "markers: %r %r" % (start, mid))
    check("big2.bin" not in st and "big3.bin" not in st, "leftovers: %s" % st)
    wire_note = "wire bytes not measured"
    if w0 and w1:
        wire_note = "wire +%d B, payload +%d B for three renames" % (w1[0] - w0[0], w1[1] - w0[1])
        check(w1[1] - w0[1] == 0 and w1[0] - w0[0] < 1_000_000, "data moved: " + wire_note)
    return "1 GiB renamed over another (%.0f ms) and away (%.0f ms) and back; size, markers, sparse disk use (%d KiB) intact; %s" % (t_over, t_away, before_kb, wire_note)


def t_quicklook():
    out_dir = "/tmp/hrf-ql-out"
    shutil.rmtree(out_dir, ignore_errors=True)
    os.makedirs(out_dir)
    d, r = fresh("ql")
    pdf = "/usr/share/doc/bash/bashbug.pdf"
    shutil.copyfile(pdf, d + "/bashbug.pdf")
    write_file(d + "/note.txt", b"Quick Look through the mount\n" * 50)
    notes = []
    for name in ("bashbug.pdf", "note.txt"):
        subprocess.run(["/usr/bin/qlmanage", "-t", "-s", "256", "-o", out_dir, d + "/" + name], capture_output=True, timeout=60)
        png = os.path.join(out_dir, name + ".png")
        ok = os.path.exists(png) and os.path.getsize(png) > 500
        notes.append("%s thumbnail %s" % (name, "%d B" % os.path.getsize(png) if ok else "MISSING"))
        check(ok, "no thumbnail for %s" % name)
    check(rcat(r + "/bashbug.pdf") == read_file(pdf), "pdf bytes changed")
    check(rls(r) == ["bashbug.pdf", "note.txt"], "leftovers: %s" % rls(r))
    shutil.rmtree(out_dir, ignore_errors=True)
    return "; ".join(notes)


TESTS = [
    ("symlinks", t_symlinks), ("vim", t_vim), ("nsdocument", t_nsdocument), ("mv", t_mv), ("cp", t_cp),
    ("git", t_git), ("open_fd", t_open_fd), ("rapid", t_rapid), ("dir_open_files", t_dir_open_files),
    ("big", t_big), ("quicklook", t_quicklook),
]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--mount", required=True)
    ap.add_argument("--target", default="herdr-remote")
    ap.add_argument("--remote-dir", default="/tmp/herdr-test")
    ap.add_argument("--status")
    ap.add_argument("--only")
    a = ap.parse_args()
    if not a.remote_dir.startswith("/tmp/herdr-test"):
        sys.exit("refusing to work outside /tmp/herdr-test")
    C.mount, C.target, C.remote_dir, C.status = a.mount, a.target, a.remote_dir, a.status
    only = set(a.only.split(",")) if a.only else None
    os.makedirs(C.work, exist_ok=True)
    try:
        for name, fn in TESTS:
            if only and name not in only:
                continue
            try:
                report("PASS", name, fn())
            except Exception as e:  # noqa: BLE001 - a failing check must not stop the others
                report("FAIL", name, "%s: %s" % (type(e).__name__, e))
    finally:
        shutil.rmtree(C.work, ignore_errors=True)
        rsh("rm -rf '%s'" % C.rwork, check=False)
    failed = [n for s, n, _ in RESULTS if s == "FAIL"]
    print("\n%d passed, %d failed%s" % (len(RESULTS) - len(failed), len(failed), (": " + ", ".join(failed)) if failed else ""))
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
