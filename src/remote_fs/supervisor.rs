//! Owns the connection of one machine: connects, notices a lost link,
//! reconnects with backoff, and makes filesystem operations wait for it.

use super::backend::{Backend, Connection, Connector, Errno, FsError, Res};
use super::backoff::{Backoff, unit_random};
use super::state::{Event, State};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, watch};

/// How long an operation waits for a connection before it fails with EIO.
/// It stays below what the NFS client waits (see `mount.rs`).
pub const WAIT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub wait: Duration,
    pub backoff: Backoff,
    /// A connection that lasted this long counts as healthy: the next retry is at once and the failure streak ends.
    pub stable_after: Duration,
    /// An operation that finds no connection cuts the backoff short, but never starts attempts closer than this.
    pub min_gap: Duration,
}

impl Config {
    pub const DEFAULT: Config = Config { wait: WAIT, backoff: Backoff::DEFAULT, stable_after: Duration::from_secs(30), min_gap: Duration::from_secs(1) };
}

/// Whether an operation may run again after the link broke while it ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Idem {
    /// Same result however often it runs (reads, stat, writes at an offset, setattr).
    Repeat,
    /// A second run could differ (create, mkdir, remove, rename, symlink): after a broken link
    /// the outcome is unknown, so the caller gets an error.
    Once,
}

#[derive(Clone)]
struct Live {
    epoch: u64,
    backend: Arc<dyn Backend>,
}

#[derive(Clone, Debug)]
pub struct Status {
    pub state: State,
    /// Connections made so far; the first is 1.
    pub connections: u64,
    pub last_error: Option<String>,
}

pub struct Supervisor {
    cfg: Config,
    live: watch::Sender<Option<Live>>,
    status: watch::Sender<Status>,
    stop: watch::Sender<bool>,
    /// The newest epoch an operation found broken; the supervisor task drops that connection.
    lost_epoch: AtomicU64,
    lost: Notify,
    /// Rung by an operation that is waiting for a connection: try again now rather than after the backoff.
    poke: Notify,
}

impl Supervisor {
    /// Starts connecting at once. Must run inside a tokio runtime.
    pub fn start(connector: Arc<dyn Connector>, cfg: Config) -> Arc<Supervisor> {
        let status = Status { state: State::Disconnected, connections: 0, last_error: None };
        let sup = Arc::new(Supervisor {
            cfg,
            live: watch::channel(None).0,
            status: watch::channel(status).0,
            stop: watch::channel(false).0,
            lost_epoch: AtomicU64::new(0),
            lost: Notify::new(),
            poke: Notify::new(),
        });
        tokio::spawn(sup.clone().supervise(connector));
        sup
    }

    pub fn status(&self) -> Status {
        self.status.borrow().clone()
    }

    pub fn is_stopped(&self) -> bool {
        *self.stop.borrow()
    }

    /// Ends the connection and the reconnecting; operations fail from now on.
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    /// Waits until connected, at most `limit`. False on timeout or stop.
    pub async fn wait_connected(&self, limit: Duration) -> bool {
        self.wait_live(0, Instant::now() + limit).await.is_some()
    }

    /// Runs `op` on the live connection. Without one it waits up to `cfg.wait`, then fails with EIO.
    /// A broken link makes the connection be replaced; `Idem::Repeat` operations then run again
    /// on the new one within the same bound.
    pub async fn run<T, F, Fut>(&self, idem: Idem, op: F) -> Result<T, Errno>
    where
        F: Fn(Arc<dyn Backend>) -> Fut,
        Fut: Future<Output = Res<T>>,
    {
        let deadline = Instant::now() + self.cfg.wait;
        let mut after = 0;
        loop {
            let Some(live) = self.wait_live(after, deadline).await else { return Err(Errno::Io) };
            match op(live.backend.clone()).await {
                Ok(value) => return Ok(value),
                Err(FsError::Errno(e)) => return Err(e),
                Err(FsError::Link(why)) => {
                    tracing::warn!("remote files: link lost during an operation: {why}");
                    self.lost_epoch.fetch_max(live.epoch, Ordering::SeqCst);
                    self.lost.notify_one();
                    if idem == Idem::Once || Instant::now() >= deadline {
                        return Err(Errno::Io);
                    }
                    after = live.epoch + 1;
                }
            }
        }
    }

    /// The live connection of epoch `after` or newer, waiting until `deadline`.
    async fn wait_live(&self, after: u64, deadline: Instant) -> Option<Live> {
        let mut rx = self.live.subscribe();
        loop {
            if self.is_stopped() {
                return None;
            }
            if let Some(live) = rx.borrow_and_update().clone()
                && live.epoch >= after
            {
                return Some(live);
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            // Ring again every `min_gap` while waiting: an attempt may have just failed into a long backoff.
            self.poke.notify_one();
            let mut stopped = self.stop.subscribe();
            tokio::select! {
                changed = rx.changed() => if changed.is_err() { return None },
                _ = stopped.wait_for(|s| *s) => return None,
                _ = tokio::time::sleep(left.min(self.cfg.min_gap)) => {}
            }
        }
    }

    fn step(&self, state: &mut State, event: Event) {
        *state = state.next(&event);
        let next = state.clone();
        self.status.send_modify(|s| {
            if let State::Failed { error, .. } = &next {
                s.last_error = Some(error.clone());
            }
            if next == State::Connected {
                s.connections += 1;
            }
            s.state = next;
        });
    }

    /// Sleeps for `delay` unless stopped (true) or poked by a waiting operation, which
    /// shortens it to what is left of `min_gap` since `last_attempt`.
    async fn pause(&self, delay: Duration, last_attempt: Instant) -> bool {
        let mut stopped = self.stop.subscribe();
        let poked = async {
            self.poke.notified().await;
            tokio::time::sleep_until((last_attempt + self.cfg.min_gap).into()).await;
        };
        tokio::select! {
            _ = tokio::time::sleep(delay) => false,
            _ = poked => false,
            _ = stopped.wait_for(|s| *s) => true,
        }
    }

    async fn supervise(self: Arc<Self>, connector: Arc<dyn Connector>) {
        let mut state = State::Disconnected;
        let mut streak: u32 = 0;
        let mut epoch = 0u64;
        self.step(&mut state, Event::Start);
        loop {
            let mut stopped = self.stop.subscribe();
            let started = Instant::now();
            let attempt = tokio::select! {
                r = connector.connect() => r,
                _ = stopped.wait_for(|s| *s) => break,
            };
            match attempt {
                Err(error) => {
                    tracing::warn!("remote files: connect failed: {error}");
                    self.step(&mut state, Event::ConnectErr(error));
                    let delay = self.cfg.backoff.delay(streak, unit_random());
                    streak += 1;
                    if self.pause(delay, started).await {
                        break;
                    }
                    self.step(&mut state, Event::Retry);
                }
                Ok(Connection { backend, lost, close }) => {
                    epoch += 1;
                    self.step(&mut state, Event::ConnectOk);
                    self.live.send_replace(Some(Live { epoch, backend }));
                    let up = Instant::now();
                    let reason = tokio::select! {
                        reason = lost => reason,
                        _ = self.wait_reported(epoch) => "an operation found the link broken".to_string(),
                        _ = stopped.wait_for(|s| *s) => String::new(),
                    };
                    self.live.send_replace(None);
                    close();
                    if self.is_stopped() {
                        break;
                    }
                    tracing::warn!("remote files: connection lost: {reason}");
                    self.status.send_modify(|s| s.last_error = Some(reason));
                    self.step(&mut state, Event::LinkLost);
                    if up.elapsed() >= self.cfg.stable_after {
                        streak = 0;
                    } else {
                        let delay = self.cfg.backoff.delay(streak, unit_random());
                        streak += 1;
                        if self.pause(delay, started).await {
                            break;
                        }
                    }
                    self.step(&mut state, Event::Retry);
                }
            }
        }
        self.live.send_replace(None);
        self.step(&mut state, Event::Stop);
    }

    async fn wait_reported(&self, epoch: u64) {
        loop {
            if self.lost_epoch.load(Ordering::SeqCst) >= epoch {
                return;
            }
            self.lost.notified().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_fs::fake::{FakeConnector, FakeFs};
    use std::time::Duration;

    fn quick() -> Config {
        Config { wait: Duration::from_millis(1500), backoff: Backoff { base: Duration::from_millis(20), cap: Duration::from_millis(100), jitter: 0.0 }, stable_after: Duration::from_secs(60), min_gap: Duration::from_millis(10) }
    }

    async fn ready(sup: &Supervisor) {
        assert!(sup.wait_connected(Duration::from_secs(2)).await);
    }

    #[tokio::test]
    async fn operations_run_on_the_live_connection() {
        let fs = FakeFs::new();
        let sup = Supervisor::start(FakeConnector::new(fs.clone()), quick());
        ready(&sup).await;
        let attr = sup.run(Idem::Repeat, |b| async move { b.lstat("/").await }).await.unwrap();
        assert_eq!(attr.kind, crate::remote_fs::backend::Kind::Dir);
        assert_eq!(sup.status().state, State::Connected);
        sup.stop();
    }

    #[tokio::test]
    async fn an_operation_issued_during_an_outage_completes_after_reconnect() {
        let fs = FakeFs::new();
        let connector = FakeConnector::new(fs.clone());
        let sup = Supervisor::start(connector.clone(), quick());
        ready(&sup).await;
        connector.drop_link("test kill");
        connector.refuse_connects(true);
        let sup2 = sup.clone();
        let op = tokio::spawn(async move { sup2.run(Idem::Repeat, |b| async move { b.write("/f", 0, b"hello").await }).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!op.is_finished(), "the write should wait for the connection");
        connector.refuse_connects(false);
        assert_eq!(op.await.unwrap(), Ok(()));
        assert_eq!(fs.contents("/f"), b"hello");
        assert!(sup.status().connections >= 2);
        sup.stop();
    }

    #[tokio::test]
    async fn an_outage_longer_than_the_bound_fails_then_the_next_call_recovers() {
        let fs = FakeFs::new();
        let connector = FakeConnector::new(fs.clone());
        let sup = Supervisor::start(connector.clone(), Config { wait: Duration::from_millis(400), ..quick() });
        ready(&sup).await;
        connector.refuse_connects(true);
        connector.drop_link("outage");
        let started = Instant::now();
        let failed = sup.run(Idem::Repeat, |b| async move { b.lstat("/").await }).await;
        assert_eq!(failed, Err(Errno::Io));
        assert!(started.elapsed() >= Duration::from_millis(390) && started.elapsed() < Duration::from_millis(1200));
        connector.refuse_connects(false);
        let ok = sup.run(Idem::Repeat, |b| async move { b.lstat("/").await }).await;
        assert!(ok.is_ok());
        sup.stop();
    }

    #[tokio::test]
    async fn a_repeatable_operation_runs_again_but_a_once_operation_reports_unknown() {
        let fs = FakeFs::new();
        let connector = FakeConnector::new(fs.clone());
        let sup = Supervisor::start(connector.clone(), quick());
        ready(&sup).await;
        // The link breaks while the operation is running: the first call of each fails with a link error.
        fs.fail_links(1);
        let read = sup.run(Idem::Repeat, |b| async move { b.write("/g", 3, b"xyz").await }).await;
        assert_eq!(read, Ok(()));
        assert_eq!(fs.writes("/g"), 1, "the failed attempt wrote nothing, the second wrote once");
        ready(&sup).await;
        fs.fail_links(1);
        let once = sup.run(Idem::Once, |b| async move { b.mkdir("/d", 0o755).await }).await;
        assert_eq!(once, Err(Errno::Io));
        assert!(sup.wait_connected(Duration::from_secs(2)).await);
        sup.stop();
    }

    #[tokio::test]
    async fn the_machines_own_errors_are_not_retried() {
        let fs = FakeFs::new();
        let sup = Supervisor::start(FakeConnector::new(fs.clone()), quick());
        ready(&sup).await;
        let started = Instant::now();
        let missing = sup.run(Idem::Repeat, |b| async move { b.lstat("/nope").await }).await;
        assert_eq!(missing, Err(Errno::NoEnt));
        assert!(started.elapsed() < Duration::from_millis(200));
        sup.stop();
    }

    #[tokio::test]
    async fn failed_connects_back_off_and_are_retried() {
        let fs = FakeFs::new();
        let connector = FakeConnector::new(fs);
        connector.refuse_connects(true);
        let sup = Supervisor::start(connector.clone(), quick());
        tokio::time::sleep(Duration::from_millis(300)).await;
        let status = sup.status();
        assert!(matches!(status.state, State::Failed { .. } | State::Connecting { .. }), "{:?}", status.state);
        assert!(status.last_error.is_some());
        let tries = connector.attempts();
        assert!((3..=12).contains(&tries), "{tries} attempts in 300 ms with 20 ms doubling to 100 ms");
        connector.refuse_connects(false);
        ready(&sup).await;
        sup.stop();
    }

    #[tokio::test]
    async fn a_waiting_operation_cuts_a_long_backoff_short() {
        let fs = FakeFs::new();
        let connector = FakeConnector::new(fs);
        connector.refuse_connects(true);
        let slow = Config { backoff: Backoff { base: Duration::from_secs(30), cap: Duration::from_secs(30), jitter: 0.0 }, wait: Duration::from_secs(5), ..quick() };
        let sup = Supervisor::start(connector.clone(), slow);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(connector.attempts(), 1, "now backing off for 30 s");
        connector.refuse_connects(false);
        let started = Instant::now();
        let ok = sup.run(Idem::Repeat, |b| async move { b.lstat("/").await }).await;
        assert!(ok.is_ok());
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        sup.stop();
    }

    #[tokio::test]
    async fn stop_ends_the_connection_and_fails_operations() {
        let fs = FakeFs::new();
        let connector = FakeConnector::new(fs);
        let sup = Supervisor::start(connector.clone(), quick());
        ready(&sup).await;
        sup.stop();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(sup.status().state, State::Disconnected);
        assert_eq!(connector.closed(), 1);
        assert_eq!(sup.run(Idem::Repeat, |b| async move { b.lstat("/").await }).await, Err(Errno::Io));
    }
}
