use super::*;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BulkAction {
    Pause,
    Resume,
    Remove,
}

impl Store {
    pub(super) fn ensure_timer(tx: &Transaction<'_>) -> Result<()> {
        // Historical transfers have no timing record.
        let has_timer: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='elapsed_ms')",
            [],
            |row| row.get(0),
        )?;
        if !has_timer {
            tx.execute_batch("ALTER TABLE jobs ADD COLUMN elapsed_ms INTEGER")?;
        }
        Ok(())
    }

    pub(super) fn migrate_ids(db: &Connection) -> Result<()> {
        let needs_upgrade = || {
            db.query_row(
                "SELECT instr(upper(sql),'AUTOINCREMENT')=0
                 FROM sqlite_master WHERE name='jobs' AND type='table'",
                [],
                |row| row.get::<_, bool>(0),
            )
        };
        if !needs_upgrade()? {
            return Ok(());
        }
        // Rebuild in one transaction. Preserve the errors FK, indexes and
        // URL cleanup trigger, including when an older daemon is still running.
        let foreign_keys: bool = db.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
        db.execute_batch("PRAGMA foreign_keys=OFF")?;
        {
            let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
            if needs_upgrade()? {
                let schema = tx
                    .prepare(
                        "SELECT sql FROM sqlite_master WHERE tbl_name='jobs'
                     AND type IN ('index','trigger') AND sql IS NOT NULL",
                    )?
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Self::ensure_timer(&tx)?;
                tx.execute_batch(&JOBS_SCHEMA.replace("IF NOT EXISTS jobs", "jobs_new"))?;
                tx.execute_batch(
                    "INSERT INTO jobs_new
                     SELECT id,url,source,output,connections,priority,status,bytes,elapsed_ms,
                            size,created_at,finished_at,error FROM jobs;
                     DROP TABLE jobs;
                     ALTER TABLE jobs_new RENAME TO jobs;",
                )?;
                for statement in schema {
                    tx.execute_batch(&statement)?;
                }
            }
            tx.commit()?;
        }
        if foreign_keys {
            db.execute_batch("PRAGMA foreign_keys=ON")?;
        }
        Ok(())
    }

    pub(crate) fn manage(&self, ids: &[i64], action: BulkAction) -> Result<usize> {
        let tx = self.transaction()?;
        let mut count = 0;
        for &id in ids.iter().collect::<BTreeSet<_>>() {
            let status = tx
                .query_row("SELECT status FROM jobs WHERE id=?1", [id], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?;
            match (action, status.as_deref()) {
                (BulkAction::Pause, Some("running" | "queued")) => self.request(id, false)?,
                (BulkAction::Resume, Some("paused")) => {
                    let _claim = self.lock_job(id, false)?;
                    tx.execute(
                        "UPDATE jobs SET status='queued',error=NULL,finished_at=NULL WHERE id=?1",
                        [id],
                    )?;
                }
                (BulkAction::Remove, Some("completed" | "failed" | "cancelled")) => {
                    let _guard = self.lock(id)?.ok_or_else(|| invalid("Download is busy"))?;
                    tx.execute("DELETE FROM errors WHERE job_id=?1", [id])?;
                    tx.execute("DELETE FROM jobs WHERE id=?1", [id])?;
                    let _ = fs::remove_file(self.lock_path(id));
                    crate::video::clear(&self.stream_cache(id));
                }
                _ => continue,
            }
            count += 1;
        }
        tx.commit()?;
        Ok(count)
    }

    pub(crate) fn link(&self, id: i64) -> Result<String> {
        self.db
            .query_row(
                "SELECT coalesce(manifest,url,source) FROM jobs LEFT JOIN videos ON job_id=id WHERE id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| invalid("Unknown download"))
    }

    pub(crate) fn edit(&self, id: i64, connections: usize, priority: i32) -> Result<()> {
        if !(1..=crate::MAX_CONNECTIONS).contains(&connections) {
            return Err(invalid("Choose 1 to 16 connections"));
        }
        let tx = self.transaction()?;
        let claim = self.lock_job(id, true)?;
        if claim.video_height.is_some() && connections != 1 {
            return Err(invalid("LinuxIDM manages video connections"));
        }
        tx.execute(
            "UPDATE jobs SET connections=?1,priority=?2 WHERE id=?3",
            params![connections, priority, id],
        )?;
        drop(claim);
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn restart(&self, id: i64) -> Result<()> {
        let tx = self.transaction()?;
        let claim = self.lock_job(id, true)?;
        let url = Url::parse(&claim.url).map_err(|_| invalid("Invalid original URL"))?;
        tx.execute(
            "UPDATE jobs SET status='queued',bytes=0,size=NULL,elapsed_ms=0,
             error=NULL,finished_at=NULL WHERE id=?1",
            [id],
        )?;
        if claim.video_height.is_some() {
            crate::video::clear(&self.stream_cache(id));
        } else if !crate::partial::Partial::absent(&claim.output)? {
            // Verify ownership and obtain the partial file lock before truncation.
            let mut part = crate::partial::Partial::existing(&url, &claim.output)?;
            part.reset_for_restart(&url)?;
        }
        drop(claim);
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn enqueue_batch(
        &self,
        folder: &Path,
        entries: &[(String, String)],
        connections: usize,
        priority: i32,
        rename: bool,
        video_height: Option<u32>,
    ) -> Result<(usize, i64)> {
        if entries.is_empty() || entries.len() > 200 {
            return Err(invalid("Enter 1 to 200 links"));
        }
        if !folder.is_absolute() || !folder.is_dir() {
            return Err(invalid("Choose an existing download folder"));
        }
        let folder = folder.canonicalize()?;
        let tx = self.transaction()?;
        let mut renamed = 0;
        let mut last_id = 0;
        for (url, name) in entries {
            if name.trim().is_empty()
                || name.contains('/')
                || name.chars().any(char::is_control)
                || matches!(name.as_str(), "." | "..")
            {
                return Err(invalid("Enter a single file name"));
            }
            let original = Path::new(name);
            let stem = original
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| invalid("Invalid filename"))?;
            let extension = &name[stem.len()..];
            let mut candidate = folder.join(name);
            for n in 1.. {
                let used: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM jobs WHERE output=?1
                     AND status NOT IN ('completed','cancelled'))",
                    [candidate.as_os_str().as_bytes()],
                    |r| r.get(0),
                )?;
                if !used && crate::partial::Partial::absent(&candidate)? {
                    break;
                }
                if !rename || n > 1000 {
                    return Err(invalid(format!(
                        "{name} already exists or is assigned. Choose a different name or enable automatic renaming."
                    )));
                }
                candidate = folder.join(format!("{stem} ({n}){extension}"));
            }
            if candidate != folder.join(name) {
                renamed += 1;
            }
            if video_height.is_none() {
                super::reject_watch_page(url)?;
            }
            last_id = Self::insert(&tx, url, &candidate, connections, priority, false)?;
            if let Some(height) = video_height {
                // Old workers must never save a playlist as a finished movie.
                tx.execute(
                    "INSERT INTO videos(job_id,height,manifest) VALUES(?1,?2,?3)",
                    params![last_id, height, url],
                )?;
                tx.execute("UPDATE jobs SET url='' WHERE id=?1", [last_id])?;
            }
        }
        tx.commit()?;
        Ok((renamed, last_id))
    }
}
