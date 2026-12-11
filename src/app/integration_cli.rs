// SPDX-FileCopyrightText: Copyright (c) 2026 owu <wqh@live.com>
// SPDX-License-Identifier: GPL-3.0-only

use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wsl_pilot::pilot::{protocol::Actual, wsl::Native};

use crate::app::{scheduler_task::schtasks, updater};
use crate::config::{Config, NetworkConfig, UsbConfigFile};
use crate::network::{
    models::{HttpProxyConfig, PortProxyRule},
    port_proxy, scanner,
};
use crate::shortcut::config as shortcuts;
use crate::usb::UsbManager;
use crate::utils::version::{UpdateChannel, effective_channel};

mod mutations;

const USAGE: &str = "wsl-pilot network interfaces [--json]
wsl-pilot network ports list|remove ID|apply ID CONNECT_IPV4 [--json]
wsl-pilot network ports add ID DISTRO LISTEN_IPV4 LISTEN_PORT TARGET_PORT [--firewall] [--json]
wsl-pilot network proxy show|set HOST PORT [--no-proxy LIST]|clear [--json]
wsl-pilot usb list|bind BUS [--force]|unbind BUS|attach BUS DISTRO|detach BUS [--json]
wsl-pilot usb config list|set VID:PID BUS DISTRO boot-attach|auto-attach|force-bind true|false [--json]
wsl-pilot scheduler list|validate CRON|enable ID|disable ID|run ID|delete ID [--json]
wsl-pilot scheduler create ID CRON COMMAND [ARGUMENTS] [--json]
wsl-pilot scheduler update OLD_ID ID CRON COMMAND [ARGUMENTS] [--json]
wsl-pilot update check|download [stable|beta] [--json]
wsl-pilot shortcut list|set TARGET CHORD|clear TARGET [--json]
wsl-pilot settings show|set KEY VALUE [--json]";

pub async fn run(args: &[String]) -> ExitCode {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let (args, json_output) = match args.split_last() {
        Some((&"--json", args)) => (args, true),
        _ => (args.as_slice(), false),
    };
    if matches!(args, [_, "--help" | "-h"]) {
        return if writeln!(io::stdout().lock(), "{USAGE}").is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let command = match parse(args) {
        Ok(command) => command,
        Err(error) => {
            report_error(&error, json_output);
            return ExitCode::from(2);
        }
    };
    match execute(command).await {
        Ok(output) => {
            let mut stdout = io::stdout().lock();
            let result = if json_output {
                serde_json::to_writer(&mut stdout, &output)
            } else {
                serde_json::to_writer_pretty(&mut stdout, &output)
            };
            if result.is_ok() && writeln!(stdout).is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            report_error(&error, json_output);
            ExitCode::FAILURE
        }
    }
}

fn report_error(error: &str, json_output: bool) {
    let mut stderr = io::stderr().lock();
    if json_output {
        let _ = serde_json::to_writer(&mut stderr, &json!({ "error": error }));
        let _ = writeln!(stderr);
    } else {
        let _ = writeln!(stderr, "{error}");
    }
}

#[derive(Debug)]
enum Command<'a> {
    Interfaces,
    Ports,
    PortAdd(PortProxyRule),
    PortRemove(&'a str),
    PortApply {
        id: &'a str,
        target: Ipv4Addr,
    },
    Proxy,
    ProxyWrite(HttpProxyConfig),
    UsbList,
    UsbConfigList,
    UsbConfigSet {
        vid_pid: &'a str,
        bus: &'a str,
        distro: &'a str,
        preference: mutations::UsbPreference,
        enabled: bool,
    },
    UsbBind {
        bus: &'a str,
        force: bool,
    },
    UsbUnbind(&'a str),
    UsbAttach {
        bus: &'a str,
        distro: &'a str,
    },
    UsbDetach(&'a str),
    TaskList,
    TaskValidate(&'a str),
    TaskChange {
        action: TaskAction,
        id: &'a str,
    },
    TaskWrite {
        old_id: Option<&'a str>,
        id: &'a str,
        cron: &'a str,
        command: &'a str,
        arguments: &'a str,
    },
    Update {
        channel: Option<UpdateChannel>,
        download: bool,
    },
    ShortcutList,
    ShortcutChange {
        target: &'a str,
        stroke: Option<crate::shortcut::keymap::KeyStroke>,
    },
    SettingsShow,
    Setting {
        key: &'a str,
        value: &'a str,
    },
}

#[derive(Debug, PartialEq, Eq)]
enum TaskAction {
    Enable,
    Disable,
    Run,
    Delete,
}

fn parse<'a>(args: &[&'a str]) -> Result<Command<'a>, String> {
    Ok(match args {
        ["network", "interfaces"] => Command::Interfaces,
        ["network", "ports", "list"] => Command::Ports,
        [
            "network",
            "ports",
            "add",
            id,
            distro,
            listen,
            source,
            target,
        ]
        | [
            "network",
            "ports",
            "add",
            id,
            distro,
            listen,
            source,
            target,
            "--firewall",
        ] => Command::PortAdd(PortProxyRule {
            id: safe_identifier(id, "rule ID")?.into(),
            distro_name: safe_identifier(distro, "distribution name")?.into(),
            listen_address: mutations::ipv4(listen)?.to_string(),
            listen_port: mutations::port(source)?,
            target_port: mutations::port(target)?,
            enable_firewall: args.len() == 9,
            notes: String::new(),
        }),
        ["network", "ports", "remove", id] => Command::PortRemove(id),
        ["network", "ports", "apply", id, target] => Command::PortApply {
            id,
            target: mutations::ipv4(target)?,
        },
        ["network", "proxy", "show"] => Command::Proxy,
        ["network", "proxy", "set", host, port] => {
            Command::ProxyWrite(mutations::proxy(host, port, "")?)
        }
        [
            "network",
            "proxy",
            "set",
            host,
            port,
            "--no-proxy",
            no_proxy,
        ] => Command::ProxyWrite(mutations::proxy(host, port, no_proxy)?),
        ["network", "proxy", "clear"] => Command::ProxyWrite(HttpProxyConfig::default()),
        ["usb", "list"] => Command::UsbList,
        ["usb", "config", "list"] => Command::UsbConfigList,
        [
            "usb",
            "config",
            "set",
            vid_pid,
            bus,
            distro,
            preference,
            enabled,
        ] => Command::UsbConfigSet {
            vid_pid: mutations::usb_vid_pid(vid_pid)?,
            bus: usb_bus(bus)?,
            distro: safe_identifier(distro, "distribution name")?,
            preference: mutations::UsbPreference::parse(preference)?,
            enabled: enabled.parse().map_err(|_| "Use true or false")?,
        },
        ["usb", "bind", bus] | ["usb", "bind", bus, "--force"] => Command::UsbBind {
            bus: usb_bus(bus)?,
            force: args.len() == 4,
        },
        ["usb", "unbind", bus] => Command::UsbUnbind(usb_bus(bus)?),
        ["usb", "attach", bus, distro] => Command::UsbAttach {
            bus: usb_bus(bus)?,
            distro: safe_identifier(distro, "distribution name")?,
        },
        ["usb", "detach", bus] => Command::UsbDetach(usb_bus(bus)?),
        ["scheduler", "list"] => Command::TaskList,
        ["scheduler", "validate", cron] => Command::TaskValidate(cron),
        [
            "scheduler",
            action @ ("enable" | "disable" | "run" | "delete"),
            id,
        ] => {
            let action = match *action {
                "enable" => TaskAction::Enable,
                "disable" => TaskAction::Disable,
                "run" => TaskAction::Run,
                _ => TaskAction::Delete,
            };
            Command::TaskChange {
                action,
                id: safe_identifier(id, "managed task identifier")?,
            }
        }
        ["scheduler", "create", id, cron, command, extra @ ..] => {
            parse_task_write(None, id, cron, command, extra)?
        }
        ["scheduler", "update", old_id, id, cron, command, extra @ ..] => parse_task_write(
            Some(safe_identifier(old_id, "managed task identifier")?),
            id,
            cron,
            command,
            extra,
        )?,
        ["update", op @ ("check" | "download"), extra @ ..] => Command::Update {
            channel: match extra {
                [] => None,
                ["stable"] => Some(UpdateChannel::Stable),
                ["beta"] => Some(UpdateChannel::Beta),
                _ => return Err("Update channel must be stable or beta".into()),
            },
            download: *op == "download",
        },
        ["shortcut", "list"] => Command::ShortcutList,
        ["shortcut", "set", target, chord] => Command::ShortcutChange {
            target,
            stroke: Some(mutations::chord(chord)?),
        },
        ["shortcut", "clear", target] => Command::ShortcutChange {
            target,
            stroke: None,
        },
        ["settings", "show"] => Command::SettingsShow,
        ["settings", "set", key, value] => Command::Setting { key, value },
        _ => return Err(format!("Invalid command.\n{USAGE}")),
    })
}

fn parse_task_write<'a>(
    old_id: Option<&'a str>,
    id: &'a str,
    cron: &'a str,
    command: &'a str,
    extra: &[&'a str],
) -> Result<Command<'a>, String> {
    let arguments = match extra {
        [] => "",
        [arguments] => arguments,
        _ => return Err("Pass task arguments as one quoted string".into()),
    };
    mutations::task_command(command, arguments)?;
    Ok(Command::TaskWrite {
        old_id,
        id: safe_identifier(id, "managed task identifier")?,
        cron,
        command,
        arguments,
    })
}

fn usb_bus(bus: &str) -> Result<&str, String> {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if bus
        .split_once('-')
        .is_some_and(|(a, b)| digits(a) && digits(b))
    {
        Ok(bus)
    } else {
        Err("USB bus ID must be in the form 1-2".into())
    }
}

// Both backends place the identifier inside a Windows command line.
fn safe_identifier<'a>(value: &'a str, description: &str) -> Result<&'a str, String> {
    if !value.trim().is_empty()
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ' '))
    {
        Ok(value)
    } else {
        Err(format!("Invalid {description}"))
    }
}

fn profile_file(name: &str) -> PathBuf {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    wsl_pilot::profile::config_dir(&home).join(name)
}

fn read_config<T: DeserializeOwned>(path: &Path, default: impl FnOnce() -> T) -> Result<T, String> {
    match crate::config::text::read_text_only(path) {
        Ok(content) => toml::from_str(&content)
            .map_err(|_| format!("Invalid Pilot configuration in {}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(default()),
        Err(error) => Err(format!("Could not read {}: {error}", path.display())),
    }
}

fn encode(value: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

fn network_settings() -> Result<NetworkConfig, String> {
    read_config(&profile_file("network.toml"), NetworkConfig::default)
}

fn settings() -> Result<Config, String> {
    let mut settings = read_config(&profile_file("settings.toml"), Config::default)?;
    crate::config::migration::migrate_config(&mut settings);
    Ok(settings)
}

async fn execute(command: Command<'_>) -> Result<Value, String> {
    match command {
        Command::Interfaces => encode(scanner::get_physical_interfaces()),
        Command::Ports => {
            let config = network_settings()?;
            let mut active: Vec<_> = port_proxy::get_active_listen_ports()?.into_iter().collect();
            active.sort_unstable();
            let active: Vec<_> = active
                .into_iter()
                .map(|(address, port)| json!({ "listen_address": address, "listen_port": port }))
                .collect();
            Ok(json!({ "configured": config.port_proxies, "active": active }))
        }
        Command::PortAdd(rule) => mutations::add_port(rule),
        Command::PortRemove(id) => mutations::remove_port(id),
        Command::PortApply { id, target } => mutations::apply_port(id, target),
        Command::ProxyWrite(proxy) => mutations::write_proxy(proxy),
        Command::Proxy => Ok(proxy_json(&network_settings()?.proxy)),
        Command::UsbList => encode(UsbManager::list_devices().await?),
        Command::UsbConfigList => encode(read_config(
            &profile_file("usb.toml"),
            UsbConfigFile::default,
        )?),
        Command::UsbConfigSet {
            vid_pid,
            bus,
            distro,
            preference,
            enabled,
        } => mutations::usb_config(vid_pid, bus, distro, preference, enabled),
        Command::UsbBind { bus, force } => {
            UsbManager::bind(bus, force).await?;
            Ok(json!({ "bus_id": bus, "action": "bind" }))
        }
        Command::UsbUnbind(bus) => {
            UsbManager::unbind(bus).await?;
            Ok(json!({ "bus_id": bus, "action": "unbind" }))
        }
        Command::UsbAttach { bus, distro } => attach_usb(bus, distro).await,
        Command::UsbDetach(bus) => {
            UsbManager::detach(bus).await?;
            Ok(json!({ "bus_id": bus, "action": "detach" }))
        }
        Command::TaskList => encode(schtasks::query_tasks()?),
        Command::TaskValidate(cron) => {
            let parsed = schtasks::parse_cron(cron)?;
            Ok(json!({ "cron": cron, "valid": true, "simple": parsed.is_simple }))
        }
        Command::TaskChange { action, id } => change_task(
            action,
            id,
            schtasks::query_tasks,
            schtasks::toggle_task,
            schtasks::run_task,
            schtasks::delete_task,
        ),
        Command::TaskWrite {
            old_id,
            id,
            cron,
            command,
            arguments,
        } => mutations::task_write(old_id, id, cron, command, arguments),
        Command::Update { channel, download } => {
            let channel = match channel {
                Some(channel) => channel,
                None => {
                    let settings = settings()?.settings;
                    effective_channel(settings.update_channel_stable, settings.update_channel_beta)
                }
            };
            let update = updater::check_update(env!("CARGO_PKG_VERSION"), channel).await?;
            if download {
                return download_update(update).await;
            }
            encode(update)
        }
        Command::ShortcutList => encode(read_config(
            &shortcuts::shortcut_config_path(),
            shortcuts::ShortcutConfigFile::default,
        )?),
        Command::ShortcutChange { target, stroke } => mutations::shortcut_change(target, stroke),
        Command::Setting { key, value } => mutations::setting(key, value),
        Command::SettingsShow => {
            let config = settings()?;
            Ok(
                json!({ "settings": config.settings, "tray": config.tray, "sidebar": config.sidebar }),
            )
        }
    }
}

async fn download_update(update: updater::UpdateResult) -> Result<Value, String> {
    use crate::app::update_installer;
    use crate::utils::machine::{self, Arch};
    use std::sync::atomic::AtomicBool;

    if !update.has_update {
        return Ok(json!({ "downloaded": false, "current_version": update.current_version }));
    }
    let arch = match machine::os_arch() {
        Arch::Unknown => machine::current_arch(),
        arch => arch,
    };
    let url = updater::resolve_installer_url(
        &update.installer_template,
        &update.latest_version,
        arch.as_str(),
    )?;
    let cancel = AtomicBool::new(false);
    let outcome = update_installer::download_installer(
        &url,
        &update.latest_version,
        arch.as_str(),
        &cancel,
        |_| {},
    )
    .await?;
    update_installer::validate_installer(&outcome.path, outcome.bytes).await?;
    Ok(json!({
        "downloaded": true,
        "path": outcome.path,
        "bytes": outcome.bytes,
        "version": update.latest_version,
    }))
}

fn proxy_json(proxy: &crate::network::models::HttpProxyConfig) -> Value {
    json!({
        "enabled": proxy.is_enabled,
        "host": proxy.host,
        "port": proxy.port,
        "auth_enabled": proxy.auth_enabled,
        "username": proxy.username,
        "has_password": !proxy.password.is_empty(),
        "no_proxy": proxy.no_proxy,
    })
}

async fn attach_usb(bus: &str, distro: &str) -> Result<Value, String> {
    if Native::status(distro).await != Actual::Running {
        return Err(format!("{distro} must be running before attaching USB"));
    }
    let version = UsbManager::get_version().await?;
    let major = version
        .split('.')
        .next()
        .and_then(|value| value.parse::<u32>().ok());
    let devices = UsbManager::list_devices().await?;
    let device = devices
        .iter()
        .find(|device| device.bus_id.as_deref() == Some(bus))
        .ok_or_else(|| format!("USB device {bus} not found"))?;
    let config = read_config(&profile_file("usb.toml"), UsbConfigFile::default)?;
    let vid_pid = format!(
        "{}:{}",
        device.vid.as_deref().unwrap_or_default(),
        device.pid.as_deref().unwrap_or_default()
    )
    .to_lowercase();
    let preference = config
        .usb
        .values()
        .find(|config| config.vid_pid.eq_ignore_ascii_case(&vid_pid));
    UsbManager::attach(
        bus,
        distro,
        preference.is_some_and(|config| config.force_bind),
        preference.is_some_and(|config| config.auto_attach),
        major.is_some_and(|major| major < 4),
    )
    .await?;
    Ok(json!({ "bus_id": bus, "action": "attach", "distro": distro }))
}

fn change_task(
    action: TaskAction,
    id: &str,
    query: impl FnOnce() -> Result<Vec<crate::app::scheduler_task::SchedulerTask>, String>,
    toggle: impl FnOnce(&str, bool, bool) -> Result<(), String>,
    run: impl FnOnce(&str, bool) -> Result<(), String>,
    delete: impl FnOnce(&str, bool) -> Result<(), String>,
) -> Result<Value, String> {
    if !query()?.iter().any(|task| task.task_id == id) {
        return Err(format!("Pilot task {id} not found"));
    }
    let action_name = match action {
        TaskAction::Enable => {
            toggle(id, true, true)?;
            "enable"
        }
        TaskAction::Disable => {
            toggle(id, false, true)?;
            "disable"
        }
        TaskAction::Run => {
            run(id, true)?;
            "run"
        }
        TaskAction::Delete => {
            delete(id, true)?;
            "delete"
        }
    };
    Ok(json!({ "id": id, "action": action_name }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unexpected_arguments_and_shell_syntax() {
        assert!(matches!(
            parse(&["usb", "bind", "2-4", "--force"]),
            Ok(Command::UsbBind {
                bus: "2-4",
                force: true
            })
        ));
        assert!(parse(&["usb", "bind", "2-4", "--unknown"]).is_err());
        assert!(parse(&["usb", "bind", "2-4&whoami"]).is_err());
        assert!(parse(&["usb", "attach", "2-4", "%USERNAME%"]).is_err());
        assert!(parse(&["scheduler", "run", r"..\OtherTask"]).is_err());
        assert!(parse(&["update", "check", "nightly"]).is_err());
    }

    #[test]
    fn config_queries_do_not_write_and_redact_proxy_password() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("network.toml");
        read_config(&path, NetworkConfig::default).unwrap();
        assert!(!path.exists());

        let source = b"\xef\xbb\xbf[proxy]\npassword = \"secret\"\n";
        std::fs::write(&path, source).unwrap();
        let config = read_config(&path, NetworkConfig::default).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), source);
        let output = proxy_json(&config.proxy);
        assert_eq!(output["has_password"], true);
        assert!(!output.to_string().contains("secret"));
    }

    #[test]
    fn task_mutation_never_runs_when_query_fails() {
        let result = change_task(
            TaskAction::Delete,
            "Report",
            || Err("Access is denied".into()),
            |_, _, _| unreachable!(),
            |_, _| unreachable!(),
            |_, _| unreachable!(),
        );
        assert_eq!(result, Err("Access is denied".into()));
    }
}
