// SPDX-License-Identifier: GPL-3.0-only

use std::{io, path::PathBuf};

pub const HELP: &str = "Usage: wsl-pilot list [--json]
       wsl-pilot {status|start|stop|restart|watch|compact} DISTRO [--json]
       wsl-pilot {keepalive|login-startup} DISTRO {status|enable|disable} [--json]
       wsl-pilot distro list [--json]
       wsl-pilot distro {show|set-default} DISTRO [--json]
       wsl-pilot distro install NAME [--json]
       wsl-pilot distro clone SOURCE NEW-NAME INSTALL-DIR [--json]
       wsl-pilot distro move DISTRO DESTINATION [--json]
       wsl-pilot distro unregister DISTRO --yes [--json]
       wsl-pilot distro config DISTRO {show|set FILE} --start [--json]
       wsl-pilot distro settings DISTRO {show|set FILE} [--json]
       wsl-pilot distro export DISTRO FILE --vhd [--json]
       wsl-pilot distro import DISTRO INSTALL-DIR FILE [--version {1|2}] [--vhd] [--json]
       wsl-pilot disk list [--json]
       wsl-pilot disk discover-physical INDEX [--json]
       wsl-pilot disk remember-physical INDEX [--json]
       wsl-pilot disk required {list|verify [RECORD-ID]|clear RECORD-ID} [--json]
       wsl-pilot disk required set RECORD-ID PARTUUID UUID FSTYPE [--json]
       wsl-pilot disk remembered [--json]
       wsl-pilot disk {restore|remove} RECORD-ID [--json]
       wsl-pilot disk ensure-physical PARTUUID UUID FSTYPE [--json]
       wsl-pilot disk mount {physical INDEX|vhd PATH} [--bare | --name NAME --partition N --type FS --options OPTIONS] [--json]
       wsl-pilot disk unmount {physical INDEX|vhd PATH} [--json]
       wsl-pilot network interfaces [--json]
       wsl-pilot network ports {list|add ID DISTRO LISTEN-ADDRESS LISTEN-PORT TARGET-PORT [--firewall]|apply ID CONNECT-IPV4|remove ID} [--json]
       wsl-pilot network proxy {show|set HOST PORT [--no-proxy LIST]|clear} [--json]
       wsl-pilot usb {list|bind BUS [--force]|unbind BUS|attach BUS DISTRO|detach BUS} [--json]
       wsl-pilot usb config {list|set VID:PID BUS DISTRO {boot-attach|auto-attach|force-bind} {true|false}} [--json]
       wsl-pilot scheduler {list|validate CRON|enable ID|disable ID|run ID|delete ID} [--json]
       wsl-pilot scheduler {create ID CRON COMMAND [ARGUMENTS]|update OLD-ID ID CRON COMMAND [ARGUMENTS]} [--json]
       wsl-pilot update {check|download} [stable|beta] [--json]
       wsl-pilot shortcut {list|set TARGET CHORD|clear TARGET} [--json]
       wsl-pilot settings {show|set KEY VALUE} [--json]
       wsl-pilot shutdown --yes [--json]
       wsl-pilot daemon run
       wsl-pilot daemon login-task {status|enable|disable}";

#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Physical(u32),
    Vhd(PathBuf),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct MountOptions {
    pub bare: bool,
    pub name: Option<String>,
    pub partition: Option<u32>,
    pub filesystem: Option<String>,
    pub options: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DiskArgs {
    List,
    DiscoverPhysical(u32),
    RememberPhysical(u32),
    RequiredList,
    RequiredSet {
        record_id: String,
        partuuid: String,
        filesystem_uuid: String,
        filesystem: String,
    },
    RequiredClear(String),
    RequiredVerify(Option<String>),
    RememberedList,
    Restore(String),
    Remove(String),
    Mount(Target, MountOptions),
    Unmount(Target),
    EnsurePhysical {
        partuuid: String,
        filesystem_uuid: String,
        filesystem: String,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum DistroArgs {
    List,
    Detail(String),
    SetDefault(String),
    Install {
        name: String,
    },
    Clone {
        source: String,
        name: String,
        install: PathBuf,
    },
    Move {
        name: String,
        destination: PathBuf,
    },
    Unregister {
        name: String,
    },
    Shutdown,
    ConfigShow {
        name: String,
    },
    ConfigSet {
        name: String,
        file: PathBuf,
    },
    SettingsShow {
        name: String,
    },
    SettingsSet {
        name: String,
        file: PathBuf,
    },
    Export {
        name: String,
        file: PathBuf,
        vhd: bool,
    },
    Import {
        name: String,
        install: PathBuf,
        file: PathBuf,
        version: Option<u8>,
        vhd: bool,
    },
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

pub fn distro(value: &str) -> io::Result<&str> {
    if value.is_empty()
        || value.trim() != value
        || value.starts_with("--")
        || value.len() > 512
        || value.chars().any(char::is_control)
    {
        return Err(invalid("expected an exact distribution name"));
    }
    Ok(value)
}

pub fn output_format<'a, 'b>(words: &'a [&'b str]) -> io::Result<(&'a [&'b str], bool)> {
    let (words, json) = words
        .strip_suffix(&["--json"])
        .map_or((words, false), |rest| (rest, true));
    if words.contains(&"--json") || (json && words.is_empty()) {
        return Err(invalid(
            "--json may appear only once, at the end of a command",
        ));
    }
    Ok((words, json))
}

fn value<'a>(value: &'a str, label: &str) -> io::Result<&'a str> {
    if value.trim().is_empty() || value.starts_with("--") || value.chars().any(char::is_control) {
        return Err(invalid(format!("expected a value for {label}")));
    }
    Ok(value)
}

fn number(value: &str, label: &str) -> io::Result<u32> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid(format!("{label} must be an unsigned integer")));
    }
    value
        .parse()
        .map_err(|_| invalid(format!("{label} is out of range")))
}

fn target(kind: &str, identifier: &str) -> io::Result<Target> {
    match kind {
        "physical" => Ok(Target::Physical(number(identifier, "physical disk index")?)),
        "vhd" => Ok(Target::Vhd(PathBuf::from(value(identifier, "VHD path")?))),
        _ => Err(invalid("expected physical INDEX or vhd PATH")),
    }
}

pub fn distro_command(words: &[&str]) -> io::Result<DistroArgs> {
    match words {
        ["list"] => Ok(DistroArgs::List),
        ["show", name] => Ok(DistroArgs::Detail(distro(name)?.to_owned())),
        ["set-default", name] => Ok(DistroArgs::SetDefault(distro(name)?.to_owned())),
        ["install", name] => Ok(DistroArgs::Install {
            name: distro(name)?.into(),
        }),
        ["clone", source, name, install] => Ok(DistroArgs::Clone {
            source: distro(source)?.into(),
            name: distro(name)?.into(),
            install: value(install, "installation directory")?.into(),
        }),
        ["move", name, destination] => Ok(DistroArgs::Move {
            name: distro(name)?.into(),
            destination: value(destination, "destination directory")?.into(),
        }),
        ["unregister", name, "--yes"] => Ok(DistroArgs::Unregister {
            name: distro(name)?.into(),
        }),
        ["unregister", ..] => Err(invalid(
            "unregister permanently removes the distribution; expected DISTRO --yes",
        )),
        ["config", name, "show", "--start"] => Ok(DistroArgs::ConfigShow {
            name: distro(name)?.into(),
        }),
        ["config", name, "set", file, "--start"] => Ok(DistroArgs::ConfigSet {
            name: distro(name)?.into(),
            file: value(file, "configuration file")?.into(),
        }),
        ["config", ..] => Err(invalid(
            "guest configuration requires DISTRO {show|set FILE} --start to authorize a start if needed",
        )),
        ["settings", name, "show"] => Ok(DistroArgs::SettingsShow {
            name: distro(name)?.into(),
        }),
        ["settings", name, "set", file] => Ok(DistroArgs::SettingsSet {
            name: distro(name)?.into(),
            file: value(file, "settings file")?.into(),
        }),
        ["export", name, file, "--vhd"] => Ok(DistroArgs::Export {
            name: distro(name)?.to_owned(),
            file: value(file, "export path")?.into(),
            vhd: true,
        }),
        ["export", ..] => Err(invalid(
            "safe export requires DISTRO FILE --vhd; tar export is not available",
        )),
        ["import", name, install, file, flags @ ..] => {
            let name = distro(name)?.to_owned();
            let install = PathBuf::from(value(install, "installation directory")?);
            let file = PathBuf::from(value(file, "import file")?);
            let mut version = None;
            let mut vhd = false;
            let mut rest = flags;
            while !rest.is_empty() {
                rest = match rest {
                    ["--vhd", tail @ ..] if !vhd => {
                        vhd = true;
                        tail
                    }
                    ["--version", item @ ("1" | "2"), tail @ ..] if version.is_none() => {
                        version = Some(if *item == "1" { 1 } else { 2 });
                        tail
                    }
                    _ => return Err(invalid("invalid, repeated or incomplete import option")),
                };
            }
            if vhd && version == Some(1) {
                return Err(invalid("VHD imports require WSL 2"));
            }
            Ok(DistroArgs::Import {
                name,
                install,
                file,
                version,
                vhd,
            })
        }
        _ => Err(invalid(
            "invalid distribution command; see wsl-pilot --help",
        )),
    }
}

pub fn disk(words: &[&str]) -> io::Result<DiskArgs> {
    match words {
        ["list"] => Ok(DiskArgs::List),
        ["discover-physical", index] => Ok(DiskArgs::DiscoverPhysical(number(
            index,
            "physical disk index",
        )?)),
        ["remember-physical", index] => Ok(DiskArgs::RememberPhysical(number(
            index,
            "physical disk index",
        )?)),
        ["required", "list"] => Ok(DiskArgs::RequiredList),
        ["required", "set", record_id, partuuid, uuid, kind] => Ok(DiskArgs::RequiredSet {
            record_id: value(record_id, "record ID")?.into(),
            partuuid: value(partuuid, "PARTUUID")?.into(),
            filesystem_uuid: value(uuid, "filesystem UUID")?.into(),
            filesystem: value(kind, "filesystem type")?.into(),
        }),
        ["required", "clear", record_id] => Ok(DiskArgs::RequiredClear(
            value(record_id, "record ID")?.into(),
        )),
        ["required", "verify"] => Ok(DiskArgs::RequiredVerify(None)),
        ["required", "verify", record_id] => Ok(DiskArgs::RequiredVerify(Some(
            value(record_id, "record ID")?.into(),
        ))),
        ["remembered"] => Ok(DiskArgs::RememberedList),
        ["restore", record_id] => Ok(DiskArgs::Restore(value(record_id, "record ID")?.into())),
        ["remove", record_id] => Ok(DiskArgs::Remove(value(record_id, "record ID")?.into())),
        ["ensure-physical", partuuid, uuid, kind] => Ok(DiskArgs::EnsurePhysical {
            partuuid: value(partuuid, "PARTUUID")?.into(),
            filesystem_uuid: value(uuid, "filesystem UUID")?.into(),
            filesystem: value(kind, "filesystem type")?.into(),
        }),
        ["unmount", kind, identifier] => Ok(DiskArgs::Unmount(target(kind, identifier)?)),
        ["mount", kind, identifier, flags @ ..] => {
            let target = target(kind, identifier)?;
            let mut options = MountOptions::default();
            let mut rest = flags;
            while !rest.is_empty() {
                rest = match rest {
                    ["--bare", tail @ ..] if !options.bare => {
                        options.bare = true;
                        tail
                    }
                    ["--name", item, tail @ ..] if options.name.is_none() => {
                        options.name = Some(value(item, "--name")?.to_owned());
                        tail
                    }
                    ["--partition", item, tail @ ..] if options.partition.is_none() => {
                        let part = number(item, "partition")?;
                        if part == 0 {
                            return Err(invalid("partition must start at 1"));
                        }
                        options.partition = Some(part);
                        tail
                    }
                    ["--type", item, tail @ ..] if options.filesystem.is_none() => {
                        options.filesystem = Some(value(item, "--type")?.to_owned());
                        tail
                    }
                    ["--options", item, tail @ ..] if options.options.is_none() => {
                        options.options = Some(value(item, "--options")?.to_owned());
                        tail
                    }
                    _ => {
                        return Err(invalid(format!(
                            "unknown, repeated, or incomplete option: {}",
                            rest[0]
                        )));
                    }
                }
            }
            if options.bare
                && (options.name.is_some()
                    || options.partition.is_some()
                    || options.filesystem.is_some()
                    || options.options.is_some())
            {
                return Err(invalid(
                    "--bare cannot be combined with filesystem mount options",
                ));
            }
            Ok(DiskArgs::Mount(target, options))
        }
        _ => Err(invalid("invalid disk command; see wsl-pilot --help")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_startup_disk_rules_without_mount_or_global_detach_options() {
        assert_eq!(
            disk(&["discover-physical", "0"]).unwrap(),
            DiskArgs::DiscoverPhysical(0)
        );
        assert_eq!(
            disk(&["remember-physical", "12"]).unwrap(),
            DiskArgs::RememberPhysical(12)
        );
        assert_eq!(disk(&["required", "list"]).unwrap(), DiskArgs::RequiredList);
        assert_eq!(
            disk(&["required", "verify"]).unwrap(),
            DiskArgs::RequiredVerify(None)
        );
        assert_eq!(
            disk(&["required", "verify", "physical-1"]).unwrap(),
            DiskArgs::RequiredVerify(Some("physical-1".into())),
        );
        assert_eq!(
            disk(&[
                "required",
                "set",
                "physical-1",
                "part-uuid",
                "fs-uuid",
                "btrfs"
            ])
            .unwrap(),
            DiskArgs::RequiredSet {
                record_id: "physical-1".into(),
                partuuid: "part-uuid".into(),
                filesystem_uuid: "fs-uuid".into(),
                filesystem: "btrfs".into(),
            },
        );
        assert_eq!(disk(&["remembered"]).unwrap(), DiskArgs::RememberedList);
        assert_eq!(
            disk(&["restore", "saved"]).unwrap(),
            DiskArgs::Restore("saved".into())
        );
        assert_eq!(
            disk(&["remove", "saved"]).unwrap(),
            DiskArgs::Remove("saved".into())
        );
        for flags in [
            &["discover-physical", "-1"][..],
            &["required", "set", "saved", "part-uuid", "fs-uuid"],
            &["required", "verify", "--mount"],
            &["required", "clear"],
            &["required", "clear", "--all"],
            &["restore", "saved", "--shutdown"],
            &["remove", "--all"],
        ] {
            assert!(disk(flags).is_err(), "{flags:?}");
        }
    }

    #[test]
    fn parses_distro_management_without_implicit_destructive_operations() {
        assert_eq!(
            distro_command(&["install", "Debian"]).unwrap(),
            DistroArgs::Install {
                name: "Debian".into()
            }
        );
        assert_eq!(
            distro_command(&[
                "clone",
                "School Arch",
                "Lab Arch",
                r"D:\WSL Profiles\Lab Arch"
            ])
            .unwrap(),
            DistroArgs::Clone {
                source: "School Arch".into(),
                name: "Lab Arch".into(),
                install: r"D:\WSL Profiles\Lab Arch".into()
            },
        );
        assert_eq!(
            distro_command(&[
                "config",
                "School Arch",
                "set",
                r"D:\New Config\wsl.conf",
                "--start"
            ])
            .unwrap(),
            DistroArgs::ConfigSet {
                name: "School Arch".into(),
                file: r"D:\New Config\wsl.conf".into()
            },
        );
        assert_eq!(
            distro_command(&["unregister", "School Arch", "--yes"]).unwrap(),
            DistroArgs::Unregister {
                name: "School Arch".into()
            },
        );
        for flags in [
            &["install", "Debian", "--launch"][..],
            &["clone", "Source", "Destination"],
            &["move", "Arch", "--shutdown"],
            &["unregister", "School Arch"],
            &["unregister", "--all", "--yes"],
            &["config", "Arch", "show"],
            &["config", "Arch", "set", "wsl.conf"],
            &["settings", "Arch", "set", "--reset"],
        ] {
            assert!(distro_command(flags).is_err(), "{flags:?}");
        }
    }

    #[test]
    fn help_lists_the_added_commands_and_explicit_disk_targets() {
        for term in [
            "restart",
            "compact",
            "disk list",
            "disk mount",
            "disk unmount",
            "physical INDEX",
            "vhd PATH",
            "--json",
        ] {
            assert!(HELP.contains(term), "CLI help omitted {term}");
        }
    }

    #[test]
    fn distro_transfers_require_explicit_exact_names_and_destinations() {
        let name = "School Arch";
        let input = r"D:\Data Images\学校.vhdx";
        let install = r"D:\WSL Profiles\New Arch";
        assert_eq!(
            distro_command(&["show", name]).unwrap(),
            DistroArgs::Detail(name.into())
        );
        assert_eq!(
            distro_command(&["export", name, input, "--vhd"]).unwrap(),
            DistroArgs::Export {
                name: name.into(),
                file: input.into(),
                vhd: true
            }
        );
        assert_eq!(
            distro_command(&["import", name, install, input, "--vhd", "--version", "2"]).unwrap(),
            DistroArgs::Import {
                name: name.into(),
                install: install.into(),
                file: input.into(),
                version: Some(2),
                vhd: true
            }
        );
        for args in [
            vec!["import", name, install],
            vec!["import", name, install, input, "--vhd", "--version", "1"],
            vec!["import", name, install, input, "--vhd", "--vhd"],
            vec!["import", name, install, input, "--version", "3"],
            vec!["export", name, "--shutdown"],
            vec!["export", name, input, "--vhd", "--vhd"],
            vec!["set-default", ""],
            vec!["show", "--all"],
        ] {
            assert!(distro_command(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn accepts_named_partition_and_preserves_a_vhd_path_as_one_argument() {
        let path = r"D:\Data Images\致钛 & lab.vhdx";
        let result = disk(&[
            "mount",
            "vhd",
            path,
            "--type",
            "btrfs",
            "--name",
            "lab",
            "--partition",
            "3",
            "--options",
            "compress=zstd:1,subvol=@data",
        ])
        .unwrap();
        assert_eq!(
            result,
            DiskArgs::Mount(
                Target::Vhd(path.into()),
                MountOptions {
                    bare: false,
                    name: Some("lab".into()),
                    partition: Some(3),
                    filesystem: Some("btrfs".into()),
                    options: Some("compress=zstd:1,subvol=@data".into()),
                }
            )
        );
    }

    #[test]
    fn ensure_physical_is_one_exact_foreground_command() {
        let guid = "d0d0d0d0-aab1-cb12-d123-111111111111";
        let uuid = "01234567-89ab-cdef-1020-a0b0c0d0e0f0";
        assert_eq!(
            disk(&["ensure-physical", guid, uuid, "btrfs"]).unwrap(),
            DiskArgs::EnsurePhysical {
                partuuid: guid.into(),
                filesystem_uuid: uuid.into(),
                filesystem: "btrfs".into(),
            }
        );
        for args in [
            vec!["ensure-physical", guid, uuid],
            vec!["ensure-physical", guid, uuid, "btrfs", "--name", "test"],
            vec!["ensure-physical", "--shutdown", uuid, "btrfs"],
            vec!["ensure-physical", guid, uuid, "--bare"],
        ] {
            assert!(disk(&args).is_err(), "{args:?}");
        }
        assert!(HELP.contains("disk ensure-physical PARTUUID UUID FSTYPE"));
    }

    #[test]
    fn never_builds_a_global_detach_or_interprets_flag_as_a_target() {
        for args in [
            vec!["unmount"],
            vec!["unmount", "vhd"],
            vec!["unmount", "physical", ""],
            vec!["unmount", "vhd", "--all"],
            vec!["unmount", "physical", "all"],
            vec!["unmount", "physical", "-1"],
            vec!["unmount", "physical", "4294967296"],
            vec!["mount", "vhd", ""],
            vec!["mount", "vhd", "--shutdown"],
        ] {
            assert!(disk(&args).is_err(), "{args:?}");
        }
        assert_eq!(
            disk(&["unmount", "physical", "12"]).unwrap(),
            DiskArgs::Unmount(Target::Physical(12))
        );
    }

    #[test]
    fn conflicting_duplicate_and_incomplete_mount_options_fail() {
        for flags in [
            vec!["--bare", "--name", "x"],
            vec!["--bare", "--partition", "1"],
            vec!["--bare", "--type", "btrfs"],
            vec!["--bare", "--options", "subvol=@"],
            vec!["--bare", "--bare"],
            vec!["--name"],
            vec!["--name", "--bare"],
            vec!["--type", "ext4", "--type", "xfs"],
            vec!["--partition", "0"],
            vec!["--bad"],
        ] {
            let mut args = vec!["mount", "physical", "2"];
            args.extend(flags);
            assert!(disk(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn finds_json_only_at_the_end_and_rejects_bad_distro_names() {
        assert_eq!(
            output_format(&["start", "Arch", "--json"]).unwrap(),
            (&["start", "Arch"][..], true)
        );
        assert!(output_format(&["--json", "list"]).is_err());
        assert!(output_format(&["--json", "--json"]).is_err());
        assert!(output_format(&["--json"]).is_err());
        assert_eq!(distro("Work Arch").unwrap(), "Work Arch");
        assert!(distro("--shutdown").is_err());
        assert!(distro("Arch\n").is_err());
    }
}
