//! LinuxIDM transfer engine and persistent download manager.
mod bandwidth;
pub mod daemon;
mod downloader;
mod interrupt;
mod manager;
mod partial;
mod preferences;
mod store;
pub mod video;

pub use downloader::{RetryInfo, download};
pub use interrupt::install as install_interrupt_handler;
pub use manager::{DownloadManager, QueueReport};
pub use preferences::{Accent, Preferences};
pub use store::{BulkAction, Job, ManagerError, Result, Status, wire_path};

pub const MAX_CONNECTIONS: usize = 16;
