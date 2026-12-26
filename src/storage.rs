//! The disk reserve: nothing new is created while the database's file system is nearly full.
use std::{
    path::PathBuf,
    str::FromStr,
    sync::Mutex,
    time::{Duration, Instant},
};

/// How long a measurement of the free space is reused.
const REFRESH: Duration = Duration::from_secs(5);

pub struct Disk {
    /// The database's directory; `None` for a database in memory.
    directory: Option<PathBuf>,
    min_free: u64,
    state: Mutex<(Option<Instant>, bool)>,
}

impl Disk {
    pub fn new(database: &str, min_free: u64) -> Self {
        let in_memory = database.contains(":memory:") || database.contains("mode=memory");
        let directory = sqlx::sqlite::SqliteConnectOptions::from_str(database)
            .ok()
            .filter(|_| !in_memory)
            .map(|options| match options.get_filename().parent() {
                Some(parent) if !parent.as_os_str().is_empty() => parent.to_owned(),
                _ => PathBuf::from("."),
            });
        Self {
            directory,
            min_free,
            state: Mutex::default(),
        }
    }

    /// Whether less than the reserve is free. Logs once per change.
    pub fn low(&self) -> bool {
        let Some(directory) = &self.directory else {
            return false;
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.0.is_some_and(|at| at.elapsed() < REFRESH) {
            return state.1;
        }
        let low = match rustix::fs::statvfs(directory) {
            Ok(fs) => fs.f_bavail.saturating_mul(fs.f_frsize) < self.min_free,
            Err(error) => {
                tracing::error!(%error, "free disk space unknown");
                state.1
            }
        };
        if low != state.1 {
            if low {
                tracing::error!(
                    min_free_bytes = self.min_free,
                    "disk space low: creation paused"
                );
            } else {
                tracing::info!("disk space recovered: creation resumed");
            }
        }
        *state = (Some(Instant::now()), low);
        low
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn measures_the_database_directory() {
        assert!(!Disk::new("sqlite::memory:", u64::MAX).low());
        assert!(Disk::new("sqlite://payroof.sqlite", u64::MAX).low());
        assert!(!Disk::new("sqlite://payroof.sqlite", 0).low());
    }
}
