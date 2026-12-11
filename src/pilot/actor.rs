// SPDX-License-Identifier: GPL-3.0-only

//! One actor per distribution owns its WSL commands, retry and disk operation.

use std::{future::Future, io, path::PathBuf, pin::Pin, sync::Arc, time::Duration};

use tokio::{
    sync::{Mutex, OwnedMutexGuard, mpsc, oneshot, watch},
    task::JoinHandle,
    time::{self, Instant, MissedTickBehavior},
};

use super::{
    controller::Login,
    journal::{self, Saved},
    protocol::{Activity, Actual, Keepalive, Operation, Status},
};

pub type Work<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

pub trait Backend: Send + Sync + 'static {
    fn spawn_keepalive(&self) -> io::Result<Session>;
    fn startup_mounts(&self) -> Work<io::Result<()>>;
    fn observe(&self) -> Work<Actual>;
    fn start(&self, login: bool) -> Work<io::Result<()>>;
    fn terminate(&self) -> Work<io::Result<()>>;
    fn prepare_login(&self) -> Work<io::Result<()>>;
    fn compact(&self) -> Work<io::Result<()>>;
    fn compact_with_progress(&self, _progress: watch::Sender<Option<u8>>) -> Work<io::Result<()>> {
        self.compact()
    }
}

pub struct Session {
    pub cancel: oneshot::Sender<()>,
    pub ready: watch::Receiver<bool>,
    pub task: JoinHandle<io::Result<()>>,
}

type Reply = oneshot::Sender<io::Result<bool>>;

struct Request {
    operation: Operation,
    reply: Reply,
    restart: Option<OwnedMutexGuard<()>>,
}

#[derive(Clone)]
pub struct Client {
    commands: mpsc::Sender<Request>,
    state: watch::Receiver<Status>,
    restart: Arc<Mutex<()>>,
}

impl Client {
    pub async fn apply(&self, operation: Operation) -> io::Result<bool> {
        let restart = if operation == Operation::Restart {
            if self.state.borrow().operation != Activity::Idle {
                return Err(operation_busy());
            }
            // The actor owns this reservation after enqueue. A dropped pipe/CLI
            // waiter must not allow a second restart while the first is running.
            Some(
                self.restart
                    .clone()
                    .try_lock_owned()
                    .map_err(|_| operation_busy())?,
            )
        } else {
            None
        };
        let (reply, result) = oneshot::channel();
        self.commands
            .send(Request {
                operation,
                reply,
                restart,
            })
            .await
            .map_err(channel_closed)?;
        result.await.map_err(channel_closed)?
    }

    pub fn subscribe(&self) -> watch::Receiver<Status> {
        self.state.clone()
    }
}

fn channel_closed(_: impl std::fmt::Debug) -> io::Error {
    io::Error::other("WSL Pilot controller exited")
}

fn operation_busy() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "WSL operation in progress")
}

pub fn start<B: Backend>(backend: Arc<B>, path: PathBuf, legacy_login: bool) -> io::Result<Client> {
    let saved = journal::read(&path, legacy_login)?;
    let (commands, requests) = mpsc::channel(16);
    let mut status = Status::offline(Actual::Unknown, saved.preferences);
    status.background_running = true;
    status.keepalive = if saved.preferences.keepalive {
        Keepalive::Waiting
    } else {
        Keepalive::Disabled
    };
    let (publish, state) = watch::channel(status);
    let actor = Actor {
        backend,
        path,
        saved,
        status,
        publish,
        child: None,
        retry: None,
        failures: 0,
        // A persisted incomplete Stop cannot prove the old session was reaped.
        stop_requires_terminate: saved.pending_stop,
        compaction: None,
    };
    tokio::spawn(actor.run(requests));
    Ok(Client {
        commands,
        state,
        restart: Arc::new(Mutex::new(())),
    })
}

struct Actor<B> {
    backend: Arc<B>,
    path: PathBuf,
    saved: Saved,
    status: Status,
    publish: watch::Sender<Status>,
    child: Option<(Session, Instant, bool)>,
    retry: Option<(Instant, bool)>,
    failures: u32,
    // Native cleanup failed or was interrupted. The pending-stop journal
    // keeps the barrier durable; an observation alone cannot clear it.
    stop_requires_terminate: bool,
    compaction: Option<Compaction>,
}

struct Compaction {
    task: JoinHandle<io::Result<()>>,
    reply: Reply,
    progress: watch::Receiver<Option<u8>>,
}

fn pending_compaction_percent(prior: Option<u8>, incoming: Option<u8>) -> Option<u8> {
    prior.max(incoming.map(|value| value.min(99)))
}

impl<B: Backend> Actor<B> {
    fn publish(&mut self) {
        let prefs = self.saved.preferences;
        self.status.login_startup = prefs.login != Login::Off;
        self.status.keepalive_enabled = prefs.keepalive;
        self.status.keepalive = if !prefs.keepalive {
            Keepalive::Disabled
        } else if self.retry.is_some() {
            Keepalive::Retrying
        } else if let Some((child, _, _)) = &self.child {
            if *child.ready.borrow() {
                Keepalive::Running
            } else {
                Keepalive::Starting
            }
        } else {
            Keepalive::Waiting
        };
        self.publish.send_if_modified(|current| {
            if *current == self.status {
                return false;
            }
            *current = self.status;
            true
        });
    }

    async fn run(mut self, mut requests: mpsc::Receiver<Request>) {
        if self.saved.pending_stop {
            // A crash before confirmation retains the stop barrier.
            if let Err(error) = self.stop().await {
                tracing::warn!(%error, "could not finish interrupted WSL stop");
            }
            self.publish();
        }
        let mut tick = time::interval(Duration::from_millis(750));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut next_probe = Instant::now();
        loop {
            tokio::select! {
                request = requests.recv() => {
                    let Some(Request { operation, reply, restart }) = request else { break; };
                    if operation == Operation::Compact {
                        if let Err(error) = self.begin_compaction(reply).await {
                            let (reply, error) = *error;
                            let _ = reply.send(Err(error));
                        }
                    } else {
                        let result = self.apply(operation).await;
                        self.publish();
                        drop(restart);
                        let _ = reply.send(result);
                    }
                }
                _ = tick.tick() => {
                    if self.compaction.as_ref().is_some_and(|work| work.task.is_finished()) {
                        let Compaction { task, reply, .. } = self.compaction.take().unwrap();
                        let result = task.await.map_err(io::Error::other).and_then(|result| result);
                        self.status.actual = self.backend.observe().await;
                        self.status.operation = Activity::Idle;
                        self.status.compact_percent = result.is_ok().then_some(100);
                        self.status.compact_failed = result.is_err();
                        self.publish();
                        let _ = reply.send(result.map(|()| false));
                    } else if let Some(work) = self.compaction.as_mut() {
                        let sample = *work.progress.borrow_and_update();
                        self.status.compact_percent =
                            pending_compaction_percent(self.status.compact_percent, sample);
                    }
                    if self.compaction.is_none() {
                        self.check_child().await;
                        if Instant::now() >= next_probe {
                            next_probe = Instant::now() + Duration::from_secs(4);
                            self.probe().await;
                        }
                        if let Some((deadline, recover)) = self.retry
                            && deadline <= Instant::now()
                        {
                            self.retry = None;
                            if recover || self.backend.observe().await == Actual::Running {
                                self.spawn(recover).await;
                            }
                        }
                    }
                    self.publish();
                }
            }
        }
    }

    fn save(&mut self, saved: Saved) -> io::Result<()> {
        if self.saved != saved {
            journal::write(&self.path, saved)?;
            self.saved = saved;
        }
        Ok(())
    }

    async fn apply(&mut self, operation: Operation) -> io::Result<bool> {
        let mut saved = self.saved;
        match operation {
            Operation::Start => self.start_instance(None).await?,
            Operation::Stop => self.stop().await?,
            Operation::Restart => self.restart().await?,
            Operation::Keepalive(enabled) => {
                if enabled
                    && !saved.preferences.keepalive
                    && saved.preferences.login != Login::Pilot
                {
                    self.backend.prepare_login().await?;
                }
                saved.preferences.keepalive = enabled;
                self.save(saved)?;
                if enabled && self.compaction.is_none() && !self.saved.pending_stop {
                    self.probe().await;
                } else if !enabled {
                    self.release().await?;
                }
            }
            Operation::LoginStartup(enabled) => {
                if enabled && saved.preferences.login != Login::Pilot {
                    self.backend.prepare_login().await?;
                }
                let auto_enabled = saved.preferences.set_login(enabled);
                self.save(saved)?;
                if auto_enabled && self.compaction.is_none() && !self.saved.pending_stop {
                    self.probe().await;
                }
                return Ok(auto_enabled);
            }
            Operation::Logon { session, legacy } => {
                let source = if legacy { Login::Legacy } else { Login::Pilot };
                if saved.last_login == Some(session) || !saved.preferences.starts_at_login(source) {
                    return Ok(false);
                }
                if self.compaction.is_some() || self.saved.pending_stop {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "WSL operation in progress",
                    ));
                }
                self.start_instance(Some(session)).await?;
            }
            Operation::Status => {
                self.status.actual = self.backend.observe().await;
            }
            Operation::Watch | Operation::Snapshot | Operation::Compact | Operation::Shutdown => {
                unreachable!("handled by the caller")
            }
        }
        Ok(false)
    }

    async fn probe(&mut self) {
        self.status.actual = self.backend.observe().await;
        if self.saved.pending_stop
            && !self.stop_requires_terminate
            && self.status.actual == Actual::Stopped
        {
            let saved = Saved {
                pending_stop: false,
                ..self.saved
            };
            if let Err(error) = self.save(saved) {
                tracing::warn!(%error, "could not record confirmed WSL stop");
            }
        }
        if !self.saved.pending_stop
            && self.child.is_none()
            && self.retry.is_none()
            && self.saved.preferences.attach(self.status.actual)
        {
            self.spawn(false).await;
        }
    }

    async fn spawn(&mut self, recover: bool) {
        debug_assert!(
            self.child.is_none() && self.compaction.is_none() && !self.saved.pending_stop
        );
        if let Err(error) = self.backend.startup_mounts().await {
            tracing::warn!(%error, "WSL keepalive blocked by startup mounts");
            self.backoff(recover);
            return;
        }
        if !recover {
            self.status.actual = self.backend.observe().await;
            if self.status.actual != Actual::Running {
                return;
            }
        }
        match self.backend.spawn_keepalive() {
            Ok(child) => self.child = Some((child, Instant::now(), recover)),
            Err(error) => {
                tracing::warn!(%error, "could not launch WSL keepalive");
                self.backoff(recover);
            }
        }
    }

    fn backoff(&mut self, recover: bool) {
        let seconds = (1_u64 << self.failures.min(6)).min(60);
        self.failures = self.failures.saturating_add(1);
        self.retry = Some((Instant::now() + Duration::from_secs(seconds), recover));
    }

    async fn check_child(&mut self) {
        if self
            .child
            .as_ref()
            .is_some_and(|(child, _, _)| child.task.is_finished())
        {
            let (child, started, recovery) = self.child.take().unwrap();
            let recover = recovery || *child.ready.borrow();
            if let Ok(Err(error)) = child.task.await {
                tracing::warn!(%error, "WSL keepalive exited");
            }
            self.status.actual = self.backend.observe().await;
            if started.elapsed() >= Duration::from_secs(30) {
                self.failures = 0;
            }
            self.backoff(recover);
        }
    }

    async fn release(&mut self) -> io::Result<()> {
        self.retry = None;
        self.failures = 0;
        if let Some((child, _, _)) = self.child.take() {
            let _ = child.cancel.send(());
            child.task.await.map_err(io::Error::other)??;
        }
        Ok(())
    }

    async fn start_instance(&mut self, login_session: Option<i64>) -> io::Result<()> {
        if self.compaction.is_some() || self.saved.pending_stop {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "WSL operation in progress",
            ));
        }
        self.status.actual = self.backend.observe().await;
        if self.status.actual == Actual::Running && login_session.is_none() {
            self.probe().await;
            return Ok(());
        }

        self.start_checked(login_session).await
    }

    async fn start_checked(&mut self, login_session: Option<i64>) -> io::Result<()> {
        self.status.compact_percent = None;
        self.status.compact_failed = false;
        self.status.operation = Activity::Starting;
        self.publish();
        if let Err(error) = self.backend.startup_mounts().await {
            self.status.operation = Activity::Idle;
            return Err(error);
        }
        if let Some(session) = login_session
            && let Err(error) = self.save(Saved {
                last_login: Some(session),
                ..self.saved
            })
        {
            self.status.operation = Activity::Idle;
            return Err(error);
        }
        let result = self.backend.start(login_session.is_some()).await;
        self.probe().await;
        self.status.operation = Activity::Idle;
        result?;
        if self.status.actual != Actual::Running {
            return Err(io::Error::other(
                "Windows did not confirm the distribution started",
            ));
        }
        Ok(())
    }

    async fn restart(&mut self) -> io::Result<()> {
        if self.compaction.is_some() || self.saved.pending_stop {
            return Err(operation_busy());
        }
        self.status.actual = self.backend.observe().await;
        let result = match self.status.actual {
            Actual::Unknown => Err(io::Error::other(
                "could not confirm distribution state; not restarting",
            )),
            Actual::Stopped => {
                // This also disarms any scheduled keepalive recovery from
                // the previous instance before starting it deliberately.
                self.release().await?;
                self.start_checked(None).await
            }
            Actual::Running => {
                self.status.operation = Activity::Stopping;
                self.publish();
                self.restart_running().await
            }
        };
        self.status.operation = Activity::Idle;
        result
    }

    async fn restart_running(&mut self) -> io::Result<()> {
        // Fail before stopping the running instance when a configured
        // startup dependency is already unavailable.
        self.backend.startup_mounts().await.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("restart stopped before terminating: {error}"),
            )
        })?;
        self.stop_inner(true).await?;
        // This verifies again after termination; the required mount could
        // disappear when the WSL instance (or its last user) exits.
        self.start_checked(None).await.map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("distribution stopped; subsequent start could not be confirmed: {error}"),
            )
        })
    }

    async fn stop(&mut self) -> io::Result<()> {
        self.stop_inner(false).await
    }

    async fn stop_inner(&mut self, strict: bool) -> io::Result<()> {
        if self.compaction.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "WSL disk is being compacted",
            ));
        }
        self.save(Saved {
            pending_stop: true,
            ..self.saved
        })?;
        self.status.operation = Activity::Stopping;
        self.publish();
        // Even if releasing the client reports an error, terminate still has
        // to finish ahead of any successor command.
        self.status.compact_percent = None;
        self.status.compact_failed = false;
        let release = self.release().await;
        let result = self.backend.terminate().await;
        self.status.actual = if release.is_err() || (strict && result.is_err()) {
            self.backend.observe().await
        } else {
            self.wait_for_stopped(if strict {
                Duration::ZERO
            } else {
                Duration::from_secs(2)
            })
            .await
        };
        self.status.operation = Activity::Idle;
        if let Err(error) = release {
            // The actor no longer owns a usable session handle. Keep the
            // durable Stop intent; no tick may rearm from one list sample.
            self.stop_requires_terminate = true;
            return Err(error);
        }
        if self.status.actual != Actual::Stopped {
            self.stop_requires_terminate = true;
            return result.and(Err(io::Error::other(
                "Windows did not confirm the distribution stopped",
            )));
        }
        let verdict = if strict || self.stop_requires_terminate {
            result
        } else {
            // Preserve ordinary Stop idempotency for an already-stopped
            // instance when our session is known reaped or there was none.
            Ok(())
        };
        if self.stop_requires_terminate && verdict.is_err() {
            return verdict;
        }
        self.save(Saved {
            pending_stop: false,
            ..self.saved
        })?;
        self.stop_requires_terminate = false;
        verdict
    }

    async fn wait_for_stopped(&self, confirmation_interval: Duration) -> Actual {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut confirm_at = None;
        loop {
            let Ok(actual) = time::timeout_at(deadline, self.backend.observe()).await else {
                return Actual::Unknown;
            };
            let now = Instant::now();
            if actual == Actual::Stopped {
                let confirm_at = *confirm_at.get_or_insert(now + confirmation_interval);
                if now >= confirm_at {
                    return Actual::Stopped;
                }
                if now >= deadline {
                    return Actual::Unknown;
                }
                time::sleep_until(confirm_at.min(deadline)).await;
            } else {
                if now >= deadline {
                    return actual;
                }
                confirm_at = None;
                time::sleep_until((now + Duration::from_millis(250)).min(deadline)).await;
            }
        }
    }

    async fn begin_compaction(&mut self, reply: Reply) -> Result<(), Box<(Reply, io::Error)>> {
        if self.compaction.is_some() || self.saved.pending_stop {
            return Err(Box::new((
                reply,
                io::Error::new(io::ErrorKind::WouldBlock, "WSL operation in progress"),
            )));
        }
        self.status.compact_percent = None;
        self.status.compact_failed = false;
        self.status.actual = self.backend.observe().await;
        if self.status.actual != Actual::Stopped {
            self.publish();
            return Err(Box::new((
                reply,
                io::Error::other("Windows must confirm the distribution is stopped"),
            )));
        }
        if let Err(error) = self.release().await {
            self.publish();
            return Err(Box::new((reply, error)));
        }
        let (progress, samples) = watch::channel(None);
        let work = self.backend.compact_with_progress(progress);
        self.compaction = Some(Compaction {
            task: tokio::spawn(work),
            reply,
            progress: samples,
        });
        self.status.operation = Activity::Compacting;
        self.publish();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    struct Fake {
        running: Arc<AtomicBool>,
        live: Arc<AtomicUsize>,
        spawns: AtomicUsize,
        starts: AtomicUsize,
        stops: AtomicUsize,
        registrations: AtomicUsize,
        compactions: Arc<AtomicUsize>,
        crash: Arc<tokio::sync::Notify>,
        finish_disk: Arc<tokio::sync::Notify>,
        fail_disk: AtomicBool,
        finish_stop: Arc<tokio::sync::Notify>,
        pause_stop: AtomicBool,
        block_startup_mounts: AtomicBool,
        stop_during_startup_mounts: AtomicBool,
        fail_stop: AtomicBool,
        observe_unknown: AtomicBool,
        release_fault: AtomicUsize,
        stop_samples: std::sync::Mutex<std::collections::VecDeque<Actual>>,
    }

    impl Backend for Fake {
        fn startup_mounts(&self) -> Work<io::Result<()>> {
            let blocked = self.block_startup_mounts.load(Ordering::SeqCst);
            let stopped = self.stop_during_startup_mounts.load(Ordering::SeqCst);
            let running = self.running.clone();
            Box::pin(async move {
                if blocked {
                    Err(io::ErrorKind::TimedOut.into())
                } else {
                    if stopped {
                        running.store(false, Ordering::SeqCst);
                    }
                    Ok(())
                }
            })
        }

        fn spawn_keepalive(&self) -> io::Result<Session> {
            self.spawns.fetch_add(1, Ordering::SeqCst);
            assert_eq!(
                self.live.fetch_add(1, Ordering::SeqCst),
                0,
                "duplicate keepalive"
            );
            self.running.store(true, Ordering::SeqCst);
            let (cancel, cancelled) = oneshot::channel();
            let (_ready, ready) = watch::channel(true);
            let crash = self.crash.clone();
            let live = self.live.clone();
            let release_fault = self.release_fault.load(Ordering::SeqCst);
            let task = tokio::spawn(async move {
                tokio::select! {
                    _ = cancelled => {}
                    _ = crash.notified() => {}
                }
                live.fetch_sub(1, Ordering::SeqCst);
                match release_fault {
                    1 => Err(io::Error::other("fixture wait I/O failed")),
                    2 => Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "fixture wait timed out",
                    )),
                    3 => panic!("fixture keepalive worker panic"),
                    _ => Ok(()),
                }
            });
            Ok(Session {
                cancel,
                ready,
                task,
            })
        }

        fn observe(&self) -> Work<Actual> {
            let running = self.running.clone();
            let unknown = self.observe_unknown.load(Ordering::SeqCst);
            let scripted = if self.stops.load(Ordering::SeqCst) > 0 {
                self.stop_samples.lock().unwrap().pop_front()
            } else {
                None
            };
            Box::pin(async move {
                if let Some(actual) = scripted {
                    actual
                } else if unknown {
                    Actual::Unknown
                } else if running.load(Ordering::SeqCst) {
                    Actual::Running
                } else {
                    Actual::Stopped
                }
            })
        }

        fn start(&self, _: bool) -> Work<io::Result<()>> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            self.running.store(true, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }

        fn terminate(&self) -> Work<io::Result<()>> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            assert_eq!(self.live.load(Ordering::SeqCst), 0);
            let running = self.running.clone();
            let finish = self.finish_stop.clone();
            let pause = self.pause_stop.load(Ordering::SeqCst);
            let fail = self.fail_stop.load(Ordering::SeqCst);
            Box::pin(async move {
                if pause {
                    finish.notified().await;
                }
                running.store(false, Ordering::SeqCst);
                if fail {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    Ok(())
                }
            })
        }

        fn prepare_login(&self) -> Work<io::Result<()>> {
            self.registrations.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }

        fn compact(&self) -> Work<io::Result<()>> {
            let compactions = self.compactions.clone();
            let finish = self.finish_disk.clone();
            let fail = self.fail_disk.load(Ordering::SeqCst);
            Box::pin(async move {
                compactions.fetch_add(1, Ordering::SeqCst);
                finish.notified().await;
                if fail {
                    Err(io::Error::other("fixture disk failed"))
                } else {
                    Ok(())
                }
            })
        }

        fn compact_with_progress(
            &self,
            progress: watch::Sender<Option<u8>>,
        ) -> Work<io::Result<()>> {
            let work = self.compact();
            Box::pin(async move {
                progress.send_replace(Some(42));
                work.await
            })
        }
    }

    async fn wait(client: &Client, condition: impl Fn(&Status) -> bool) -> io::Result<Status> {
        let mut state = client.subscribe();
        let found = time::timeout(Duration::from_secs(12), state.wait_for(condition))
            .await
            .map_err(io::Error::other)?
            .map_err(io::Error::other)?;
        Ok(*found)
    }

    #[test]
    fn a_pending_native_sample_is_never_completion_or_a_regression() {
        assert_eq!(pending_compaction_percent(None, None), None);
        assert_eq!(pending_compaction_percent(None, Some(100)), Some(99));
        assert_eq!(pending_compaction_percent(Some(63), Some(12)), Some(63));
        assert_eq!(pending_compaction_percent(Some(63), None), Some(63));
    }

    #[tokio::test(start_paused = true)]
    async fn publishes_compaction_from_its_actor_to_all_observers() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let fake = Arc::new(Fake::default());
        let client = start(fake.clone(), dir.path().join("Arch"), false)?;
        for failed in [false, true] {
            fake.fail_disk.store(failed, Ordering::SeqCst);
            let job = tokio::spawn({
                let client = client.clone();
                async move { client.apply(Operation::Compact).await }
            });
            let active = wait(&client, |state| {
                state.operation == Activity::Compacting && state.compact_percent == Some(42)
            })
            .await?;
            assert!(!active.compact_failed);
            assert_eq!(client.subscribe().borrow().compact_percent, Some(42));
            fake.finish_disk.notify_one();
            assert_eq!(job.await.map_err(io::Error::other)?.is_err(), failed);
            let terminal = *client.subscribe().borrow();
            assert_eq!(terminal.operation, Activity::Idle);
            assert_eq!(terminal.compact_percent, (!failed).then_some(100));
            assert_eq!(terminal.compact_failed, failed);
            if !failed {
                fake.running.store(true, Ordering::SeqCst);
                assert!(client.apply(Operation::Compact).await.is_err());
                let after_rejection = *client.subscribe().borrow();
                assert_eq!(after_rejection.actual, Actual::Running);
                assert_eq!(after_rejection.compact_percent, None);
                assert!(!after_rejection.compact_failed);
                fake.running.store(false, Ordering::SeqCst);
            }
        }
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        assert_eq!(fake.stops.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn manual_running_instance_is_attached_once_and_can_be_released() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let fake = Arc::new(Fake::default());
        let client = start(fake.clone(), dir.path().join("Arch"), false)?;
        client.apply(Operation::Keepalive(true)).await?;
        assert_eq!(
            wait(&client, |s| s.actual == Actual::Stopped)
                .await?
                .keepalive,
            Keepalive::Waiting
        );
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 0);

        fake.running.store(true, Ordering::SeqCst);
        wait(&client, |s| s.keepalive == Keepalive::Running).await?;
        let (first, second) = tokio::join!(
            client.apply(Operation::Keepalive(true)),
            client.apply(Operation::Start),
        );
        first?;
        second?;
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 1);
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);

        client.apply(Operation::Keepalive(false)).await?;
        assert_eq!(fake.live.load(Ordering::SeqCst), 0);
        assert_eq!(fake.stops.load(Ordering::SeqCst), 0);
        assert!(fake.running.load(Ordering::SeqCst));
        assert_eq!(
            wait(&client, |s| s.keepalive == Keepalive::Disabled)
                .await?
                .actual,
            Actual::Running
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn passive_keepalive_rechecks_after_mount_preflight() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let fake = Arc::new(Fake::default());
        fake.running.store(true, Ordering::SeqCst);
        fake.stop_during_startup_mounts
            .store(true, Ordering::SeqCst);
        let actor = start(fake.clone(), dir.path().join("fixture"), false)?;

        actor.apply(Operation::Keepalive(true)).await?;
        assert_eq!(actor.subscribe().borrow().actual, Actual::Stopped);
        assert_eq!(actor.subscribe().borrow().keepalive, Keepalive::Waiting);
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn all_four_login_combinations_only_launch_when_configured() -> io::Result<()> {
        for (login, keepalive) in [(false, false), (true, false), (false, true), (true, true)] {
            let dir = tempfile::tempdir()?;
            let fake = Arc::new(Fake::default());
            let client = start(fake.clone(), dir.path().join("Arch"), false)?;
            assert_eq!(client.apply(Operation::LoginStartup(login)).await?, login);
            client.apply(Operation::Keepalive(keepalive)).await?;
            let event = Operation::Logon {
                session: 1,
                legacy: false,
            };
            client.apply(event).await?;
            client.apply(event).await?;
            assert_eq!(fake.starts.load(Ordering::SeqCst), usize::from(login));
            assert_eq!(
                fake.spawns.load(Ordering::SeqCst),
                usize::from(login && keepalive)
            );
            assert_eq!(
                fake.registrations.load(Ordering::SeqCst),
                usize::from(login || keepalive)
            );
            if login && !keepalive {
                fake.running.store(false, Ordering::SeqCst);
                wait(&client, |s| s.actual == Actual::Stopped).await?;
                assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
            }
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn retries_exit_then_active_stop_disarms_retry_across_restart() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Arch");
        let fake = Arc::new(Fake::default());
        fake.running.store(true, Ordering::SeqCst);
        let client = start(fake.clone(), path.clone(), false)?;
        client.apply(Operation::Keepalive(true)).await?;
        wait(&client, |s| s.keepalive == Keepalive::Running).await?;

        fake.running.store(false, Ordering::SeqCst);
        fake.crash.notify_one();
        wait(&client, |s| s.keepalive == Keepalive::Retrying).await?;
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 1);
        wait(&client, |s| s.keepalive == Keepalive::Running).await?;
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 2);

        fake.running.store(false, Ordering::SeqCst);
        fake.crash.notify_one();
        wait(&client, |s| s.keepalive == Keepalive::Retrying).await?;
        client.apply(Operation::Stop).await?;
        assert!(journal::read(&path, false)?.preferences.keepalive);
        assert!(!journal::read(&path, false)?.pending_stop);
        time::sleep(Duration::from_secs(8)).await;
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 2);
        drop(client);

        let client = start(fake.clone(), path, false)?;
        wait(&client, |s| {
            s.keepalive == Keepalive::Waiting && s.actual == Actual::Stopped
        })
        .await?;
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 2);
        fake.running.store(true, Ordering::SeqCst);
        wait(&client, |s| s.keepalive == Keepalive::Running).await?;
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 3);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn reaped_or_absent_session_preserves_idempotent_stop() -> io::Result<()> {
        for have_session in [false, true] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("fixture");
            let fake = Arc::new(Fake::default());
            fake.running.store(have_session, Ordering::SeqCst);
            let client = start(fake.clone(), path.clone(), false)?;
            if have_session {
                client.apply(Operation::Keepalive(true)).await?;
                wait(&client, |s| s.keepalive == Keepalive::Running).await?;
            }
            fake.fail_stop.store(true, Ordering::SeqCst);
            client.apply(Operation::Stop).await?;
            assert_eq!(fake.live.load(Ordering::SeqCst), 0);
            assert_eq!(client.subscribe().borrow().actual, Actual::Stopped);
            assert!(!journal::read(&path, false)?.pending_stop);
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn stop_does_not_acknowledge_an_isolated_stopped_sample() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("fixture");
        let fake = Arc::new(Fake::default());
        fake.running.store(true, Ordering::SeqCst);
        let actor = start(fake.clone(), path.clone(), false)?;
        actor.apply(Operation::Keepalive(true)).await?;
        let samples = [
            Actual::Stopped,
            Actual::Running,
            Actual::Stopped,
            Actual::Stopped,
        ];
        fake.stop_samples.lock().unwrap().extend(samples);

        actor.apply(Operation::Stop).await?;
        assert!(fake.stop_samples.lock().unwrap().is_empty());
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 1);
        assert_eq!(actor.subscribe().borrow().keepalive, Keepalive::Waiting);
        assert!(!journal::read(&path, false)?.pending_stop);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn release_errors_never_ack_or_rearm_until_a_proven_stop_retry() -> io::Result<()> {
        for (fault, error_kind) in [
            (1, io::ErrorKind::Other),
            (2, io::ErrorKind::TimedOut),
            (3, io::ErrorKind::Other),
        ] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("fixture");
            let fake = Arc::new(Fake::default());
            fake.release_fault.store(fault, Ordering::SeqCst);
            fake.running.store(true, Ordering::SeqCst);
            let client = start(fake.clone(), path.clone(), false)?;
            client.apply(Operation::Keepalive(true)).await?;
            wait(&client, |s| s.keepalive == Keepalive::Running).await?;

            assert_eq!(
                client.apply(Operation::Stop).await.unwrap_err().kind(),
                error_kind
            );
            // The terminate still happens and we sample Stopped, but that
            // cannot hide a wait/worker error in the Stop result.
            assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
            assert_eq!(client.subscribe().borrow().actual, Actual::Stopped);
            assert!(journal::read(&path, false)?.pending_stop);

            time::sleep(Duration::from_secs(8)).await;
            assert!(journal::read(&path, false)?.pending_stop);
            fake.running.store(true, Ordering::SeqCst);
            time::sleep(Duration::from_secs(8)).await;
            assert_eq!(fake.spawns.load(Ordering::SeqCst), 1);
            assert!(client.apply(Operation::Start).await.is_err());

            fake.fail_stop.store(true, Ordering::SeqCst);
            assert_eq!(
                client.apply(Operation::Stop).await.unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            assert!(journal::read(&path, false)?.pending_stop);
            fake.fail_stop.store(false, Ordering::SeqCst);
            client.apply(Operation::Stop).await?;
            let saved = journal::read(&path, false)?;
            assert!(!saved.pending_stop);
            assert!(saved.preferences.keepalive);
            assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn persisted_pending_stop_requires_native_success_on_daemon_recovery() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("fixture");
        let mut saved = Saved {
            pending_stop: true,
            ..Saved::default()
        };
        saved.preferences.keepalive = true;
        journal::write(&path, saved)?;
        let fake = Arc::new(Fake::default());
        fake.fail_stop.store(true, Ordering::SeqCst);
        let client = start(fake.clone(), path.clone(), false)?;
        wait(&client, |s| s.actual == Actual::Stopped).await?;
        time::sleep(Duration::from_secs(8)).await;
        assert!(journal::read(&path, false)?.pending_stop);
        fake.running.store(true, Ordering::SeqCst);
        time::sleep(Duration::from_secs(8)).await;
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 0);
        fake.fail_stop.store(false, Ordering::SeqCst);
        client.apply(Operation::Stop).await?;
        assert!(!journal::read(&path, false)?.pending_stop);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn failed_release_is_a_wire_error_not_an_accepted_stop() -> io::Result<()> {
        use crate::pilot::protocol::{self, Body, Response};
        use crate::pilot::server::Registry;
        let dir = tempfile::tempdir()?;
        let fake = Arc::new(Fake::default());
        fake.running.store(true, Ordering::SeqCst);
        fake.release_fault.store(1, Ordering::SeqCst);
        let client = start(fake.clone(), dir.path().join("fixture"), false)?;
        client.apply(Operation::Keepalive(true)).await?;
        wait(&client, |s| s.keepalive == Keepalive::Running).await?;

        let registry = Registry::default();
        registry
            .distributions
            .write()
            .await
            .insert("fixture".into(), client);
        let (mut pipe, server) = tokio::io::duplex(4096);
        let serving = tokio::spawn(async move { registry.handle(server).await });
        protocol::write(
            &mut pipe,
            &protocol::Request {
                version: protocol::VERSION,
                distro: "fixture".into(),
                operation: Operation::Stop,
            },
        )
        .await?;
        let message: Response = protocol::read(&mut pipe).await?;
        assert!(matches!(message.body, Body::Error { code, .. } if code == "cannot-apply"));
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
        serving.await.map_err(io::Error::other)??;
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn newer_start_waits_for_confirmed_stop() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Arch");
        let fake = Arc::new(Fake::default());
        fake.running.store(true, Ordering::SeqCst);
        fake.pause_stop.store(true, Ordering::SeqCst);
        let client = start(fake.clone(), path.clone(), false)?;
        client.apply(Operation::Keepalive(true)).await?;
        let stop = tokio::spawn({
            let client = client.clone();
            async move { client.apply(Operation::Stop).await }
        });
        let stopping = wait(&client, |s| s.operation == Activity::Stopping).await?;
        assert_eq!(stopping.actual, Actual::Running);
        assert!(journal::read(&path, false)?.pending_stop);
        let later_start = tokio::spawn({
            let client = client.clone();
            async move { client.apply(Operation::Start).await }
        });
        tokio::task::yield_now().await;
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        fake.finish_stop.notify_one();
        stop.await??;
        later_start.await??;
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
        assert!(!journal::read(&path, false)?.pending_stop);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_disarms_retries_and_defers_a_new_wire_start_until_native_completion()
    -> io::Result<()> {
        use crate::pilot::protocol::{self, Body, Response};
        use crate::pilot::server::Registry;

        let dir = tempfile::tempdir()?;
        let journal_path = dir.path().join("fixture");
        let fake = Arc::new(Fake::default());
        fake.running.store(true, Ordering::SeqCst);
        let client = start(fake.clone(), journal_path.clone(), false)?;
        client.apply(Operation::Keepalive(true)).await?;
        wait(&client, |s| s.keepalive == Keepalive::Running).await?;
        fake.running.store(false, Ordering::SeqCst);
        fake.crash.notify_one();
        wait(&client, |s| s.keepalive == Keepalive::Retrying).await?;

        let registry = Arc::new(Registry::default());
        registry
            .distributions
            .write()
            .await
            .insert("fixture".into(), client.clone());
        let (native_started, reached_native) = oneshot::channel();
        let (native_done, finish_native) = oneshot::channel();
        let shutdown = tokio::spawn({
            let registry = registry.clone();
            async move {
                registry
                    .shutdown_with(async {
                        native_started.send(()).map_err(channel_closed)?;
                        finish_native.await.map_err(channel_closed)
                    })
                    .await
            }
        });
        reached_native.await.map_err(channel_closed)?;
        assert_eq!(client.subscribe().borrow().actual, Actual::Stopped);
        assert_eq!(client.subscribe().borrow().keepalive, Keepalive::Waiting);
        assert_eq!(fake.live.load(Ordering::SeqCst), 0);
        assert!(journal::read(&journal_path, false)?.preferences.keepalive);

        let (mut pipe, server) = tokio::io::duplex(4096);
        let request_handler = tokio::spawn(async move { registry.handle(server).await });
        protocol::write(
            &mut pipe,
            &protocol::Request {
                version: protocol::VERSION,
                distro: "fixture".into(),
                operation: Operation::Start,
            },
        )
        .await?;
        time::sleep(Duration::from_secs(8)).await;
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 1);

        native_done.send(()).map_err(channel_closed)?;
        shutdown.await.map_err(io::Error::other)??;
        let result: Response = protocol::read(&mut pipe).await?;
        assert!(
            matches!(result.body, Body::Accepted { status, .. } if status.actual == Actual::Running)
        );
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
        request_handler.await.map_err(io::Error::other)??;
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn restart_remains_serialized_even_when_the_client_disconnects() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Arch");
        let fake = Arc::new(Fake::default());
        fake.running.store(true, Ordering::SeqCst);
        fake.pause_stop.store(true, Ordering::SeqCst);
        let client = start(fake.clone(), path.clone(), false)?;
        client.apply(Operation::LoginStartup(true)).await?;
        wait(&client, |s| s.keepalive == Keepalive::Running).await?;

        let restart = tokio::spawn({
            let client = client.clone();
            async move { client.apply(Operation::Restart).await }
        });
        wait(&client, |s| s.operation == Activity::Stopping).await?;
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
        assert!(journal::read(&path, false)?.pending_stop);
        restart.abort();
        assert!(restart.await.unwrap_err().is_cancelled());

        assert_eq!(
            client.apply(Operation::Restart).await.unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let queued_start = tokio::spawn({
            let client = client.clone();
            async move { client.apply(Operation::Start).await }
        });
        tokio::task::yield_now().await;
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 1);
        fake.finish_stop.notify_one();
        queued_start.await??;
        let status = wait(&client, |s| {
            s.operation == Activity::Idle && s.actual == Actual::Running
        })
        .await?;
        assert!(status.keepalive_enabled && status.login_startup);
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 2);
        assert!(!journal::read(&path, false)?.pending_stop);
        assert_eq!(journal::read(&path, false)?.preferences.login, Login::Pilot);
        Ok(())
    }

    #[tokio::test]
    async fn restart_rejects_missing_mount_before_stopping_a_live_instance() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Arch");
        let fake = Arc::new(Fake::default());
        fake.running.store(true, Ordering::SeqCst);
        let client = start(fake.clone(), path.clone(), false)?;
        client.apply(Operation::Keepalive(true)).await?;
        wait(&client, |s| s.keepalive == Keepalive::Running).await?;
        fake.block_startup_mounts.store(true, Ordering::SeqCst);

        let error = client.apply(Operation::Restart).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(error.to_string().contains("before terminating"));
        assert_eq!(fake.stops.load(Ordering::SeqCst), 0);
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        assert_eq!(fake.live.load(Ordering::SeqCst), 1);
        assert!(fake.running.load(Ordering::SeqCst));
        assert!(!journal::read(&path, false)?.pending_stop);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn restart_rechecks_required_mounts_after_stop() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Arch");
        let fake = Arc::new(Fake::default());
        fake.running.store(true, Ordering::SeqCst);
        fake.pause_stop.store(true, Ordering::SeqCst);
        let client = start(fake.clone(), path.clone(), false)?;
        client.apply(Operation::Keepalive(true)).await?;

        let restart = tokio::spawn({
            let client = client.clone();
            async move { client.apply(Operation::Restart).await }
        });
        wait(&client, |s| s.operation == Activity::Stopping).await?;
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
        fake.block_startup_mounts.store(true, Ordering::SeqCst);
        fake.finish_stop.notify_one();

        let error = restart.await?.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(error.to_string().contains("distribution stopped"));
        assert!(!fake.running.load(Ordering::SeqCst));
        assert!(!journal::read(&path, false)?.pending_stop);
        time::sleep(Duration::from_secs(10)).await;
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[tokio::test]
    async fn restart_never_starts_after_a_failed_terminate() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Arch");
        let fake = Arc::new(Fake::default());
        fake.running.store(true, Ordering::SeqCst);
        fake.fail_stop.store(true, Ordering::SeqCst);
        let client = start(fake.clone(), path.clone(), false)?;
        assert_eq!(
            client.apply(Operation::Restart).await.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(!journal::read(&path, false)?.pending_stop);
        assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[tokio::test]
    async fn restart_fails_on_unknown_state_and_starts_a_confirmed_stopped_instance()
    -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let fake = Arc::new(Fake::default());
        let client = start(fake.clone(), dir.path().join("Arch"), false)?;
        fake.observe_unknown.store(true, Ordering::SeqCst);
        let error = client.apply(Operation::Restart).await.unwrap_err();
        assert!(error.to_string().contains("could not confirm"));
        assert_eq!(fake.stops.load(Ordering::SeqCst), 0);
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);

        fake.observe_unknown.store(false, Ordering::SeqCst);
        client.apply(Operation::Restart).await?;
        assert_eq!(fake.stops.load(Ordering::SeqCst), 0);
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn compaction_rejects_running_and_blocks_manual_start_and_retry() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let fake = Arc::new(Fake::default());
        fake.running.store(true, Ordering::SeqCst);
        let client = start(fake.clone(), dir.path().join("Arch"), false)?;
        client.apply(Operation::Keepalive(true)).await?;
        assert!(client.apply(Operation::Compact).await.is_err());
        assert_eq!(fake.stops.load(Ordering::SeqCst), 0);
        fake.running.store(false, Ordering::SeqCst);
        fake.crash.notify_one();
        wait(&client, |s| s.keepalive == Keepalive::Retrying).await?;

        let compact = tokio::spawn({
            let client = client.clone();
            async move { client.apply(Operation::Compact).await }
        });
        let busy = wait(&client, |s| s.operation == Activity::Compacting).await?;
        assert_eq!(busy.keepalive, Keepalive::Waiting);
        for operation in [Operation::Start, Operation::Restart] {
            assert_eq!(
                client.apply(operation).await.unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
        time::sleep(Duration::from_secs(8)).await;
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 1);
        assert_eq!(fake.compactions.load(Ordering::SeqCst), 1);
        fake.finish_disk.notify_one();
        compact.await??;
        assert_eq!(
            wait(&client, |s| s.operation == Activity::Idle)
                .await?
                .actual,
            Actual::Stopped
        );
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn migrated_login_follows_only_legacy_trigger_until_explicit_change() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("Arch");
        let fake = Arc::new(Fake::default());
        let client = start(fake.clone(), path.clone(), true)?;
        client
            .apply(Operation::Logon {
                session: 1,
                legacy: false,
            })
            .await?;
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        assert!(!path.exists());
        client
            .apply(Operation::Logon {
                session: 1,
                legacy: true,
            })
            .await?;
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
        client.apply(Operation::LoginStartup(false)).await?;
        client
            .apply(Operation::Logon {
                session: 2,
                legacy: true,
            })
            .await?;
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn required_mounts_also_gate_keepalive_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(Fake::default());
        let client = start(fake.clone(), dir.path().join("state"), false).unwrap();
        client.apply(Operation::Keepalive(true)).await.unwrap();
        client.apply(Operation::Start).await.unwrap();
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 1);
        fake.block_startup_mounts.store(true, Ordering::SeqCst);
        fake.running.store(false, Ordering::SeqCst);
        fake.crash.notify_one();
        for _ in 0..5 {
            time::advance(Duration::from_secs(2)).await;
            tokio::task::yield_now().await;
        }
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 1);
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn required_mounts_gate_manual_and_login_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let fake = Arc::new(Fake::default());
        fake.block_startup_mounts.store(true, Ordering::SeqCst);
        let client = start(fake.clone(), path, true).unwrap();
        assert_eq!(
            client.apply(Operation::Start).await.unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(
            client
                .apply(Operation::Logon {
                    session: 1,
                    legacy: true
                })
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        assert_eq!(fake.spawns.load(Ordering::SeqCst), 0);
        fake.block_startup_mounts.store(false, Ordering::SeqCst);
        // The failed preflight did not spend the login session's one start.
        let logon = Operation::Logon {
            session: 1,
            legacy: true,
        };
        client.apply(logon).await.unwrap();
        client.apply(logon).await.unwrap();
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
    }
}
