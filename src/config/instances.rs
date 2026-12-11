// SPDX-FileCopyrightText: Copyright (c) 2026 owu <wqh@live.com>
// SPDX-License-Identifier: GPL-3.0-only

use std::path::Path;

use crate::config::models::InstancesContainer;
use wsl_pilot::profile::instances;

pub use instances::update;

pub fn load_instances(path: &Path) -> InstancesContainer {
    instances::read(path).unwrap_or_else(|error| {
        tracing::warn!(%error, path = %path.display(), "Could not read instance settings");
        InstancesContainer::default()
    })
}
