// SPDX-License-Identifier: GPL-3.0-only

//! Policy for explicitly required filesystems. Mount history is not a startup policy.

use serde::{Deserialize, Serialize};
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
    #[serde(skip)]
    await_shared_attach: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    mount: Vec<Mount>,
}

/// Observed filesystem identity of a GPT partition in a shared physical disk.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PhysicalIdentity {
    pub partuuid: String,
    pub uuid: String,
    pub filesystem: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalPhysical {
    pub record_id: String,
    pub disk_label: String,
    pub identity: PhysicalIdentity,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GlobalPolicy {
    #[serde(default)]
    disk: Vec<GlobalPhysical>,
}

fn invalid_global(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("startup-physical.toml: {what}"),
    )
}

fn validate_global(entries: &[GlobalPhysical]) -> io::Result<()> {
    let (mut records, mut partitions, mut filesystems) =
        (HashSet::new(), HashSet::new(), HashSet::new());
    for entry in entries {
        let i = &entry.identity;
        Mount::explicit_physical(&i.partuuid, &i.uuid, &i.filesystem)?;
        if !token(&entry.record_id)
            || entry.disk_label.is_empty()
            || entry.disk_label.len() > 512
            || entry.disk_label.chars().any(char::is_control)
            || !records.insert(entry.record_id.to_ascii_lowercase())
            || !partitions.insert(i.partuuid.to_ascii_lowercase())
            || !filesystems.insert(i.uuid.to_ascii_lowercase())
        {
            return Err(invalid_global(
                "invalid label or duplicate record, partition or filesystem",
            ));
        }
    }
    Ok(())
}

pub(crate) fn read_global(path: &std::path::Path) -> io::Result<Vec<GlobalPhysical>> {
    match std::fs::read_to_string(path) {
        Ok(contents) => {
            let p: GlobalPolicy =
                toml::from_str(&contents).map_err(|e| invalid_global(&e.to_string()))?;
            validate_global(&p.disk)?;
            Ok(p.disk)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

pub(crate) fn write_global(
    path: &std::path::Path,
    record_id: &str,
    replacement: Option<GlobalPhysical>,
) -> io::Result<()> {
    if !token(record_id)
        || replacement
            .as_ref()
            .is_some_and(|r| r.record_id != record_id)
    {
        return Err(invalid_global("invalid disk record identity"));
    }
    let _lock = super::disk_cli::mount_profile::lock_file(path)?;
    let mut disk = read_global(path)?;
    if let Some(existing) = disk.iter().position(|e| e.record_id == record_id) {
        disk.remove(existing);
    } else if replacement.is_none() {
        return Ok(());
    }
    disk.extend(replacement);
    validate_global(&disk)?;
    let bytes = toml::to_string_pretty(&GlobalPolicy { disk }).map_err(io::Error::other)?;
    super::disk_cli::mount_profile::write_atomic(path, bytes.as_bytes())
}

pub(super) fn for_version(
    mut per_distro: Vec<Mount>,
    global: &[GlobalPhysical],
    wsl_version: u32,
) -> io::Result<Vec<Mount>> {
    match wsl_version {
        1 => return Ok(per_distro),
        2 => {}
        _ => return Err(invalid_global("unknown WSL distribution version")),
    }
    for entry in global {
        let id = &entry.identity;
        let same_partition = per_distro.iter_mut().find(|m| {
            m.physical_partuuid
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(&id.partuuid))
        });
        if let Some(mount) = same_partition {
            if mount.uuid.eq_ignore_ascii_case(&id.uuid)
                && mount
                    .filesystem
                    .as_deref()
                    .is_some_and(|kind| kind.eq_ignore_ascii_case(&id.filesystem))
            {
                mount.await_shared_attach = true;
                continue;
            }
            return Err(invalid_global(
                "global and instance filesystem identities conflict",
            ));
        }
        if per_distro
            .iter()
            .any(|m| m.uuid.eq_ignore_ascii_case(&id.uuid))
        {
            return Err(invalid_global(
                "global and instance entries share a conflicting filesystem UUID",
            ));
        }
        let mut mount = Mount::explicit_physical(&id.partuuid, &id.uuid, &id.filesystem)?;
        mount.name.clone_from(&entry.disk_label);
        mount.await_shared_attach = true;
        per_distro.push(mount);
    }
    Ok(per_distro)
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
            await_shared_attach: false,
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

impl Probe {
    pub(super) fn status(&self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Missing => "missing",
            Self::Wrong => "wrong-identity",
        }
    }
}

pub(super) fn select_rules<'a>(
    rules: &'a [GlobalPhysical],
    id: Option<&str>,
) -> io::Result<Vec<&'a GlobalPhysical>> {
    match id {
        None => Ok(rules.iter().collect()),
        Some(id) => rules
            .iter()
            .find(|rule| rule.record_id == id)
            .map(|rule| vec![rule])
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "required disk rule was not found")
            }),
    }
}

pub(super) fn verify_rules<'a>(
    stdout: &str,
    rules: &[&'a GlobalPhysical],
) -> io::Result<Vec<(&'a GlobalPhysical, Probe)>> {
    let inventory = read_block_inventory(stdout)?;
    Ok(rules
        .iter()
        .map(|&rule| (rule, probe_identity(&inventory, &rule.identity)))
        .collect())
}

pub(super) fn verify_physical(stdout: &str, identity: &PhysicalIdentity) -> io::Result<Probe> {
    Mount::explicit_physical(&identity.partuuid, &identity.uuid, &identity.filesystem)?;
    Ok(probe_identity(&read_block_inventory(stdout)?, identity))
}

fn probe_identity(inventory: &BlockInventory, identity: &PhysicalIdentity) -> Probe {
    physical_probe_result_in(
        inventory,
        &identity.partuuid,
        &identity.uuid,
        &identity.filesystem,
    )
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

fn read_block_inventory(stdout: &str) -> io::Result<BlockInventory> {
    let inventory: BlockInventory = serde_json::from_str(stdout).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid WSL block inventory: {e}"),
        )
    })?;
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
    Ok(inventory)
}

pub(super) fn physical_choices(
    stdout: &str,
    allowed: &[String],
) -> io::Result<Vec<PhysicalIdentity>> {
    let inventory = read_block_inventory(stdout)?;
    let mut result = Vec::new();
    for disk in &inventory.blockdevices {
        let (Some(partuuid), Some(uuid), Some(filesystem)) =
            (&disk.partuuid, &disk.uuid, &disk.fstype)
        else {
            continue;
        };
        if !allowed.iter().any(|x| x.eq_ignore_ascii_case(partuuid))
            || Mount::explicit_physical(partuuid, uuid, filesystem).is_err()
        {
            continue;
        }
        if physical_probe_result_in(&inventory, partuuid, uuid, filesystem) == Probe::Ready {
            result.push(PhysicalIdentity {
                partuuid: partuuid.to_ascii_lowercase(),
                uuid: uuid.clone(),
                filesystem: filesystem.clone(),
            });
        }
    }
    result.sort_by(|a, b| a.partuuid.cmp(&b.partuuid));
    Ok(result)
}

pub(super) fn physical_probe_result(stdout: &str, mount: &Mount) -> io::Result<Probe> {
    let inventory = read_block_inventory(stdout)?;
    let (Some(partuuid), Some(fs)) = (&mount.physical_partuuid, &mount.filesystem) else {
        return Err(invalid(
            "physical verification requires partition GUID and filesystem",
        ));
    };
    Ok(physical_probe_result_in(
        &inventory,
        partuuid,
        &mount.uuid,
        fs,
    ))
}

fn physical_probe_result_in(
    inventory: &BlockInventory,
    partuuid: &str,
    uuid: &str,
    fs: &str,
) -> Probe {
    let with_uuid = |disk: &BlockDevice| {
        disk.uuid
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(uuid))
    };
    let mut matches = inventory.blockdevices.iter().filter(|disk| {
        disk.partuuid
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(partuuid))
    });
    let Some(disk) = matches.next() else {
        return if inventory.blockdevices.iter().any(with_uuid) {
            // A different device already owns the UUID used by the distro's fstab.
            Probe::Wrong
        } else {
            Probe::Missing
        };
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
    if is_correct {
        Probe::Ready
    } else {
        Probe::Wrong
    }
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
            if mount.physical_partuuid.is_some() {
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(12);
                let proven = loop {
                    match verify().await {
                        Ok(Probe::Ready) => break true,
                        Ok(Probe::Missing)
                            if mount.await_shared_attach
                                && tokio::time::Instant::now() < deadline =>
                        {
                            tokio::time::sleep(std::time::Duration::from_millis(750)).await;
                        }
                        _ => break false,
                    }
                };
                if proven {
                    continue;
                }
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

    fn shared_disk(record: &str) -> GlobalPhysical {
        GlobalPhysical {
            record_id: record.into(),
            disk_label: "Shared disk".into(),
            identity: PhysicalIdentity {
                partuuid: PART.into(),
                uuid: FS.into(),
                filesystem: "btrfs".into(),
            },
        }
    }

    #[test]
    fn required_verification_reports_each_identity_and_rejects_unreliable_snapshots()
    -> io::Result<()> {
        let ready = shared_disk("ready");
        let mut missing = shared_disk("missing");
        missing.identity.partuuid = "40112120-c498-43c1-bb1b-e08cffe76a87".into();
        missing.identity.uuid = "c47761e7-f52d-42f6-835c-3a0bd5dd4bbf".into();
        let mut wrong = shared_disk("wrong");
        wrong.identity.partuuid = "29eb16ea-7c03-4ca7-847e-e17d2f073909".into();
        wrong.identity.uuid = "c3cf0565-8371-475c-93dd-15fb3bacc897".into();
        let rules = [ready.clone(), missing, wrong.clone()];
        let snapshot = serde_json::json!({"blockdevices":[
            {"name":"/dev/sda1", "partuuid":ready.identity.partuuid,
             "uuid":ready.identity.uuid,"fstype":ready.identity.filesystem},
            {"name":"/dev/sdb1", "partuuid":wrong.identity.partuuid,
             "uuid":wrong.identity.uuid,"fstype":"xfs"},
        ]})
        .to_string();

        let selected = select_rules(&rules, None)?;
        let verified = verify_rules(&snapshot, &selected)?;
        assert_eq!(
            verified
                .iter()
                .map(|(_, probe)| probe.status())
                .collect::<Vec<_>>(),
            ["ready", "missing", "wrong-identity"],
        );
        assert_eq!(select_rules(&rules, Some("ready"))?, [&rules[0]]);
        assert_eq!(
            select_rules(&rules, Some("unknown")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            verify_rules("not JSON", &selected).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(verify_rules(r#"{"blockdevices":[]}"#, &selected).is_err());
        Ok(())
    }

    #[test]
    fn shared_scope_is_wsl2_only_and_does_not_replace_instance_rules() {
        let shared = [shared_disk("disk_a")];
        assert!(for_version(Vec::new(), &shared, 1).unwrap().is_empty());
        assert!(for_version(Vec::new(), &shared, 3).is_err());
        for name in ["Arch", "Ubuntu"] {
            let existing = required(ONE, name).unwrap();
            let expected = existing.len() + 1;
            let result = for_version(existing, &shared, 2).unwrap();
            assert_eq!(result.len(), expected);
            assert_eq!(
                result.last().unwrap().physical_partuuid.as_deref(),
                Some(PART)
            );
        }
    }

    #[test]
    fn shared_and_scoped_copy_of_same_identity_is_checked_once() {
        let shared = [shared_disk("disk_a")];
        let scoped = required(&physical_config(), "Arch").unwrap();
        assert_eq!(for_version(scoped, &shared, 2).unwrap().len(), 1);
        let mut conflict = shared;
        conflict[0].identity.filesystem = "ext4".into();
        let scoped = required(&physical_config(), "Arch").unwrap();
        assert!(for_version(scoped, &conflict, 2).is_err());
    }

    #[test]
    fn explicit_switch_round_trips_and_duplicate_does_not_destroy_policy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("startup-physical.toml");
        assert!(read_global(&path).unwrap().is_empty());
        write_global(&path, "disk_a", None).unwrap();
        assert!(!path.exists());
        let original = shared_disk("disk_a");
        write_global(&path, "disk_a", Some(original.clone())).unwrap();
        assert_eq!(read_global(&path).unwrap(), [original.clone()]);
        assert!(write_global(&path, "disk_b", Some(shared_disk("disk_b"))).is_err());
        assert_eq!(read_global(&path).unwrap(), [original]);
        write_global(&path, "disk_a", None).unwrap();
        assert!(read_global(&path).unwrap().is_empty());
    }

    #[test]
    fn selection_never_promotes_a_different_or_ambiguous_partition() {
        let row = |path: &str, part: &str, uuid: &str| serde_json::json!({"name":path, "partuuid":part, "uuid":uuid, "fstype":"btrfs"});
        let allowed = vec![PART.to_owned()];
        let json = |items| serde_json::json!({"blockdevices":items}).to_string();
        let matching = row("/dev/sda1", PART, FS);
        let other = row("/dev/sdb1", "11111111-2222-3333-4444-555555555555", "5678");
        let copied = row("/dev/sdb2", "11111111-2222-3333-4444-555555555556", FS);
        let choices = physical_choices(&json(vec![matching.clone(), other]), &allowed).unwrap();
        assert_eq!(choices, vec![shared_disk("disk_a").identity]);
        assert!(
            physical_choices(&json(vec![matching, copied]), &allowed)
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn global_gate_allows_a_separate_helper_to_finish_without_a_second_attach() {
        let policy = for_version(Vec::new(), &[shared_disk("disk_a")], 2).unwrap();
        let ready = fake(
            vec![Probe::Missing, Probe::Missing, Probe::Ready],
            Some(io::ErrorKind::PermissionDenied),
        );
        ensure(&policy, &ready).await.unwrap();
        assert_eq!(
            *ready.1.lock().unwrap(),
            ["probe", "attach", "probe", "probe"]
        );
        let wrong = fake(
            vec![Probe::Missing, Probe::Wrong],
            Some(io::ErrorKind::PermissionDenied),
        );
        assert!(ensure(&policy, &wrong).await.is_err());
        assert_eq!(*wrong.1.lock().unwrap(), ["probe", "attach", "probe"]);
    }

    #[tokio::test]
    async fn two_serialized_instance_starts_need_only_one_physical_attachment() {
        let global = [shared_disk("disk_a")];
        let arch = for_version(required("", "Arch").unwrap(), &global, 2).unwrap();
        let ubuntu = for_version(required("", "Ubuntu").unwrap(), &global, 2).unwrap();
        let state = fake(vec![Probe::Missing, Probe::Ready, Probe::Ready], None);
        let lock = tokio::sync::Mutex::new(());
        let both = tokio::join!(
            async {
                let _guard = lock.lock().await;
                ensure(&arch, &state).await
            },
            async {
                let _guard = lock.lock().await;
                ensure(&ubuntu, &state).await
            }
        );
        both.0.unwrap();
        both.1.unwrap();
        assert_eq!(
            *state.1.lock().unwrap(),
            ["probe", "attach", "probe", "probe"]
        );
    }
}
