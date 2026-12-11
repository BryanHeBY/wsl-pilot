// SPDX-License-Identifier: GPL-3.0-only

use std::path::{Path, PathBuf};

pub mod instances;

pub fn config_dir(home: &Path) -> PathBuf {
    let current = home.join(".wsl-pilot");
    let legacy = home.join(".wsldashboard");
    if legacy.try_exists().unwrap_or(true) {
        legacy
    } else {
        current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_profiles_use_pilot_and_existing_profiles_remain_readable() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        let current = home.path().join(".wsl-pilot");
        let legacy = home.path().join(".wsldashboard");
        assert_eq!(config_dir(home.path()), current);
        assert!(!current.exists());
        std::fs::create_dir(&legacy)?;
        assert_eq!(config_dir(home.path()), legacy);
        std::fs::create_dir(&current)?;
        assert_eq!(config_dir(home.path()), legacy);
        Ok(())
    }
}
