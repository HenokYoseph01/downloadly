mod management;
use crate::Preferences;
pub use management::BulkAction;
use reqwest::Url;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum ManagerError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("{0}")]
    Invalid(String),
}
pub type Result<T> = std::result::Result<T, ManagerError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Queued,
    Running,
    Pausing,
    Cancelling,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl Status {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: i64,
    #[serde(with = "wire_path")]
    pub output: PathBuf,
    pub source: String,
    #[serde(default)]
    /// Zero selects the audio track only. None is an ordinary file.
    pub video_height: Option<u32>,
    pub status: Status,
    pub connections: usize,
    /// Live admitted requests, available only from the worker running the job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_connections: Option<usize>,
    /// Live retry waits are scoped to the current transfer and never saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<crate::RetryInfo>,
    pub priority: i32,
    pub bytes: u64,
    pub size: Option<u64>,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    pub error: Option<String>,
}

pub(crate) struct Store {
    db: Connection,
    dir: PathBuf,
}

struct JobLock(File);

impl Drop for JobLock {
    fn drop(&mut self) {
        // A concurrently spawned helper can inherit the open file description
        // until exec. Release the lock now so an immediate requeue can claim it.
        // SAFETY: self owns the descriptor until after drop returns.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

// Held until the terminal state has been committed. Linux releases the lock
// even if the worker is killed, so another CLI can safely recover the row.
pub(crate) struct Claim {
    pub id: i64,
    pub output: PathBuf,
    pub url: String,
    /// Zero selects the audio track only. None is an ordinary file.
    pub video_height: Option<u32>,
    pub connections: usize,
    pub bytes: u64,
    pub size: Option<u64>,
    pub elapsed_ms: u64,
    _lock: JobLock,
}

fn invalid(message: impl Into<String>) -> ManagerError {
    ManagerError::Invalid(message.into())
}

fn reject_watch_page(raw: &str) -> Result<()> {
    if Url::parse(raw).is_ok_and(|url| crate::video::youtube_host(&url)) {
        return Err(invalid(
            "Choose a YouTube quality with linuxidm qualities URL, then use add-video.",
        ));
    }
    Ok(())
}

fn public_source(url: &Url) -> Url {
    let mut source = url.clone();
    source.set_query(None);
    source.set_fragment(None);
    let _ = source.set_password(None);
    let _ = source.set_username("");
    source
}

const JOBS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                url TEXT,
                source TEXT NOT NULL,
                output BLOB NOT NULL,
                connections INTEGER NOT NULL CHECK(connections BETWEEN 1 AND 16),
                priority INTEGER NOT NULL,
                status TEXT NOT NULL CHECK(status IN ('queued','running','pausing','cancelling','paused','completed','failed','cancelled')),
                bytes INTEGER NOT NULL DEFAULT 0,
                elapsed_ms INTEGER,
                size INTEGER,
                created_at INTEGER NOT NULL DEFAULT (unixepoch()),
                finished_at INTEGER,
                error TEXT
            );";

impl Preferences {
    /// A hover should never create a queue, run migrations or recover jobs.
    pub fn read_only(dir: &Path) -> Result<Self> {
        let path = dir.join("downloads.sqlite3");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(Store::load_preferences(&db)?.unwrap_or_default())
    }
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let path = dir.join("downloads.sqlite3");
        File::options()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(JOBS_SCHEMA)?;
        // Never reuse a removed ID. A desktop window may still have that ID
        // selected when another client removes the last history entry.
        Self::migrate_ids(&db)?;
        // Phase 4 required positive heights. Preserve its jobs and private links.
        let tx = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
        let old:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='videos' AND instr(sql,'CHECK(height > 0)')>0)",[],|r|r.get(0))?;
        if old {
            tx.execute_batch(
                "DROP TRIGGER IF EXISTS forget_finished_manifest;
                ALTER TABLE videos RENAME TO videos_old;",
            )?;
        }
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS videos (
                job_id INTEGER PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
                height INTEGER NOT NULL CHECK(height >= 0),
                manifest TEXT
            );
            CREATE TRIGGER IF NOT EXISTS forget_finished_manifest
            AFTER UPDATE OF status ON jobs WHEN NEW.status IN ('completed','cancelled')
            BEGIN
                UPDATE videos SET manifest=NULL WHERE job_id=NEW.id;
            END;
            CREATE TABLE IF NOT EXISTS preferences (
                id INTEGER PRIMARY KEY CHECK(id=1), settings TEXT NOT NULL
            );
            CREATE TRIGGER IF NOT EXISTS forget_finished_url
            AFTER UPDATE OF status ON jobs WHEN NEW.status IN ('completed','cancelled')
            BEGIN
                UPDATE jobs SET url=NULL WHERE id=NEW.id;
            END;
            CREATE UNIQUE INDEX IF NOT EXISTS active_output ON jobs(output)
                WHERE status NOT IN ('completed','cancelled','failed');
            CREATE INDEX IF NOT EXISTS pending ON jobs(status, priority DESC, id);
            CREATE TABLE IF NOT EXISTS errors (
                job_id INTEGER NOT NULL REFERENCES jobs(id),
                occurred_at INTEGER NOT NULL DEFAULT (unixepoch()),
                message TEXT NOT NULL
            );",
        )?;
        if old {
            tx.execute_batch("INSERT INTO videos SELECT job_id,height,manifest FROM videos_old; DROP TABLE videos_old;")?;
        }
        tx.commit()?;
        let store = Store {
            db,
            dir: dir.to_owned(),
        };
        store.recover()?;
        Ok(store)
    }

    pub fn saved_preferences(&self) -> Result<Option<Preferences>> {
        Self::load_preferences(&self.db)
    }

    fn load_preferences(db: &Connection) -> Result<Option<Preferences>> {
        let json: Option<String> = db
            .query_row("SELECT settings FROM preferences WHERE id=1", [], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(json) = json else { return Ok(None) };
        let prefs: Preferences = serde_json::from_str(&json).map_err(io::Error::other)?;
        prefs.check_limits()?;
        Ok(Some(prefs))
    }

    pub fn preferences(&self) -> Result<Preferences> {
        Ok(self.saved_preferences()?.unwrap_or_default())
    }

    pub fn save_preferences(&self, prefs: &Preferences) -> Result<()> {
        prefs.validate()?;
        let json = serde_json::to_string(prefs).map_err(io::Error::other)?;
        self.db.execute("INSERT INTO preferences(id,settings) VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET settings=excluded.settings", [json])?;
        Ok(())
    }

    fn transaction(&self) -> Result<Transaction<'_>> {
        Ok(Transaction::new_unchecked(
            &self.db,
            TransactionBehavior::Immediate,
        )?)
    }

    pub(crate) fn stream_cache(&self, id: i64) -> PathBuf {
        self.dir.join(format!("stream-{id}"))
    }

    fn lock_path(&self, id: i64) -> PathBuf {
        self.dir.join(format!("job-{id}.lock"))
    }

    fn lock(&self, id: i64) -> Result<Option<JobLock>> {
        let file = File::options()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.lock_path(id))?;
        // SAFETY: the descriptor is owned by file throughout the call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(JobLock(file)));
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(error.into())
        }
    }

    fn recover(&self) -> Result<()> {
        let tx = self.transaction()?;
        // The immediate transaction serializes first launch by a CLI and GUI.
        Self::ensure_timer(&tx)?;
        let ids = tx
            .prepare("SELECT id FROM jobs WHERE status IN ('running','pausing','cancelling')")?
            .query_map([], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in ids {
            if let Some(_guard) = self.lock(id)? {
                tx.execute("UPDATE jobs SET status=CASE WHEN status='cancelling' THEN 'cancelled' ELSE 'paused' END,
                    finished_at=CASE WHEN status='cancelling' THEN unixepoch() END WHERE id=?1",[id])?;
                let _ = fs::remove_file(self.lock_path(id));
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn add(
        &self,
        url: &str,
        output: &Path,
        connections: usize,
        priority: i32,
        direct: bool,
    ) -> Result<i64> {
        let tx = self.transaction()?;
        reject_watch_page(url)?;
        let id = Self::insert(&tx, url, output, connections, priority, direct)?;
        tx.commit()?;
        Ok(id)
    }

    fn insert(
        tx: &Transaction<'_>,
        url: &str,
        output: &Path,
        connections: usize,
        priority: i32,
        direct: bool,
    ) -> Result<i64> {
        let url = Url::parse(url)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .ok_or_else(|| invalid("expected an HTTP or HTTPS URL"))?;
        if !(1..=crate::MAX_CONNECTIONS).contains(&connections) {
            return Err(invalid("invalid connection limit"));
        }
        let name = output
            .file_name()
            .ok_or_else(|| invalid("invalid output path"))?;
        let parent = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let path = parent.canonicalize()?.join(name);
        if path.try_exists()? {
            return Err(invalid(format!(
                "{}: destination already exists",
                path.display()
            )));
        }
        let bytes = path.as_os_str().as_bytes();
        let source = public_source(&url);
        let existing = tx
            .query_row(
                "SELECT id, url, status FROM jobs WHERE output=?1
             AND status NOT IN ('completed','cancelled') ORDER BY id DESC LIMIT 1",
                [bytes],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        if let Some((id, old, status)) = existing {
            if direct
                && old == url.as_str()
                && matches!(status.as_str(), "paused" | "failed" | "queued")
            {
                tx.execute(
                    "UPDATE jobs SET connections=?1 WHERE id=?2",
                    params![connections, id],
                )?;
                return Ok(id);
            }
            if status != "failed" {
                return Err(invalid(format!("destination already assigned to job {id}")));
            }
        }
        tx.execute(
            "INSERT INTO jobs(url,source,output,connections,priority,status,elapsed_ms) VALUES(?1,?2,?3,?4,?5,?6,0)",
            params![
                url.as_str(),
                source.as_str(),
                bytes,
                connections,
                priority,
                if direct { "paused" } else { "queued" }
            ],
        )?;
        Ok(tx.last_insert_rowid())
    }

    pub fn requeue(&self, id: i64) -> Result<()> {
        let tx = self.transaction()?;
        // A foreground refresh holds this lock while verifying a replacement.
        let claim = self.lock_job(id, true)?;
        tx.execute(
            "UPDATE jobs SET status='queued',error=NULL,finished_at=NULL WHERE id=?1",
            [id],
        )?;
        drop(claim);
        tx.commit()?;
        Ok(())
    }

    pub fn claim(&self, selected: Option<i64>) -> Result<Option<Claim>> {
        let tx = self.transaction()?;
        let id = if let Some(id) = selected {
            id
        } else {
            let Some(id) = tx
                .query_row(
                    "SELECT id FROM jobs WHERE status='queued' ORDER BY priority DESC,id LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .optional()?
            else {
                return Ok(None);
            };
            id
        };
        let claim = self.lock_job(id, true)?;
        tx.execute(
            "UPDATE jobs SET status='running',error=NULL,finished_at=NULL WHERE id=?1",
            [id],
        )?;
        tx.commit()?;
        Ok(Some(claim))
    }

    fn lock_job(&self, id: i64, allow_queued: bool) -> Result<Claim> {
        let (url, output, connections, bytes, size, elapsed_ms, video_height) = self
            .db
            .query_row(
                "SELECT coalesce(manifest,url), output, connections,bytes,size,coalesce(elapsed_ms,0), height FROM jobs LEFT JOIN videos ON job_id=id
            WHERE id=?1 AND (status IN ('paused','failed') OR (?2 AND status='queued'))",
                params![id, allow_queued],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, usize>(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| invalid(format!("job {id} does not exist or cannot start")))?;
        let lock = self
            .lock(id)?
            .ok_or_else(|| invalid("job is already running"))?;
        Ok(Claim {
            id,
            url,
            video_height,
            output: OsString::from_vec(output).into(),
            connections,
            bytes,
            size,
            elapsed_ms,
            _lock: lock,
        })
    }

    // Keep the job locked during network checks without holding a SQLite
    // write transaction or changing the visible job state.
    pub fn for_refresh(&self, id: i64) -> Result<Claim> {
        let tx = self.transaction()?;
        let claim = self.lock_job(id, false)?;
        tx.commit()?;
        Ok(claim)
    }

    pub fn replace_url(
        &self,
        claim: &mut Claim,
        url: &Url,
        queued: bool,
        stage: impl FnOnce() -> io::Result<()>,
    ) -> Result<()> {
        let tx = self.transaction()?;
        let changed = tx.execute(
            "UPDATE jobs SET url=?1, source=?2, status=CASE WHEN ?5 THEN 'paused' ELSE 'running' END, error=NULL, finished_at=NULL
            WHERE id=?3 AND url=?4 AND status IN ('paused','failed')",
            params![
                url.as_str(),
                public_source(url).as_str(),
                claim.id,
                claim.url,
                queued
            ],
        )?;
        if changed != 1 {
            return Err(invalid("job changed during verification"));
        }
        stage()?;
        tx.commit()?;
        claim.url = url.to_string();
        Ok(())
    }

    pub fn request(&self, id: i64, cancel: bool) -> Result<()> {
        let sql = if cancel {
            "UPDATE jobs SET status=CASE WHEN status IN ('running','pausing') THEN 'cancelling' ELSE 'cancelled' END,
            finished_at=CASE WHEN status NOT IN ('running','pausing') THEN unixepoch() END
            WHERE id=?1 AND status IN ('running','pausing','queued','paused','failed')"
        } else {
            "UPDATE jobs SET status=CASE WHEN status='running' THEN 'pausing' ELSE 'paused' END
            WHERE id=?1 AND status IN ('running','queued')"
        };
        if self.db.execute(sql, [id])? == 0 {
            return Err(invalid(format!(
                "unknown job {id} or invalid state transition"
            )));
        }
        if cancel
            && self.db.query_row(
                "SELECT status='cancelled' FROM jobs WHERE id=?1",
                [id],
                |r| r.get::<_, bool>(0),
            )?
        {
            crate::video::clear(&self.stream_cache(id));
        }
        Ok(())
    }

    pub fn stopping(&self, id: i64) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT status IN ('pausing','cancelling') FROM jobs WHERE id=?1",
            [id],
            |r| r.get(0),
        )?)
    }

    pub fn update(&self, id: i64, bytes: u64, size: Option<u64>, elapsed_ms: u64) -> Result<()> {
        self.db.execute(
            "UPDATE jobs SET bytes=?1,size=?2,elapsed_ms=?4 WHERE id=?3",
            params![bytes, size, id, elapsed_ms],
        )?;
        Ok(())
    }

    pub fn finish(
        &self,
        claim: &Claim,
        bytes: u64,
        size: Option<u64>,
        elapsed_ms: u64,
        result: &io::Result<u64>,
    ) -> Result<()> {
        let tx = self.transaction()?;
        let (status, error) = match result {
            Ok(_) => ("completed", None),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                let cancelled: bool = tx.query_row(
                    "SELECT status='cancelling' FROM jobs WHERE id=?1",
                    [claim.id],
                    |r| r.get(0),
                )?;
                (if cancelled { "cancelled" } else { "paused" }, None)
            }
            Err(e) => ("failed", Some(e.to_string())),
        };
        tx.execute(
            "UPDATE jobs SET status=?1,bytes=?2,size=?3,error=?4,elapsed_ms=?6,
            finished_at=CASE WHEN ?1!='paused' THEN unixepoch() END WHERE id=?5",
            params![status, bytes, size, error, claim.id, elapsed_ms],
        )?;
        if let Some(message) = error {
            tx.execute(
                "INSERT INTO errors(job_id,message) VALUES(?1,?2)",
                params![claim.id, message],
            )?;
        }
        let _ = fs::remove_file(self.lock_path(claim.id));
        tx.commit()?;
        if claim.video_height.is_some() && matches!(status, "completed" | "cancelled") {
            crate::video::clear(&self.stream_cache(claim.id));
        }
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<Job>> {
        let mut query = self.db.prepare(
            "SELECT id,output,status,connections,priority,bytes,size,created_at,finished_at,error,source,elapsed_ms,height
            FROM jobs LEFT JOIN videos ON job_id=id ORDER BY priority DESC,id",
        )?;
        let jobs = query
            .query_map([], |r| {
                let status = match r.get::<_, String>(2)?.as_str() {
                    "queued" => Status::Queued,
                    "running" => Status::Running,
                    "pausing" => Status::Pausing,
                    "cancelling" => Status::Cancelling,
                    "paused" => Status::Paused,
                    "completed" => Status::Completed,
                    "failed" => Status::Failed,
                    "cancelled" => Status::Cancelled,
                    _ => return Err(rusqlite::Error::InvalidQuery),
                };
                Ok(Job {
                    id: r.get(0)?,
                    output: OsString::from_vec(r.get(1)?).into(),
                    status,
                    connections: r.get(3)?,
                    active_connections: None,
                    retry: None,
                    priority: r.get(4)?,
                    bytes: r.get(5)?,
                    size: r.get(6)?,
                    created_at: r.get(7)?,
                    finished_at: r.get(8)?,
                    error: r.get(9)?,
                    source: r.get(10)?,
                    elapsed_ms: r.get(11)?,
                    video_height: r.get(12)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(jobs)
    }

    pub fn errors(&self, id: i64) -> Result<Vec<(i64, String)>> {
        let mut q = self
            .db
            .prepare("SELECT occurred_at,message FROM errors WHERE job_id=?1 ORDER BY rowid")?;
        Ok(q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

// JSON paths are normally strings. Preserve non-UTF-8 Linux filenames as bytes.
pub mod wire_path {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        path: &Path,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match path.to_str() {
            Some(s) => serializer.serialize_str(s),
            None => serializer.serialize_bytes(path.as_os_str().as_bytes()),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<PathBuf, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Name {
            Text(String),
            Bytes(Vec<u8>),
        }
        Ok(match Name::deserialize(d)? {
            Name::Text(s) => s.into(),
            Name::Bytes(b) => OsString::from_vec(b).into(),
        })
    }
}

#[test]
fn helper_inheriting_a_descriptor_cannot_delay_requeue() {
    let dir = std::env::temp_dir().join(format!("linuxidm-helper-lock-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    {
        let store = Store::open(&dir).unwrap();
        let guard = store.lock(1).unwrap().unwrap();
        let _inherited = guard.0.try_clone().unwrap();
        assert!(store.lock(1).unwrap().is_none());
        drop(guard);
        assert!(store.lock(1).unwrap().is_some());
    }
    fs::remove_dir_all(dir).unwrap();
}
