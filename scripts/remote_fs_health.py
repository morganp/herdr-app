#!/usr/bin/env python3
"""Mount health check against a live mount: wedge the server, time the detection and the recovery.

  scripts/remote_fs_health.py --home /tmp/hrf-home --holder-pid PID [--mount DIR] [--only NAME]

The holder is `remote_fs_check hold` (it writes `status.json` and watches `wedge` in --home).
Scenarios (run each on a fresh holder: more than 4 steps in 10 minutes is refused on purpose):
  restart    every call from the kernel stalls until the listener is restarted: step 1 must fix it
  remount    the stall survives a listener restart: step 2 (umount -f, remount) must fix it
  reconnect  the ssh child is killed: health must say "connecting" and no recovery step may run
For each: when the probe first failed, when the step ran, when health was ok again, how long a
read through the mount (issued while wedged) blocked, and that no probe child is left behind.
"""
import argparse
import json
import os
import signal
import subprocess
import sys
import time


def status(home):
    try:
        with open(os.path.join(home, "status.json")) as f:
            return json.load(f)["machines"][0]
    except Exception:
        return None


def wait_for(home, pred, timeout, step=0.1):
    t = time.monotonic()
    while time.monotonic() - t < timeout:
        m = status(home)
        if m and pred(m):
            return m, time.monotonic() - t
        time.sleep(step)
    return None, time.monotonic() - t


def probe_children():
    out = subprocess.run(["ps", "-axo", "pid,ppid,stat,etime,command"], capture_output=True, text=True).stdout
    return [l for l in out.splitlines() if "/usr/bin/stat -f %i" in l and ".herdr-health-" in l]


def read_at(path):
    """A read through the mount, issued as a child so a hang cannot take this script with it."""
    return subprocess.Popen(["/bin/cat", path], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)


def scenario_wedge(home, mount, kind):
    m = status(home)
    assert m and m["health"] == "ok", "not healthy at the start: %s" % (m and m["health"])
    base = m["health_detail"]
    recov0 = base["recoveries"]
    # Files the Mac has never looked up, so no client cache can answer for the mount.
    for n in ("rd1", "rd2"):
        subprocess.run(["ssh", "-T", "-o", "BatchMode=yes", "herdr-remote", "echo hello > /tmp/herdr-test/%s_%s.txt" % (n, kind)], check=True)
    path = os.path.join(mount, "rd1_%s.txt" % kind)
    after = os.path.join(mount, "rd2_%s.txt" % kind)
    t0 = time.monotonic()
    with open(os.path.join(home, "wedge"), "w") as f:
        f.write(kind)
    # An app reads while the mount is wedged (a fresh name each time so the client cache cannot answer).
    reader = read_at(path)
    time.sleep(0.3)
    print("  [%s] reader pid %d issued at +%.1fs" % (kind, reader.pid, time.monotonic() - t0))
    seen, detected, acted, ok_at = [], None, None, None
    while time.monotonic() - t0 < 120:
        m = status(home)
        if m:
            h = m["health"]
            d = m["health_detail"]
            if not seen or seen[-1][1] != h:
                seen.append((time.monotonic() - t0, h))
            if detected is None and h != "ok":
                detected = time.monotonic() - t0
            la = d["last_action"]
            if acted is None and la and d["recoveries"] > recov0:
                acted = time.monotonic() - t0
            if detected is not None and h == "ok" and d["recoveries"] > recov0 and la and la["result"] == "recovered":
                ok_at = time.monotonic() - t0
                break
        time.sleep(0.1)
    d = status(home)["health_detail"]
    steps = []
    # The recovery steps taken (the holder keeps only the last; count tells how many).
    print("  [%s] health: %s" % (kind, ", ".join("%.1fs %s" % s for s in seen)))
    print("  [%s] first bad health at +%.1fs; first step ran by +%.1fs; ok again at +%s" % (kind, detected or -1, acted or -1, "%.1fs" % ok_at if ok_at else "NEVER"))
    print("  [%s] last action: %s; recoveries +%d; probes %d (bad %d); probe children killed %d, stuck %d" % (kind, d["last_action"], d["recoveries"] - recov0, d["probes"], d["bad_probes"], d["probe_children_killed"], d["probe_children_stuck"]))
    # The blocked read.
    try:
        reader.wait(timeout=60)
        took = time.monotonic() - t0
        print("  [%s] the read issued while wedged ended at +%.1fs with exit %d %s" % (kind, took, reader.returncode, (reader.stderr.read().decode().strip() if reader.returncode else "")))
    except subprocess.TimeoutExpired:
        reader.kill()
        print("  [%s] the read issued while wedged was still blocked after +60s (killed)" % kind)
    # And a fresh read works again.
    t = time.monotonic()
    data = open(after, "rb").read()
    print("  [%s] read after recovery: %r in %.0f ms" % (kind, data, (time.monotonic() - t) * 1000))
    assert ok_at is not None, "never recovered"
    assert data == b"hello\n"
    return d["last_action"]["action"], ok_at, steps


def scenario_reconnect(home, holder):
    m = status(home)
    assert m["health"] == "ok"
    recov0 = m["health_detail"]["recoveries"]
    t0 = time.monotonic()
    kids = subprocess.run(["pgrep", "-P", str(holder), "-x", "ssh"], capture_output=True, text=True).stdout.split()
    assert kids, "no ssh child of the holder"
    conn0 = m["connections"]
    # Keep killing the ssh child for a few seconds, so the supervisor is reconnecting across probes.
    end = time.monotonic() + 8
    healths = set()
    reasons = set()
    while time.monotonic() < end:
        for k in subprocess.run(["pgrep", "-P", str(holder), "-x", "ssh"], capture_output=True, text=True).stdout.split():
            os.kill(int(k), signal.SIGKILL)
        m = status(home)
        if m:
            healths.add(m["health"])
            reasons.add(m["health_detail"]["reason"])
        time.sleep(0.2)
    m, took = wait_for(home, lambda m: m["state"] == "connected" and m["health"] == "ok", 60)
    assert m, "did not come back"
    d = m["health_detail"]
    print("  [reconnect] health seen during the outage: %s, reasons %s; connections %d -> %d; recovered to ok after %.1fs; recovery steps run: %d" % (sorted(healths), sorted(r for r in reasons if r), conn0, m["connections"], time.monotonic() - t0, d["recoveries"] - recov0))
    assert d["recoveries"] == recov0, "a recovery step ran during a plain reconnect"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--home", default="/tmp/hrf-home")
    ap.add_argument("--mount", default="/tmp/hrf-home/remote/pve")
    ap.add_argument("--holder-pid", type=int, required=True)
    ap.add_argument("--only")
    a = ap.parse_args()
    m = status(a.home)
    assert m, "no status.json: is `remote_fs_check hold` running?"
    print("start: health %s, detail %s" % (m["health"], m["health_detail"]))
    ok = True
    for name in ("restart", "remount", "reconnect"):
        if a.only and a.only != name:
            continue
        print("scenario %s" % name)
        try:
            if name == "reconnect":
                scenario_reconnect(a.home, a.holder_pid)
            else:
                scenario_wedge(a.home, a.mount, name)
        except AssertionError as e:
            ok = False
            print("  FAIL %s: %s" % (name, e))
        time.sleep(3)
    time.sleep(2)
    left = probe_children()
    print("probe children left behind: %d %s" % (len(left), left))
    m = status(a.home)
    print("end: health %s, detail %s" % (m["health"], json.dumps(m["health_detail"])))
    sys.exit(0 if ok and not left else 1)


if __name__ == "__main__":
    main()
