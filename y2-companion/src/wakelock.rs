//! Suspend-inhibitor wakelocks, sync mutex locks, and SD protected write windows.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::storage::StoragePaths;

const LOCK_SH: i32 = 1;
const LOCK_EX: i32 = 2;
const LOCK_NB: i32 = 4;
const LOCK_UN: i32 = 8;

extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

fn try_flock(file: &File, op: i32) -> Result<bool, String> {
    // SAFETY: `file.as_raw_fd()` is a valid open descriptor owned by `file`.
    let rc = unsafe { flock(file.as_raw_fd(), op) };
    if rc == 0 {
        Ok(true)
    } else {
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::WouldBlock {
            Ok(false)
        } else {
            Err(format!("flock failed: {err}"))
        }
    }
}

fn unlock_flock(file: &File) {
    // SAFETY: `file.as_raw_fd()` is a valid open descriptor owned by `file`.
    unsafe {
        let _ = flock(file.as_raw_fd(), LOCK_UN);
    }
}

/// Shared activity lease on `/run/y2/activity.lock` + `/dev/y2-workload` renewal.
pub struct ActivityLease {
    file: File,
    stop_tx: Option<Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

impl ActivityLease {
    /// Acquire a shared non-blocking `flock` on `<run>/activity.lock` and renew `/dev/y2-workload`
    /// every second when that kernel device exists.
    pub fn acquire(paths: &StoragePaths, workload_class: &str) -> Result<Self, String> {
        fs::create_dir_all(&paths.run_root)
            .map_err(|e| format!("failed to create {}: {e}", paths.run_root.display()))?;
        let lock_path = paths.activity_lock_file();
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|e| format!("failed to open {}: {e}", lock_path.display()))?;

        if !try_flock(&file, LOCK_SH | LOCK_NB)? {
            return Err("sleep_operation_in_progress".to_string());
        }

        let mut lease = Self {
            file,
            stop_tx: None,
            worker: None,
        };

        let workload_dev = Path::new("/dev/y2-workload");
        if workload_dev.exists() {
            let payload = format!("{workload_class} 3000\n").into_bytes();
            if let Ok(mut dev) = OpenOptions::new()
                .write(true)
                .custom_flags(0o2000000) // O_CLOEXEC on Linux; harmless if unused
                .open(workload_dev)
            {
                if dev.write_all(&payload).is_ok() {
                    let (tx, rx) = mpsc::channel::<()>();
                    if let Ok(handle) = thread::Builder::new()
                        .name("y2-workload-lease".to_string())
                        .spawn(move || {
                            while let Err(RecvTimeoutError::Timeout) =
                                rx.recv_timeout(Duration::from_secs(1))
                            {
                                if dev.write_all(&payload).is_err() {
                                    break;
                                }
                            }
                        })
                    {
                        lease.stop_tx = Some(tx);
                        lease.worker = Some(handle);
                    }
                }
            }
        }

        Ok(lease)
    }
}

impl Drop for ActivityLease {
    fn drop(&mut self) {
        drop(self.stop_tx.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        unlock_flock(&self.file);
    }
}

/// Exclusive sync lock shared across Navidrome, Podcasts, and Gift fetch.
pub struct SyncLock {
    file: File,
}

impl SyncLock {
    /// Try to acquire exclusive lock on `<run>/y2allen-sync.lock`.
    pub fn try_acquire(paths: &StoragePaths) -> Result<Self, String> {
        fs::create_dir_all(&paths.run_root)
            .map_err(|e| format!("failed to create {}: {e}", paths.run_root.display()))?;
        let lock_path = paths.sync_lock_file();
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .map_err(|e| format!("failed to open {}: {e}", lock_path.display()))?;

        if !try_flock(&file, LOCK_EX | LOCK_NB)? {
            return Err("another sync operation is already running".to_string());
        }
        Ok(Self { file })
    }
}

impl Drop for SyncLock {
    fn drop(&mut self) {
        unlock_flock(&self.file);
    }
}

/// Timed write window on protected `/media/sd` via `y2-platform media write --holder companion`.
pub struct SdWriteLease {
    platform_bin: String,
    active: bool,
}

impl SdWriteLease {
    /// Request a writable `/media/sd` window if `y2-platform` is present.
    pub fn acquire(seconds: u32) -> Result<Self, String> {
        let bin = std::env::var("Y2_PLATFORM_BIN")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/usr/sbin/y2-platform".to_string());
        if !Path::new(&bin).is_file() {
            return Ok(Self {
                platform_bin: bin,
                active: false,
            });
        }
        let secs = seconds.clamp(1, 600).to_string();
        let out = Command::new(&bin)
            .args([
                "media",
                "write",
                "--holder",
                "companion",
                "--seconds",
                &secs,
            ])
            .output()
            .map_err(|e| format!("failed to run {bin} media write: {e}"))?;
        if !out.status.success() {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let reason = crate::storage::json_get_str(&stdout, "failure")
                .or_else(|| crate::storage::json_get_str(&stdout, "reason"))
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    let s = stdout.trim();
                    (!s.is_empty()).then(|| s.to_string())
                })
                .or_else(|| {
                    let s = stderr.trim();
                    (!s.is_empty()).then(|| s.to_string())
                })
                .unwrap_or_else(|| format!("exit status {}", out.status));
            return Err(format!("SD write window refused: {}", reason.trim()));
        }
        Ok(Self {
            platform_bin: bin,
            active: true,
        })
    }
}

impl Drop for SdWriteLease {
    fn drop(&mut self) {
        if self.active {
            let _ = Command::new(&self.platform_bin)
                .args(["media", "write", "--holder", "companion", "--release"])
                .output();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths(suffix: &str) -> StoragePaths {
        let root =
            std::env::temp_dir().join(format!("y2allen-lock-test-{suffix}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        StoragePaths {
            data_root: root.join("data"),
            sd_root: root.join("sd"),
            run_root: root.join("run"),
        }
    }

    #[test]
    fn activity_lease_shares_and_releases_cleanly() {
        let paths = temp_paths("activity");
        let a = ActivityLease::acquire(&paths, "Maintenance").expect("first shared lease");
        let b = ActivityLease::acquire(&paths, "NetworkTransfer").expect("second shared lease");
        drop(a);
        drop(b);
        let file = File::open(paths.activity_lock_file()).unwrap();
        assert!(try_flock(&file, LOCK_EX | LOCK_NB).unwrap());
        unlock_flock(&file);
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn sync_lock_excludes_concurrent_syncs() {
        let paths = temp_paths("sync");
        let first = SyncLock::try_acquire(&paths).expect("first sync lock");
        assert!(SyncLock::try_acquire(&paths).is_err());
        drop(first);
        let second = SyncLock::try_acquire(&paths).expect("re-acquire after drop");
        drop(second);
        let _ = fs::remove_dir_all(paths.data_root.parent().unwrap());
    }

    #[test]
    fn sd_write_lease_gracefully_handles_missing_platform_binary() {
        let missing = "/tmp/y2allen-nonexistent-platform-bin";
        let prev = std::env::var_os("Y2_PLATFORM_BIN");
        std::env::set_var("Y2_PLATFORM_BIN", missing);
        let lease = SdWriteLease::acquire(10).expect("missing binary should be a no-op");
        assert!(!lease.active);
        drop(lease);
        if let Some(val) = prev {
            std::env::set_var("Y2_PLATFORM_BIN", val);
        } else {
            std::env::remove_var("Y2_PLATFORM_BIN");
        }
    }
}
