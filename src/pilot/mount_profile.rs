// SPDX-FileCopyrightText: Copyright (c) 2026 owu <wqh@live.com>
// SPDX-License-Identifier: GPL-3.0-only

use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

// Persisted record of a mounted disk in mount.toml
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct MountedDiskRecord {
    pub mount_id: String,
    pub disk_path: String,
    pub disk_type: String, // "physical" or "vhd"
    pub mount_point: String,
    pub mount_time: String,
    pub is_bare: bool,
    #[serde(default = "default_mounted_true")]
    pub is_mounted: bool,
    #[serde(default)]
    pub partition: Option<String>,
    #[serde(default)]
    pub filesystem: Option<String>,
    #[serde(default)]
    pub mount_options: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub physical_identities: Vec<super::PhysicalIdentity>,
}

fn default_mounted_true() -> bool {
    true
}

pub const MOUNT_DISK_CONFIG_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountDiskCommonConfig {
    #[serde(rename = "setting-version", default = "default_mount_disk_version")]
    pub setting_version: u32,
    #[serde(rename = "modify-time", default = "default_modify_time")]
    pub modify_time: String,
}

fn default_mount_disk_version() -> u32 {
    MOUNT_DISK_CONFIG_VERSION
}

fn default_modify_time() -> String {
    chrono::Utc::now().timestamp_millis().to_string()
}

impl Default for MountDiskCommonConfig {
    fn default() -> Self {
        Self {
            setting_version: MOUNT_DISK_CONFIG_VERSION,
            modify_time: default_modify_time(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MountDiskConfig {
    #[serde(default)]
    pub common: MountDiskCommonConfig,
    #[serde(rename = "mounted-disks", alias = "mounted_disks", default)]
    pub mounted_disks: Vec<MountedDiskRecord>,
}

pub(super) fn config_dir() -> io::Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| io::Error::other("missing Windows home folder"))?;
    Ok(crate::profile::config_dir(&home))
}

impl MountDiskConfig {
    pub fn load() -> Self {
        Self::read().unwrap_or_else(|error| {
            tracing::warn!("Failed to read mount.toml: {error}");
            Self::default()
        })
    }

    pub(super) fn read() -> io::Result<Self> {
        Self::read_from(&config_dir()?.join("mount.toml"))
    }

    pub(super) fn read_from(path: &Path) -> io::Result<Self> {
        match crate::config_text::read_text_only(path) {
            Ok(text) => toml::from_str(&text)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }

    pub(super) fn edit<T>(
        update: impl FnOnce(&mut Self) -> io::Result<(T, bool)>,
    ) -> io::Result<(Self, T)> {
        Self::edit_file(&config_dir()?.join("mount.toml"), update)
    }

    fn edit_file<T>(
        path: &Path,
        update: impl FnOnce(&mut Self) -> io::Result<(T, bool)>,
    ) -> io::Result<(Self, T)> {
        let _lock = lock_file(path)?;
        let mut config = Self::read_from(path)?;
        let (result, changed) = update(&mut config)?;
        if changed {
            config.common.modify_time = default_modify_time();
            let text = toml::to_string_pretty(&config).map_err(io::Error::other)?;
            write_atomic(path, text.as_bytes())?;
        }
        Ok((config, result))
    }

    pub(super) fn record(&self, id: &str) -> io::Result<&MountedDiskRecord> {
        let mut matches = self
            .mounted_disks
            .iter()
            .filter(|record| record.mount_id == id);
        let record = matches
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "disk record was not found"))?;
        if matches.next().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "duplicate disk record ID",
            ));
        }
        Ok(record)
    }

    pub(super) fn forget(
        &mut self,
        id: &str,
        rules: &[super::super::startup_mounts::GlobalPhysical],
    ) -> io::Result<MountedDiskRecord> {
        let record = self.record(id)?.clone();
        if rules.iter().any(|rule| rule.record_id == id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "clear the required disk rule before forgetting this record",
            ));
        }
        self.mounted_disks.retain(|item| item.mount_id != id);
        Ok(record)
    }

    pub fn add_or_update(&mut self, record: MountedDiskRecord) {
        self.apply(|config| {
            config.mounted_disks.retain(|item| {
                item.disk_path != record.disk_path || item.mount_id != record.mount_id
            });
            config.mounted_disks.push(record);
            true
        });
    }

    pub fn set_mount_status(&mut self, disk_path_or_id: &str, is_mounted: bool) {
        self.apply(|config| {
            let Some(record) = config
                .mounted_disks
                .iter_mut()
                .find(|item| matches_record(item, disk_path_or_id))
            else {
                return false;
            };
            let changed = record.is_mounted != is_mounted;
            record.is_mounted = is_mounted;
            changed
        });
    }

    pub fn update_observations(&mut self, observations: &[(MountedDiskRecord, bool)]) {
        if observations.is_empty() {
            return;
        }
        self.apply(|config| {
            let mut changed = false;
            for (previous, is_mounted) in observations {
                if let Some(record) = config
                    .mounted_disks
                    .iter_mut()
                    .find(|current| *current == previous)
                {
                    record.is_mounted = *is_mounted;
                    changed = true;
                }
            }
            changed
        });
    }

    fn apply(&mut self, update: impl FnOnce(&mut Self) -> bool) {
        match Self::edit(|config| Ok(((), update(config)))) {
            Ok((config, ())) => *self = config,
            Err(error) => tracing::warn!("Failed to update mount.toml: {error}"),
        }
    }
}

fn matches_record(record: &MountedDiskRecord, key: &str) -> bool {
    record.mount_id == key || record.disk_path == key || record.disk_path == key.replace('/', "\\")
}

pub(in crate::pilot) fn lock_file(path: &Path) -> io::Result<fs::File> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing profile directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("missing profile file name"))?;
    let mut lock_name = name.to_os_string();
    lock_name.push(".lock");
    fs::create_dir_all(parent)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(parent.join(lock_name))?;
    lock.lock()?;
    Ok(lock)
}

pub(in crate::pilot) fn write_atomic(path: &Path, text: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing profile directory"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(text)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pilot::startup_mounts::{GlobalPhysical, PhysicalIdentity};

    const LEGACY: &str = r#"
[[mounted_disks]]
mount-id = "phys_legacy"
disk-path = '\\.\PHYSICALDRIVE9'
disk-type = "physical"
mount-point = "/mnt/wsl (bare)"
mount-time = "2026-01-01 00:00"
is-bare = true
"#;

    #[test]
    fn read_only_history_preserves_missing_profile_and_legacy_encoding() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("profile").join("mount.toml");
        assert!(MountDiskConfig::read_from(&path)?.mounted_disks.is_empty());
        let parent = path.parent().unwrap();
        assert!(!parent.exists());

        fs::create_dir(parent)?;
        let mut legacy = vec![0xff, 0xfe];
        legacy.extend(LEGACY.encode_utf16().flat_map(u16::to_le_bytes));
        fs::write(&path, &legacy)?;
        let cfg = MountDiskConfig::read_from(&path)?;
        let record = cfg.record("phys_legacy")?;
        assert!(record.is_mounted);
        assert!(record.physical_identities.is_empty());
        assert_eq!(fs::read(&path)?, legacy);
        assert!(!parent.join("mount.toml.lock").exists());
        Ok(())
    }

    #[test]
    fn forgetting_a_required_disk_preserves_history_until_rule_is_cleared() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("mount.toml");
        fs::write(&path, LEGACY)?;
        let rule = GlobalPhysical {
            record_id: "phys_legacy".into(),
            disk_label: "Test disk".into(),
            identity: PhysicalIdentity {
                partuuid: "40112120-c498-43c1-bb1b-e08cffe76a87".into(),
                uuid: "c47761e7-f52d-42f6-835c-3a0bd5dd4bbf".into(),
                filesystem: "ext4".into(),
            },
        };
        let result = MountDiskConfig::edit_file(&path, |config| {
            config
                .forget("phys_legacy", &[rule])
                .map(|record| (record, true))
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(fs::read_to_string(&path)?, LEGACY);

        MountDiskConfig::edit_file(&path, |config| {
            config
                .forget("phys_legacy", &[])
                .map(|record| (record, true))
        })?;
        assert!(MountDiskConfig::read_from(&path)?.mounted_disks.is_empty());
        Ok(())
    }

    #[test]
    fn concurrent_history_edits_do_not_lose_records_or_overwrite_invalid_history() -> io::Result<()>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("mount.toml");
        fs::write(&path, LEGACY)?;
        let legacy = MountDiskConfig::read_from(&path)?
            .record("phys_legacy")?
            .clone();
        let results = std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                MountDiskConfig::edit_file(&path, |config| {
                    config.mounted_disks.push(MountedDiskRecord {
                        mount_id: "first".into(),
                        ..legacy.clone()
                    });
                    Ok(((), true))
                })
            });
            let second = scope.spawn(|| {
                MountDiskConfig::edit_file(&path, |config| {
                    config.mounted_disks.push(MountedDiskRecord {
                        mount_id: "second".into(),
                        ..legacy.clone()
                    });
                    Ok(((), true))
                })
            });
            (first.join().unwrap(), second.join().unwrap())
        });
        results.0?;
        results.1?;
        let cfg = MountDiskConfig::read_from(&path)?;
        assert_eq!(cfg.mounted_disks.len(), 3);
        assert!(cfg.record("first").is_ok());
        assert!(cfg.record("second").is_ok());

        fs::write(&path, "invalid = [")?;
        let result = MountDiskConfig::edit_file(&path, |_| Ok(((), true)));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read_to_string(&path)?, "invalid = [");
        Ok(())
    }
}
