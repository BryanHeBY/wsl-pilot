// SPDX-License-Identifier: GPL-3.0-only

//! Shared per-distribution lifecycle and local IPC for WSL Pilot.

pub mod actor;
pub mod controller;
pub mod journal;
pub mod protocol;
pub mod server;

#[cfg(any(windows, test))]
mod compaction_gate;

#[cfg(any(windows, test))]
mod process_reap;

#[cfg(any(windows, test))]
mod startup_mounts;

#[cfg(windows)]
pub mod client;
#[cfg(windows)]
pub mod daemon;
#[cfg(windows)]
pub mod login_task;
#[cfg(windows)]
pub mod pipe;
#[cfg(windows)]
pub mod wsl;

#[cfg(windows)]
mod disks;

#[cfg(any(windows, test))]
pub mod disk_cli;

#[cfg(any(windows, test))]
pub mod distro_cli;
