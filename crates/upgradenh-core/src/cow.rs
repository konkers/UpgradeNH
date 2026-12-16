use anyhow::{Context, Result};
use std::fs::{self, File};
use std::path::Path;

/// Attempts a filesystem-level Copy-on-Write (CoW) reflink (`FICLONE` on Linux Btrfs/XFS/bcachefs,
/// `clonefile` on macOS APFS), falling back transparently to `std::fs::copy` on NTFS/ext4/cross-device.
/// Returns `Ok(true)` if a zero-copy CoW reflink succeeded, or `Ok(false)` if a standard copy was used.
pub fn reflink_or_copy(src: &Path, dst: &Path) -> Result<bool> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    if dst.exists() {
        fs::remove_file(dst)?;
    }

    if try_os_reflink(src, dst) {
        return Ok(true);
    }

    fs::copy(src, dst)
        .with_context(|| format!("Failed to copy {} -> {}", src.display(), dst.display()))?;
    Ok(false)
}

#[cfg(target_os = "linux")]
fn try_os_reflink(src: &Path, dst: &Path) -> bool {
    use std::os::unix::io::AsRawFd;
    // Linux FICLONE ioctl constant: _IOW(0x94, 9, int) = 0x40049409
    const FICLONE: libc::c_ulong = 0x4004_9409;

    let Ok(src_file) = File::open(src) else {
        return false;
    };
    let Ok(dst_file) = File::create(dst) else {
        return false;
    };
    // SAFETY: `dst_file` and `src_file` are valid open file descriptors owned by this scope.
    let rc = unsafe { libc::ioctl(dst_file.as_raw_fd(), FICLONE, src_file.as_raw_fd()) };
    if rc == 0 {
        true
    } else {
        let _ = fs::remove_file(dst);
        false
    }
}

#[cfg(target_os = "macos")]
fn try_os_reflink(src: &Path, dst: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn clonefile(
            src: *const libc::c_char,
            dst: *const libc::c_char,
            flags: u32,
        ) -> libc::c_int;
    }

    let Ok(c_src) = CString::new(src.as_os_str().as_bytes()) else {
        return false;
    };
    let Ok(c_dst) = CString::new(dst.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: Both paths are valid NUL-terminated C strings.
    let rc = unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0) };
    rc == 0
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn try_os_reflink(_src: &Path, _dst: &Path) -> bool {
    false
}
