// SPDX-License-Identifier: GPL-3.0-only

//! Policy for explicitly required filesystems. Mount history is not a startup policy.

use serde::Deserialize;
use std::{collections::HashSet, io};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Mount {
    pub distro: String,
    pub name: String,
    pub uuid: String,
    // An omitted source means verify an externally managed mount only.
    pub vhd: Option<String>,
    /// Stable GPT partition identity; the corresponding Windows disk is attached bare.
    pub physical_partuuid: Option<String>,
    pub partition: Option<u32>,
    pub filesystem: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    mount: Vec<Mount>,
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("startup-mounts.toml: {what}"),
    )
}

fn token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        && s.as_bytes()[0].is_ascii_alphanumeric()
}

/// Require the canonical hyphenated representation of a non-nil GPT GUID.
pub(super) fn gpt_guid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, ch)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                ch == b'-'
            } else {
                ch.is_ascii_hexdigit()
            }
        })
        && s.bytes().any(|ch| ch != b'0' && ch != b'-')
}

pub(super) fn required(text: &str, distro: &str) -> io::Result<Vec<Mount>> {
    let config: Config = toml::from_str(text).map_err(|e| invalid(&e.to_string()))?;
    let mounts: Vec<_> = config
        .mount
        .into_iter()
        .filter(|m| m.distro.eq_ignore_ascii_case(distro))
        .collect();
    let mut names = HashSet::new();
    let mut gpt_partitions = HashSet::new();
    for m in &mounts {
        if !token(&m.name)
            || !token(&m.uuid)
            || m.partition == Some(0)
            || m.filesystem.as_deref().is_some_and(|x| !token(x))
            || m.vhd
                .as_deref()
                .is_some_and(|v| v.is_empty() || v.chars().any(char::is_control))
        {
            return Err(invalid(
                "invalid mount name, UUID, VHD, partition or filesystem",
            ));
        }
        if let Some(partuuid) = &m.physical_partuuid {
            if !gpt_guid(partuuid)
                || m.filesystem.is_none()
                || m.vhd.is_some()
                || m.partition.is_some()
            {
                return Err(invalid(
                    "physical_partuuid requires a GPT GUID and filesystem; do not specify vhd or partition",
                ));
            }
            if !gpt_partitions.insert(partuuid.to_ascii_lowercase()) {
                return Err(invalid(
                    "duplicate physical partition for this distribution",
                ));
            }
        } else if m.vhd.is_none() && (m.partition.is_some() || m.filesystem.is_some()) {
            return Err(invalid(
                "partition or filesystem requires a configured disk source",
            ));
        }
        if !names.insert(m.name.to_ascii_lowercase()) {
            return Err(invalid("duplicate mount name for this distribution"));
        }
    }
    Ok(mounts)
}

impl Mount {
    // Foreground administrator helper: construct a physical-only requirement
    // from fixed arguments, without a distribution, config file or VHD path.
    pub(super) fn explicit_physical(partuuid: &str, uuid: &str, fs: &str) -> io::Result<Self> {
        if !gpt_guid(partuuid) || !token(uuid) || !token(fs) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected exact GPT PARTUUID, filesystem UUID and filesystem type",
            ));
        }
        Ok(Self {
            distro: String::new(),
            name: "startup-disk".into(),
            uuid: uuid.into(),
            vhd: None,
            physical_partuuid: Some(partuuid.into()),
            partition: None,
            filesystem: Some(fs.into()),
        })
    }

    pub fn target(&self) -> String {
        format!("/mnt/wsl/{}", self.name)
    }

    fn description(&self) -> String {
        match &self.physical_partuuid {
            Some(guid) => format!("physical partition {} (PARTUUID {guid})", self.name),
            None => self.target(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Probe {
    Missing,
    Ready,
    Wrong,
}

pub(super) fn probe_result(
    stdout: &str,
    success: bool,
    clean_absence: bool,
    uuid: &str,
) -> io::Result<Probe> {
    if success {
        let mut rows = stdout.lines();
        return Ok(
            if rows
                .next()
                .is_some_and(|row| row.trim().eq_ignore_ascii_case(uuid))
                && rows.next().is_none()
            {
                Probe::Ready
            } else {
                Probe::Wrong
            },
        );
    }
    if clean_absence && stdout.trim().is_empty() {
        Ok(Probe::Missing)
    } else {
        Err(io::Error::other(
            "could not verify the mount in the WSL system distribution",
        ))
    }
}

#[derive(Deserialize)]
struct BlockInventory {
    blockdevices: Vec<BlockDevice>,
}

#[derive(Deserialize)]
struct BlockDevice {
    name: String,
    partuuid: Option<String>,
    uuid: Option<String>,
    fstype: Option<String>,
}

pub(super) fn physical_probe_result(stdout: &str, mount: &Mount) -> io::Result<Probe> {
    let inventory: BlockInventory = serde_json::from_str(stdout).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid WSL block inventory: {e}"),
        )
    })?;
    let (Some(partuuid), Some(fs)) = (&mount.physical_partuuid, &mount.filesystem) else {
        return Err(invalid(
            "physical verification requires partition GUID and filesystem",
        ));
    };
    if inventory.blockdevices.is_empty()
        || inventory
            .blockdevices
            .iter()
            .any(|d| !d.name.starts_with("/dev/"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "WSL block inventory is empty or contains invalid device paths",
        ));
    }
    let with_uuid = |disk: &BlockDevice| {
        disk.uuid
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(&mount.uuid))
    };
    let mut matches = inventory.blockdevices.iter().filter(|disk| {
        disk.partuuid
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(partuuid))
    });
    let Some(disk) = matches.next() else {
        return Ok(if inventory.blockdevices.iter().any(with_uuid) {
            // A different device already owns the UUID used by the distro's fstab.
            Probe::Wrong
        } else {
            Probe::Missing
        });
    };
    let is_correct = matches.next().is_none()
        && with_uuid(disk)
        && disk
            .fstype
            .as_deref()
            .is_some_and(|kind| kind.eq_ignore_ascii_case(fs))
        && inventory
            .blockdevices
            .iter()
            .filter(|d| with_uuid(d))
            .count()
            == 1;
    Ok(if is_correct {
        Probe::Ready
    } else {
        Probe::Wrong
    })
}

pub(super) trait Ops: Sync {
    fn probe(&self, mount: &Mount) -> impl std::future::Future<Output = io::Result<Probe>> + Send;
    fn mount_vhd(&self, mount: &Mount) -> impl std::future::Future<Output = io::Result<()>> + Send;
    fn attach_physical(
        &self,
        guid: &str,
    ) -> impl std::future::Future<Output = io::Result<()>> + Send;
}

pub(super) async fn ensure(mounts: &[Mount], ops: &impl Ops) -> io::Result<()> {
    for mount in mounts {
        let description = mount.description();
        let verify = || async {
            ops.probe(mount)
                .await
                .map_err(|e| io::Error::new(e.kind(), format!("{description}: {e}")))
        };
        match verify().await? {
            Probe::Ready => continue,
            Probe::Wrong => {
                return Err(io::Error::other(format!(
                    "{description} does not uniquely match the required filesystem; will not remount it"
                )));
            }
            Probe::Missing => {}
        }
        let attached = if let Some(guid) = &mount.physical_partuuid {
            ops.attach_physical(guid).await
        } else if mount.vhd.is_some() {
            ops.mount_vhd(mount).await
        } else {
            return Err(io::Error::other(format!(
                "{description} is required but not mounted. Mount the configured filesystem before starting."
            )));
        };
        if let Err(error) = attached {
            // A separately authorized process may have attached the exact disk
            // while our attempt was denied or racing. Only a fresh positive
            // GPT+filesystem proof is sufficient; do not attach again or detach.
            if mount.physical_partuuid.is_some() && matches!(verify().await, Ok(Probe::Ready)) {
                continue;
            }
            return Err(io::Error::new(
                error.kind(),
                format!("could not mount {description}: {error}"),
            ));
        }
        if verify().await? != Probe::Ready {
            return Err(io::Error::other(format!(
                "{description} was not confirmed with the required filesystem identity after WSL reported success"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::VecDeque, sync::Mutex};

    const ONE: &str =
        "[[mount]]\ndistro='Arch'\nname='data'\nuuid='1234-ABCD'\nvhd='C:/Data/data.vhdx'\n";

    struct Fake(
        Mutex<VecDeque<io::Result<Probe>>>,
        Mutex<Vec<&'static str>>,
        Option<io::ErrorKind>,
    );

    impl Ops for Fake {
        async fn probe(&self, _: &Mount) -> io::Result<Probe> {
            self.1.lock().unwrap().push("probe");
            self.0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected probe")
        }
        async fn mount_vhd(&self, _: &Mount) -> io::Result<()> {
            self.1.lock().unwrap().push("mount");
            self.2.map_or(Ok(()), |error| Err(error.into()))
        }

        async fn attach_physical(&self, _: &str) -> io::Result<()> {
            self.1.lock().unwrap().push("attach");
            self.2.map_or(Ok(()), |error| Err(error.into()))
        }
    }

    fn fake(p: Vec<Probe>, error: Option<io::ErrorKind>) -> Fake {
        Fake(
            Mutex::new(p.into_iter().map(Ok).collect()),
            Mutex::default(),
            error,
        )
    }

    const PART: &str = "d0d0d0d0-aab1-cb12-d123-111111111111";
    const FS: &str = "01234567-89ab-cdef-1020-a0b0c0d0e0f0";

    fn physical_config() -> String {
        format!(
            "[[mount]]\ndistro='Arch'\nname='home-disk'\nuuid='{FS}'\nfilesystem='btrfs'\nphysical_partuuid='{PART}'\n"
        )
    }

    #[test]
    fn physical_config_requires_exact_guid_and_excludes_other_source_options() {
        let valid = physical_config();
        assert!(required(&valid, "Arch").is_ok());
        for bad in [
            valid.replace(PART, "1"),
            valid.replace(PART, "00000000-0000-0000-0000-000000000000"),
            format!("{valid}vhd='C:/Data/data.vhdx'"),
            format!("{valid}partition=3"),
            format!("{valid}{}", valid.replace("home-disk", "other-disk")),
            valid.replace("filesystem='btrfs'\n", ""),
        ] {
            assert!(required(&bad, "Arch").is_err(), "{bad}");
        }
    }

    #[test]
    fn foreground_physical_target_is_validated_without_config_or_distribution() {
        let mount = Mount::explicit_physical(PART, FS, "btrfs").unwrap();
        assert_eq!(mount.physical_partuuid.as_deref(), Some(PART));
        assert_eq!(mount.filesystem.as_deref(), Some("btrfs"));
        assert!(mount.distro.is_empty() && mount.vhd.is_none() && mount.partition.is_none());
        for (guid, uuid, fs) in [
            ("0", FS, "btrfs"),
            (PART, " --shutdown", "btrfs"),
            (PART, FS, "btrfs;touch"),
        ] {
            assert_eq!(
                Mount::explicit_physical(guid, uuid, fs).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn physical_probe_requires_gpt_and_filesystem_identity_without_uuid_aliases() {
        let config = required(&physical_config(), "Arch").unwrap();
        let mount = &config[0];
        let row = |part: &str, fs_uuid: &str, kind: &str| {
            serde_json::json!({
                "name": "/dev/sde3", "partuuid": part, "uuid": fs_uuid, "fstype": kind
            })
        };
        for (rows, expected) in [
            (vec![row(PART, FS, "btrfs")], Probe::Ready),
            (vec![row("other", "other", "btrfs")], Probe::Missing),
            (vec![row("other", FS, "btrfs")], Probe::Wrong),
            (vec![row(PART, "other", "btrfs")], Probe::Wrong),
            (vec![row(PART, FS, "xfs")], Probe::Wrong),
            (
                vec![row(PART, FS, "btrfs"), row("other", FS, "btrfs")],
                Probe::Wrong,
            ),
            (
                vec![row(PART, FS, "btrfs"), row(PART, "other", "btrfs")],
                Probe::Wrong,
            ),
        ] {
            let snapshot = serde_json::json!({"blockdevices":rows}).to_string();
            assert_eq!(physical_probe_result(&snapshot, mount).unwrap(), expected);
        }
        assert!(physical_probe_result("{}", mount).is_err());
        assert!(physical_probe_result(r#"{"blockdevices":[]}"#, mount).is_err());
    }

    #[tokio::test]
    async fn physical_attach_checks_before_and_after_and_stops_on_a_denied_attach() {
        let config = required(&physical_config(), "Arch").unwrap();
        let existing = fake(vec![Probe::Ready], None);
        ensure(&config, &existing).await.unwrap();
        assert_eq!(*existing.1.lock().unwrap(), ["probe"]);
        let wrong = fake(vec![Probe::Wrong], None);
        assert!(ensure(&config, &wrong).await.is_err());
        assert_eq!(*wrong.1.lock().unwrap(), ["probe"]);
        let attached = fake(vec![Probe::Missing, Probe::Ready], None);
        ensure(&config, &attached).await.unwrap();
        assert_eq!(*attached.1.lock().unwrap(), ["probe", "attach", "probe"]);
        let wrong_after_attach = fake(vec![Probe::Missing, Probe::Wrong], None);
        assert!(ensure(&config, &wrong_after_attach).await.is_err());
        for proof in [Probe::Missing, Probe::Wrong] {
            let denied = fake(
                vec![Probe::Missing, proof],
                Some(io::ErrorKind::PermissionDenied),
            );
            assert_eq!(
                ensure(&config, &denied).await.unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            assert_eq!(*denied.1.lock().unwrap(), ["probe", "attach", "probe"]);
        }
        let prepared_concurrently = fake(
            vec![Probe::Missing, Probe::Ready],
            Some(io::ErrorKind::PermissionDenied),
        );
        ensure(&config, &prepared_concurrently).await.unwrap();
        assert_eq!(
            *prepared_concurrently.1.lock().unwrap(),
            ["probe", "attach", "probe"]
        );
    }

    #[test]
    fn only_explicit_distro_and_valid_unique_entries_are_accepted() {
        assert!(required(ONE, "Ubuntu").unwrap().is_empty());
        assert_eq!(required(ONE, "arch").unwrap()[0].target(), "/mnt/wsl/data");
        assert!(required(&format!("{ONE}{ONE}"), "Arch").is_err());
        assert!(required(&ONE.replace("'data'", "'../data'"), "Arch").is_err());
        assert!(required(&ONE.replace("uuid=", "uid="), "Arch").is_err());
        assert!(required(&format!("{ONE}partition=0"), "Arch").is_err());
    }

    #[test]
    fn exact_uuid_only_and_absence_is_not_probe_failure() {
        for sample in ["", "WXYZ", "1234-abcd\n1234-abcd", "/mnt/wsl/data"] {
            assert_eq!(
                probe_result(sample, true, false, "1234-ABCD").unwrap(),
                Probe::Wrong
            );
        }
        assert_eq!(
            probe_result("1234-abcd\n", true, false, "1234-ABCD").unwrap(),
            Probe::Ready
        );
        assert_eq!(
            probe_result("", false, true, "1234-ABCD").unwrap(),
            Probe::Missing
        );
        assert!(probe_result("", false, false, "1234-ABCD").is_err());
    }

    #[tokio::test]
    async fn preexisting_mount_is_not_replaced_and_new_mount_is_verified() {
        let config = required(ONE, "Arch").unwrap();
        for (answers, order) in [
            (vec![Probe::Ready], vec!["probe"]),
            (
                vec![Probe::Missing, Probe::Ready],
                vec!["probe", "mount", "probe"],
            ),
        ] {
            let f = fake(answers, None);
            ensure(&config, &f).await.unwrap();
            assert_eq!(*f.1.lock().unwrap(), order);
        }
    }

    #[tokio::test]
    async fn no_startup_proof_when_mount_fails_times_out_or_claims_false_success() {
        let config = required(ONE, "Arch").unwrap();
        for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::TimedOut] {
            let f = fake(vec![Probe::Missing], Some(kind));
            assert_eq!(ensure(&config, &f).await.unwrap_err().kind(), kind);
            assert_eq!(*f.1.lock().unwrap(), ["probe", "mount"]);
        }
        for answer in [Probe::Missing, Probe::Wrong] {
            let f = fake(vec![Probe::Missing, answer], None);
            assert!(ensure(&config, &f).await.is_err());
            assert_eq!(*f.1.lock().unwrap(), ["probe", "mount", "probe"]);
        }
        let f = fake(vec![Probe::Wrong], None);
        assert!(ensure(&config, &f).await.is_err());
        assert_eq!(*f.1.lock().unwrap(), ["probe"]);
    }

    #[tokio::test]
    async fn verify_only_supports_physical_disks_without_elevating() {
        let config = required(
            ONE.lines().take(4).collect::<Vec<_>>().join("\n").as_str(),
            "Arch",
        )
        .unwrap();
        let f = fake(vec![Probe::Missing], None);
        assert!(ensure(&config, &f).await.is_err());
        assert_eq!(*f.1.lock().unwrap(), ["probe"]);
    }
}
