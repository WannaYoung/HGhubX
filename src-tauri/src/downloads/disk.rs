//! Free-space probes for download roots (no extra crate).

use std::path::Path;

/// 开始下载前至少要留出的空间（分片暂存 + 成品，粗下限）。
pub const MIN_FREE_BYTES: u64 = 256 * 1024 * 1024;

/// 目录所在卷的可用字节；探测失败返回 `None`（不挡下载）。
pub fn free_space_bytes(path: &Path) -> Option<u64> {
    let probe = if path.exists() {
        path.to_path_buf()
    } else {
        path.parent().unwrap_or(path).to_path_buf()
    };
    free_space_bytes_inner(&probe)
}

#[cfg(unix)]
fn free_space_bytes_inner(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    let c_path = CString::new(path.to_str()?).ok()?;
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c_path.as_ptr(), &mut stat) != 0 {
            return None;
        }
        Some(u64::from(stat.f_bavail).saturating_mul(u64::from(stat.f_frsize)))
    }
}

#[cfg(windows)]
fn free_space_bytes_inner(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_for_caller: *mut u64,
            _total: *mut u64,
            _total_free: *mut u64,
        ) -> i32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    if ok == 0 { None } else { Some(free) }
}

#[cfg(not(any(unix, windows)))]
fn free_space_bytes_inner(_path: &Path) -> Option<u64> {
    None
}

/// 空间明确不足时返回错误文案；探测失败放行。
pub fn ensure_free_space(path: &Path) -> Result<(), String> {
    match free_space_bytes(path) {
        Some(free) if free < MIN_FREE_BYTES => {
            Err(format!(
                "磁盘空间不足（剩余约 {} MB，至少需要 {} MB）",
                free / (1024 * 1024),
                MIN_FREE_BYTES / (1024 * 1024)
            ))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_dir_reports_some_free_space_on_supported_platforms() {
        let free = free_space_bytes(&std::env::temp_dir());
        #[cfg(any(unix, windows))]
        assert!(free.is_some_and(|n| n > 0), "free={free:?}");
        #[cfg(not(any(unix, windows)))]
        assert!(free.is_none());
    }

    #[test]
    fn ensure_free_space_accepts_temp_dir() {
        assert!(ensure_free_space(&std::env::temp_dir()).is_ok());
    }
}
