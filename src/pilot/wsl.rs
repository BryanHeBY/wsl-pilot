// SPDX-License-Identifier: GPL-3.0-only

//! Command construction and status decoding for the Windows WSL client.
//! Callers must obtain the distribution name from the user's WSL inventory.

use std::process::{Command, Stdio};
use std::{io, os::windows::process::CommandExt, path::PathBuf};

use super::protocol::Actual;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn command() -> io::Result<Command> {
    let root = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Windows SystemRoot is missing"))?;
    let root = PathBuf::from(root);
    let mut cmd = Command::new(root.join("System32").join("wsl.exe"));
    cmd.current_dir(root)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(cmd)
}

pub fn list_running() -> io::Result<Command> {
    let mut cmd = command()?;
    cmd.args(["--list", "--running", "--quiet"]);
    Ok(cmd)
}

pub fn keepalive(distro: &str) -> io::Result<Command> {
    let mut cmd = command()?;
    cmd.args([
        "--distribution",
        distro,
        "--user",
        "root",
        "--exec",
        "/bin/sh",
        "-c",
        r#"exec 9>/run/wsl-pilot-keepalive.lock
flock -n 9 || exit 1
exec 8<&0
sleep infinity < /dev/null 8<&- &
child=$!
trap 'kill "$child" "$reader" 2>/dev/null; wait "$child" "$reader" 2>/dev/null' EXIT
( IFS= read -r _ <&8; kill "$child" 2>/dev/null ) &
reader=$!
kill -0 "$child" || exit 1
printf 'ready\n'
wait "$child""#,
    ])
    .stdin(Stdio::piped())
    .stderr(Stdio::null());
    Ok(cmd)
}

pub fn terminate(distro: &str) -> io::Result<Command> {
    let mut cmd = command()?;
    cmd.args(["--terminate", distro]);
    Ok(cmd)
}

/// Interpret the successful output of the quiet, running-only list. A
/// command failure or malformed response is never proof that WSL stopped.
/// Only use this after verifying that the named distro is registered.
pub fn observation(success: bool, stdout: &[u8], distro: &str) -> Actual {
    if !success {
        return Actual::Unknown;
    }
    let Ok(decoded) = decode_output(stdout) else {
        return Actual::Unknown;
    };
    if decoded.lines().any(|line| line.trim() == distro) {
        Actual::Running
    } else {
        Actual::Stopped
    }
}

pub(super) fn decode_output(stdout: &[u8]) -> io::Result<String> {
    let decoded = if let Some(bytes) = stdout.strip_prefix(&[0xff, 0xfe]) {
        utf16le(bytes)
    } else if stdout.contains(&0) {
        utf16le(stdout)
    } else {
        std::str::from_utf8(stdout)
            .ok()
            .map(|s| s.trim_start_matches('\u{feff}').to_owned())
    };
    decoded
        .filter(|text| !text.contains('\0'))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid Windows command output"))
}

pub async fn registered_names() -> io::Result<Vec<String>> {
    let mut list = command()?;
    list.args(["--list", "--quiet"]);
    let mut list = tokio::process::Command::from(list);
    list.kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), list.output())
        .await
        .map_err(io::Error::other)??;
    if !output.status.success() {
        return Err(io::Error::other("could not list WSL distributions"));
    }
    let text = decode_output(&output.stdout)?;
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

fn utf16le(bytes: &[u8]) -> Option<String> {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let units: Vec<_> = chunks.iter().copied().map(u16::from_le_bytes).collect();
    String::from_utf16(&units).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_keeps_distro_name_out_of_the_shell_program() -> io::Result<()> {
        let distro = "Arch test & echo example";
        let cmd = keepalive(distro)?;
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args[1], distro);
        assert!(!args.last().unwrap().to_string_lossy().contains(distro));
        assert_eq!(
            terminate(distro)?.get_args().collect::<Vec<_>>(),
            ["--terminate", distro]
        );
        Ok(())
    }

    #[test]
    fn matches_full_names_in_real_wsl_encoding() {
        let raw = "Arch Test\r\n麒麟\r\n";
        let utf16: Vec<_> = raw.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(observation(true, &utf16, "麒麟"), Actual::Running);
        assert_eq!(observation(true, &utf16, "Arch"), Actual::Stopped);
        assert_eq!(
            observation(true, raw.as_bytes(), "Arch Test"),
            Actual::Running
        );
        assert_eq!(observation(true, b"", "Arch"), Actual::Stopped);
    }

    #[test]
    fn bad_status_output_is_not_stopped() {
        assert_eq!(observation(false, b"", "Arch"), Actual::Unknown);
        assert_eq!(
            observation(true, &[0xff, 0xfe, b'A'], "Arch"),
            Actual::Unknown
        );
        assert_eq!(observation(true, &[0, 0], "Arch"), Actual::Unknown);
    }
}

/// Get the current backing-file length without booting the distribution.
pub fn registered_disk_size(distro: &str) -> io::Result<u64> {
    let path = super::disks::registered_disk(distro)?;
    Ok(std::fs::metadata(path)?.len())
}

#[derive(Clone)]
pub struct Native {
    distro: String,
}

impl Native {
    pub fn new(distro: String) -> Self {
        Self { distro }
    }

    pub async fn status(distro: &str) -> Actual {
        let Ok(list) = list_running() else {
            return Actual::Unknown;
        };
        match timed_output(list, 5).await {
            Ok(result) => observation(result.status.success(), &result.stdout, distro),
            Err(_) => Actual::Unknown,
        }
    }

    async fn require_stopped(distro: &str) -> io::Result<()> {
        // Absence from the running list alone does not prove that a
        // missing, converting or ambiguously registered distro is stopped.
        let ready = registered_names().await?;
        if ready.iter().filter(|name| name.as_str() == distro).count() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Windows must confirm the exact distribution is registered and ready",
            ));
        }
        if Self::status(distro).await == Actual::Stopped {
            Ok(())
        } else {
            Err(io::Error::other(
                "Windows must confirm the WSL 2 distribution is stopped",
            ))
        }
    }
}

async fn timed_output(command: Command, seconds: u64) -> io::Result<std::process::Output> {
    let mut cmd = tokio::process::Command::from(command);
    cmd.kill_on_drop(true);
    tokio::time::timeout(std::time::Duration::from_secs(seconds), cmd.output())
        .await
        .map_err(io::Error::other)?
}

fn checked(output: std::process::Output, operation: &str) -> io::Result<std::process::Output> {
    if output.status.success() {
        return Ok(output);
    }
    let detail = decode_output(&output.stderr).unwrap_or_default();
    let detail = detail.trim();
    Err(io::Error::other(format!(
        "WSL could not {operation} ({}): {detail}",
        output.status
    )))
}

pub(super) async fn startup_block_inventory() -> io::Result<String> {
    // Fixed, read-only system-distro query; does not start any user distribution.
    let mut cmd = command()?;
    cmd.args([
        "--system",
        "--user",
        "root",
        "--exec",
        "lsblk",
        "--json",
        "--list",
        "--paths",
        "--output",
        "NAME,PARTUUID,UUID,FSTYPE",
    ]);
    let result = checked(timed_output(cmd, 7).await?, "read physical disk identity")?;
    decode_output(&result.stdout)
}

struct StartupMounts;

impl super::startup_mounts::Ops for StartupMounts {
    async fn probe(
        &self,
        mount: &super::startup_mounts::Mount,
    ) -> io::Result<super::startup_mounts::Probe> {
        // The WSL system distribution can inspect shared mounts without
        // booting the target distribution or invoking its login hook.
        if mount.physical_partuuid.is_some() {
            return super::startup_mounts::physical_probe_result(
                &startup_block_inventory().await?,
                mount,
            );
        }
        let mut cmd = command()?;
        cmd.args([
            "--system",
            "--exec",
            "findmnt",
            "--noheadings",
            "--raw",
            "--output",
            "UUID",
            "--mountpoint",
            &mount.target(),
        ]);
        let output = timed_output(cmd, 7).await?;
        super::startup_mounts::probe_result(
            &decode_output(&output.stdout)?,
            output.status.success(),
            output.status.code() == Some(1) && decode_output(&output.stderr)?.trim().is_empty(),
            &mount.uuid,
        )
    }

    async fn mount_vhd(&self, mount: &super::startup_mounts::Mount) -> io::Result<()> {
        let source = mount.vhd.as_deref().expect("verified configured source");
        let source = std::path::Path::new(source);
        if !source.is_absolute()
            || !source
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| x.eq_ignore_ascii_case("vhd") || x.eq_ignore_ascii_case("vhdx"))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "VHD must be an absolute .vhd/.vhdx file",
            ));
        }
        let canonical = tokio::fs::canonicalize(source).await?;
        if !tokio::fs::metadata(&canonical).await?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "VHD is not a file",
            ));
        }
        // Never repurpose any registered distribution's root disk as data.
        for distro in registered_names().await? {
            match super::disks::registered_disk(&distro) {
                Ok(root) => {
                    let root = tokio::fs::canonicalize(root).await?;
                    if canonical
                        .as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&root.as_os_str().to_string_lossy())
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "VHD belongs to a registered distribution",
                        ));
                    }
                }
                // WSL1 has no registered virtual hard disk.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        let mut cmd = command()?;
        cmd.args(["--mount", "--vhd"]).arg(source);
        cmd.args(["--name", &mount.name]);
        if let Some(partition) = mount.partition {
            cmd.arg("--partition").arg(partition.to_string());
        }
        if let Some(fs) = &mount.filesystem {
            cmd.args(["--type", fs]);
        }
        checked(
            timed_output(cmd, 12).await?,
            "mount required VHD (Windows may require Administrator privileges)",
        )?;
        Ok(())
    }

    async fn attach_physical(&self, guid: &str) -> io::Result<()> {
        super::disk_cli::attach_startup_physical(guid).await
    }
}

pub(super) async fn ensure_explicit_physical(
    partuuid: &str,
    uuid: &str,
    fs: &str,
) -> io::Result<()> {
    let requirement = super::startup_mounts::Mount::explicit_physical(partuuid, uuid, fs)?;
    ensure_mount_requirements(&[requirement]).await
}

pub use super::startup_mounts::{GlobalPhysical, PhysicalIdentity};

fn global_policy_path() -> io::Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| io::Error::other("missing Windows home folder"))?;
    Ok(crate::profile::config_dir(&home).join("startup-physical.toml"))
}

pub fn global_physical_rules() -> io::Result<Vec<GlobalPhysical>> {
    super::startup_mounts::read_global(&global_policy_path()?)
}

pub fn set_global_physical_rule(record_id: &str, rule: Option<GlobalPhysical>) -> io::Result<()> {
    super::startup_mounts::write_global(&global_policy_path()?, record_id, rule)
}

async fn registered_execution_generation(distro: &str) -> io::Result<u32> {
    // The registry's Version field identifies the rootfs format, not the
    // execution generation. Only the WSL inventory's exact row can exempt
    // WSL 1; unavailable or ambiguous inventory must block the start.
    let names = registered_names().await?;
    let mut list = command()?;
    list.args(["--list", "--verbose"]);
    let output = checked(
        timed_output(list, 10).await?,
        "list distribution generations",
    )?;
    super::distro_cli::execution_generation(&decode_output(&output.stdout)?, &names, distro)
}

pub async fn ensure_startup_mounts(distro: &str) -> io::Result<()> {
    let path = global_policy_path()?;
    let config = path.with_file_name("startup-mounts.toml");
    let mounts = match tokio::fs::read(config).await {
        Ok(bytes) => super::startup_mounts::required(&decode_output(&bytes)?, distro)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let mounts = if tokio::fs::try_exists(&path).await? {
        let version = registered_execution_generation(distro).await?;
        if version == 1 {
            mounts
        } else {
            let global =
                tokio::task::spawn_blocking(move || super::startup_mounts::read_global(&path))
                    .await
                    .map_err(io::Error::other)??;
            super::startup_mounts::for_version(mounts, &global, version)?
        }
    } else {
        mounts
    };
    ensure_mount_requirements(&mounts).await
}

async fn ensure_mount_requirements(mounts: &[super::startup_mounts::Mount]) -> io::Result<()> {
    static MOUNT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    if mounts.is_empty() {
        return Ok(());
    }
    let seconds = if mounts.iter().any(|mount| mount.physical_partuuid.is_some()) {
        55
    } else {
        16
    };
    tokio::time::timeout(std::time::Duration::from_secs(seconds), async {
        let _lock = MOUNT_LOCK.lock().await;
        super::startup_mounts::ensure(mounts, &StartupMounts).await
    })
    .await
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "startup mount verification timed out",
        )
    })?
}

impl super::actor::Backend for Native {
    fn startup_mounts(&self) -> super::actor::Work<io::Result<()>> {
        let distro = self.distro.clone();
        Box::pin(async move { ensure_startup_mounts(&distro).await })
    }

    fn spawn_keepalive(&self) -> io::Result<super::actor::Session> {
        use std::time::Duration;
        use tokio::{
            io::{AsyncBufReadExt, BufReader},
            sync::{oneshot, watch},
            time::timeout,
        };

        let mut cmd = tokio::process::Command::from(keepalive(&self.distro)?);
        let mut child = cmd.kill_on_drop(true).spawn()?;
        let (cancel, mut cancelled) = oneshot::channel();
        let (mark_ready, ready) = watch::channel(false);
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            let handshake = tokio::select! {
                _ = &mut cancelled => None,
                line = timeout(Duration::from_secs(12), lines.next_line()) => Some(line),
            };
            if matches!(handshake, Some(Ok(Ok(Some(ref line)))) if line == "ready") {
                mark_ready.send_replace(true);
                tokio::select! {
                    _ = cancelled => {}
                    status = child.wait() => {
                        if let Ok(exit) = &status {
                            // The worker exited unexpectedly, but the process
                            // is reaped. The actor's existing recovery still runs.
                            tracing::warn!(%exit, "WSL keepalive exited");
                            return Ok(());
                        }
                        drop(stdin);
                        return super::process_reap::finish_wait(Ok(status), child.kill()).await;
                    }
                }
            }
            // Closing only this client's stdin releases the guest sleep and
            // its per-distro lock. Reap the client before a successor can run.
            drop(stdin);
            let waited = timeout(Duration::from_secs(3), child.wait()).await;
            super::process_reap::finish_wait(waited, child.kill()).await?;
            if handshake.is_some() && !*mark_ready.borrow() {
                // Readiness failure and a proven release are separate.
                tracing::warn!(
                    "guest keepalive did not become ready (requires flock and sleep infinity)"
                );
            }
            Ok(())
        });
        Ok(super::actor::Session {
            cancel,
            ready,
            task,
        })
    }

    fn observe(&self) -> super::actor::Work<Actual> {
        let distro = self.distro.clone();
        Box::pin(async move { Self::status(&distro).await })
    }

    fn start(&self, login: bool) -> super::actor::Work<io::Result<()>> {
        let distro = self.distro.clone();
        Box::pin(async move {
            let mut cmd = command()?;
            cmd.args(["--distribution", &distro]);
            if login {
                let settings = super::daemon::legacy_settings()?;
                if let Some(hook) = settings.get(&distro).and_then(|settings| settings.hook()) {
                    cmd.args(["--user", "root", "--exec", hook]);
                } else {
                    cmd.args(["--exec", "/bin/true"]);
                }
            } else {
                cmd.args(["--exec", "/bin/true"]);
            }
            checked(timed_output(cmd, 20).await?, "start distribution")?;
            Ok(())
        })
    }

    fn terminate(&self) -> super::actor::Work<io::Result<()>> {
        let distro = self.distro.clone();
        Box::pin(async move {
            checked(
                timed_output(terminate(&distro)?, 12).await?,
                "terminate distribution",
            )?;
            Ok(())
        })
    }

    fn prepare_login(&self) -> super::actor::Work<io::Result<()>> {
        Box::pin(async {
            let endpoint = super::pipe::Endpoint::current_user()?;
            let dashboard = super::login_task::gui_executable(&std::env::current_exe()?);
            super::login_task::register(endpoint.owner_sid(), &dashboard).await
        })
    }

    fn compact(&self) -> super::actor::Work<io::Result<()>> {
        let (progress, _) = tokio::sync::watch::channel(None);
        self.compact_with_progress(progress)
    }

    fn compact_with_progress(
        &self,
        progress: tokio::sync::watch::Sender<Option<u8>>,
    ) -> super::actor::Work<io::Result<()>> {
        let distro = self.distro.clone();
        Box::pin(async move {
            super::compaction_gate::guarded(
                || registered_execution_generation(&distro),
                || Self::require_stopped(&distro),
                || super::disks::registered_disk(&distro),
                |path| async move {
                    tokio::task::spawn_blocking(move || {
                        super::disks::compact_with_progress(&path, |sample| {
                            progress.send_replace(sample);
                        })
                    })
                    .await
                    .map_err(io::Error::other)?
                },
            )
            .await
        })
    }
}
