//! Health of a mounted machine: tells a server that is merely reconnecting from a mount that is
//! wedged (the kernel's NFS client or our server stuck while the process is alive), and recovers
//! the second.
//!
//! Touching a hung NFS mount blocks in uninterruptible I/O, so the mount is never touched from
//! this process: each probe is a short-lived `/usr/bin/stat` child with a hard timeout and a kill
//! (`StatProbe`). The server side is checked separately and directly (supervisor state plus a
//! getattr through the same code the NFS layer uses, no kernel involved), so "server unhealthy" is
//! told from "kernel client wedged".
//!
//! `Monitor` is the decision table (pure, tested with fakes); `run` drives it against an `Env`.
//!
//! | server (supervisor, self check) | mount probe | health | action |
//! |---|---|---|---|
//! | reconnecting | anything | degraded ("connecting") | none, never counted |
//! | connected, self check failed | anything | degraded ("server") | none: the supervisor owns it |
//! | healthy | ok | ok | none, counters reset |
//! | healthy | bad, fewer than `WEDGED_AFTER` in a row | degraded | none (hysteresis) |
//! | healthy | bad `WEDGED_AFTER` in a row | recovering | step 1: restart the listener |
//! | healthy | still bad `CONFIRM_AFTER_ACTION` after a step | recovering | step 2: `umount -f`, remount |
//! | healthy | still bad `CONFIRM_AFTER_ACTION` after step 2 | failed | none; back off, then start over |
//!
//! Anti-flap: at most `MAX_RECOVERIES` steps per `WINDOW`; more and the machine is failed for
//! `FAILED_BACKOFF`, during which nothing is attempted (probing goes on, slowly, and an ok probe
//! clears the failure).

use async_trait::async_trait;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// Between probes of a healthy mount.
pub const PROBE_EVERY: Duration = Duration::from_secs(12);
/// Between probes while something looks wrong (to confirm or clear it quickly).
pub const SUSPECT_EVERY: Duration = Duration::from_secs(3);
/// Between probes of a failed machine.
pub const FAILED_EVERY: Duration = Duration::from_secs(30);
/// The first probe after a mount.
pub const FIRST_PROBE_AFTER: Duration = Duration::from_secs(3);
/// A probe child that has not finished by then is killed and counts as a timeout. A healthy
/// probe is answered by our own server without reaching the machine, in a few milliseconds.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a killed probe child gets to disappear before it is set aside as stuck.
pub const KILL_GRACE: Duration = Duration::from_millis(1500);
/// Consecutive bad probes (with a healthy server) that mean "wedged".
pub const WEDGED_AFTER: u32 = 3;
/// After a recovery step, consecutive bad probes that mean "that did not help".
pub const CONFIRM_AFTER_ACTION: u32 = 2;
/// Wait after a recovery step before probing again.
pub const SETTLE: Duration = Duration::from_secs(2);
/// The direct check of the server (a getattr through the NFS layer's code) must answer within this.
pub const SERVER_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// Recovery steps allowed per `WINDOW`.
pub const MAX_RECOVERIES: usize = 4;
pub const WINDOW: Duration = Duration::from_secs(600);
/// How long a failed machine is left alone before the steps are tried again.
pub const FAILED_BACKOFF: Duration = Duration::from_secs(120);
/// Probe children that did not exit after the kill; above this no new one is started (they would pile up).
pub const MAX_STUCK_CHILDREN: usize = 3;
/// A name in the mount's root that never exists: the server answers "no such file" for it at once,
/// so the probe exercises the kernel client, the socket and our NFS layer without the machine.
pub const PROBE_NAME_PREFIX: &str = ".herdr-health-";

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub first_probe_after: Duration,
    pub probe_every: Duration,
    pub suspect_every: Duration,
    pub failed_every: Duration,
    pub wedged_after: u32,
    pub confirm_after_action: u32,
    pub settle: Duration,
    pub max_recoveries: usize,
    pub window: Duration,
    pub failed_backoff: Duration,
}

impl Config {
    pub const DEFAULT: Config = Config {
        first_probe_after: FIRST_PROBE_AFTER,
        probe_every: PROBE_EVERY,
        suspect_every: SUSPECT_EVERY,
        failed_every: FAILED_EVERY,
        wedged_after: WEDGED_AFTER,
        confirm_after_action: CONFIRM_AFTER_ACTION,
        settle: SETTLE,
        max_recoveries: MAX_RECOVERIES,
        window: WINDOW,
        failed_backoff: FAILED_BACKOFF,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Ok,
    Degraded,
    Recovering,
    Failed,
}

impl Health {
    pub fn name(self) -> &'static str {
        match self {
            Health::Ok => "ok",
            Health::Degraded => "degraded",
            Health::Recovering => "recovering",
            Health::Failed => "failed",
        }
    }
}

/// What the direct look at the server found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Server {
    /// Connected, and a getattr through the NFS layer's code answered.
    Healthy,
    /// The supervisor has no connection (connecting, backing off).
    Reconnecting,
    /// Connected, but the self check failed or timed out.
    Unhealthy,
}

/// The outcome of one mount probe child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    Ok(Duration),
    Timeout,
    /// The child ended with an unexpected error (ESTALE, EIO, ...).
    Error(String),
}

impl Probe {
    fn bad(&self) -> bool {
        !matches!(self, Probe::Ok(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Bind the listener again on the same socket (its connections end, so the client reconnects).
    RestartListener,
    /// `umount -f` our private path and mount again with a fresh armed MOUNT.
    Remount,
}

impl Step {
    pub fn name(self) -> &'static str {
        match self {
            Step::RestartListener => "restart_listener",
            Step::Remount => "remount",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub health: Health,
    pub reason: String,
    pub action: Option<Step>,
    /// When to probe next.
    pub next_in: Duration,
}

/// The decision table, with its counters. No I/O and no clock of its own.
pub struct Monitor {
    cfg: Config,
    /// Consecutive bad probes with a healthy server.
    bad: u32,
    /// The next step to try: 0 restart, 1 remount, 2 give up.
    ladder: u8,
    /// A step was taken and no probe has succeeded since.
    after_action: bool,
    actions: VecDeque<Instant>,
    failed_until: Option<Instant>,
    failed_why: &'static str,
}

impl Monitor {
    pub fn new(cfg: Config) -> Monitor {
        Monitor { cfg, bad: 0, ladder: 0, after_action: false, actions: VecDeque::new(), failed_until: None, failed_why: "" }
    }

    pub fn observe(&mut self, now: Instant, server: Server, probe: &Probe) -> Decision {
        let c = self.cfg;
        let say = |health, reason: &str, action, next_in| Decision { health, reason: reason.to_string(), action, next_in };
        match server {
            Server::Reconnecting => {
                self.bad = 0;
                say(Health::Degraded, "connecting", None, c.suspect_every)
            }
            Server::Unhealthy => {
                self.bad = 0;
                say(Health::Degraded, "server not answering", None, c.suspect_every)
            }
            Server::Healthy if !probe.bad() => {
                self.bad = 0;
                self.ladder = 0;
                self.after_action = false;
                self.failed_until = None;
                say(Health::Ok, "", None, c.probe_every)
            }
            Server::Healthy => {
                self.bad += 1;
                let detail = match probe {
                    Probe::Timeout => "mount probe timed out".to_string(),
                    Probe::Error(e) => format!("mount probe failed: {e}"),
                    Probe::Ok(_) => String::new(),
                };
                if let Some(until) = self.failed_until {
                    if now < until {
                        return say(Health::Failed, &format!("{detail}; {}", self.failed_why), None, c.failed_every);
                    }
                    self.failed_until = None;
                    self.ladder = 0;
                    self.after_action = false;
                    self.bad = 1;
                }
                let needed = if self.after_action { c.confirm_after_action } else { c.wedged_after };
                if self.bad < needed {
                    let health = if self.after_action { Health::Recovering } else { Health::Degraded };
                    return say(health, &format!("{detail} ({}/{needed})", self.bad), None, c.suspect_every);
                }
                while self.actions.front().is_some_and(|t| now.duration_since(*t) > c.window) {
                    self.actions.pop_front();
                }
                if self.ladder >= 2 || self.actions.len() >= c.max_recoveries {
                    self.failed_until = Some(now + c.failed_backoff);
                    self.failed_why = if self.ladder >= 2 { "restarting the listener and remounting did not help" } else { "too many recoveries in the last 10 minutes" };
                    return say(Health::Failed, &format!("{detail}; {}", self.failed_why), None, c.failed_every);
                }
                let step = if self.ladder == 0 { Step::RestartListener } else { Step::Remount };
                self.ladder += 1;
                self.bad = 0;
                self.after_action = true;
                self.actions.push_back(now);
                say(Health::Recovering, &format!("{detail}; {}", step.name()), Some(step), c.settle)
            }
        }
    }
}

/// What `remote.status` shows about health.
#[derive(Clone, Debug)]
pub struct Report {
    pub health: Health,
    pub reason: String,
    pub server: Option<Server>,
    pub last_probe: Option<(SystemTime, Probe)>,
    /// The last probe that succeeded.
    pub last_latency: Option<Duration>,
    pub last_action: Option<(SystemTime, Step, String)>,
    /// Recovery steps taken since the mount.
    pub recoveries: u64,
    /// Probes run, probes that were bad.
    pub probes: u64,
    pub bad_probes: u64,
}

impl Default for Report {
    fn default() -> Report {
        Report { health: Health::Ok, reason: String::new(), server: None, last_probe: None, last_latency: None, last_action: None, recoveries: 0, probes: 0, bad_probes: 0 }
    }
}

/// What the loop needs from the mounted machine. The real one is in `mod.rs`; tests use a fake.
#[async_trait]
pub trait Env: Send + Sync {
    /// False once the machine is unmounted or has lost its socket: the loop ends.
    fn mounted(&self) -> bool;
    async fn server(&self) -> Server;
    async fn probe(&self) -> Probe;
    async fn act(&self, step: Step) -> Result<(), String>;
}

pub type Cell = Arc<Mutex<Report>>;

/// Probes while mounted, until `env` says it no longer is. Never touches the mount itself.
pub async fn run(env: &dyn Env, cfg: Config, report: Cell) {
    let mut monitor = Monitor::new(cfg);
    let mut wait = cfg.first_probe_after;
    loop {
        tokio::time::sleep(wait).await;
        if !env.mounted() {
            return;
        }
        let server = env.server().await;
        let probe = env.probe().await;
        let decision = monitor.observe(Instant::now(), server, &probe);
        {
            let mut r = report.lock().unwrap();
            r.health = decision.health;
            r.reason = decision.reason.clone();
            r.server = Some(server);
            r.probes += 1;
            if probe.bad() {
                r.bad_probes += 1;
            }
            if let Probe::Ok(latency) = &probe {
                r.last_latency = Some(*latency);
            }
            r.last_probe = Some((SystemTime::now(), probe));
        }
        if let Some(step) = decision.action {
            tracing::warn!("remote files: mount is wedged ({}); step: {}", decision.reason, step.name());
            let result = env.act(step).await;
            let mut r = report.lock().unwrap();
            r.recoveries += 1;
            let text = match &result {
                Ok(()) => "done, waiting to see if it helped".to_string(),
                Err(e) => format!("failed: {e}"),
            };
            r.last_action = Some((SystemTime::now(), step, text));
            if let Err(e) = result
                && step == Step::Remount
            {
                // The machine is unmounted now (a new mount command starts afresh): nothing to probe.
                r.health = Health::Failed;
                r.reason = format!("remount failed: {e}");
                return;
            }
        } else if decision.health == Health::Ok {
            // A step that was followed by a good probe worked.
            let mut r = report.lock().unwrap();
            if let Some((_, _, text)) = r.last_action.as_mut()
                && text.starts_with("done")
            {
                *text = "recovered".to_string();
            }
        }
        wait = decision.next_in;
    }
}

/// Runs `/usr/bin/stat` on a name that does not exist in the mount's root, in a child process.
///
/// A hung NFS mount blocks the caller in uninterruptible I/O, so the caller must be a process
/// that can be abandoned. The child gets `PROBE_TIMEOUT`, then SIGKILL, then `KILL_GRACE` to go
/// away; one that does not is kept in `stuck` (and reaped later when it finally dies) and while
/// `MAX_STUCK_CHILDREN` of them exist no new probe is started: that counts as a timeout, so
/// children never pile up.
pub struct StatProbe {
    dir: PathBuf,
    /// `/usr/bin/stat -f %i`; tests use another command to have a child that hangs.
    command: (String, Vec<String>),
    timeout: Duration,
    next: AtomicU64,
    stuck: Mutex<Vec<Child>>,
    /// Children killed for taking too long (whether or not they went away at once).
    pub killed: AtomicU64,
}

impl StatProbe {
    pub fn new(dir: PathBuf, timeout: Duration) -> StatProbe {
        let command = ("/usr/bin/stat".to_string(), vec!["-f".to_string(), "%i".to_string()]);
        StatProbe { dir, command, timeout, next: AtomicU64::new(1), stuck: Mutex::new(Vec::new()), killed: AtomicU64::new(0) }
    }

    #[cfg(test)]
    fn with_command(mut self, program: &str, args: &[&str]) -> StatProbe {
        self.command = (program.to_string(), args.iter().map(|a| a.to_string()).collect());
        self
    }

    /// Children that were killed and have not exited yet.
    pub fn stuck(&self) -> usize {
        let mut list = self.stuck.lock().unwrap();
        list.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        list.len()
    }

    pub async fn run(&self) -> Probe {
        if self.stuck() >= MAX_STUCK_CHILDREN {
            return Probe::Timeout;
        }
        // A new name every time: a name the client has seen is answered from its cache.
        let name = format!("{PROBE_NAME_PREFIX}{}-{}", std::process::id(), self.next.fetch_add(1, Ordering::Relaxed));
        let path = self.dir.join(name);
        let started = Instant::now();
        let mut child = match Command::new(&self.command.0).args(&self.command.1).arg(&path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => return Probe::Error(format!("cannot run {}: {e}", self.command.0)),
        };
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let mut text = String::new();
                    if let Some(mut e) = child.stderr.take() {
                        use std::io::Read;
                        let _ = e.read_to_string(&mut text);
                    }
                    return classify(status.success(), &text, started.elapsed());
                }
                Ok(None) if started.elapsed() >= self.timeout => break,
                Ok(None) => tokio::time::sleep(Duration::from_millis(10)).await,
                Err(e) => return Probe::Error(format!("stat child: {e}")),
            }
        }
        let _ = child.kill();
        self.killed.fetch_add(1, Ordering::Relaxed);
        let until = Instant::now() + KILL_GRACE;
        while Instant::now() < until {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return Probe::Timeout;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        self.stuck.lock().unwrap().push(child);
        Probe::Timeout
    }
}

/// `stat` of the missing name must fail with "No such file or directory" (that is the success);
/// anything else (a stale handle, an I/O error) is a bad mount.
fn classify(success: bool, stderr: &str, took: Duration) -> Probe {
    if success || stderr.contains("No such file or directory") {
        Probe::Ok(took)
    } else {
        Probe::Error(stderr.trim().lines().next().unwrap_or("stat failed").to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Probe = Probe::Timeout;

    fn ok() -> Probe {
        Probe::Ok(Duration::from_millis(4))
    }

    fn mon() -> (Monitor, Instant) {
        (Monitor::new(Config::DEFAULT), Instant::now())
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn a_healthy_mount_is_probed_slowly() {
        let (mut m, t) = mon();
        let d = m.observe(t, Server::Healthy, &ok());
        assert_eq!((d.health, d.action, d.next_in), (Health::Ok, None, PROBE_EVERY));
    }

    #[test]
    fn a_reconnecting_server_is_fine_and_never_counts_towards_a_wedge() {
        let (mut m, t) = mon();
        for i in 0..20 {
            let d = m.observe(t + secs(i), Server::Reconnecting, &T);
            assert_eq!((d.health, d.action), (Health::Degraded, None));
            assert_eq!(d.reason, "connecting");
        }
        // Back up: two bad probes are still only suspicious, the old ones did not count.
        let d = m.observe(t + secs(30), Server::Healthy, &T);
        assert_eq!((d.health, d.action), (Health::Degraded, None));
    }

    #[test]
    fn an_unhealthy_server_is_the_supervisors_business() {
        let (mut m, t) = mon();
        for i in 0..10 {
            let d = m.observe(t + secs(i), Server::Unhealthy, &T);
            assert_eq!((d.health, d.action), (Health::Degraded, None));
        }
    }

    #[test]
    fn one_or_two_timeouts_are_not_a_wedge_and_one_good_probe_clears_them() {
        let (mut m, t) = mon();
        assert_eq!(m.observe(t, Server::Healthy, &T).action, None);
        assert_eq!(m.observe(t + secs(3), Server::Healthy, &T).action, None);
        let d = m.observe(t + secs(6), Server::Healthy, &ok());
        assert_eq!(d.health, Health::Ok);
        // The count starts again.
        assert_eq!(m.observe(t + secs(9), Server::Healthy, &T).action, None);
        assert_eq!(m.observe(t + secs(12), Server::Healthy, &T).action, None);
    }

    #[test]
    fn a_wedge_is_recovered_in_order_restart_then_remount_then_failed() {
        let (mut m, t) = mon();
        let mut acts = Vec::new();
        let mut first_failed = None;
        for i in 0..30 {
            let d = m.observe(t + secs(i * 3), Server::Healthy, &T);
            if let Some(a) = d.action {
                acts.push((i, a));
            }
            if d.health == Health::Failed && first_failed.is_none() {
                first_failed = Some((i, d.reason));
            }
        }
        assert_eq!(acts, vec![(2, Step::RestartListener), (4, Step::Remount)]);
        let (at, why) = first_failed.unwrap();
        assert_eq!(at, 6);
        assert!(why.contains("did not help"), "{why}");
    }

    #[test]
    fn a_step_that_works_ends_recovery_and_the_next_wedge_starts_from_the_first_step() {
        let (mut m, t) = mon();
        for i in 0..2 {
            m.observe(t + secs(i), Server::Healthy, &T);
        }
        let d = m.observe(t + secs(2), Server::Healthy, &T);
        assert_eq!((d.health, d.action, d.next_in), (Health::Recovering, Some(Step::RestartListener), SETTLE));
        assert_eq!(m.observe(t + secs(5), Server::Healthy, &ok()).health, Health::Ok);
        for i in 0..2 {
            m.observe(t + secs(100 + i), Server::Healthy, &T);
        }
        assert_eq!(m.observe(t + secs(102), Server::Healthy, &T).action, Some(Step::RestartListener));
    }

    #[test]
    fn after_a_step_fewer_probes_confirm_that_it_did_not_help() {
        let (mut m, t) = mon();
        for i in 0..3 {
            m.observe(t + secs(i), Server::Healthy, &T);
        }
        let first = m.observe(t + secs(10), Server::Healthy, &T);
        assert_eq!((first.health, first.action), (Health::Recovering, None));
        assert_eq!(m.observe(t + secs(13), Server::Healthy, &T).action, Some(Step::Remount));
    }

    #[test]
    fn a_mount_that_keeps_wedging_is_failed_instead_of_flapping() {
        let (mut m, t) = mon();
        let mut now = t;
        let mut steps = 0;
        // Wedge, restart works, wedge again, restart works, ... : each cycle is one step.
        let mut failed_at = None;
        for cycle in 0..10 {
            for _ in 0..3 {
                now += secs(3);
                let d = m.observe(now, Server::Healthy, &T);
                if d.action.is_some() {
                    steps += 1;
                }
                if d.health == Health::Failed && failed_at.is_none() {
                    failed_at = Some(cycle);
                }
            }
            now += secs(5);
            m.observe(now, Server::Healthy, &ok());
        }
        assert_eq!(steps, MAX_RECOVERIES);
        assert!(failed_at.is_some());
    }

    #[test]
    fn a_failed_machine_is_left_alone_for_the_backoff_then_tried_again_and_clears_on_a_good_probe() {
        let (mut m, t) = mon();
        let mut now = t;
        let mut acts = 0;
        for _ in 0..12 {
            now += secs(3);
            if m.observe(now, Server::Healthy, &T).action.is_some() {
                acts += 1;
            }
        }
        assert_eq!(acts, 2);
        // Inside the backoff nothing is attempted however long it stays bad.
        for _ in 0..10 {
            now += secs(10);
            let d = m.observe(now, Server::Healthy, &T);
            assert_eq!((d.health, d.action), (Health::Failed, None));
            assert_eq!(d.next_in, FAILED_EVERY);
        }
        // After it, the ladder starts again (the window still allows two more steps).
        now += FAILED_BACKOFF;
        let mut again = Vec::new();
        for _ in 0..6 {
            now += secs(3);
            if let Some(a) = m.observe(now, Server::Healthy, &T).action {
                again.push(a);
            }
        }
        assert_eq!(again, vec![Step::RestartListener, Step::Remount]);
        // A good probe clears the failure at once.
        assert_eq!(m.observe(now + secs(3), Server::Healthy, &ok()).health, Health::Ok);
    }

    #[test]
    fn old_steps_leave_the_window() {
        let (mut m, t) = mon();
        let mut now = t;
        let mut steps = 0;
        for _ in 0..8 {
            for _ in 0..3 {
                now += secs(3);
                if m.observe(now, Server::Healthy, &T).action.is_some() {
                    steps += 1;
                }
            }
            now += secs(5);
            m.observe(now, Server::Healthy, &ok());
            now += WINDOW + secs(1);
        }
        // One step per cycle, and the window is empty at every new wedge.
        assert_eq!(steps, 8);
    }

    #[test]
    fn an_error_from_the_mount_counts_like_a_timeout() {
        let (mut m, t) = mon();
        let e = Probe::Error("Stale NFS file handle".into());
        m.observe(t, Server::Healthy, &e);
        m.observe(t + secs(3), Server::Healthy, &e);
        let d = m.observe(t + secs(6), Server::Healthy, &e);
        assert_eq!(d.action, Some(Step::RestartListener));
        assert!(d.reason.contains("Stale NFS"), "{}", d.reason);
    }

    #[test]
    fn stat_output_is_classified() {
        assert!(matches!(classify(false, "stat: /m/.herdr-health-1-1: stat: No such file or directory\n", Duration::ZERO), Probe::Ok(_)));
        assert!(matches!(classify(true, "", Duration::ZERO), Probe::Ok(_)));
        assert_eq!(classify(false, "stat: x: Stale NFS file handle\n", Duration::ZERO), Probe::Error("stat: x: Stale NFS file handle".into()));
        assert!(matches!(classify(false, "", Duration::ZERO), Probe::Error(_)));
    }

    /// A scripted machine for the loop: the probe and server answers are queues.
    struct Fake {
        mounted: Mutex<bool>,
        server: Mutex<Server>,
        probes: Mutex<VecDeque<Probe>>,
        acts: Mutex<Vec<Step>>,
        act_result: Mutex<Result<(), String>>,
        /// A step "fixes" the mount: later probes are ok.
        fix_with: Mutex<Option<Step>>,
        fixed: Mutex<bool>,
    }

    #[async_trait]
    impl Env for Fake {
        fn mounted(&self) -> bool {
            *self.mounted.lock().unwrap()
        }
        async fn server(&self) -> Server {
            *self.server.lock().unwrap()
        }
        async fn probe(&self) -> Probe {
            if *self.fixed.lock().unwrap() {
                return ok();
            }
            self.probes.lock().unwrap().pop_front().unwrap_or(Probe::Timeout)
        }
        async fn act(&self, step: Step) -> Result<(), String> {
            self.acts.lock().unwrap().push(step);
            if *self.fix_with.lock().unwrap() == Some(step) {
                *self.fixed.lock().unwrap() = true;
            }
            self.act_result.lock().unwrap().clone()
        }
    }

    fn fake(fix_with: Option<Step>) -> Arc<Fake> {
        Arc::new(Fake {
            mounted: Mutex::new(true),
            server: Mutex::new(Server::Healthy),
            probes: Mutex::new(VecDeque::new()),
            acts: Mutex::new(Vec::new()),
            act_result: Mutex::new(Ok(())),
            fix_with: Mutex::new(fix_with),
            fixed: Mutex::new(false),
        })
    }

    fn quick() -> Config {
        let ms = Duration::from_millis;
        Config { first_probe_after: ms(5), probe_every: ms(5), suspect_every: ms(5), failed_every: ms(5), settle: ms(5), failed_backoff: ms(60_000), ..Config::DEFAULT }
    }

    async fn drive(env: &Arc<Fake>, cfg: Config, for_ms: u64) -> Cell {
        let report: Cell = Arc::default();
        let (e, r) = (env.clone(), report.clone());
        let task = tokio::spawn(async move { run(&*e, cfg, r).await });
        tokio::time::sleep(Duration::from_millis(for_ms)).await;
        *env.mounted.lock().unwrap() = false;
        let _ = tokio::time::timeout(Duration::from_millis(500), task).await;
        report
    }

    #[tokio::test]
    async fn the_loop_restarts_the_listener_and_reports_the_recovery() {
        let env = fake(Some(Step::RestartListener));
        let report = drive(&env, quick(), 150).await;
        assert_eq!(*env.acts.lock().unwrap(), vec![Step::RestartListener]);
        let r = report.lock().unwrap();
        assert_eq!((r.health, r.recoveries), (Health::Ok, 1));
        assert_eq!(r.last_action.as_ref().map(|a| (a.1, a.2.as_str())), Some((Step::RestartListener, "recovered")));
        assert!(r.last_latency.is_some() && r.last_probe.is_some());
    }

    #[tokio::test]
    async fn the_loop_goes_on_to_the_remount_when_the_restart_did_not_help() {
        let env = fake(Some(Step::Remount));
        let report = drive(&env, quick(), 250).await;
        assert_eq!(*env.acts.lock().unwrap(), vec![Step::RestartListener, Step::Remount]);
        assert_eq!(report.lock().unwrap().health, Health::Ok);
    }

    #[tokio::test]
    async fn nothing_helps_so_the_machine_is_failed_with_a_reason_and_left_alone() {
        let env = fake(None);
        let report = drive(&env, quick(), 400).await;
        assert_eq!(*env.acts.lock().unwrap(), vec![Step::RestartListener, Step::Remount]);
        let r = report.lock().unwrap();
        assert_eq!(r.health, Health::Failed);
        assert!(r.reason.contains("did not help"), "{}", r.reason);
        assert!(r.bad_probes >= 8);
    }

    #[tokio::test]
    async fn a_failed_remount_is_a_failed_machine() {
        let env = fake(None);
        *env.act_result.lock().unwrap() = Err("mount_nfs failed".into());
        let report = drive(&env, quick(), 150).await;
        let r = report.lock().unwrap();
        assert_eq!(r.health, Health::Failed);
        assert!(r.reason.contains("remount failed: mount_nfs failed"), "{}", r.reason);
    }

    #[tokio::test]
    async fn a_reconnecting_server_gets_no_action_however_long_it_takes() {
        let env = fake(None);
        *env.server.lock().unwrap() = Server::Reconnecting;
        let report = drive(&env, quick(), 200).await;
        assert!(env.acts.lock().unwrap().is_empty());
        let r = report.lock().unwrap();
        assert_eq!((r.health, r.reason.as_str()), (Health::Degraded, "connecting"));
    }

    #[tokio::test]
    async fn the_loop_ends_when_the_machine_is_unmounted() {
        let env = fake(None);
        *env.mounted.lock().unwrap() = false;
        let report: Cell = Arc::default();
        tokio::time::timeout(Duration::from_millis(500), run(&*env, quick(), report.clone())).await.expect("ends");
        assert_eq!(report.lock().unwrap().probes, 0);
    }

    #[tokio::test]
    async fn a_missing_name_is_the_healthy_answer() {
        let probe = StatProbe::new(std::env::temp_dir().join("herdr-no-such-dir"), Duration::from_secs(2));
        let started = Instant::now();
        assert!(matches!(probe.run().await, Probe::Ok(_)));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!((probe.stuck(), probe.killed.load(Ordering::Relaxed)), (0, 0));
    }

    #[tokio::test]
    async fn a_hung_child_is_killed_at_the_timeout_and_reaped() {
        let probe = StatProbe::new(PathBuf::from("/nonexistent"), Duration::from_millis(150)).with_command("/bin/sh", &["-c", "exec sleep 30"]);
        let started = Instant::now();
        assert_eq!(probe.run().await, Probe::Timeout);
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(150) && took < Duration::from_secs(2), "{took:?}");
        assert_eq!((probe.killed.load(Ordering::Relaxed), probe.stuck()), (1, 0));
    }

    #[tokio::test]
    async fn children_that_will_not_die_do_not_pile_up() {
        let probe = StatProbe::new(PathBuf::from("/nonexistent"), Duration::from_millis(100)).with_command("/bin/sh", &["-c", "exec sleep 30"]);
        // Pretend the kernel keeps MAX_STUCK_CHILDREN of them in uninterruptible I/O.
        for _ in 0..MAX_STUCK_CHILDREN {
            probe.stuck.lock().unwrap().push(Command::new("/bin/sleep").arg("30").spawn().unwrap());
        }
        let started = Instant::now();
        assert_eq!(probe.run().await, Probe::Timeout);
        // No new child was started: no kill, no wait.
        assert_eq!(probe.killed.load(Ordering::Relaxed), 0);
        assert!(started.elapsed() < Duration::from_millis(50));
        assert_eq!(probe.stuck(), MAX_STUCK_CHILDREN);
        // They are reaped once they do go: the probe works again.
        for c in probe.stuck.lock().unwrap().iter_mut() {
            let _ = c.kill();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(probe.stuck(), 0);
        assert_eq!(probe.run().await, Probe::Timeout);
        assert_eq!(probe.killed.load(Ordering::Relaxed), 1);
    }
}
