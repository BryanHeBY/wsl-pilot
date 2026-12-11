// SPDX-FileCopyrightText: Copyright (c) 2026 owu <wqh@live.com>
// SPDX-License-Identifier: GPL-3.0-only

use std::net::Ipv4Addr;

use crate::app::scheduler_task::CreateTaskParams;
use crate::config::persist::{lock_config, write_atomic};
use crate::config::{ConfigManager, UsbDeviceConfig, UserSettings};
use crate::network::models::{HttpProxyConfig, PortProxyRule};
use crate::shortcut::keymap::{self, KeyStroke};

use super::*;

pub(super) fn port(text: &str) -> Result<u16, String> {
    text.parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| "Port must be an integer between 1 and 65535".into())
}

pub(super) fn ipv4(text: &str) -> Result<Ipv4Addr, String> {
    text.parse().map_err(|_| "Invalid IPv4 address".into())
}

fn edit_network<T>(
    path: &Path,
    edit: impl FnOnce(&mut NetworkConfig) -> Result<T, String>,
) -> Result<T, String> {
    ConfigManager::edit_network_at(path, |config| edit(config).map_err(Into::into))
        .map_err(|error| error.to_string())
}

fn save_toml(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let text = toml::to_string_pretty(value).map_err(|error| error.to_string())?;
    write_atomic(path, &text).map_err(|error| error.to_string())
}

pub(super) fn add_port(rule: PortProxyRule) -> Result<Value, String> {
    add_port_at(&profile_file("network.toml"), rule)
}

fn add_port_at(path: &Path, rule: PortProxyRule) -> Result<Value, String> {
    edit_network(path, |config| {
        if config.port_proxies.iter().any(|existing| {
            existing.id == rule.id
                || (existing.listen_address == rule.listen_address
                    && existing.listen_port == rule.listen_port)
        }) {
            return Err("A rule with the same ID or listen endpoint already exists".into());
        }
        let output = encode(&rule)?;
        config.port_proxies.push(rule);
        Ok(output)
    })
}

fn find_port<'a>(id: &str, config: &'a NetworkConfig) -> Result<&'a PortProxyRule, String> {
    config
        .port_proxies
        .iter()
        .find(|rule| rule.id == id)
        .ok_or_else(|| format!("Port forwarding rule {id} not found"))
}

pub(super) fn apply_port(id: &str, target: Ipv4Addr) -> Result<Value, String> {
    let path = profile_file("network.toml");
    let _lock = lock_config(&path).map_err(|error| error.to_string())?;
    let config = read_config(&path, NetworkConfig::default)?;
    let rule = find_port(id, &config)?;
    let listen = ipv4(&rule.listen_address)?.to_string();
    let endpoint = (listen.clone(), rule.listen_port);
    safe_identifier(&rule.distro_name, "distribution name")?;
    if port_proxy::get_active_listen_ports()?.contains(&endpoint) {
        return Err(format!(
            "A Windows port forward is already active at {}:{}",
            endpoint.0, endpoint.1
        ));
    }
    port_proxy::add_port_proxy_and_firewall_elevated(
        &listen,
        rule.listen_port,
        &target.to_string(),
        rule.target_port,
        rule.enable_firewall,
        &rule.distro_name,
    )?;
    if !port_proxy::get_active_listen_ports()?.contains(&endpoint) {
        return Err("Windows did not report the new port forward".into());
    }
    Ok(json!({ "id": id, "active": true, "connect_address": target }))
}

pub(super) fn remove_port(id: &str) -> Result<Value, String> {
    remove_port_at(
        &profile_file("network.toml"),
        id,
        port_proxy::get_active_listen_ports,
        |rule, listen| {
            if rule.enable_firewall {
                port_proxy::delete_port_proxy_and_firewall_elevated(
                    listen,
                    rule.listen_port,
                    &rule.distro_name,
                )
            } else {
                port_proxy::delete_port_proxy_elevated(listen, rule.listen_port, &rule.distro_name)
            }
        },
    )
}

fn remove_port_at(
    path: &Path,
    id: &str,
    active_ports: impl Fn() -> Result<std::collections::HashSet<(String, u16)>, String>,
    remove: impl FnOnce(&PortProxyRule, &str) -> Result<(), String>,
) -> Result<Value, String> {
    edit_network(path, |config| {
        let rule = find_port(id, config)?;
        let listen = ipv4(&rule.listen_address)?.to_string();
        let active = (listen.clone(), rule.listen_port);
        if active_ports()?.contains(&active) {
            safe_identifier(&rule.distro_name, "distribution name")?;
            remove(rule, &listen)?;
            if active_ports()?.contains(&active) {
                return Err("Windows still reports the port forward".into());
            }
        }
        config.port_proxies.retain(|rule| rule.id != id);
        Ok(json!({ "id": id, "removed": true }))
    })
}

pub(super) fn proxy(host: &str, port: &str, no_proxy: &str) -> Result<HttpProxyConfig, String> {
    let port = self::port(port)?;
    if port == u16::MAX
        || host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host.is_empty()
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        || !no_proxy.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b',' | b':' | b'/' | b'_' | b'-' | b'*')
        })
    {
        return Err("Invalid Pilot HTTP proxy host, port, or exclusion list".into());
    }
    Ok(HttpProxyConfig {
        is_enabled: true,
        host: host.into(),
        port: port.to_string(),
        no_proxy: no_proxy.into(),
        ..HttpProxyConfig::default()
    })
}

pub(super) fn write_proxy(proxy: HttpProxyConfig) -> Result<Value, String> {
    edit_network(&profile_file("network.toml"), |config| {
        config.proxy = proxy;
        Ok(proxy_json(&config.proxy))
    })
}

#[derive(Clone, Copy, Debug)]
pub(super) enum UsbPreference {
    BootAttach,
    AutoAttach,
    ForceBind,
}

impl UsbPreference {
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "boot-attach" => Ok(Self::BootAttach),
            "auto-attach" => Ok(Self::AutoAttach),
            "force-bind" => Ok(Self::ForceBind),
            _ => Err("USB preference must be boot-attach, auto-attach, or force-bind".into()),
        }
    }
}

pub(super) fn usb_vid_pid(value: &str) -> Result<&str, String> {
    let is_hex = |part: &str| part.len() == 4 && part.bytes().all(|byte| byte.is_ascii_hexdigit());
    if value
        .split_once(':')
        .is_some_and(|(vid, pid)| is_hex(vid) && is_hex(pid))
    {
        Ok(value)
    } else {
        Err("USB VID:PID must be two four-digit hexadecimal values".into())
    }
}

pub(super) fn usb_config(
    vid_pid: &str,
    bus: &str,
    distro: &str,
    preference: UsbPreference,
    enabled: bool,
) -> Result<Value, String> {
    usb_config_at(
        &profile_file("usb.toml"),
        vid_pid,
        bus,
        distro,
        preference,
        enabled,
    )
}

fn usb_config_at(
    path: &Path,
    vid_pid: &str,
    bus: &str,
    distro: &str,
    preference: UsbPreference,
    enabled: bool,
) -> Result<Value, String> {
    let entry = ConfigManager::edit_usb_at(path, |config| {
        let key = config
            .usb
            .keys()
            .find(|key| key.eq_ignore_ascii_case(vid_pid))
            .cloned()
            .unwrap_or_else(|| vid_pid.to_ascii_lowercase());
        let entry = config.usb.entry(key.clone()).or_insert(UsbDeviceConfig {
            boot_attach: false,
            auto_attach: false,
            force_bind: false,
            bus_id: String::new(),
            vid_pid: key,
            distribution: String::new(),
        });
        entry.bus_id = bus.into();
        entry.distribution = distro.into();
        match preference {
            UsbPreference::BootAttach => entry.boot_attach = enabled,
            UsbPreference::AutoAttach => entry.auto_attach = enabled,
            UsbPreference::ForceBind => entry.force_bind = enabled,
        }
        entry.clone()
    })
    .map_err(|error| error.to_string())?;
    encode(entry)
}

pub(super) fn task_write(
    old_id: Option<&str>,
    id: &str,
    cron: &str,
    command: &str,
    arguments: &str,
) -> Result<Value, String> {
    schtasks::parse_cron(cron)?;
    let tasks = schtasks::query_tasks()?;
    let old = old_id
        .map(|id| {
            tasks
                .iter()
                .find(|task| task.task_id.eq_ignore_ascii_case(id))
                .ok_or_else(|| format!("Pilot task {id} not found"))
        })
        .transpose()?;
    let same_task = old.is_some_and(|task| task.task_id.eq_ignore_ascii_case(id));
    if !same_task
        && tasks
            .iter()
            .any(|task| task.task_id.eq_ignore_ascii_case(id))
    {
        return Err(format!("Pilot task {id} already exists"));
    }

    let params = CreateTaskParams {
        display_name: id.into(),
        command: command.into(),
        arguments: arguments.into(),
        cron_expr: cron.into(),
        admin_mode: old.is_some_and(|task| task.admin_mode),
    };
    // Create the replacement first. A registration failure leaves the original task intact.
    schtasks::create_task(&params, true, None)?;
    if let Some(old) = old {
        if !old.enabled {
            schtasks::toggle_task(id, false, true)?;
        }
        if !same_task {
            schtasks::delete_task(&old.task_id, true)?;
        }
    }
    Ok(
        json!({ "id": id, "cron": cron, "action": if old_id.is_some() { "update" } else { "create" } }),
    )
}

pub(super) fn task_command(command: &str, arguments: &str) -> Result<(), String> {
    let invalid = |c: char| {
        c.is_control() || matches!(c, '"' | '&' | '|' | '<' | '>' | '^' | '%' | '!' | '(' | ')')
    };
    if command.trim().is_empty() || command.chars().any(invalid) || arguments.chars().any(invalid) {
        return Err("Task command and arguments contain unsupported shell syntax".into());
    }
    Ok(())
}

pub(super) fn chord(input: &str) -> Result<KeyStroke, String> {
    let mut tokens: Vec<_> = input.split('+').collect();
    let key = tokens.pop().unwrap_or_default();
    let mut modifiers = [false; 4];
    for token in tokens {
        let index = match token.to_ascii_lowercase().as_str() {
            "ctrl" => 0,
            "alt" => 1,
            "shift" => 2,
            "win" => 3,
            _ => return Err(format!("Unknown shortcut modifier {token}")),
        };
        if modifiers[index] {
            return Err(format!("Duplicate shortcut modifier {token}"));
        }
        modifiers[index] = true;
    }
    let function = key
        .strip_prefix(['F', 'f'])
        .and_then(|value| value.parse::<u32>().ok());
    let key = match function {
        Some(value @ 1..=24) => char::from_u32(0xF703 + value).unwrap().to_string(),
        _ if key.eq_ignore_ascii_case("space") => " ".into(),
        _ => key.into(),
    };
    let [ctrl, alt, shift, win] = modifiers;
    keymap::parse(&key, ctrl, alt, shift, win)
        .map_err(|_| "Use a supported key with Ctrl, Alt, Shift, or Win".into())
}

pub(super) fn shortcut_change(target: &str, stroke: Option<KeyStroke>) -> Result<Value, String> {
    shortcut_change_at(&shortcuts::shortcut_config_path(), target, stroke)
}

fn shortcut_change_at(
    path: &Path,
    target: &str,
    stroke: Option<KeyStroke>,
) -> Result<Value, String> {
    let _lock = lock_config(path).map_err(|error| error.to_string())?;
    let mut config = read_config(path, shortcuts::ShortcutConfigFile::default)?;
    let is_window = target == "toggle-window";
    let distro = if is_window {
        ""
    } else {
        target
            .strip_prefix("terminal:")
            .filter(|value| !value.trim().is_empty())
            .ok_or("Shortcut target must be toggle-window or terminal:DISTRO")?
    };
    let entry = stroke.map(|stroke| shortcuts::ShortcutEntry {
        shortcut: stroke.display,
        modifiers: stroke.modifiers,
        key: stroke.key,
        enabled: true,
    });

    if let Some(entry) = &entry {
        let matching = |other: &shortcuts::ShortcutEntry| {
            other.enabled && entry.modifiers == other.modifiers && entry.key == other.key
        };
        if (!is_window && config.global.toggle_window.as_ref().is_some_and(matching))
            || config
                .terminals
                .iter()
                .any(|(name, other)| name != distro && matching(other))
        {
            return Err("Another Pilot shortcut already uses that key combination".into());
        }
    }

    if is_window {
        config.global.toggle_window = entry.clone();
    } else if let Some(entry) = &entry {
        config.terminals.insert(distro.into(), entry.clone());
    } else {
        config.terminals.remove(distro);
    }
    shortcuts::touch(&mut config);
    shortcuts::save(path, &config)?;
    Ok(json!({ "target": target, "binding": entry, "activation": "gui-reload" }))
}

fn assign<T: Copy + Serialize>(field: &mut T, value: T) -> Value {
    *field = value;
    json!(value)
}

pub(super) fn setting(key: &str, value: &str) -> Result<Value, String> {
    change_setting_at(&profile_file("settings.toml"), key, value)
}

fn change_setting_at(path: &Path, key: &str, value: &str) -> Result<Value, String> {
    let _lock = lock_config(path).map_err(|error| error.to_string())?;
    let mut config = read_config(path, Config::default)?;
    crate::config::migration::migrate_config(&mut config);
    let boolean = || {
        value
            .parse::<bool>()
            .map_err(|_| "Use true or false".to_string())
    };
    let number = |min, max| {
        value
            .parse::<u8>()
            .ok()
            .filter(|value| (min..=max).contains(value))
            .ok_or_else(|| format!("Use an integer between {min} and {max}"))
    };
    let UserSettings {
        system_color,
        dark_mode,
        colorful_icons,
        sidebar_collapsed,
        log_level,
        log_days,
        mail,
        hide_pin,
        show_drag,
        update_channel_beta,
        update_channel_stable,
        ..
    } = &mut config.settings;
    let value = match key {
        "system-color" => assign(system_color, boolean()?),
        "dark-mode" => assign(dark_mode, boolean()?),
        "colorful-icons" => assign(colorful_icons, boolean()?),
        "sidebar-collapsed" => assign(sidebar_collapsed, boolean()?),
        "mail" => assign(mail, boolean()?),
        "hide-pin" => assign(hide_pin, boolean()?),
        "show-drag" => assign(show_drag, boolean()?),
        "log-level" => assign(log_level, number(0, 5)?),
        "log-days" => assign(log_days, number(1, 255)?),
        "update-channel-beta" => assign(update_channel_beta, boolean()?),
        "update-channel-stable" => assign(update_channel_stable, boolean()?),
        "start-minimized" => assign(&mut config.tray.start_minimized, boolean()?),
        "close-to-tray" => assign(&mut config.tray.close_to_tray, boolean()?),
        _ => return Err(format!("Unknown Pilot setting {key}")),
    };
    config.settings.modify_time = chrono::Utc::now().timestamp_millis().to_string();
    save_toml(path, &config)?;
    Ok(json!({ "key": key, "value": value, "activation": "gui-reload" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_edits_preserve_proxy_and_reject_duplicate_port() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("network.toml");
        edit_network(&path, |config| {
            config.proxy.host = "proxy.example".into();
            Ok(())
        })
        .unwrap();
        let rule = PortProxyRule {
            id: "web".into(),
            distro_name: "Demo".into(),
            listen_address: "127.0.0.1".into(),
            listen_port: 9180,
            target_port: 8080,
            enable_firewall: false,
            notes: String::new(),
        };
        add_port_at(&path, rule.clone()).unwrap();
        assert!(add_port_at(&path, rule).is_err());
        let config = read_config(&path, NetworkConfig::default).unwrap();
        assert_eq!(config.port_proxies.len(), 1);
        assert_eq!(config.proxy.host, "proxy.example");
    }

    #[test]
    fn denied_windows_port_removal_keeps_configured_rule() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("network.toml");
        let rule = PortProxyRule {
            id: "web".into(),
            distro_name: "Demo".into(),
            listen_address: "127.0.0.1".into(),
            listen_port: 9180,
            target_port: 8080,
            enable_firewall: false,
            notes: String::new(),
        };
        add_port_at(&path, rule).unwrap();
        let before = std::fs::read(&path).unwrap();
        let result = remove_port_at(
            &path,
            "web",
            || Ok([("127.0.0.1".into(), 9180)].into()),
            |_, _| Err("UAC denied".into()),
        );
        assert_eq!(result, Err("UAC denied".into()));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn shortcut_edits_preserve_other_bindings_and_reject_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("shortcuts.toml");
        shortcut_change_at(&path, "toggle-window", Some(chord("Ctrl+Alt+W").unwrap())).unwrap();
        assert!(
            shortcut_change_at(&path, "terminal:Demo", Some(chord("Ctrl+Alt+W").unwrap())).is_err()
        );
        shortcut_change_at(&path, "terminal:Demo", Some(chord("Alt+F12").unwrap())).unwrap();
        shortcut_change_at(&path, "toggle-window", None).unwrap();
        let config = read_config(&path, shortcuts::ShortcutConfigFile::default).unwrap();
        assert!(config.global.toggle_window.is_none());
        assert_eq!(config.terminals["Demo"].shortcut, "Alt+F12");
    }

    #[test]
    fn usb_configuration_updates_the_requested_preference_only() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("usb.toml");
        usb_config_at(
            &path,
            "1234:abcd",
            "2-4",
            "Demo",
            UsbPreference::BootAttach,
            true,
        )
        .unwrap();
        let output = usb_config_at(
            &path,
            "1234:ABCD",
            "2-4",
            "Demo",
            UsbPreference::ForceBind,
            true,
        )
        .unwrap();
        assert_eq!(output["boot-attach"], true);
        assert_eq!(output["force-bind"], true);
        assert_eq!(output["auto-attach"], false);
        assert_eq!(
            read_config(&path, UsbConfigFile::default)
                .unwrap()
                .usb
                .len(),
            1
        );
    }

    #[test]
    fn refuses_shell_syntax_in_proxy_exclusions_and_task_inputs() {
        assert!(proxy("proxy.example", "8080", "localhost,127.0.0.1,.example.com").is_ok());
        assert!(proxy("proxy.example", "8080", "localhost;whoami").is_err());
        assert!(task_command("whoami", "/groups").is_ok());
        assert!(task_command("demo.cmd", "& other.cmd").is_err());
    }

    #[test]
    fn settings_persist_typed_values_and_refuse_invalid_ones() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        assert_eq!(
            change_setting_at(&path, "dark-mode", "true").unwrap()["value"],
            true
        );
        change_setting_at(&path, "start-minimized", "true").unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(change_setting_at(&path, "log-days", "0").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let config = read_config(&path, Config::default).unwrap();
        assert!(config.settings.dark_mode);
        assert!(config.tray.start_minimized);
    }
}
