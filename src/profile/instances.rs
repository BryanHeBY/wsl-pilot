// SPDX-FileCopyrightText: Copyright (c) 2026 owu <wqh@live.com>
// SPDX-License-Identifier: GPL-3.0-only

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

const VERSION: u32 = 2;
pub const LEGACY_INIT_SCRIPT: &str = "/etc/init.wsl-dashboard";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedDistro {
    pub name: String,
    pub status: String,
    pub version: String,
    #[serde(rename = "is-default", default)]
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct InstanceCommonConfig {
    pub setting_version: u32,
    pub modify_time: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct DistroInstanceConfig {
    pub terminal_dir: String,
    pub vscode_dir: String,
    pub distro_notes: String,
    pub auto_startup: bool,
    pub startup_script: String,
    pub terminal_proxy: bool,
}

impl Default for DistroInstanceConfig {
    fn default() -> Self {
        Self {
            terminal_dir: "~".into(),
            vscode_dir: "/home".into(),
            distro_notes: String::new(),
            auto_startup: false,
            startup_script: String::new(),
            terminal_proxy: true,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct InstancePatch {
    terminal_dir: Option<String>,
    vscode_dir: Option<String>,
    distro_notes: Option<String>,
    startup_script: Option<String>,
    terminal_proxy: Option<bool>,
}

impl InstancePatch {
    pub fn parse(contents: &str) -> io::Result<Self> {
        let mut patch: Self = toml::from_str(contents)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        for path in [&mut patch.terminal_dir, &mut patch.vscode_dir]
            .into_iter()
            .flatten()
        {
            *path = path.trim().to_owned();
            if path.is_empty() || path.contains(char::is_control) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid guest directory",
                ));
            }
        }
        if let Some(notes) = &patch.distro_notes
            && (notes.chars().count() > 24 || notes.contains(char::is_control))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "distribution notes must be at most 24 characters",
            ));
        }
        if let Some(script) = &mut patch.startup_script {
            *script = script.trim().to_owned();
            if script == LEGACY_INIT_SCRIPT
                || script.contains(char::is_control)
                || (!script.is_empty() && !script.starts_with('/'))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "startup script must be an absolute guest path outside the reserved Pilot hook",
                ));
            }
        }
        if patch.terminal_dir.is_none()
            && patch.vscode_dir.is_none()
            && patch.distro_notes.is_none()
            && patch.startup_script.is_none()
            && patch.terminal_proxy.is_none()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "instance settings patch is empty",
            ));
        }
        Ok(patch)
    }

    pub fn apply(self, instance: &mut DistroInstanceConfig) {
        if let Some(path) = self.terminal_dir {
            instance.terminal_dir = path;
        }
        if let Some(path) = self.vscode_dir {
            instance.vscode_dir = path;
        }
        if let Some(notes) = self.distro_notes {
            instance.distro_notes = notes;
        }
        if let Some(path) = self.startup_script {
            instance.startup_script = path;
        }
        if let Some(proxy) = self.terminal_proxy {
            instance.terminal_proxy = proxy;
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstancesContainer {
    pub common: InstanceCommonConfig,
    #[serde(rename = "last-distros", alias = "last_distros", default)]
    pub last_distros: Vec<CachedDistro>,
    pub instances: HashMap<String, DistroInstanceConfig>,
}

impl Default for InstancesContainer {
    fn default() -> Self {
        Self {
            common: InstanceCommonConfig {
                setting_version: VERSION,
                modify_time: chrono::Utc::now().timestamp_millis().to_string(),
            },
            last_distros: Vec::new(),
            instances: HashMap::new(),
        }
    }
}

pub fn path() -> io::Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| io::Error::other("missing Windows home folder"))?;
    Ok(super::config_dir(&home).join("instances.toml"))
}

pub fn read(path: &Path) -> io::Result<InstancesContainer> {
    let text = match crate::config_text::read_text_only(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(InstancesContainer::default());
        }
        Err(error) => return Err(error),
    };
    let mut container: InstancesContainer =
        toml::from_str(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if container.common.setting_version < 2 {
        for instance in container.instances.values_mut() {
            instance.distro_notes.clear();
        }
    }
    Ok(container)
}

/// Serialize GUI and CLI read-modify-write operations on the instance file.
pub fn update(path: &Path, edit: impl FnOnce(&mut InstancesContainer) -> bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing instance settings directory"))?;
    fs::create_dir_all(parent)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut container = read(path)?;
    if container.common.setting_version > VERSION {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported instance settings version",
        ));
    }
    if edit(&mut container) {
        container.common.modify_time = chrono::Utc::now().timestamp_millis().to_string();
        container.common.setting_version = VERSION;
        let text = toml::to_string_pretty(&container).map_err(io::Error::other)?;
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        staged.write_all(text.as_bytes())?;
        staged.as_file().sync_all()?;
        staged.persist(path).map_err(|error| error.error)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_login_and_sibling_settings_remain_when_cli_patches_instance() -> io::Result<()> {
        let temporary = tempfile::tempdir()?;
        let path = temporary.path().join("instances.toml");
        assert!(read(&path)?.instances.is_empty());
        assert!(!path.exists());
        let old = r#"[common]
setting-version = 1
modify-time = "old"

[[last_distros]]
name = "Other"
status = "Stopped"
version = "2"

[instances.Other]
terminal-dir = "/home/other"

[instances."Pilot Test"]
auto-startup = true
startup-script = "/usr/bin/legacy-hook"
"#;
        fs::write(&path, old)?;
        let current = read(&path)?;
        assert!(current.instances["Pilot Test"].auto_startup);
        assert!(current.instances["Pilot Test"].terminal_proxy);
        assert_eq!(fs::read_to_string(&path)?, old);

        let patch = InstancePatch::parse("distro-notes = \"实验\"\nterminal-proxy = false")?;
        update(&path, |container| {
            patch.apply(container.instances.get_mut("Pilot Test").unwrap());
            true
        })?;
        let current = read(&path)?;
        assert_eq!(current.common.setting_version, VERSION);
        let edited = &current.instances["Pilot Test"];
        assert_eq!(edited.distro_notes, "实验");
        assert_eq!(edited.startup_script, "/usr/bin/legacy-hook");
        assert!(edited.auto_startup);
        assert!(!edited.terminal_proxy);
        assert_eq!(current.instances["Other"].terminal_dir, "/home/other");
        assert_eq!(current.last_distros[0].name, "Other");
        Ok(())
    }

    #[test]
    fn invalid_patch_and_invalid_profile_cannot_choose_or_replace_legacy_policy() -> io::Result<()>
    {
        for invalid in [
            "auto-startup = false",
            "distro-notes = '1234567890123456789012345'",
            "startup-script = '/etc/init.wsl-dashboard'",
            "startup-script = 'relative'",
            "terminal-dir = '   '",
            "",
        ] {
            assert_eq!(
                InstancePatch::parse(invalid).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        let temporary = tempfile::tempdir()?;
        let path = temporary.path().join("instances.toml");
        fs::write(&path, "[invalid")?;
        let error = update(&path, |_| panic!("must not edit unreadable settings")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read_to_string(path)?, "[invalid");
        Ok(())
    }
}
