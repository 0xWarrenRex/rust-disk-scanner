use std::path::PathBuf;
use sysinfo::{DiskKind, Disks};

#[derive(Debug, Clone)]
pub struct DiskInfo {
    pub name: String,
    pub mount_point: PathBuf,
    pub file_system: String,
    pub kind: String,
    pub total_space: u64,
    pub available_space: u64,
    pub used_space: u64,
    pub is_removable: bool,
}

impl DiskInfo {
    pub fn usage_ratio(&self) -> f32 {
        if self.total_space == 0 {
            0.0
        } else {
            (self.used_space as f64 / self.total_space as f64).clamp(0.0, 1.0) as f32
        }
    }

    pub fn display_label(&self) -> String {
        let mount = self.mount_point.to_string_lossy();
        let trimmed = mount.trim_end_matches('\\');
        if self.name.trim().is_empty() {
            format!("本地磁盘 ({})", trimmed)
        } else {
            format!("{} ({})", self.name, trimmed)
        }
    }
}

/// Enumerate all mounted disks on the system, sorted by mount point.
#[cfg(windows)]
pub fn list_disks() -> Vec<DiskInfo> {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
        fn GetDiskFreeSpaceExW(
            lp_directory_name: *const u16,
            lp_free_bytes_available_to_caller: *mut u64,
            lp_total_number_of_bytes: *mut u64,
            lp_total_number_of_free_bytes: *mut u64,
        ) -> i32;
        fn GetVolumeInformationW(
            lp_root_path_name: *const u16,
            lp_volume_name_buffer: *mut u16,
            n_volume_name_size: u32,
            lp_volume_serial_number: *mut u32,
            lp_maximum_component_length: *mut u32,
            lp_file_system_flags: *mut u32,
            lp_file_system_name_buffer: *mut u16,
            n_file_system_name_size: u32,
        ) -> i32;
    }

    const DRIVE_UNKNOWN: u32 = 0;
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const DRIVE_REMOTE: u32 = 4;
    const DRIVE_CDROM: u32 = 5;
    const DRIVE_RAMDISK: u32 = 6;

    // Optionally enrich with SSD/HDD kind from sysinfo without letting sysinfo filter drives out.
    let sys_disks = Disks::new_with_refreshed_list();
    let mut kind_map: HashMap<String, &'static str> = HashMap::new();
    for d in sys_disks.iter() {
        let key = d.mount_point().to_string_lossy().to_ascii_uppercase();
        let k = match d.kind() {
            DiskKind::SSD => "SSD",
            DiskKind::HDD => "HDD",
            DiskKind::Unknown(_) => continue,
        };
        kind_map.insert(key, k);
    }

    let mask = unsafe { GetLogicalDrives() };
    let mut list = Vec::new();

    for bit in 0..26u32 {
        if (mask & (1 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let root_str = format!("{}:\\", letter);
        let wide_root: Vec<u16> = root_str.encode_utf16().chain(std::iter::once(0)).collect();

        let drive_type = unsafe { GetDriveTypeW(wide_root.as_ptr()) };
        if drive_type == DRIVE_UNKNOWN || drive_type == DRIVE_NO_ROOT_DIR {
            continue;
        }

        let mut free_avail: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut total_free: u64 = 0;
        let space_ok = unsafe {
            GetDiskFreeSpaceExW(
                wide_root.as_ptr(),
                &mut free_avail,
                &mut total_bytes,
                &mut total_free,
            )
        } != 0;

        // Skip empty optical drives or unreadable unmounted media
        if !space_ok && drive_type == DRIVE_CDROM {
            continue;
        }
        if !space_ok && total_bytes == 0 && !PathBuf::from(&root_str).exists() {
            continue;
        }

        let mut vol_name_buf = [0u16; 261];
        let mut fs_name_buf = [0u16; 65];
        let vol_ok = unsafe {
            GetVolumeInformationW(
                wide_root.as_ptr(),
                vol_name_buf.as_mut_ptr(),
                vol_name_buf.len() as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs_name_buf.as_mut_ptr(),
                fs_name_buf.len() as u32,
            )
        } != 0;

        let name = if vol_ok {
            let len = vol_name_buf.iter().position(|&c| c == 0).unwrap_or(0);
            OsString::from_wide(&vol_name_buf[..len])
                .to_string_lossy()
                .to_string()
        } else {
            String::new()
        };

        let file_system = if vol_ok {
            let len = fs_name_buf.iter().position(|&c| c == 0).unwrap_or(0);
            let fs = OsString::from_wide(&fs_name_buf[..len])
                .to_string_lossy()
                .to_string();
            if fs.is_empty() {
                "Unknown".to_string()
            } else {
                fs
            }
        } else {
            "Unknown".to_string()
        };

        let is_removable = matches!(drive_type, DRIVE_REMOVABLE | DRIVE_CDROM);
        let kind = kind_map
            .get(&root_str)
            .copied()
            .unwrap_or(match drive_type {
                DRIVE_FIXED => "本地磁盘",
                DRIVE_REMOVABLE => "移动磁盘",
                DRIVE_REMOTE => "网络磁盘",
                DRIVE_CDROM => "光驱",
                DRIVE_RAMDISK => "内存盘",
                _ => "磁盘",
            })
            .to_string();

        let used_space = total_bytes.saturating_sub(free_avail);

        list.push(DiskInfo {
            name,
            mount_point: PathBuf::from(root_str),
            file_system,
            kind,
            total_space: total_bytes,
            available_space: free_avail,
            used_space,
            is_removable,
        });
    }

    list
}

#[cfg(not(windows))]
pub fn list_disks() -> Vec<DiskInfo> {
    let disks = Disks::new_with_refreshed_list();
    let mut list: Vec<DiskInfo> = disks
        .iter()
        .filter(|d| {
            let total = d.total_space();
            if total == 0 {
                return false;
            }
            let mount = d.mount_point().to_string_lossy();
            // On macOS, hide internal APFS system volume duplicates under /System/Volumes/
            #[cfg(target_os = "macos")]
            if mount.starts_with("/System/Volumes/") && mount != "/System/Volumes/Data" {
                return false;
            }
            // On Linux, hide virtual/snap loop mounts
            #[cfg(target_os = "linux")]
            if mount.starts_with("/snap/") || mount.starts_with("/boot/efi") {
                return false;
            }
            true
        })
        .map(|d| {
            let total = d.total_space();
            let avail = d.available_space();
            let used = total.saturating_sub(avail);
            let kind = match d.kind() {
                DiskKind::SSD => "SSD",
                DiskKind::HDD => "HDD",
                DiskKind::Unknown(_) => "Disk",
            }
            .to_string();

            DiskInfo {
                name: d.name().to_string_lossy().to_string(),
                mount_point: d.mount_point().to_path_buf(),
                file_system: d.file_system().to_string_lossy().to_string(),
                kind,
                total_space: total,
                available_space: avail,
                used_space: used,
                is_removable: d.is_removable(),
            }
        })
        .collect();

    list.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
    list
}
