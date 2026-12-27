//! The free space of the volume a path is on, for a job that preflights the temporary disk it
//! will write: `statvfs` on Unix (the blocks available to an unprivileged process times the
//! fragment size) and `GetDiskFreeSpaceExW` on Windows (the bytes available to the calling user).
//! A platform without either reports `Unsupported`, never a guess. And a rename that never
//! replaces an existing file ([`rename_no_replace`]), which a copy into a folder the person owns
//! is put in place with.
use std::{io, path::Path};

/// The bytes a process may still write on the volume that holds `path`, which must exist.
pub fn available_bytes(path: &Path) -> io::Result<u64> {
    platform(path)
}

#[cfg(unix)]
fn platform(path: &Path) -> io::Result<u64> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let name = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path holds a NUL byte"))?;
    // SAFETY: `statvfs` is plain old data, for which all zero bytes is a valid value.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `name` is a NUL-terminated string that outlives the call, and `stats` is a writable
    // `statvfs` the call fills in.
    let status = unsafe { libc::statvfs(name.as_ptr(), &raw mut stats) };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
    Ok(u64::from(stats.f_bavail as u64).saturating_mul(u64::from(stats.f_frsize as u64)))
}

#[cfg(windows)]
fn platform(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0_u64;
    // SAFETY: `wide` is a NUL-terminated UTF-16 path that outlives the call; `available` is a
    // writable u64, and the two totals the call may also fill are passed as null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &raw mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(available)
    }
}

#[cfg(not(any(unix, windows)))]
fn platform(_: &Path) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "free disk space is not reported on this platform",
    ))
}

/// Rename the file `from` to `to` on the same volume without replacing anything: an existing `to`
/// fails with [`io::ErrorKind::AlreadyExists`] and leaves both files as they were. One atomic call
/// where the platform has it — `renamex_np(RENAME_EXCL)` on macOS, `renameat2(RENAME_NOREPLACE)`
/// on Linux, `MoveFileExW` without `MOVEFILE_REPLACE_EXISTING` on Windows. Where the file system
/// refuses that call (`ENOTSUP`, `EINVAL`, `ENOSYS`) and elsewhere on Unix, a hard link to `to`
/// (which never replaces) and the removal of `from`; a file system with neither answers the
/// platform's refusal, never a rename that could replace.
pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    match exclusive_rename(from, to) {
        Err(error) if unsupported_rename(&error) => linked_rename(from, to),
        answer => answer,
    }
}

/// Whether a no-replace rename was refused because the file system or kernel lacks it, rather
/// than because of the files.
fn unsupported_rename(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(
            error.raw_os_error(),
            Some(libc::ENOTSUP | libc::EINVAL | libc::ENOSYS)
        ) || error.kind() == io::ErrorKind::Unsupported
    }
    #[cfg(not(unix))]
    {
        error.kind() == io::ErrorKind::Unsupported
    }
}

#[cfg(unix)]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path holds a NUL byte"))
}

#[cfg(target_os = "macos")]
fn exclusive_rename(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both are NUL-terminated strings that outlive the call; the call reads them only.
    let status = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn exclusive_rename(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both are NUL-terminated strings that outlive the call, resolved against the working
    // directory as `rename` resolves them; the call reads them only.
    let status = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn exclusive_rename(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide =
        |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both are NUL-terminated UTF-16 paths that outlive the call. Without
    // MOVEFILE_REPLACE_EXISTING the call fails when `to` exists.
    let ok = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn exclusive_rename(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no atomic no-replace rename on this platform",
    ))
}

/// A no-replace rename as a hard link, which fails when `to` exists, then the removal of `from`.
fn linked_rename(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::hard_link(from, to)?;
    std::fs::remove_file(from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_no_replace_rename_moves_a_file_and_never_replaces_one() {
        let dir = std::env::temp_dir().join(format!("luxforge-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (from, to, taken) = (dir.join("from"), dir.join("to"), dir.join("taken"));
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&taken, b"kept").unwrap();
        let refused = rename_no_replace(&from, &taken).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&taken).unwrap(), b"kept");
        assert_eq!(std::fs::read(&from).unwrap(), b"new");
        rename_no_replace(&from, &to).unwrap();
        assert!(!from.exists());
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        let refused = linked_rename(&to, &taken).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_temporary_directory_has_space_and_a_missing_path_is_an_error() {
        let available = available_bytes(&std::env::temp_dir()).expect("free space");
        assert!(available > 0);
        assert!(available_bytes(Path::new("/luxforge/no/such/path")).is_err());
    }
}
