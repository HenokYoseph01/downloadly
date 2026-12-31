use crate::store::{Claim, Store};
use crate::{Job, ManagerError, Result, download, interrupt};
use futures_util::stream::{FuturesUnordered, StreamExt};
use std::cell::Cell;
use std::io;
use std::path::Path;
use std::time::Duration;

pub struct DownloadManager {
    store: Store,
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
        Ok(Self {
            store: Store::open(dir)?,
        })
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
        self.store.list()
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
        let url = reqwest::Url::parse(replacement)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .ok_or_else(|| ManagerError::Invalid("expected an HTTP or HTTPS URL".into()))?;
        let mut claim = self.store.for_refresh(id)?;
        let old = reqwest::Url::parse(&claim.url)
            .map_err(|_| ManagerError::Invalid("invalid original URL".into()))?;
        if old == url {
            return Err(ManagerError::Invalid(
                "supply a different download URL".into(),
            ));
        }
        {
            let mut part = crate::partial::Partial::existing(&old, &claim.output)?;
            let verified = crate::downloader::verify(&part, &url, verifying).await?;
            self.store.replace_url(&mut claim, &url, || {
                part.stage_refresh(&url, &verified.target, verified.etag, verified.size)
            })?;
            // The dual identity is safe to leave in place if compaction fails.
            if let Err(error) = part.save_metadata() {
                eprintln!("Could not compact refresh metadata: {error}");
            }
        }
        self.execute(claim, progress, &Cell::new(false)).await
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
        let snapshot = Cell::new((claim.bytes, claim.size));
        let mut last = snapshot.get();
        let mut db_error = None;
        let result = interrupt::JOB_STOP
            .scope(Cell::new(false), async {
                let transfer = download(
                    &claim.url,
                    &claim.output,
                    claim.connections,
                    |bytes, size, offset, finished| {
                        snapshot.set((bytes, size));
                        progress(bytes, size, offset, finished);
                    },
                );
                tokio::pin!(transfer);
                let mut tick = tokio::time::interval(Duration::from_millis(250));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tokio::select! {
                        result = &mut transfer => break result,
                        _ = tick.tick(), if db_error.is_none() => {
                            let current = snapshot.get();
                            let check = self.store.stopping(id).and_then(|stop| {
                                if current != last {
                                    self.store.update(id, current.0, current.1)?;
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
        } else {
            let mut path = claim.output.as_os_str().to_owned();
            path.push(".part");
            if !Path::new(&path).exists() {
                bytes = 0;
            }
        }
        self.store.finish(&claim, bytes, size, &result)?;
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
        tokio::pin!(shutdown);
        let stopping = Cell::new(false);
        let mut tasks = FuturesUnordered::new();
        let mut report = QueueReport::default();
        let mut error = None;
        loop {
            if interrupt::check().is_err() || error.is_some() {
                stopping.set(true);
            }
            while tasks.len() < limit && !stopping.get() {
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
                    if persistent && !stopping.get() && tasks.len() < limit => continue,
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
