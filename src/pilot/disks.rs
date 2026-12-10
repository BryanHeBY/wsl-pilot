// SPDX-License-Identifier: GPL-3.0-only

use std::{
    cell::UnsafeCell,
    io,
    os::windows::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_IO_PENDING, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE, WAIT_FAILED,
            WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Storage::Vhd::{
            COMPACT_VIRTUAL_DISK_FLAG_NONE, CompactVirtualDisk, GetVirtualDiskOperationProgress,
            OPEN_VIRTUAL_DISK_FLAG_NONE, OpenVirtualDisk, VIRTUAL_DISK_ACCESS_METAOPS,
            VIRTUAL_DISK_PROGRESS, VIRTUAL_STORAGE_TYPE, VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
            VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
        },
        System::{
            IO::{GetOverlappedResult, OVERLAPPED},
            Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey,
                RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
            },
            Threading::{CreateEventW, INFINITE, WaitForSingleObject},
        },
    },
    core::{PCWSTR, PWSTR, w},
};

struct RegistryKey(HKEY);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        // SAFETY: this is the handle returned by RegOpenKeyExW.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn value(key: HKEY, subkey: PCWSTR, name: PCWSTR) -> io::Result<String> {
    let mut bytes = 0;
    // SAFETY: the first call only requests the byte count.
    unsafe {
        RegGetValueW(
            key,
            subkey,
            name,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        )
    }
    .ok()
    .map_err(io::Error::other)?;
    let mut buffer = vec![0u16; (bytes as usize).div_ceil(2)];
    // SAFETY: storage is aligned and has room for the byte count passed to Windows.
    unsafe {
        RegGetValueW(
            key,
            subkey,
            name,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    }
    .ok()
    .map_err(io::Error::other)?;
    let end = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16(&buffer[..end]).map_err(io::Error::other)
}

pub fn registered_disk(distro: &str) -> io::Result<PathBuf> {
    registered_disk_impl(distro, false)
}

pub fn registered_wsl2_disk(distro: &str) -> io::Result<PathBuf> {
    registered_disk_impl(distro, true)
}

pub(super) fn registered_version(distro: &str) -> io::Result<u32> {
    with_registration(distro, registration_version)
}

fn registration_version(key: HKEY, subkey: PCWSTR) -> io::Result<u32> {
    let mut version: u32 = 0;
    let mut size = std::mem::size_of_val(&version) as u32;
    // SAFETY: the registered key and subkey are valid for this call,
    // and a DWORD fits in the writable u32 buffer.
    unsafe {
        RegGetValueW(
            key,
            subkey,
            w!("Version"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut version as *mut u32).cast()),
            Some(&mut size),
        )
    }
    .ok()
    .map_err(io::Error::other)?;
    if size != std::mem::size_of_val(&version) as u32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid WSL version size",
        ));
    }
    Ok(version)
}

fn registered_disk_impl(distro: &str, require_wsl2: bool) -> io::Result<PathBuf> {
    with_registration(distro, |key, subkey| {
        if require_wsl2 && registration_version(key, subkey)? != 2 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "disk compaction requires WSL 2",
            ));
        }
        let base = PathBuf::from(value(key, subkey, w!("BasePath"))?);
        let disk_name =
            value(key, subkey, w!("VhdFileName")).unwrap_or_else(|_| "ext4.vhdx".to_owned());
        let mut parts = Path::new(&disk_name).components();
        if !base.is_absolute()
            || !matches!(parts.next(), Some(Component::Normal(_)))
            || parts.next().is_some()
        {
            return Err(io::Error::other("invalid WSL disk registration"));
        }
        let path = base.join(disk_name);
        if path
            .extension()
            .is_none_or(|ext| !ext.eq_ignore_ascii_case("vhdx"))
            || !path.is_file()
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "registered WSL 2 VHDX was not found",
            ));
        }
        Ok(path)
    })
}

fn with_registration<T>(
    distro: &str,
    read: impl FnOnce(HKEY, PCWSTR) -> io::Result<T>,
) -> io::Result<T> {
    let mut key = HKEY::default();
    // SAFETY: the path is NUL-terminated and the destination is writable.
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Lxss"),
            None,
            KEY_READ,
            &mut key,
        )
    }
    .ok()
    .map_err(io::Error::other)?;
    let key = RegistryKey(key);
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut length = name.len() as u32;
        // SAFETY: the buffer and its length belong to this iteration.
        let result = unsafe {
            RegEnumKeyExW(
                key.0,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut length,
                None,
                None,
                None,
                None,
            )
        };
        if result == ERROR_NO_MORE_ITEMS {
            break;
        }
        result.ok().map_err(io::Error::other)?;
        let key_name = PCWSTR(name.as_ptr());
        if value(key.0, key_name, w!("DistributionName"))
            .as_deref()
            .ok()
            != Some(distro)
        {
            continue;
        }
        return read(key.0, key_name);
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "distribution disk is not registered",
    ))
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: this wrapper owns a handle returned by Windows.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct CompactResources {
    disk: OwnedHandle,
    event: OwnedHandle,
    // The provider can update this structure asynchronously. Rust never reads
    // or writes the storage while the operation is outstanding.
    overlapped: UnsafeCell<OVERLAPPED>,
}

struct PendingCompact(Option<Box<CompactResources>>);

impl Drop for PendingCompact {
    fn drop(&mut self) {
        if let Some(resources) = self.0.take() {
            // SAFETY: this is the private event of the pending native request.
            // Neither the disk nor the OVERLAPPED may be released until it signals,
            // including during an unwind from a progress callback.
            if unsafe { WaitForSingleObject(resources.event.0, INFINITE) } != WAIT_OBJECT_0 {
                // A private valid event should not fail to wait. If it does,
                // completion lies outside our proof: leak rather than free live I/O.
                let _ = Box::leak(resources);
            }
        }
    }
}

/// Compact a stopped distribution's registered disk and report measured progress.
///
/// `None` means Windows has not supplied a usable denominator. Pending
/// percentages never go backwards and are capped at 99; only successful I/O
/// completion publishes 100. Invoke from a blocking task.
pub fn compact_with_progress(
    path: &Path,
    mut on_progress: impl FnMut(Option<u8>),
) -> io::Result<()> {
    let mut path: Vec<u16> = path.as_os_str().encode_wide().collect();
    if path.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid VHDX path",
        ));
    }
    path.push(0);
    let storage = VIRTUAL_STORAGE_TYPE {
        DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
        VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
    };
    let mut handle = HANDLE::default();
    // SAFETY: the path and storage description live until OpenVirtualDisk returns.
    unsafe {
        OpenVirtualDisk(
            &storage,
            PCWSTR(path.as_ptr()),
            VIRTUAL_DISK_ACCESS_METAOPS,
            OPEN_VIRTUAL_DISK_FLAG_NONE,
            None,
            &mut handle,
        )
    }
    .ok()
    .map_err(io::Error::other)?;
    let disk = OwnedHandle(handle);
    // SAFETY: null event attributes/name select a private, noninherited event.
    let event = OwnedHandle(
        unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(io::Error::other)?,
    );
    let resources = Box::new(CompactResources {
        disk,
        overlapped: UnsafeCell::new(OVERLAPPED {
            hEvent: event.0,
            ..OVERLAPPED::default()
        }),
        event,
    });
    // The virtual disk provider rejects disks attached read/write. There is no
    // automatic terminate or guest launch, even if an external start raced our probe.
    // SAFETY: the disk was opened for metadata ops and all native state has
    // stable owned storage. An asynchronous result transfers that storage to
    // the guard below until the event signals.
    let result = unsafe {
        CompactVirtualDisk(
            resources.disk.0,
            COMPACT_VIRTUAL_DISK_FLAG_NONE,
            None,
            Some(resources.overlapped.get()),
        )
    };
    match result {
        ERROR_SUCCESS => {
            on_progress(Some(100));
            return Ok(());
        }
        ERROR_IO_PENDING => {}
        error => return Err(io::Error::from_raw_os_error(error.0 as i32)),
    }
    let mut pending = PendingCompact(Some(resources));
    on_progress(None);
    let mut seen = PendingProgress::default();
    loop {
        let resources = pending.0.as_ref().expect("active native request");
        // SAFETY: event, disk and OVERLAPPED are kept alive by pending.
        match unsafe { WaitForSingleObject(resources.event.0, 250) } {
            WAIT_TIMEOUT => {
                let mut progress = VIRTUAL_DISK_PROGRESS::default();
                // SAFETY: query the original OVERLAPPED with writable local output.
                let status = unsafe {
                    GetVirtualDiskOperationProgress(
                        resources.disk.0,
                        resources.overlapped.get(),
                        &mut progress,
                    )
                };
                if status == ERROR_SUCCESS
                    && progress.OperationStatus == ERROR_IO_PENDING.0
                    && let Some(percent) =
                        seen.sample(progress.CurrentValue, progress.CompletionValue)
                {
                    on_progress(Some(percent));
                }
            }
            WAIT_OBJECT_0 => {
                let resources = pending.0.take().expect("signaled native request");
                let mut transferred = 0;
                // SAFETY: the event signaled, so output is terminal; use the
                // original request to distinguish successful and failed completion.
                unsafe {
                    GetOverlappedResult(
                        resources.disk.0,
                        resources.overlapped.get(),
                        &mut transferred,
                        false,
                    )
                }
                .map_err(io::Error::other)?;
                on_progress(Some(100));
                return Ok(());
            }
            WAIT_FAILED => return Err(io::Error::last_os_error()),
            _ => return Err(io::Error::other("unexpected VHDX compaction event state")),
        }
    }
}

#[derive(Default)]
struct PendingProgress(Option<u8>);

impl PendingProgress {
    fn sample(&mut self, current: u64, completion: u64) -> Option<u8> {
        if completion == 0 {
            return None;
        }
        // Win32's current and completion values form a pair for this sample.
        // Widen before multiplying so a large provider value cannot overflow.
        let percent = ((u128::from(current) * 100) / u128::from(completion)).min(99) as u8;
        if self.0.is_some_and(|previous| percent <= previous) {
            return None;
        }
        self.0 = Some(percent);
        Some(percent)
    }
}

#[cfg(test)]
mod tests {
    use super::PendingProgress;

    #[test]
    fn unknown_total_does_not_publish_or_reset_percent() {
        let mut progress = PendingProgress::default();
        assert_eq!(progress.sample(0, 0), None);
        assert_eq!(progress.sample(1, 10), Some(10));
        assert_eq!(progress.sample(500, 0), None);
        assert_eq!(progress.sample(12, 120), None);
    }

    #[test]
    fn pending_progress_is_monotonic_using_each_samples_pair() {
        let mut progress = PendingProgress::default();
        assert_eq!(progress.sample(0, 7), Some(0));
        assert_eq!(progress.sample(4, 8), Some(50));
        assert_eq!(progress.sample(7, 16), None);
        assert_eq!(progress.sample(400, 800), None);
        assert_eq!(progress.sample(15, 16), Some(93));
    }

    #[test]
    fn never_reports_pending_as_complete_even_at_maximum_values() {
        let mut progress = PendingProgress::default();
        assert_eq!(progress.sample(u64::MAX, u64::MAX), Some(99));
        assert_eq!(progress.sample(u64::MAX, 1), None);

        let mut progress = PendingProgress::default();
        assert_eq!(progress.sample(u64::MAX / 2, u64::MAX), Some(49));
        assert_eq!(progress.sample(200, 100), Some(99));
    }
}
