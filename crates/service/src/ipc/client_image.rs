//! Short-lived, positive-only cache for repeated checks of one running
//! Windows client. Never cache the caller, user, directory or session checks.

use parking_lot::Mutex;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const VALID_FOR: Duration = Duration::from_secs(2);

#[derive(Clone, PartialEq, Eq)]
struct Image {
    pid: u32,
    started: u64,
    path: PathBuf,
    volume: u32,
    file_id: u64,
    size: u64,
    modified: u64,
}

#[derive(Default)]
struct Verified(Mutex<Option<(Image, Instant)>>);

impl Verified {
    fn check(
        &self,
        image: Image,
        verify: impl FnOnce() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let now = Instant::now();
        if self.0.lock().as_ref().is_some_and(|(cached, at)| {
            *cached == image && now.saturating_duration_since(*at) < VALID_FOR
        }) {
            return Ok(());
        }
        // Do not serialize unrelated clients behind a slow trust provider.
        verify()?;
        *self.0.lock() = Some((image, Instant::now()));
        Ok(())
    }
}

#[cfg(windows)]
pub(super) fn creation_time(process: winapi::shared::ntdef::HANDLE) -> Option<u64> {
    use winapi::um::processthreadsapi::GetProcessTimes;
    let mut created = unsafe { std::mem::zeroed() };
    let mut exit = unsafe { std::mem::zeroed() };
    let mut kernel = unsafe { std::mem::zeroed() };
    let mut user = unsafe { std::mem::zeroed() };
    if unsafe { GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user) } == 0 {
        return None;
    }
    Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

#[cfg(windows)]
pub(super) fn verify(pid: u32, started: Option<u64>, path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use winapi::um::fileapi::GetFileInformationByHandle;
    use winapi::um::winnt::FILE_SHARE_READ;

    static LAST: once_cell::sync::Lazy<Verified> = once_cell::sync::Lazy::new(Verified::default);
    let check = || super::verify_authenticode(path);
    let Some(started) = started else {
        return check();
    };
    // Keep this file open without write/delete sharing through verification,
    // but never retain the handle in the cache or across an upgrade.
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
    else {
        return check();
    };
    let mut info = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) } == 0 {
        return check();
    }
    let pair = |hi: u32, lo: u32| (u64::from(hi) << 32) | u64::from(lo);
    let file_id = pair(info.nFileIndexHigh, info.nFileIndexLow);
    if file_id == 0 {
        return check();
    }
    LAST.check(
        Image {
            pid,
            started,
            path: path.to_owned(),
            volume: info.dwVolumeSerialNumber,
            file_id,
            size: pair(info.nFileSizeHigh, info.nFileSizeLow),
            modified: pair(
                info.ftLastWriteTime.dwHighDateTime,
                info.ftLastWriteTime.dwLowDateTime,
            ),
        },
        check,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_cache_is_positive_only_and_bound_to_the_process_and_file() {
        let cache = Verified::default();
        let original = Image {
            pid: 11,
            started: 12,
            path: "client.exe".into(),
            volume: 13,
            file_id: 14,
            size: 15,
            modified: 16,
        };
        let reject = || anyhow::bail!("not verified");
        assert!(cache.check(original.clone(), reject).is_err());
        assert!(cache.check(original.clone(), reject).is_err());
        cache.check(original.clone(), || Ok(())).unwrap();
        cache
            .check(original.clone(), || {
                panic!("unexpected repeat verification")
            })
            .unwrap();
        for different in [
            Image {
                pid: 20,
                ..original.clone()
            },
            Image {
                started: 21,
                ..original.clone()
            },
            Image {
                path: "other.exe".into(),
                ..original.clone()
            },
            Image {
                volume: 22,
                ..original.clone()
            },
            Image {
                file_id: 23,
                ..original.clone()
            },
            Image {
                size: 24,
                ..original.clone()
            },
            Image {
                modified: 25,
                ..original.clone()
            },
        ] {
            assert!(cache.check(different, reject).is_err());
        }
        cache.0.lock().as_mut().unwrap().1 -= VALID_FOR;
        assert!(cache.check(original, reject).is_err());
    }
}
