//! What kind of disk a file is on.

use std::path::Path;

/// Whether several reads of files next to `path` at the same time cost nothing
/// extra, which is so for a disk without moving heads.
///
/// `false` whenever that is not known for certain: a network share, a USB
/// enclosure that does not say, a mechanical disk. Two passes over one file on
/// a mechanical disk are slower side by side than one after the other.
pub fn reads_side_by_side(path: &Path) -> bool {
    #[cfg(test)]
    if let Some(assumed) = ASSUMED.get() {
        return assumed;
    }
    #[cfg(windows)]
    {
        windows_disk::has_no_seek_penalty(path).unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// The room on a volume, for this account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Space {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

/// What this account may still write on the volume of `folder`. `None` when
/// nobody can say.
pub fn free_bytes(folder: &Path) -> Option<u64> {
    space(folder).map(|s| s.free_bytes)
}

/// `None` when nobody can say, as for a folder that is not there.
pub fn space(folder: &Path) -> Option<Space> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        let (mut free, mut total) = (0u64, 0u64);
        // SAFETY: NUL-terminated and alive through the call; the third answer
        // is not wanted.
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free,
                &mut total,
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(Space { free_bytes: free, total_bytes: total })
    }
    #[cfg(not(windows))]
    {
        let _ = folder;
        None
    }
}

/// Whether what one folder gains is missing from the other.
pub fn same_volume(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        let of = windows_disk::volume_of;
        of(a).is_some_and(|v| of(b) == Some(v))
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;
        let of = |p: &Path| p.metadata().map(|m| m.dev()).ok();
        of(a).is_some_and(|v| of(b) == Some(v))
    }
}

#[cfg(test)]
thread_local! {
    /// The answer on this thread, so that a test does not depend on the disk
    /// under `%TEMP%`.
    pub static ASSUMED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(windows)]
mod windows_disk {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageDeviceSeekPenaltyProperty, DEVICE_SEEK_PENALTY_DESCRIPTOR,
        IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    /// The volume a folder is on: its own name, whatever drive letter or folder
    /// it is mounted at, or `\\server\share\` for a share.
    pub fn volume_of(path: &Path) -> Option<String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut mount = [0u16; 1024];
        let mut volume = [0u16; 64];
        let text = |w: &[u16]| {
            let end = w.iter().position(|c| *c == 0).unwrap_or(w.len());
            String::from_utf16_lossy(&w[..end]).to_lowercase()
        };
        // SAFETY: both names are NUL-terminated and the buffers have the length
        // that is given.
        unsafe {
            if GetVolumePathNameW(wide.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) == 0 {
                return None;
            }
            let named = GetVolumeNameForVolumeMountPointW(mount.as_ptr(), volume.as_mut_ptr(), volume.len() as u32);
            Some(text(if named != 0 { &volume } else { &mount }))
        }
    }

    /// `None` when the volume cannot be asked. Needs no elevation: the volume is
    /// opened for its properties only.
    pub fn has_no_seek_penalty(path: &Path) -> Option<bool> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut mount = [0u16; 1024];
        let mut volume = [0u16; 64];
        unsafe {
            if GetVolumePathNameW(wide.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) == 0 {
                return None;
            }
            // Fails for a network share, which has no volume here.
            if GetVolumeNameForVolumeMountPointW(
                mount.as_ptr(),
                volume.as_mut_ptr(),
                volume.len() as u32,
            ) == 0
            {
                return None;
            }
            // `\\?\Volume{..}\` is the root folder, without the last `\` the device.
            let end = volume.iter().position(|c| *c == 0)?;
            volume[end.checked_sub(1)?] = 0;
            let device = CreateFileW(
                volume.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if device == INVALID_HANDLE_VALUE {
                return None;
            }
            let query = STORAGE_PROPERTY_QUERY {
                PropertyId: StorageDeviceSeekPenaltyProperty,
                QueryType: PropertyStandardQuery,
                AdditionalParameters: [0],
            };
            let mut answer: DEVICE_SEEK_PENALTY_DESCRIPTOR = std::mem::zeroed();
            let mut returned = 0u32;
            let ok = DeviceIoControl(
                device,
                IOCTL_STORAGE_QUERY_PROPERTY,
                &query as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                &mut answer as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
                &mut returned,
                std::ptr::null_mut(),
            );
            CloseHandle(device);
            let whole = returned as usize >= std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>();
            (ok != 0 && whole).then_some(!answer.IncursSeekPenalty)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_cannot_be_asked_is_read_one_pass_at_a_time() {
        assert!(!reads_side_by_side(Path::new(r"\\192.0.2.7\media\clip.mxf")));
        assert!(!reads_side_by_side(Path::new("")));
        // The answer for a real disk depends on the disk; it must only come.
        let _ = reads_side_by_side(&std::env::temp_dir());
    }

    #[test]
    fn two_folders_of_one_disk_share_its_room() {
        let here = std::env::temp_dir();
        assert!(same_volume(&here, &here.join(".")));
        assert!(!same_volume(&here, Path::new(r"\\192.0.2.7\media")));
        #[cfg(windows)]
        {
            let s = space(&here).expect("the disk of %TEMP%");
            assert!(s.free_bytes <= s.total_bytes && s.total_bytes > 0, "{s:?}");
            assert_eq!(space(&here.join("not-there-at-all")), None);
        }
    }
}
