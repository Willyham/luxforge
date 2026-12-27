//! How much room a volume has for a caller's files: the bytes an unprivileged process may still
//! write to the file system that holds a path. One call that reads the file system's own counters
//! and no file; a caller compares it with what it is about to write, and treats it as a hint, since
//! other processes write too.
use std::{io, path::Path};

/// The bytes free to the caller on the file system that holds `path`, which must exist.
pub fn free_space(path: &Path) -> io::Result<u64> {
    platform::free_space(path)
}

#[cfg(target_os = "linux")]
mod platform {
    use std::{io, path::Path};

    pub(super) fn free_space(path: &Path) -> io::Result<u64> {
        let stats = rustix::fs::statvfs(path)?;
        Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::{ffi::CString, io, os::unix::ffi::OsStrExt, path::Path};

    pub(super) fn free_space(path: &Path) -> io::Result<u64> {
        let path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "the path holds a NUL"))?;
        // SAFETY: `statfs` is plain data, and all zeros is a valid value of it.
        let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: `path` is NUL-terminated and `stats` is a whole `statfs` to fill.
        if unsafe { libc::statfs(path.as_ptr(), &raw mut stats) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(stats.f_bavail.saturating_mul(u64::from(stats.f_bsize)))
    }
}

#[cfg(windows)]
mod platform {
    use std::{io, os::windows::ffi::OsStrExt, path::Path};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    pub(super) fn free_space(path: &Path) -> io::Result<u64> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0_u64;
        // SAFETY: `wide` is NUL-terminated, `free` is a `u64` the call fills, and the two totals
        // it may also answer are not asked for.
        let answered = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &raw mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if answered == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(free)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod platform {
    use std::{io, path::Path};

    pub(super) fn free_space(_: &Path) -> io::Result<u64> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "free space is not read on this platform",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch folder's file system answers how much room it has, and a path that is not there
    /// is an error rather than a figure.
    #[test]
    fn free_space_answers_for_a_folder_and_refuses_a_missing_path() {
        let dir = luxforge_testbase::paths::temp_dir("free-space");
        assert!(free_space(&dir).unwrap() > 0);
        assert!(free_space(&dir.join("not-here")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
