use reqwest::Url;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAX_METADATA_BYTES: u64 = 65536;

// Sidecars omit URLs and credentials. A redirect target can change
// independently of the original URL, and ETags are scoped to a resource.
pub fn fingerprint(url: &Url) -> Vec<u8> {
    digest(&SHA256, url.as_str().as_bytes()).as_ref().to_vec()
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Segment {
    /// Exclusive end, in file order. Older sidecars used equal partitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<u64>,
    pub written: u64,
    pub hash: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Saved {
    source: Vec<u8>,
    pub target: Vec<u8>,
    pub etag: String,
    pub size: Option<u64>,
    inode: u64,
    #[serde(default)]
    pub segments: Vec<Segment>,
    #[serde(default)]
    refreshed: bool,
}

// A worker killed before headers arrive can leave a .part without any
// validator. Only restart such a file if we can still prove its ownership.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Metadata {
    Switching { old: Box<Saved>, new: Box<Saved> },
    Resumable(Saved),
    Pending { pending_source: Vec<u8>, inode: u64 },
}

pub struct Partial {
    path: PathBuf,
    sidecar: PathBuf,
    source: Vec<u8>,
    pub file: File,
    pub saved: Option<Saved>,
}

impl Partial {
    pub(crate) fn absent(output: &Path) -> io::Result<bool> {
        for suffix in ["", ".part", ".part.json"] {
            let mut candidate = output.as_os_str().to_owned();
            candidate.push(suffix);
            match std::fs::symlink_metadata(candidate) {
                Ok(_) => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    pub fn open(url: &Url, output: &Path) -> io::Result<Self> {
        Self::open_inner(url, output, true)
    }

    pub fn existing(url: &Url, output: &Path) -> io::Result<Self> {
        Self::open_inner(url, output, false)
    }

    fn open_inner(url: &Url, output: &Path, create: bool) -> io::Result<Self> {
        if output.try_exists()? {
            return Err(io::Error::other("destination already exists"));
        }
        let mut name = output.as_os_str().to_owned();
        name.push(".part");
        let path = PathBuf::from(&name);
        name.push(".json");
        let sidecar = PathBuf::from(name);
        let source = fingerprint(url);

        let mut options = OpenOptions::new();
        options
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let (file, existing) = if !create {
            (
                options.open(&path).map_err(|e| {
                    io::Error::new(e.kind(), format!("cannot open saved partial file: {e}"))
                })?,
                true,
            )
        } else {
            match options.create_new(true).open(&path) {
                Ok(file) => (file, false),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    (options.create_new(false).open(&path)?, true)
                }
                Err(e) => return Err(e),
            }
        };
        // A helper forked during a transfer can retain the old descriptor
        // until exec. Give it a few milliseconds on immediate reopen. Never
        // force-unlock a descriptor that may still have a write in flight.
        for attempt in 0..=4 {
            // SAFETY: the file owns this live descriptor throughout the call.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != ErrorKind::WouldBlock {
                return Err(error);
            }
            if attempt == 4 {
                return Err(io::Error::other(
                    "partial file is locked by another download",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(1 << attempt));
        }
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 || output.try_exists()? {
            return Err(io::Error::other(
                "destination exists or partial file is unsafe",
            ));
        }
        let saved = if existing {
            let invalid = || {
                io::Error::other(
                    "partial file exists without matching resume data; choose a different output",
                )
            };
            let state = File::options()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&sidecar)
                .map_err(|_| invalid())?;
            if !state.metadata()?.is_file() || state.metadata()?.len() > MAX_METADATA_BYTES {
                return Err(invalid());
            }
            let metadata: Metadata = serde_json::from_reader(state).map_err(|_| invalid())?;
            // SQLite selects the committed version if a crash interrupted a refresh.
            let metadata = match metadata {
                Metadata::Switching { old, new } => {
                    Metadata::Resumable(if new.source == source { *new } else { *old })
                }
                other => other,
            };
            match metadata {
                Metadata::Pending {
                    pending_source,
                    inode,
                } if pending_source == source && inode == meta.ino() => None,
                Metadata::Resumable(saved)
                    if saved.source == source
                        && saved.inode == meta.ino()
                        && strong(&saved.etag)
                        && !saved.size.is_some_and(|n| meta.len() > n) =>
                {
                    Some(saved)
                }
                _ => return Err(invalid()),
            }
        } else {
            let marker = Metadata::Pending {
                pending_source: source.clone(),
                inode: meta.ino(),
            };
            let mut state = match File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&sidecar)
            {
                Ok(state) => state,
                Err(error) => {
                    fs::remove_file(&path)?;
                    return Err(error);
                }
            };
            if let Err(error) = state
                .write_all(&serde_json::to_vec(&marker)?)
                .and_then(|_| state.sync_all())
            {
                let _ = fs::remove_file(&sidecar);
                let _ = fs::remove_file(&path);
                return Err(error);
            }
            None
        };
        Ok(Self {
            path,
            sidecar,
            source,
            file,
            saved,
        })
    }

    pub fn offset(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    pub(crate) fn reset_for_restart(&mut self, source: &Url) -> io::Result<()> {
        // Explicitly confirmed by the user, even for a verified replacement.
        self.saved = None;
        self.restart(source, None, None)
    }

    pub fn restart(
        &mut self,
        target: &Url,
        tag: Option<&str>,
        size: Option<u64>,
    ) -> io::Result<()> {
        if self.saved.as_ref().is_some_and(|state| state.refreshed) {
            return Err(io::Error::other(
                "replacement changed or ignored the range. Saved data kept",
            ));
        }
        // Invalidate the previous bytes before installing a different validator.
        self.file.set_len(0)?;
        self.file.sync_data()?;
        let inode = self.file.metadata()?.ino();
        self.saved = tag.filter(|tag| strong(tag)).map(|tag| Saved {
            source: self.source.clone(),
            target: fingerprint(target),
            etag: tag.to_owned(),
            size,
            inode,
            segments: Vec::new(),
            refreshed: false,
        });
        self.save_metadata()
    }

    pub fn segmented(&self) -> bool {
        self.saved.as_ref().is_some_and(|s| !s.segments.is_empty())
    }

    // Commit the map only after its byte ranges are on disk. Readers see
    // either the old checkpoint or the new one, never half a JSON document.
    pub fn checkpoint(&mut self, segments: Vec<Segment>) -> io::Result<()> {
        self.file.sync_data()?;
        let saved = self
            .saved
            .as_mut()
            .ok_or_else(|| io::Error::other("missing validator"))?;
        saved.segments = segments;
        self.save_metadata()
    }

    // Write both identities atomically before the SQLite commit. This file
    // remains readable with the database URL on either side of a crash.
    pub fn stage_refresh(
        &mut self,
        url: &Url,
        target: &Url,
        etag: String,
        size: u64,
    ) -> io::Result<()> {
        let old = self
            .saved
            .as_ref()
            .ok_or_else(|| io::Error::other("missing resume metadata"))?;
        let new = Saved {
            source: fingerprint(url),
            target: fingerprint(target),
            etag,
            size: Some(size),
            refreshed: true,
            ..old.clone()
        };
        self.write_metadata(&serde_json::to_vec(&Metadata::Switching {
            old: Box::new(old.clone()),
            new: Box::new(new.clone()),
        })?)?;
        self.saved = Some(new);
        Ok(())
    }

    pub fn save_metadata(&self) -> io::Result<()> {
        let data = match &self.saved {
            Some(saved) => serde_json::to_vec(saved)?,
            None => serde_json::to_vec(&Metadata::Pending {
                pending_source: self.source.clone(),
                inode: self.file.metadata()?.ino(),
            })?,
        };
        self.write_metadata(&data)
    }

    fn write_metadata(&self, data: &[u8]) -> io::Result<()> {
        if data.len() as u64 > MAX_METADATA_BYTES {
            return Err(io::Error::other("resume metadata exceeds size limit"));
        }
        let tmp = self
            .sidecar
            .with_extension(format!("json.{}.tmp", std::process::id()));
        let mut state = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = (|| {
            state.write_all(data)?;
            state.sync_all()?;
            fs::rename(&tmp, &self.sidecar)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    pub fn writer(&mut self) -> io::Result<tokio::fs::File> {
        self.file.seek(SeekFrom::End(0))?;
        Ok(tokio::fs::File::from_std(self.file.try_clone()?))
    }

    pub fn publish(&self, output: &Path) -> io::Result<()> {
        self.file.sync_all()?;
        fs::hard_link(&self.path, output)
    }

    pub fn cleanup(&self) {
        if let Err(e) = fs::remove_file(&self.path) {
            eprintln!("Could not remove {:?}: {e}", self.path);
        }
        if let Err(e) = fs::remove_file(&self.sidecar) {
            eprintln!("Could not remove {:?}: {e}", self.sidecar);
        }
    }
}

pub fn strong(tag: &str) -> bool {
    tag.len() >= 2
        && tag.starts_with('"')
        && tag.ends_with('"')
        && tag[1..tag.len() - 1]
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"')
}
