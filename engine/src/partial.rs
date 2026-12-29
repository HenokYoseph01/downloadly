use reqwest::Url;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

// Never persist signed URLs or credentials. A redirect target can change
// independently of the original URL, and ETags are scoped to a resource.
pub fn fingerprint(url: &Url) -> Vec<u8> {
    digest(&SHA256, url.as_str().as_bytes()).as_ref().to_vec()
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Segment {
    pub written: u64,
    pub hash: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
pub struct Saved {
    source: Vec<u8>,
    pub target: Vec<u8>,
    pub etag: String,
    pub size: Option<u64>,
    inode: u64,
    #[serde(default)]
    pub segments: Vec<Segment>,
}

pub struct Partial {
    path: PathBuf,
    sidecar: PathBuf,
    source: Vec<u8>,
    pub file: File,
    pub saved: Option<Saved>,
}

impl Partial {
    pub fn open(url: &Url, output: &Path) -> io::Result<Self> {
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
        let (file, existing) = match options.create_new(true).open(&path) {
            Ok(file) => (file, false),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                (options.create_new(false).open(&path)?, true)
            }
            Err(e) => return Err(e),
        };
        // SAFETY: the file owns this live descriptor throughout the call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::other(
                "partial file is locked by another download",
            ));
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
            if !state.metadata()?.is_file() || state.metadata()?.len() > 65536 {
                return Err(invalid());
            }
            let saved: Saved = serde_json::from_reader(state).map_err(|_| invalid())?;
            if saved.source != source
                || saved.inode != meta.ino()
                || !strong(&saved.etag)
                || saved.size.is_some_and(|n| meta.len() > n)
            {
                return Err(invalid());
            }
            Some(saved)
        } else {
            if sidecar.try_exists()? {
                fs::remove_file(&path)?;
                return Err(io::Error::other(
                    "resume metadata already exists without a partial file",
                ));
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

    pub fn restart(
        &mut self,
        target: &Url,
        tag: Option<&str>,
        size: Option<u64>,
    ) -> io::Result<()> {
        // Invalidate the previous bytes before installing a different validator.
        self.file.set_len(0)?;
        self.file.sync_data()?;
        if self.saved.is_some() {
            fs::remove_file(&self.sidecar)?;
            self.saved = None;
        }
        if let Some(tag) = tag.filter(|tag| strong(tag)) {
            let saved = Saved {
                source: self.source.clone(),
                target: fingerprint(target),
                etag: tag.to_owned(),
                size,
                inode: self.file.metadata()?.ino(),
                segments: Vec::new(),
            };
            let mut state = File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&self.sidecar)?;
            self.saved = Some(saved);
            state.write_all(&serde_json::to_vec(&self.saved)?)?;
            state.sync_all()?;
        }
        Ok(())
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
        let tmp = self
            .sidecar
            .with_extension(format!("json.{}.tmp", std::process::id()));
        let mut state = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = (|| {
            state.write_all(&serde_json::to_vec(saved)?)?;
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
        if self.saved.is_some() {
            if let Err(e) = fs::remove_file(&self.sidecar) {
                eprintln!("Could not remove {:?}: {e}", self.sidecar);
            }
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
