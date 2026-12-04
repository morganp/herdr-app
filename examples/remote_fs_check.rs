//! Integration check for remote files against a real machine. Not part of the app.
//!
//!   cargo run --features remote-files --example remote_fs_check -- <phase>
//!
//! Environment: HRF_HOME (scratch app home, default /tmp/hrf-home), HRF_TARGET (ssh target, default
//! herdr-remote), HRF_DIR (the only remote directory touched, default /tmp/herdr-test).
//! Phases: setup, session, hold, recover, teardown. See docs/remote-files.md.
#![allow(dead_code)]

#[path = "../src/remote_fs/mod.rs"]
mod remote_fs;

use remote_fs::{Machine, RemoteFiles};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MARK_START: &[u8] = b"MARKER_START";
const MARK_MID: &[u8] = b"MARKER_MID_512MiB";
const MID: u64 = 512 * 1024 * 1024;

fn env(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn machine() -> Machine {
    Machine { id: "dc85a9c0a807feae6cc99c23924f7ab1".into(), name: "pve".into(), target: env("HRF_TARGET", "herdr-remote"), root: env("HRF_DIR", "/tmp/herdr-test") }
}

fn files() -> &'static RemoteFiles {
    let base = PathBuf::from(env("HRF_HOME", "/tmp/hrf-home")).join("remote");
    Box::leak(Box::new(RemoteFiles::new(base)))
}

/// Runs a command on the machine; only ever used with paths below the test directory.
fn remote(script: &str) -> String {
    let out = Command::new("ssh").args(["-T", "-o", "BatchMode=yes", &machine().target, script]).output().expect("ssh");
    assert!(out.status.success(), "remote command failed: {script}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn bytes(files: &RemoteFiles) -> [u64; 4] {
    let s = files.status();
    let b = &s["machines"][0]["bytes"];
    ["read", "written", "wire_rx", "wire_tx"].map(|k| b[k].as_u64().unwrap_or(0))
}

fn delta(before: [u64; 4], after: [u64; 4]) -> String {
    format!("payload read +{} written +{}, wire rx +{} tx +{}", after[0] - before[0], after[1] - before[1], after[2] - before[2], after[3] - before[3])
}

fn mount_lines() -> Vec<String> {
    let out = Command::new("/sbin/mount").output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.contains("herdr") || l.contains("hrf")).map(String::from).collect()
}

fn volumes() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir("/Volumes").unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
    v.sort();
    v
}

/// Kills every ssh child of this process, over and over, for `secs`: an outage.
fn outage(secs: u64) -> std::thread::JoinHandle<u32> {
    std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(secs);
        let mut kills = 0;
        while Instant::now() < end {
            kills += kill_ssh_children();
            std::thread::sleep(Duration::from_millis(40));
        }
        kills
    })
}

fn kill_ssh_children() -> u32 {
    let out = Command::new("pgrep").args(["-P", &std::process::id().to_string(), "-x", "ssh"]).output().unwrap();
    let mut n = 0;
    for pid in String::from_utf8_lossy(&out.stdout).split_whitespace() {
        let _ = Command::new("kill").args(["-9", pid]).status();
        n += 1;
    }
    n
}

fn pread(file: &std::fs::File, at: u64, len: usize) -> (std::io::Result<Vec<u8>>, Duration) {
    let started = Instant::now();
    let mut buf = vec![0u8; len];
    let r = file.read_at(&mut buf, at).map(|n| {
        buf.truncate(n);
        buf
    });
    (r, started.elapsed())
}

fn report(label: &str, line: String) {
    println!("[{label}] {line}");
}

fn setup() {
    let dir = machine().root;
    remote(&format!("mkdir -p {dir} && rm -f {dir}/big.bin && truncate -s 1G {dir}/big.bin && printf 'MARKER_START' | dd of={dir}/big.bin bs=1 conv=notrunc 2>/dev/null && printf 'MARKER_MID_512MiB' | dd of={dir}/big.bin bs=1 seek={MID} conv=notrunc 2>/dev/null && echo hello > {dir}/small.txt"));
    println!("{}", remote(&format!("ls -l {dir}; du -k {dir}/big.bin")));
}

fn teardown() {
    let dir = machine().root;
    assert!(dir.starts_with("/tmp/herdr-test"), "refusing to delete {dir}");
    remote(&format!("rm -rf {dir}"));
    println!("removed {dir}; remote now: {}", remote(&format!("ls -d {dir} 2>&1 || true")).trim());
}

fn session() {
    let files = files();
    let m = machine();
    let volumes_before = volumes();
    let t = Instant::now();
    let root = files.mount_blocking(&m, Duration::from_secs(40)).expect("mount");
    report("mount", format!("{} ms, path {}", t.elapsed().as_millis(), root.display()));
    report("mount", format!("mount output: {:?}", mount_lines()));
    let big = std::fs::OpenOptions::new().read(true).write(true).open(root.join("big.bin")).expect("open big.bin");

    // Ranged read.
    let before = bytes(files);
    let (r, took) = pread(&big, MID, 4096);
    let data = r.expect("read");
    report("read", format!("4096 B at 512 MiB in {} ms, marker ok: {}, {}", took.as_millis(), data.starts_with(MARK_MID), delta(before, bytes(files))));
    let (r, took) = pread(&big, 0, 4096);
    report("read", format!("4096 B at 0 in {} ms, marker ok: {}, {}", took.as_millis(), r.unwrap().starts_with(MARK_START), delta(before, bytes(files))));

    // In-place ranged write.
    let before = bytes(files);
    let t = Instant::now();
    big.write_all_at(b"HERDR_WRITE_TEST!", 700_000_000).expect("write");
    big.sync_all().ok();
    report("write", format!("17 B at 700000000 in {} ms, {}", t.elapsed().as_millis(), delta(before, bytes(files))));
    std::thread::sleep(Duration::from_millis(1500));
    let dir = &m.root;
    let check = remote(&format!("dd if={dir}/big.bin bs=1 skip=700000000 count=17 2>/dev/null; echo; stat -c %s {dir}/big.bin; du -k {dir}/big.bin"));
    report("write", format!("remote sees: {:?}", check.replace('\n', " | ")));

    // (a) a read and a write issued during a short outage complete after the reconnect.
    let before = bytes(files);
    let connections = files.status()["machines"][0]["connections"].as_u64().unwrap();
    let kills = outage(4);
    std::thread::sleep(Duration::from_millis(500));
    let t = Instant::now();
    let (r, took) = pread(&big, MID + 123 * 4096, 4096);
    let read_ok = r.as_ref().map(|d| d.len() == 4096).unwrap_or(false);
    let w = big.write_all_at(b"DURING_OUTAGE", 800_000_000).and_then(|()| big.sync_all());
    let write_took = t.elapsed();
    let kills = kills.join().unwrap();
    report("a", format!("outage 4 s ({kills} ssh kills): read issued at +0.5 s returned after {} ms ok={read_ok}; write ok={} total {} ms", took.as_millis(), w.is_ok(), write_took.as_millis()));
    let status = files.status();
    report("a", format!("connections {} -> {}, state {}, {}", connections, status["machines"][0]["connections"], status["machines"][0]["state"], delta(before, bytes(files))));
    std::thread::sleep(Duration::from_millis(1500));
    report("a", format!("remote sees: {:?}", remote(&format!("dd if={dir}/big.bin bs=1 skip=800000000 count=13 2>/dev/null")).trim()));

    // (b) an outage longer than the wait bound returns EIO, and the next call recovers.
    for i in 0..20 {
        let _ = pread(&big, MID + (i + 1) * 65536, 4096);
    }
    let secs: u64 = env("HRF_OUTAGE", "38").parse().unwrap();
    let kills = outage(secs);
    std::thread::sleep(Duration::from_millis(300));
    let (r, took) = pread(&big, MID + 999 * 4096, 4096);
    report("b", format!("read during a {secs} s outage: {} after {} ms", match &r { Ok(d) => format!("ok {} B", d.len()), Err(e) => format!("error {e} (os error {:?})", e.raw_os_error()) }, took.as_millis()));
    let waited = kills.join().unwrap();
    let t = Instant::now();
    let (r, took) = pread(&big, MID + 1000 * 4096, 4096);
    report("b", format!("next read after the outage ended ({waited} kills): ok={} after {} ms (since outage end {} ms)", r.map(|d| d.len() == 4096).unwrap_or(false), took.as_millis(), t.elapsed().as_millis()));
    let (r, took) = pread(&big, MID, 17);
    report("b", format!("and again: marker ok={} {} ms", r.map(|d| d == MARK_MID).unwrap_or(false), took.as_millis()));

    // Listener restart on the same port.
    let socket = files.socket(&m.id).unwrap();
    files.restart_server(&m.id);
    std::thread::sleep(Duration::from_millis(600));
    // An offset nothing has read yet, so the answer is not from the client's cache.
    let (r, took) = pread(&big, 300 * 1024 * 1024 + 8192, 4096);
    report("restart", format!("listener restarted on {}, read ok={} in {} ms", socket.display(), r.is_ok(), took.as_millis()));

    // (d) quit path.
    drop(big);
    let t = Instant::now();
    files.shutdown();
    report("d", format!("shutdown {} ms; mount output now {:?}; dir exists: {}; /Volumes unchanged: {}", t.elapsed().as_millis(), mount_lines(), root.exists(), volumes() == volumes_before));
}

/// Only check (b): a read during an outage longer than the wait bound.
fn long_outage() {
    let files = files();
    let root = files.mount_blocking(&machine(), Duration::from_secs(40)).expect("mount");
    let big = std::fs::File::open(root.join("big.bin")).unwrap();
    for i in 0..20 {
        let _ = pread(&big, MID + (i + 1) * 65536, 4096);
    }
    let secs: u64 = env("HRF_OUTAGE", "38").parse().unwrap();
    let kills = outage(secs);
    std::thread::sleep(Duration::from_millis(300));
    let (r, took) = pread(&big, MID + 999 * 4096, 4096);
    report("b", format!("read during a {secs} s outage: {} after {} ms", match &r { Ok(d) => format!("ok {} B", d.len()), Err(e) => format!("error {e} (os error {:?})", e.raw_os_error()) }, took.as_millis()));
    kills.join().unwrap();
    let (r, took) = pread(&big, MID, 17);
    report("b", format!("next read: marker ok={} {} ms", r.map(|d| d == MARK_MID).unwrap_or(false), took.as_millis()));
    drop(big);
    files.shutdown();
}

/// Mounts and waits to be killed (SIGKILL) by the harness.
fn hold() {
    let files = files();
    let root = files.mount_blocking(&machine(), Duration::from_secs(40)).expect("mount");
    let data = std::fs::read(root.join("small.txt")).expect("read through the mount");
    println!("held {} ({:?}); mount output: {:?}", root.display(), String::from_utf8_lossy(&data).trim(), mount_lines());
    println!("socket {} machine {}", files.socket(&machine().id).unwrap().display(), machine().id);
    // `remote.status` once a second into `$HRF_HOME/status.json`, for the scripts that measure from outside.
    let status_file = PathBuf::from(env("HRF_HOME", "/tmp/hrf-home")).join("status.json");
    // `$HRF_HOME/wedge` containing `restart` or `remount` makes the server stall every call from the
    // kernel (see `RemoteFiles::inject_wedge`); scripts/remote_fs_health.py uses it.
    let wedge_file = PathBuf::from(env("HRF_HOME", "/tmp/hrf-home")).join("wedge");
    let stop = Arc::new(AtomicBool::new(false));
    while !stop.load(Ordering::SeqCst) {
        if let Ok(kind) = std::fs::read_to_string(&wedge_file) {
            let _ = std::fs::remove_file(&wedge_file);
            println!("wedge injected: {}", kind.trim());
            files.inject_wedge(&machine().id, kind.trim() == "remount");
        }
        let tmp = status_file.with_extension("tmp");
        if std::fs::write(&tmp, files.status().to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &status_file);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// A fresh process after the crash: clean up, then a new mount works.
fn recover() {
    let files = files();
    println!("[c] before cleanup, mount output: {:?}", mount_lines());
    let t = Instant::now();
    let done = files.clean_stale();
    report("c", format!("clean_stale {} ms: {:?}", t.elapsed().as_millis(), done));
    report("c", format!("after cleanup, mount output: {:?}", mount_lines()));
    let t = Instant::now();
    let root = files.mount_blocking(&machine(), Duration::from_secs(40)).expect("fresh mount");
    let data = std::fs::read(root.join("small.txt")).expect("read through the fresh mount");
    report("c", format!("fresh mount in {} ms, read {:?}", t.elapsed().as_millis(), String::from_utf8_lossy(&data).trim()));
    files.shutdown();
    report("c", format!("after shutdown, mount output: {:?}", mount_lines()));
}

fn main() {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_env("HRF_LOG").unwrap_or_else(|_| "warn".into())).with_target(false).init();
    match std::env::args().nth(1).as_deref() {
        Some("setup") => setup(),
        Some("session") => session(),
        Some("hold") => hold(),
        Some("long") => long_outage(),
        Some("recover") => recover(),
        Some("teardown") => teardown(),
        _ => eprintln!("usage: remote_fs_check setup | session | hold | recover | teardown"),
    }
}
