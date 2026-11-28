//! Healthchecks. The daemon probes on each check's interval; without a
//! daemon, compose probes while waiting on `service_healthy` dependencies.

use crate::{records, records::Record, Engine};
use hullr_core::stream::{read_frame, write_frame, Frame};
use hullr_core::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn probe_cmd(h: &HealthCheck) -> Option<Vec<String>> {
    match h.test.first().map(String::as_str) {
        Some("CMD") => Some(h.test[1..].to_vec()),
        Some("CMD-SHELL") => Some(vec!["/bin/sh".into(), "-c".into(), h.test[1..].join(" ")]),
        Some("NONE") | None => None,
        // A bare list is treated like CMD.
        Some(_) => Some(h.test.clone()),
    }
}

/// Run the healthcheck once. Ok(true) = healthy.
pub async fn probe(engine: &Engine, rec: &Record) -> Result<bool> {
    let Some(h) = &rec.healthcheck else { return Ok(true) };
    let Some(cmd) = probe_cmd(h) else { return Ok(true) };
    let spec = ExecSpec { cmd, kill_on_disconnect: true, ..Default::default() };
    let run = async {
        let mut s = engine.runtime.exec(&rec.id, &spec).await?;
        let _ = write_frame(&mut s, &Frame::CloseStdin).await;
        loop {
            match read_frame(&mut s).await? {
                Some(Frame::Exit(code)) => return Ok::<i32, Error>(code),
                Some(_) => {}
                None => return Ok(1),
            }
        }
    };
    match tokio::time::timeout(Duration::from_secs(h.timeout_secs.max(1)), run).await {
        Ok(Ok(code)) => Ok(code == 0),
        Ok(Err(_)) | Err(_) => Ok(false),
    }
}

/// Health of one running container over time, as Docker defines it.
#[derive(Debug, Clone)]
struct Tracker {
    started: Instant,
    failures: u32,
    /// The free first probe has been made.
    probed: bool,
    health: Health,
}

impl Tracker {
    fn new(now: Instant, health: Health) -> Self {
        Self { started: now, failures: 0, probed: false, health }
    }

    /// Still in the start period and never healthy so far?
    fn starting(&self, h: &HealthCheck, now: Instant) -> bool {
        self.health == Health::Starting && now - self.started < Duration::from_secs(h.start_period_secs)
    }

    /// Record a probe made at `now`. Failures during the start period do not
    /// count, nor does the extra probe made right at the start.
    fn observe(&mut self, h: &HealthCheck, now: Instant, ok: bool) -> Health {
        if ok {
            self.failures = 0;
            self.health = Health::Healthy;
        } else if !self.starting(h, now) && self.probed {
            self.failures += 1;
            if self.failures >= h.retries.max(1) {
                self.health = Health::Unhealthy;
            }
        }
        self.probed = true;
        self.health
    }

    /// How long to wait before the next probe.
    fn delay(&self, h: &HealthCheck, now: Instant) -> Duration {
        let secs = if self.starting(h, now) { h.start_interval_secs.min(h.interval_secs) } else { h.interval_secs };
        Duration::from_secs(secs.max(1))
    }
}

/// Probe until healthy; fails when the check turns unhealthy, after `limit`,
/// or when the container exits.
pub async fn wait_healthy(engine: &Engine, id: &str, limit: Duration) -> Result<()> {
    let rec = engine.find_record(id)?;
    let Some(h) = rec.healthcheck.clone() else { return Ok(()) };
    let started = Instant::now();
    let mut t = Tracker::new(started, Health::Starting);
    loop {
        if !engine.is_running(&rec.id) {
            return Err(Error::Runtime(format!("{} exited before becoming healthy", rec.name)));
        }
        let asked = Instant::now();
        let ok = probe(engine, &rec).await?;
        let health = t.observe(&h, asked, ok);
        records::set_health(&engine.paths, &rec.id, Some(health))?;
        match health {
            Health::Healthy => return Ok(()),
            Health::Unhealthy => return Err(Error::Runtime(format!("{} is unhealthy", rec.name))),
            Health::Starting if started.elapsed() > limit => {
                return Err(Error::Runtime(format!("{} did not become healthy in time", rec.name)))
            }
            Health::Starting => {}
        }
        tokio::time::sleep(t.delay(&h, Instant::now())).await;
    }
}

/// Daemon task: keep every running container's health status current. Each
/// container is probed by its own task, so a slow probe delays only itself.
pub async fn health_loop(engine: Arc<Engine>) {
    let mut tasks: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
    loop {
        tasks.retain(|_, t| !t.is_finished());
        for r in records::list(&engine.paths).unwrap_or_default() {
            if r.healthcheck.is_some() && engine.is_running(&r.id) && !tasks.contains_key(&r.id) {
                tasks.insert(r.id.clone(), tokio::spawn(watch(engine.clone(), r)));
            }
        }
        engine.collect_garbage();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Probe one container until it stops.
async fn watch(engine: Arc<Engine>, rec: Record) {
    let Some(h) = rec.healthcheck.clone() else { return };
    let run_of = |e: &Engine| e.runtime.state(&rec.id).ok().and_then(|s| s.started_at);
    let run = run_of(&engine);
    let mut t = Tracker::new(Instant::now(), rec.health.unwrap_or(Health::Starting));
    // A restarted container is a new run: end here and be watched afresh.
    while engine.is_running(&rec.id) && run_of(&engine) == run {
        let asked = Instant::now();
        let ok = probe(&engine, &rec).await.unwrap_or(false);
        if run_of(&engine) != run {
            break;
        }
        let health = t.observe(&h, asked, ok);
        let _ = records::set_health(&engine.paths, &rec.id, Some(health));
        tokio::time::sleep(t.delay(&h, Instant::now())).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_commands() {
        let h = |t: &[&str]| HealthCheck {
            test: t.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        assert_eq!(probe_cmd(&h(&["CMD", "true"])).unwrap(), vec!["true"]);
        assert_eq!(probe_cmd(&h(&["CMD-SHELL", "curl -f x"])).unwrap()[2], "curl -f x");
        assert!(probe_cmd(&h(&["NONE"])).is_none());
    }

    #[test]
    fn tracker_follows_docker_rules() {
        let h = HealthCheck { interval_secs: 10, retries: 2, start_period_secs: 20, start_interval_secs: 3, ..Default::default() };
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut t = Tracker::new(t0, Health::Starting);
        assert_eq!(t.delay(&h, at(0)).as_secs(), 3);
        assert_eq!(t.observe(&h, at(0), false), Health::Starting);
        assert_eq!(t.observe(&h, at(19), false), Health::Starting, "start period failures are free");
        assert_eq!(t.failures, 0);
        assert_eq!(t.observe(&h, at(21), false), Health::Starting);
        assert_eq!(t.delay(&h, at(21)).as_secs(), 10);
        assert_eq!(t.observe(&h, at(31), false), Health::Unhealthy);
        assert_eq!(t.observe(&h, at(41), true), Health::Healthy);
        assert_eq!(t.observe(&h, at(51), false), Health::Healthy, "one failure of two");

        // Once healthy, the start period no longer excuses failures.
        let mut t = Tracker::new(t0, Health::Starting);
        t.observe(&h, at(1), true);
        t.observe(&h, at(5), false);
        assert_eq!(t.observe(&h, at(9), false), Health::Unhealthy);

        // The probe made at the very start never counts.
        let h = HealthCheck { retries: 1, ..Default::default() };
        let mut t = Tracker::new(t0, Health::Starting);
        assert_eq!(t.observe(&h, at(0), false), Health::Starting);
        assert_eq!(t.observe(&h, at(30), false), Health::Unhealthy);
    }
}
