// SPDX-License-Identifier: GPL-3.0-only

#[cfg(any(windows, test))]
#[path = "wsl-pilot/args.rs"]
mod cli_args;

#[cfg(not(windows))]
fn main() {
    eprintln!("WSL Pilot requires Windows.");
    std::process::exit(1);
}

#[cfg(windows)]
#[tokio::main]
async fn main() -> std::process::ExitCode {
    match windows_cli::run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wsl-pilot: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
mod windows_cli {
    use std::io;
    use wsl_pilot::pilot::{
        client, daemon, login_task,
        pipe::Endpoint,
        protocol::{self, Operation, Request, Response},
    };

    use super::cli_args::{self, DiskArgs, DistroArgs, HELP, Target};

    pub async fn run() -> io::Result<()> {
        let args = std::env::args_os()
            .skip(1)
            .map(|value| {
                value.into_string().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "arguments must be valid Unicode",
                    )
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        let words: Vec<_> = args.iter().map(String::as_str).collect();
        let (words, json) = cli_args::output_format(&words)?;
        let (operation, distro) = match words {
            [] | ["--help" | "-h"] | ["distro" | "disk", "--help" | "-h"] => {
                println!("{HELP}");
                return Ok(());
            }
            ["--version" | "-V"] => {
                println!("wsl-pilot {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            ["list"] => {
                let names = wsl_pilot::pilot::wsl::registered_names().await?;
                if json {
                    write_value(&names, true)?;
                } else {
                    for name in names {
                        println!("{name}");
                    }
                }
                return Ok(());
            }
            ["distro", args @ ..] => {
                return distro_command(cli_args::distro_command(args)?, json).await;
            }
            ["shutdown", "--yes"] => return distro_command(DistroArgs::Shutdown, json).await,
            ["shutdown", ..] => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected shutdown --yes",
                ));
            }
            ["disk", disk_args @ ..] => {
                return disk_command(cli_args::disk(disk_args)?, json).await;
            }
            [
                "network" | "usb" | "scheduler" | "update" | "shortcut" | "settings",
                ..,
            ] => {
                return integration_command(words, json).await;
            }
            ["daemon", "run"] => return daemon::run().await,
            ["daemon", "login-task", action] | ["autostart", action] => {
                return daemon_login_task(action).await;
            }
            ["status", distro] | ["keepalive" | "login-startup", distro, "status"] => {
                (Operation::Status, *distro)
            }
            ["watch", distro] => (Operation::Watch, *distro),
            ["start", distro] => (Operation::Start, *distro),
            ["stop", distro] => (Operation::Stop, *distro),
            ["restart", distro] => (Operation::Restart, *distro),
            ["compact", distro] => (Operation::Compact, *distro),
            ["keepalive", distro, action @ ("enable" | "disable")] => {
                (Operation::Keepalive(*action == "enable"), *distro)
            }
            ["login-startup", distro, action @ ("enable" | "disable")] => {
                (Operation::LoginStartup(*action == "enable"), *distro)
            }
            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, HELP)),
        };
        let distro = cli_args::distro(distro)?;
        if operation == Operation::Compact && !json {
            return compact(distro).await;
        }
        if operation != Operation::Watch {
            return show(client::request(distro, operation).await?, json);
        }
        let request = Request {
            version: protocol::VERSION,
            distro: distro.to_owned(),
            operation,
        };
        let mut pipe = client::open(&request).await?;
        show(client::reply(&mut pipe, operation).await?, json)?;
        loop {
            show(protocol::read(&mut pipe).await?, json)?;
        }
    }

    async fn compact(distro: &str) -> io::Result<()> {
        use protocol::Activity;
        use std::time::Duration;

        let work = client::request(distro, Operation::Compact);
        tokio::pin!(work);
        let mut poll = tokio::time::interval(Duration::from_millis(750));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last = None;
        loop {
            tokio::select! {
                biased;
                result = &mut work => {
                    let reply = result?;
                    let (state, _) = client::status(reply.clone())?;
                    if state.compact_percent == Some(100) {
                        eprintln!("Compaction complete: 100%");
                    }
                    return show(reply, false);
                }
                _ = poll.tick() => {
                    // Observing progress is best effort; the daemon still owns
                    // compaction and its final reply if an observer fails.
                    if let Ok(Ok(reply)) = tokio::time::timeout(
                        Duration::from_millis(600),
                        client::request(distro, Operation::Status),
                    ).await
                    && let Ok((state, _)) = client::status(reply)
                    && state.operation == Activity::Compacting
                    && last != Some(state.compact_percent)
                    {
                        last = Some(state.compact_percent);
                        if let Some(percent) = state.compact_percent {
                            eprintln!("Compacting {distro}: {percent}%");
                        } else {
                            eprintln!("Compacting {distro}…");
                        }
                    }
                }
            }
        }
    }

    fn write_value(value: &impl serde::Serialize, json: bool) -> io::Result<()> {
        let output = if json {
            serde_json::to_string(value)
        } else {
            serde_json::to_string_pretty(value)
        };
        println!("{}", output.map_err(io::Error::other)?);
        Ok(())
    }

    async fn integration_command(words: &[&str], json: bool) -> io::Result<()> {
        use std::{os::windows::process::CommandExt, process::Stdio};
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;

        let executable = login_task::gui_executable(&std::env::current_exe()?);
        let mut helper = std::process::Command::new(executable);
        helper
            .arg("/pilot-integration")
            .args(words)
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0);
        if json {
            helper.arg("--json");
        }
        let status = tokio::process::Command::from(helper).status().await?;
        if !status.success() {
            // The helper already reported the error in the requested format.
            std::process::exit(status.code().unwrap_or(1));
        }
        Ok(())
    }

    async fn distro_command(args: DistroArgs, json: bool) -> io::Result<()> {
        use wsl_pilot::pilot::distro_cli::{DistroCommand, ExportSpec, ImportSpec, execute};

        let command = match args {
            DistroArgs::List => DistroCommand::List,
            DistroArgs::Detail(name) => DistroCommand::Detail(name),
            DistroArgs::SetDefault(name) => DistroCommand::SetDefault(name),
            DistroArgs::Install { name } => DistroCommand::Install { name },
            DistroArgs::Clone {
                source,
                name,
                install,
            } => DistroCommand::Clone {
                source,
                name,
                install,
            },
            DistroArgs::Move { name, destination } => DistroCommand::Move { name, destination },
            DistroArgs::Unregister { name } => DistroCommand::Unregister { name },
            DistroArgs::Shutdown => DistroCommand::Shutdown,
            DistroArgs::ConfigShow { name } => DistroCommand::ConfigShow { name },
            DistroArgs::ConfigSet { name, file } => DistroCommand::ConfigSet { name, file },
            DistroArgs::SettingsShow { name } => DistroCommand::SettingsShow { name },
            DistroArgs::SettingsSet { name, file } => DistroCommand::SettingsSet { name, file },
            DistroArgs::Export { name, file, vhd } => {
                DistroCommand::Export(ExportSpec { name, file, vhd })
            }
            DistroArgs::Import {
                name,
                install,
                file,
                version,
                vhd,
            } => DistroCommand::Import(ImportSpec {
                name,
                install,
                file,
                version,
                vhd,
            }),
        };
        write_value(&execute(command).await?, json)
    }

    async fn disk_command(args: DiskArgs, json: bool) -> io::Result<()> {
        use wsl_pilot::pilot::disk_cli::{DiskCommand, DiskTarget, MountSpec, execute};

        let target = |target| match target {
            Target::Physical(number) => DiskTarget::Physical(number),
            Target::Vhd(path) => DiskTarget::Vhd(path),
        };
        let command = match args {
            DiskArgs::List => DiskCommand::List,
            DiskArgs::DiscoverPhysical(index) => DiskCommand::DiscoverPhysical(index),
            DiskArgs::RememberPhysical(index) => DiskCommand::RememberPhysical(index),
            DiskArgs::RequiredList => DiskCommand::RequiredList,
            DiskArgs::RequiredSet {
                record_id,
                partuuid,
                filesystem_uuid,
                filesystem,
            } => DiskCommand::RequiredSet {
                record_id,
                partuuid,
                filesystem_uuid,
                filesystem,
            },
            DiskArgs::RequiredClear(record_id) => DiskCommand::RequiredClear(record_id),
            DiskArgs::RequiredVerify(record_id) => DiskCommand::RequiredVerify(record_id),
            DiskArgs::RememberedList => DiskCommand::RememberedList,
            DiskArgs::Restore(record_id) => DiskCommand::Restore(record_id),
            DiskArgs::Remove(record_id) => DiskCommand::Remove(record_id),
            DiskArgs::Unmount(disk) => DiskCommand::Unmount(target(disk)),
            DiskArgs::EnsurePhysical {
                partuuid,
                filesystem_uuid,
                filesystem,
            } => DiskCommand::EnsurePhysical {
                partuuid,
                filesystem_uuid,
                filesystem,
            },
            DiskArgs::Mount(disk, options) => DiskCommand::Mount(MountSpec {
                target: target(disk),
                bare: options.bare,
                name: options.name,
                partition: options.partition,
                filesystem: options.filesystem,
                options: options.options,
            }),
        };
        write_value(&execute(command).await?, json)
    }

    async fn daemon_login_task(action: &str) -> io::Result<()> {
        let endpoint = Endpoint::current_user()?;
        match action {
            "enable" => {
                let dashboard = login_task::gui_executable(&std::env::current_exe()?);
                login_task::register(endpoint.owner_sid(), &dashboard).await?;
                println!("The WSL Pilot background process will start at Windows login.");
            }
            "disable" => {
                login_task::disable(endpoint.owner_sid()).await?;
                println!("The background login task is disabled.");
            }
            "status" => print!("{}", login_task::query(endpoint.owner_sid()).await?),
            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, HELP)),
        }
        Ok(())
    }

    fn show(reply: Response, json: bool) -> io::Result<()> {
        if json {
            println!(
                "{}",
                serde_json::to_string(&reply).map_err(io::Error::other)?
            );
        }
        let (status, enabled_keepalive) = client::status(reply)?;
        if !json {
            println!(
                "{:?} · Keepalive {} ({:?}) · Login startup {} · Background {}",
                status.actual,
                if status.keepalive_enabled {
                    "on"
                } else {
                    "off"
                },
                status.keepalive,
                if status.login_startup { "on" } else { "off" },
                if status.background_running {
                    "running"
                } else {
                    "not running"
                },
            );
            if status.operation == protocol::Activity::Compacting {
                if let Some(percent) = status.compact_percent {
                    println!("Compacting: {percent}%");
                } else {
                    println!("Compacting…");
                }
            } else if status.compact_failed {
                println!("Last compaction failed.");
            }
            if enabled_keepalive {
                println!("Keepalive was also enabled for this distribution.");
            }
        }
        Ok(())
    }
}
