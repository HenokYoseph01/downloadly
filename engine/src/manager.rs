use crate::Preferences;
use crate::bandwidth::{LIMITER, Limiter};
use crate::downloader::{self, Connections};
use crate::store::{Claim, Store};
use crate::{Job, ManagerError, Result, interrupt};
use futures_util::stream::{FuturesUnordered, StreamExt};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

pub struct DownloadManager {
    store: Store,
    limiter: Arc<Limiter>,
    job_limit: Cell<usize>,
    notifications: Cell<bool>,
    adaptive: Cell<bool>,
    transfers: RefCell<HashMap<i64, Arc<Connections>>>,
}

#[derive(Debug, Default)]
pub struct QueueReport {
    pub completed: usize,
    pub failed: usize,
    pub stopped: usize,
}

impl DownloadManager {
    /// Open the queue in a private state directory. No network activity occurs here.
    pub fn open(dir: &Path) -> Result<Self> {
        let store = Store::open(dir)?;
        let prefs = store.preferences()?;
        Ok(Self {
            store,
            limiter: Arc::new(Limiter::new(prefs.speed_kbps)),
            job_limit: Cell::new(prefs.jobs),
            notifications: Cell::new(prefs.notifications),
            adaptive: Cell::new(prefs.adaptive_connections),
            transfers: RefCell::default(),
        })
    }

    pub fn preferences(&self) -> Result<Preferences> {
        self.store.preferences()
    }

    pub fn saved_preferences(&self) -> Result<Option<Preferences>> {
        self.store.saved_preferences()
    }

    pub fn save_preferences(&self, prefs: &Preferences) -> Result<()> {
        self.store.save_preferences(prefs)?;
        self.limiter.set(prefs.speed_kbps);
        self.job_limit.set(prefs.jobs);
        self.notifications.set(prefs.notifications);
        self.adaptive.set(prefs.adaptive_connections);
        Ok(())
    }

    pub fn job_limit(&self) -> usize {
        self.job_limit.get()
    }

    pub fn enqueue(
        &self,
        url: &str,
        output: &Path,
        connections: usize,
        priority: i32,
    ) -> Result<i64> {
        self.store.add(url, output, connections, priority, false)
    }

    /// Resume through the scheduler, observing the existing priority and job limit.
    pub fn requeue(&self, id: i64) -> Result<()> {
        self.store.requeue(id)
    }
    pub fn jobs(&self) -> Result<Vec<Job>> {
        let mut jobs = self.store.list()?;
        let transfers = self.transfers.borrow();
        for job in &mut jobs {
            if let Some(plan) = transfers.get(&job.id) {
                job.active_connections = Some(plan.active());
                if job.status == crate::Status::Running && job.active_connections == Some(0) {
                    job.retry = plan.retry_info();
                }
            }
        }
        Ok(jobs)
    }
    pub fn errors(&self, id: i64) -> Result<Vec<(i64, String)>> {
        self.store.errors(id)
    }
    pub fn pause(&self, id: i64) -> Result<()> {
        self.store.request(id, false)
    }
    pub fn cancel(&self, id: i64) -> Result<()> {
        self.store.request(id, true)
    }

    /// Start immediately, preserving the ID of an earlier interrupted invocation.
    pub async fn start(
        &self,
        url: &str,
        output: &Path,
        connections: usize,
        progress: impl FnMut(u64, Option<u64>, u64, bool),
    ) -> Result<u64> {
        let id = self.store.add(url, output, connections, 0, true)?;
        self.resume(id, progress).await
    }

    /// Verify the replacement against every saved range, then resume the same job.
    pub async fn refresh(
        &self,
        id: i64,
        replacement: &str,
        verifying: impl FnMut(u64, u64),
        progress: impl FnMut(u64, Option<u64>, u64, bool),
    ) -> Result<u64> {
        let claim = self.verify_url(id, replacement, verifying, false).await?;
        self.execute(claim, progress, &Cell::new(false)).await
    }

    /// Desktop replacements go back to the scheduler after verification.
    pub async fn refresh_queued(
        &self,
        id: i64,
        replacement: &str,
        verifying: impl FnMut(u64, u64),
    ) -> Result<()> {
        drop(self.verify_url(id, replacement, verifying, true).await?);
        self.requeue(id)
    }

    async fn verify_url(
        &self,
        id: i64,
        replacement: &str,
        verifying: impl FnMut(u64, u64),
        queued: bool,
    ) -> Result<Claim> {
        let url = reqwest::Url::parse(replacement)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .ok_or_else(|| ManagerError::Invalid("expected an HTTP or HTTPS URL".into()))?;
        let mut claim = self.store.for_refresh(id)?;
        if claim.video_height.is_some() {
            return Err(ManagerError::Invalid(
                "Add the new stream link as a new video".into(),
            ));
        }
        let old = reqwest::Url::parse(&claim.url)
            .map_err(|_| ManagerError::Invalid("invalid original URL".into()))?;
        if old == url {
            return Err(ManagerError::Invalid(
                "supply a different download URL".into(),
            ));
        }
        // A failed request may have received no bytes at all. With nothing
        // on disk, a desktop replacement can start fresh without verification.
        if queued && claim.bytes == 0 && crate::partial::Partial::absent(&claim.output)? {
            self.store.replace_url(&mut claim, &url, true, || Ok(()))?;
            return Ok(claim);
        }
        {
            let mut part = crate::partial::Partial::existing(&old, &claim.output)?;
            let verified = LIMITER
                .scope(
                    self.limiter.clone(),
                    crate::downloader::verify(&part, &url, verifying),
                )
                .await?;
            self.store.replace_url(&mut claim, &url, queued, || {
                part.stage_refresh(&url, &verified.target, verified.etag, verified.size)
            })?;
            // The dual identity is safe to leave in place if compaction fails.
            if let Err(error) = part.save_metadata() {
                eprintln!("Could not compact refresh metadata: {error}");
            }
        }
        Ok(claim)
    }

    pub fn manage(&self, ids: &[i64], action: crate::BulkAction) -> Result<usize> {
        self.store.manage(ids, action)
    }

    pub fn edit(&self, id: i64, connections: usize, priority: i32) -> Result<()> {
        self.store.edit(id, connections, priority)
    }

    pub fn restart(&self, id: i64) -> Result<()> {
        self.store.restart(id)
    }

    pub fn link(&self, id: i64) -> Result<String> {
        self.store.link(id)
    }

    pub fn enqueue_batch(
        &self,
        folder: &Path,
        entries: &[(String, String)],
        connections: usize,
        priority: i32,
        rename: bool,
    ) -> Result<usize> {
        self.store
            .enqueue_batch(folder, entries, connections, priority, rename, None)
            .map(|(renamed, _)| renamed)
    }

    pub fn enqueue_video(
        &self,
        folder: &Path,
        url: &str,
        name: &str,
        height: u32,
        priority: i32,
        rename: bool,
    ) -> Result<i64> {
        let url = crate::video::media_url(url, height == 0)?;
        let extension = if height == 0 { ".mka" } else { ".mkv" };
        if !name.to_ascii_lowercase().ends_with(extension) || name.len() <= 4 {
            return Err(ManagerError::Invalid(format!(
                "Choose a {extension} file name"
            )));
        }
        self.store
            .enqueue_batch(
                folder,
                &[(url.into(), name.to_owned())],
                1,
                priority,
                rename,
                Some(height),
            )
            .map(|(_, id)| id)
    }

    pub async fn resume(
        &self,
        id: i64,
        progress: impl FnMut(u64, Option<u64>, u64, bool),
    ) -> Result<u64> {
        let claim = self
            .store
            .claim(Some(id))?
            .ok_or_else(|| ManagerError::Invalid("unknown job".into()))?;
        self.execute(claim, progress, &Cell::new(false)).await
    }

    async fn execute(
        &self,
        claim: Claim,
        mut progress: impl FnMut(u64, Option<u64>, u64, bool),
        shutdown: &Cell<bool>,
    ) -> Result<u64> {
        let id = claim.id;
        let started = Instant::now();
        let elapsed = || {
            claim
                .elapsed_ms
                .saturating_add(started.elapsed().as_millis() as u64)
        };
        let mut checkpoint = claim.elapsed_ms;
        let snapshot = Cell::new((claim.bytes, claim.size));
        let mut last = snapshot.get();
        let mut db_error = None;
        let result = interrupt::JOB_STOP
            .scope(Cell::new(false), async {
                let transfer = LIMITER.scope(self.limiter.clone(), async {
                    let report = |bytes, size, offset, finished| {
                        snapshot.set((bytes, size));
                        progress(bytes, size, offset, finished);
                    };
                    match claim.video_height {
                        Some(height) => {
                            crate::video::download(
                                &claim.url,
                                &claim.output,
                                height,
                                &self.store.stream_cache(id),
                                report,
                            )
                            .await
                        }
                        None => {
                            let plan =
                                Arc::new(Connections::new(claim.connections, self.adaptive.get()));
                            self.transfers.borrow_mut().insert(id, plan.clone());
                            let result =
                                downloader::configured(&claim.url, &claim.output, &plan, report)
                                    .await;
                            self.transfers.borrow_mut().remove(&id);
                            result
                        }
                    }
                });
                tokio::pin!(transfer);
                let mut tick = tokio::time::interval(Duration::from_millis(250));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tokio::select! {
                        result = &mut transfer => break result,
                        _ = tick.tick(), if db_error.is_none() => {
                            let current = snapshot.get();
                            let check = self.store.stopping(id).and_then(|stop| {
                                let ms = elapsed();
                                if current != last || ms - checkpoint >= 1000 {
                                    self.store.update(id, current.0, current.1, ms)?;
                                    checkpoint = ms;
                                    last = current;
                                }
                                Ok(stop)
                            });
                            match check {
                                Ok(false) if !shutdown.get() => continue,
                                Ok(_) => (),
                                Err(e) => db_error = Some(e),
                            }
                            // Allow the engine to flush buffered data before stopping.
                            interrupt::JOB_STOP.with(|flag| flag.set(true));
                        }
                    }
                }
            })
            .await;
        let (mut bytes, mut size) = snapshot.get();
        if let Ok(total) = result {
            bytes = total;
            size = Some(total);
        } else if claim.video_height.is_none() {
            let mut path = claim.output.as_os_str().to_owned();
            path.push(".part");
            if !Path::new(&path).exists() {
                bytes = 0;
            }
        }
        self.store.finish(&claim, bytes, size, elapsed(), &result)?;
        if self.notifications.get() {
            match &result {
                Ok(_) => notify("Download complete", &claim.output),
                Err(e) if e.kind() != io::ErrorKind::Interrupted => {
                    notify("Download failed", &claim.output)
                }
                _ => (),
            }
        }
        if let Some(e) = db_error {
            return Err(e);
        }
        Ok(result?)
    }

    /// Drain queued jobs, highest priority first. A failed transfer leaves
    /// other active transfers running and frees its slot for the next job.
    pub async fn run_queue(&self, limit: usize) -> Result<QueueReport> {
        self.drive_queue(limit, false, std::future::pending()).await
    }

    /// Keep filling free slots until the control loop ends. Always let active
    /// workers flush partial files and commit their final states before returning.
    pub async fn run_until(
        &self,
        limit: usize,
        shutdown: impl Future<Output = Result<()>>,
    ) -> Result<QueueReport> {
        self.drive_queue(limit, true, shutdown).await
    }

    async fn drive_queue(
        &self,
        limit: usize,
        persistent: bool,
        shutdown: impl Future<Output = Result<()>>,
    ) -> Result<QueueReport> {
        if !(1..=16).contains(&limit) {
            return Err(ManagerError::Invalid(
                "job limit must be between 1 and 16".into(),
            ));
        }
        self.job_limit.set(limit);
        tokio::pin!(shutdown);
        let stopping = Cell::new(false);
        let mut tasks = FuturesUnordered::new();
        let mut report = QueueReport::default();
        let mut error = None;
        loop {
            if interrupt::check().is_err() || error.is_some() {
                stopping.set(true);
            }
            while tasks.len() < self.job_limit.get() && !stopping.get() {
                match self.store.claim(None) {
                    Ok(Some(job)) => tasks.push(self.execute(job, |_, _, _, _| {}, &stopping)),
                    Ok(None) => break,
                    Err(e) => {
                        stopping.set(true);
                        error = Some(e);
                    }
                }
            }
            if tasks.is_empty() && (!persistent || stopping.get()) {
                break;
            }
            let next = tokio::select! {
                result = &mut shutdown, if !stopping.get() => {
                    error = result.err();
                    stopping.set(true);
                    continue;
                }
                // Also notice jobs inserted directly by other library users.
                _ = tokio::time::sleep(Duration::from_millis(350)),
                    if persistent && !stopping.get() => continue,
                result = tasks.next(), if !tasks.is_empty() => result,
            };
            match next {
                None => break,
                Some(Ok(_)) => report.completed += 1,
                Some(Err(ManagerError::Io(e))) if e.kind() == io::ErrorKind::Interrupted => {
                    report.stopped += 1
                }
                Some(Err(ManagerError::Io(_))) => report.failed += 1,
                Some(Err(e)) => error = Some(e),
            }
        }
        if !persistent {
            interrupt::check()?;
        }
        if let Some(e) = error {
            return Err(e);
        }
        Ok(report)
    }
}

// Notifications are best effort. Reap the helper without blocking other jobs.
fn notify(title: &str, path: &Path) {
    let Some(name) = path.file_name() else { return };
    let name = name
        .to_string_lossy()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    if let Ok(mut child) = std::process::Command::new("notify-send")
        .args([
            "--app-name=LinuxIDM",
            "--icon=folder-download",
            "--",
            title,
            &name,
        ])
        .spawn()
    {
        std::thread::spawn(move || child.wait());
    }
}
