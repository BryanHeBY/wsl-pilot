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

pub(super) fn required(text: &str, distro: &str) -> io::Result<Vec<Mount>> {
    let config: Config = toml::from_str(text).map_err(|e| invalid(&e.to_string()))?;
    let mounts: Vec<_> = config
        .mount
        .into_iter()
        .filter(|m| m.distro.eq_ignore_ascii_case(distro))
        .collect();
    let mut names = HashSet::new();
    for m in &mounts {
        if !token(&m.name)
            || !token(&m.uuid)
            || m.partition == Some(0)
            || m.filesystem.as_deref().is_some_and(|x| !token(x))
            || m.vhd
                .as_deref()
                .is_some_and(|v| v.is_empty() || v.chars().any(char::is_control))
            || (m.vhd.is_none() && (m.partition.is_some() || m.filesystem.is_some()))
        {
            return Err(invalid(
                "invalid mount name, UUID, VHD, partition or filesystem",
            ));
        }
        if !names.insert(m.name.to_ascii_lowercase()) {
            return Err(invalid("duplicate mount name for this distribution"));
        }
    }
    Ok(mounts)
}

impl Mount {
    pub fn target(&self) -> String {
        format!("/mnt/wsl/{}", self.name)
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

pub(super) trait Ops: Sync {
    fn probe(&self, mount: &Mount) -> impl std::future::Future<Output = io::Result<Probe>> + Send;
    fn mount_vhd(&self, mount: &Mount) -> impl std::future::Future<Output = io::Result<()>> + Send;
}

pub(super) async fn ensure(mounts: &[Mount], ops: &impl Ops) -> io::Result<()> {
    for mount in mounts {
        let verify = || async {
            ops.probe(mount)
                .await
                .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", mount.target())))
        };
        match verify().await? {
            Probe::Ready => continue,
            Probe::Wrong => {
                return Err(io::Error::other(format!(
                    "{} does not contain the required filesystem UUID; will not remount it",
                    mount.target()
                )));
            }
            Probe::Missing => {}
        }
        if mount.vhd.is_none() {
            return Err(io::Error::other(format!(
                "{} is required but not mounted. Mount the configured filesystem before starting.",
                mount.target()
            )));
        }
        ops.mount_vhd(mount).await.map_err(|e| {
            io::Error::new(e.kind(), format!("could not mount {}: {e}", mount.target()))
        })?;
        if verify().await? != Probe::Ready {
            return Err(io::Error::other(format!(
                "{} was not confirmed with the required filesystem UUID after WSL reported success",
                mount.target()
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
    }

    fn fake(p: Vec<Probe>, error: Option<io::ErrorKind>) -> Fake {
        Fake(
            Mutex::new(p.into_iter().map(Ok).collect()),
            Mutex::default(),
            error,
        )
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
