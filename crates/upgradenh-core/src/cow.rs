use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

/// Copy a file using a filesystem Copy-on-Write clone when supported.
///
/// Falls back transparently to a regular copy when the filesystem or volume
/// does not support reflinks. Returns `Ok(true)` if a zero-copy clone succeeded,
/// or `Ok(false)` if a regular copy was used.
pub fn reflink_or_copy(src: &Path, dest: &Path) -> Result<bool> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }

    if dest.exists() {
        fs::remove_file(dest)?;
    }

    if try_os_reflink(src, dest) {
        return Ok(true);
    }

    fs::copy(src, dest)
        .with_context(|| format!("Failed to copy {} -> {}", src.display(), dest.display()))?;
    Ok(false)
}

#[cfg(target_os = "linux")]
fn try_os_reflink(src: &Path, dest: &Path) -> bool {
    use std::fs::File;
    use std::os::unix::io::AsRawFd;

    // Linux FICLONE ioctl constant: _IOW(0x94, 9, int) = 0x40049409.
    const FICLONE: libc::c_ulong = 0x4004_9409;

    let Ok(src_file) = File::open(src) else {
        return false;
    };
    let Ok(dest_file) = File::create(dest) else {
        return false;
    };

    // SAFETY: `dest_file` and `src_file` are valid open file descriptors owned by this scope.
    let rc = unsafe { libc::ioctl(dest_file.as_raw_fd(), FICLONE, src_file.as_raw_fd()) };
    if rc == 0 {
        true
    } else {
        let _ = fs::remove_file(dest);
        false
    }
}

#[cfg(target_os = "macos")]
fn try_os_reflink(src: &Path, dest: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn clonefile(
            src: *const libc::c_char,
            dest: *const libc::c_char,
            flags: u32,
        ) -> libc::c_int;
    }

    let Ok(c_src) = CString::new(src.as_os_str().as_bytes()) else {
        return false;
    };
    let Ok(c_dest) = CString::new(dest.as_os_str().as_bytes()) else {
        return false;
    };

    // SAFETY: Both paths are valid NUL-terminated C strings.
    let rc = unsafe { clonefile(c_src.as_ptr(), c_dest.as_ptr(), 0) };
    rc == 0
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn try_os_reflink(_src: &Path, _dest: &Path) -> bool {
    false
}
