// SPDX-License-Identifier: GPL-3.0-only

//! Explicit WSL disk operations for the foreground CLI. These commands never
//! delegate to the lifecycle daemon, request elevation, or bring a disk offline.

#[path = "mount_profile.rs"]
pub(super) mod mount_profile;

pub use mount_profile::{MountDiskConfig, MountedDiskRecord};

pub use super::startup_mounts::PhysicalIdentity;
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiskTarget {
    Physical(u32),
    Vhd(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MountSpec {
    pub target: DiskTarget,
    pub bare: bool,
    pub name: Option<String>,
    pub partition: Option<u32>,
    pub filesystem: Option<String>,
    pub options: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiskCommand {
    List,
    DiscoverPhysical(u32),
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
    RememberPhysical(u32),
    Restore(String),
    Remove(String),
    Mount(MountSpec),
    Unmount(DiskTarget),
    EnsurePhysical {
        partuuid: String,
        filesystem_uuid: String,
        filesystem: String,
    },
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn physical_number(path: &str) -> Option<u32> {
    let (prefix, suffix) = path.split_at_checked(r"\\.\PHYSICALDRIVE".len())?;
    if !prefix.eq_ignore_ascii_case(r"\\.\PHYSICALDRIVE")
        || suffix.is_empty()
        || !suffix.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    suffix.parse().ok()
}

fn record_physical_number(record: &MountedDiskRecord) -> io::Result<u32> {
    if record.is_bare
        && record.disk_type == "physical"
        && let Some(number) = physical_number(&record.disk_path)
    {
        return Ok(number);
    }
    Err(invalid("expected a remembered bare physical disk"))
}

fn exact_identity(
    choices: &[PhysicalIdentity],
    requested: &PhysicalIdentity,
) -> io::Result<PhysicalIdentity> {
    choices
        .iter()
        .find(|choice| {
            choice.partuuid.eq_ignore_ascii_case(&requested.partuuid)
                && choice.uuid.eq_ignore_ascii_case(&requested.uuid)
                && choice.filesystem == requested.filesystem
        })
        .cloned()
        .ok_or_else(|| invalid("the exact partition and filesystem were not found on this disk"))
}

fn remembered_mount_name(point: &str) -> Option<&str> {
    point
        .strip_prefix("/mnt/wsl/")
        .filter(|name| valid_name(name))
}

fn remembered_vhd_spec(record: &MountedDiskRecord) -> io::Result<MountSpec> {
    let mut spec = MountSpec {
        target: DiskTarget::Vhd(PathBuf::from(&record.disk_path)),
        bare: record.is_bare,
        name: None,
        partition: None,
        filesystem: None,
        options: None,
    };
    if !record.is_bare {
        let nonempty = |field: &Option<String>| {
            field
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        let name = remembered_mount_name(&record.mount_point)
            .ok_or_else(|| invalid("invalid remembered mount point"))?;
        spec.name = Some(name.to_owned());
        spec.partition = nonempty(&record.partition)
            .map(|p| {
                p.parse::<u32>()
                    .map_err(|_| invalid("invalid remembered partition number"))
            })
            .transpose()?;
        spec.filesystem = nonempty(&record.filesystem);
        spec.options = nonempty(&record.mount_options);
    }
    mount_args(&spec)?;
    Ok(spec)
}

fn image_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("vhd") || ext.eq_ignore_ascii_case("vhdx"))
}

fn path_arg(target: &DiskTarget) -> io::Result<OsString> {
    match target {
        DiskTarget::Physical(number) => Ok(format!(r"\\.\PHYSICALDRIVE{number}").into()),
        DiskTarget::Vhd(path) if image_extension(path) => Ok(path.as_os_str().to_owned()),
        DiskTarget::Vhd(_) => Err(invalid("expected a .vhd or .vhdx file")),
    }
}

fn valid_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() <= 64
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(b))
}

fn valid_options(options: &str) -> bool {
    // WSL documents filesystem-specific options only. Never allow a second
    // device selection, bind/move/remount, or runtime/options-file indirection.
    const SWITCHES: &[&str] = &[
        "acl",
        "autodefrag",
        "barrier",
        "compress",
        "discard",
        "inode_cache",
        "nobarrier",
        "nodiscard",
        "norecovery",
        "recovery",
        "skip_balance",
        "space_cache",
        "ssd",
        "ssd_spread",
        "user_xattr",
    ];
    const KEYS: &[&str] = &[
        "charset",
        "check",
        "codepage",
        "commit",
        "compress",
        "compress-force",
        "data",
        "dmask",
        "errors",
        "fmask",
        "gid",
        "iocharset",
        "logbufs",
        "logbsize",
        "max_batch_time",
        "min_batch_time",
        "resuid",
        "resgid",
        "sunit",
        "swidth",
        "space_cache",
        "subvol",
        "subvolid",
        "uid",
        "umask",
    ];
    !options.is_empty()
        && options.len() <= 1024
        && options.split(',').all(|option| {
            SWITCHES.contains(&option)
                || option.split_once('=').is_some_and(|(key, value)| {
                    KEYS.contains(&key)
                        && !value.is_empty()
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.-/:@+".contains(&b))
                })
        })
}

fn mount_args(spec: &MountSpec) -> io::Result<Vec<OsString>> {
    if spec.bare
        && (spec.name.is_some()
            || spec.partition.is_some()
            || spec.filesystem.is_some()
            || spec.options.is_some())
    {
        return Err(invalid(
            "--bare cannot be combined with filesystem mount flags",
        ));
    }

    let mut args = vec![OsString::from("--mount"), path_arg(&spec.target)?];
    if matches!(spec.target, DiskTarget::Vhd(_)) {
        args.push("--vhd".into());
    }
    if spec.bare {
        args.push("--bare".into());
    }
    if let Some(name) = &spec.name {
        if !valid_name(name) {
            return Err(invalid(
                "invalid WSL mount name; use letters, digits, dot, underscore or hyphen",
            ));
        }
        args.extend([OsString::from("--name"), name.into()]);
    }
    if let Some(partition) = spec.partition {
        if partition == 0 {
            return Err(invalid("partition numbering starts at 1"));
        }
        args.extend([OsString::from("--partition"), partition.to_string().into()]);
    }
    if let Some(fs) = &spec.filesystem {
        if ![
            "ext2", "ext3", "ext4", "btrfs", "xfs", "vfat", "exfat", "ntfs", "ntfs3",
        ]
        .contains(&fs.as_str())
        {
            return Err(invalid("unsupported filesystem for the disk command"));
        }
        args.extend([OsString::from("--type"), fs.into()]);
    }
    if let Some(options) = &spec.options {
        if !valid_options(options) {
            return Err(invalid(
                "unsupported filesystem mount options; WSL does not accept generic flags such as ro here",
            ));
        }
        args.extend([OsString::from("--options"), options.into()]);
    }
    Ok(args)
}

fn unmount_args(target: &DiskTarget) -> io::Result<Vec<OsString>> {
    // NEVER let the target be optional: WSL interprets that as "all disks".
    Ok(vec![OsString::from("--unmount"), path_arg(target)?])
}

#[derive(serde::Deserialize, serde::Serialize)]
struct PhysicalDisk {
    number: u32,
    model: Option<String>,
    size_bytes: Option<u64>,
    is_boot: bool,
    is_system: bool,
    is_clustered: bool,
    is_offline: Option<bool>,
}

fn authorize_physical_target(disks: &[PhysicalDisk], number: u32) -> io::Result<()> {
    if !disks.iter().any(|disk| disk.is_boot) || !disks.iter().any(|disk| disk.is_system) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Windows boot/system disks could not be verified in the inventory",
        ));
    }
    let mut matches = disks.iter().filter(|disk| disk.number == number);
    let disk = matches.next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "physical disk was not found in Windows inventory",
        )
    })?;
    if matches.next().is_some() || disk.is_boot || disk.is_system || disk.is_clustered {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing a Windows boot, system, clustered, or ambiguous physical disk",
        ));
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct StartupPhysicalInventory {
    disks: Vec<PhysicalDisk>,
    partitions: Vec<StartupPartition>,
}

#[derive(serde::Deserialize)]
struct StartupPartition {
    disk_number: u32,
    partition_number: u32,
    gpt_guid: Option<String>,
    is_boot: bool,
    is_system: bool,
    has_windows_mount: bool,
}

fn resolve_startup_disk(inventory: &StartupPhysicalInventory, guid: &str) -> io::Result<u32> {
    if !super::startup_mounts::gpt_guid(guid) {
        return Err(invalid("an exact non-nil GPT partition GUID is required"));
    }
    let mut matches = inventory.partitions.iter().filter(|p| {
        p.gpt_guid.as_deref().is_some_and(|id| {
            id.strip_prefix('{')
                .and_then(|id| id.strip_suffix('}'))
                .unwrap_or(id)
                .eq_ignore_ascii_case(guid)
        })
    });
    let partition = matches.next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "configured GPT partition not found in Windows",
        )
    })?;
    if matches.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "configured GPT partition matches multiple physical partitions",
        ));
    }
    let number = partition.disk_number;
    authorize_physical_target(&inventory.disks, number)?;
    let mut partition_numbers = std::collections::HashSet::new();
    for p in inventory
        .partitions
        .iter()
        .filter(|p| p.disk_number == number)
    {
        if p.partition_number == 0 || !partition_numbers.insert(p.partition_number) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ambiguous physical disk partition inventory",
            ));
        }
        if p.is_boot || p.is_system || p.has_windows_mount {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to attach a physical disk with Windows boot, system or mounted partitions",
            ));
        }
    }
    Ok(number)
}

#[cfg(windows)]
pub(super) use windows_backend::attach_startup_physical;

#[cfg(windows)]
pub use windows_backend::{
    execute, forget_remembered_path, save_required_physical, startup_physical_choices,
};

#[cfg(windows)]
mod windows_backend {
    use super::super::{startup_mounts as startup, wsl};
    use super::*;
    use serde::Deserialize;
    use serde_json::{Value, json};
    use startup::GlobalPhysical;
    use std::{
        fs::{self, OpenOptions},
        os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle, process::CommandExt},
        path::{Component, Prefix},
        process::{Command, Output, Stdio},
        time::Duration,
    };
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle},
        System::SystemInformation::GetSystemDirectoryW,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DISK_INVENTORY: &str = r#"
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$rows=@(CimCmdlets\Get-CimInstance -Namespace 'root/Microsoft/Windows/Storage' -ClassName 'MSFT_Disk' |
ForEach-Object {
    [pscustomobject]@{number=$_.Number; model=$_.FriendlyName; size_bytes=$_.Size;
    is_boot=$_.IsBoot; is_system=$_.IsSystem; is_clustered=$_.IsClustered; is_offline=$_.IsOffline}
})
Microsoft.PowerShell.Utility\ConvertTo-Json -InputObject $rows -Compress
"#;

    // Same authoritative Windows boot/system flags as manual disk commands. Treat
    // volume GUID aliases as identifiers, not Windows drive/directory mount paths.
    const STARTUP_PHYSICAL_INVENTORY: &str = r#"
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$namespace='root/Microsoft/Windows/Storage'
$disks=@(CimCmdlets\Get-CimInstance -Namespace $namespace -ClassName 'MSFT_Disk' |
ForEach-Object {
    [pscustomobject]@{number=$_.Number; model=$_.FriendlyName; size_bytes=$_.Size;
    is_boot=$_.IsBoot; is_system=$_.IsSystem; is_clustered=$_.IsClustered; is_offline=$_.IsOffline}
})
$partitions=@(CimCmdlets\Get-CimInstance -Namespace $namespace -ClassName 'MSFT_Partition' |
ForEach-Object {
    $p=$_
    $letter=[string]$p.DriveLetter
    $paths=@($p.AccessPaths | Where-Object {
        $_ -and $_ -notmatch '^\\\\\?\\Volume\{[0-9a-fA-F-]{36}\}\\$'
    })
    [pscustomobject]@{disk_number=$p.DiskNumber; partition_number=$p.PartitionNumber;
    gpt_guid=if ($p.Guid) { [string]$p.Guid } else { $null };
    is_boot=$p.IsBoot; is_system=$p.IsSystem;
    has_windows_mount=($paths.Count -gt 0 -or ($letter -and $letter -ne [string][char]0))}
})
Microsoft.PowerShell.Utility\ConvertTo-Json -InputObject @{disks=$disks;partitions=$partitions} -Depth 3 -Compress
"#;

    const REGISTRATIONS: &str = r#"
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$root='Registry::HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Lxss'
$rows=@(
    if (Microsoft.PowerShell.Management\Test-Path -LiteralPath $root) {
        foreach ($key in Microsoft.PowerShell.Management\Get-ChildItem -LiteralPath $root) {
            $row=Microsoft.PowerShell.Management\Get-ItemProperty -LiteralPath $key.PSPath
            if ($row.PSObject.Properties['DistributionName']) {
                [pscustomobject]@{version=$row.Version; base=$row.BasePath; vhd=$row.VhdFileName}
            }
        }
    }
)
Microsoft.PowerShell.Utility\ConvertTo-Json -InputObject $rows -Compress
"#;

    #[derive(Deserialize)]
    struct Registration {
        version: u32,
        base: Option<PathBuf>,
        vhd: Option<PathBuf>,
    }

    fn system_dir() -> io::Result<PathBuf> {
        let mut path = [0u16; 32768];
        // SAFETY: the mutable buffer is valid and remains live for this call.
        let len = unsafe { GetSystemDirectoryW(Some(&mut path)) } as usize;
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        let Some(path) = path.get(..len).filter(|p| p.len() < 32768) else {
            return Err(io::Error::other("Windows system path is too long"));
        };
        Ok(PathBuf::from(OsString::from_wide(path)))
    }

    fn system_command(system: &Path, path: &str) -> tokio::process::Command {
        let mut cmd = Command::new(system.join(path));
        cmd.current_dir(system)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        tokio::process::Command::from(cmd)
    }

    async fn inventory<T: serde::de::DeserializeOwned>(
        system: &Path,
        script: &str,
    ) -> io::Result<T> {
        let powershell = r"WindowsPowerShell\v1.0\powershell.exe";
        let mut cmd = system_command(system, powershell);
        let ps_modules = system.join(r"WindowsPowerShell\v1.0\Modules");
        // This is a fixed read-only OS query. No CLI value becomes script text.
        cmd.env("PSModulePath", ps_modules)
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ])
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(20), cmd.output())
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "Windows disk inventory timed out")
            })??;
        if !output.status.success() {
            return Err(command_error("Windows disk inventory", &output));
        }
        serde_json::from_slice(&output.stdout).map_err(io::Error::other)
    }

    fn command_error(operation: &str, output: &Output) -> io::Error {
        let output_text =
            |bytes: &[u8]| super::super::wsl::decode_output(bytes).unwrap_or_default();
        let error = output_text(&output.stderr);
        let fallback = output_text(&output.stdout);
        let detail = [error.trim(), fallback.trim()]
            .into_iter()
            .find(|line| !line.is_empty())
            .unwrap_or("no further details");
        io::Error::other(format!("{operation} failed ({}): {detail}", output.status))
    }

    async fn check_physical(system: &Path, number: u32) -> io::Result<()> {
        let disks: Vec<PhysicalDisk> = inventory(system, DISK_INVENTORY).await?;
        authorize_physical_target(&disks, number)
    }

    #[derive(Eq, PartialEq)]
    struct FileIdentity(u32, u32, u32);

    fn identity(path: &Path) -> io::Result<FileIdentity> {
        let file = OpenOptions::new().access_mode(0).open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: file owns an open Windows handle and info is writable.
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
            .map_err(io::Error::other)?;
        Ok(FileIdentity(
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    }

    fn disk_path(path: &Path) -> bool {
        matches!(
            path.components().next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        ) && path.is_absolute()
    }

    async fn checked_target(system: &Path, target: DiskTarget) -> io::Result<DiskTarget> {
        match target {
            DiskTarget::Physical(number) => {
                check_physical(system, number).await?;
                Ok(DiskTarget::Physical(number))
            }
            DiskTarget::Vhd(path) => {
                if !disk_path(&path) || !image_extension(&path) {
                    return Err(invalid("use an absolute local-drive .vhd/.vhdx path"));
                }
                let path = fs::canonicalize(path)?;
                if !disk_path(&path) || !image_extension(&path) || !fs::metadata(&path)?.is_file() {
                    return Err(invalid(
                        "the resolved VHD path is not a local-drive image file",
                    ));
                }
                let target_identity = identity(&path)?;
                let registrations: Vec<Registration> = inventory(system, REGISTRATIONS).await?;
                for entry in registrations {
                    if entry.version == 1 {
                        continue;
                    }
                    let base = entry.base.filter(|base| disk_path(base)).ok_or_else(|| {
                        io::Error::other("invalid WSL distribution registration disk directory")
                    })?;
                    let filename = entry.vhd.unwrap_or_else(|| "ext4.vhdx".into());
                    let mut parts = filename.components();
                    if !matches!(parts.next(), Some(Component::Normal(_))) || parts.next().is_some()
                    {
                        return Err(io::Error::other(
                            "invalid WSL distribution registration disk name",
                        ));
                    }
                    match identity(&base.join(filename)) {
                        Ok(registered) if registered == target_identity => {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "refusing to attach or detach a registered WSL distribution disk",
                            ));
                        }
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error),
                    }
                }
                if identity(&path)? != target_identity {
                    return Err(io::Error::other(
                        "VHD changed during validation; no disk operation issued",
                    ));
                }
                Ok(DiskTarget::Vhd(path))
            }
        }
    }

    async fn run_wsl(system: &Path, args: &[OsString], operation: &str) -> io::Result<()> {
        let mut cmd = system_command(system, "wsl.exe");
        // Do not time out or claim rollback after issuing a disk mutation.
        // WSL's service may complete an operation after its CLI is interrupted.
        let output = cmd.args(args).output().await?;
        if !output.status.success() {
            return Err(command_error(operation, &output));
        }
        Ok(())
    }

    /// Correlate the currently selected Windows disk and attached WSL partition by GPT GUID.
    /// The disk label and identity are shown before confirmation; this never attaches a disk.
    pub async fn startup_physical_choices(
        number: u32,
    ) -> io::Result<(String, Vec<super::super::startup_mounts::PhysicalIdentity>)> {
        let system = system_dir()?;
        let snapshot: StartupPhysicalInventory =
            inventory(&system, STARTUP_PHYSICAL_INVENTORY).await?;
        authorize_physical_target(&snapshot.disks, number)?;
        let disk = snapshot
            .disks
            .iter()
            .find(|disk| disk.number == number)
            .ok_or_else(|| invalid("the selected physical disk no longer exists"))?;
        let label = format!(
            "{} (Disk {number})",
            disk.model.as_deref().unwrap_or("Physical disk").trim()
        );
        let mut allowed = Vec::new();
        for p in snapshot
            .partitions
            .iter()
            .filter(|p| p.disk_number == number)
        {
            let Some(id) = p.gpt_guid.as_deref() else {
                continue;
            };
            let id = id
                .strip_prefix('{')
                .and_then(|id| id.strip_suffix('}'))
                .unwrap_or(id);
            if super::super::startup_mounts::gpt_guid(id) {
                if resolve_startup_disk(&snapshot, id)? != number {
                    return Err(invalid("the selected physical disk changed"));
                }
                allowed.push(id.to_owned());
            }
        }
        if allowed.is_empty() {
            return Err(invalid(
                "the selected physical disk has no verified GPT partition",
            ));
        }
        let stdout = super::super::wsl::startup_block_inventory().await?;
        let choices = super::super::startup_mounts::physical_choices(&stdout, &allowed)?;
        if choices.is_empty() {
            return Err(invalid(
                "attach this disk bare before selecting a filesystem for startup",
            ));
        }
        Ok((label, choices))
    }

    pub(in crate::pilot) async fn attach_startup_physical(guid: &str) -> io::Result<()> {
        let system = system_dir()?;
        let snapshot: StartupPhysicalInventory =
            inventory(&system, STARTUP_PHYSICAL_INVENTORY).await?;
        let number = resolve_startup_disk(&snapshot, guid)?;
        let args = mount_args(&MountSpec {
            target: DiskTarget::Physical(number),
            bare: true,
            name: None,
            partition: None,
            filesystem: None,
            options: None,
        })?;
        let mut cmd = system_command(&system, "wsl.exe");
        cmd.args(&args).kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(12), cmd.output())
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut,
                "physical attachment timed out; WSL may still be processing it (no rollback was attempted)"))??;
        if !output.status.success() {
            return Err(command_error(
                "WSL physical attach (may require an authorized Administrator session)",
                &output,
            ));
        }
        Ok(())
    }

    pub fn save_required_physical(rule: GlobalPhysical, number: u32) -> io::Result<()> {
        MountDiskConfig::edit(|config| {
            let record = config.record(&rule.record_id)?;
            if record_physical_number(record)? != number {
                return Err(invalid("mount record changed; select it again"));
            }
            if !record.physical_identities.is_empty() {
                exact_identity(&record.physical_identities, &rule.identity)?;
            }
            let id = rule.record_id.clone();
            wsl::set_global_physical_rule(&id, Some(rule))?;
            Ok(((), false))
        })
        .map(|_| ())
    }

    fn forget_remembered_disk(id: &str) -> io::Result<MountedDiskRecord> {
        MountDiskConfig::edit(|config| {
            let record = config.forget(id, &wsl::global_physical_rules()?)?;
            Ok((record, true))
        })
        .map(|(_, record)| record)
    }

    pub fn forget_remembered_path(path: &str) -> io::Result<()> {
        MountDiskConfig::edit(|config| {
            let mut records = config
                .mounted_disks
                .iter()
                .filter(|record| record.disk_path == path);
            let id = records
                .next()
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "disk record was not found")
                })?
                .mount_id
                .clone();
            if records.next().is_some() {
                return Err(invalid("multiple records match this disk path"));
            }
            config.forget(&id, &wsl::global_physical_rules()?)?;
            Ok(((), true))
        })
        .map(|_| ())
    }

    fn preferred_identity<'a>(
        record: &'a MountedDiskRecord,
        rules: &'a [GlobalPhysical],
    ) -> Option<&'a PhysicalIdentity> {
        rules
            .iter()
            .find(|rule| rule.record_id == record.mount_id)
            .map(|rule| &rule.identity)
            .or_else(|| record.physical_identities.first())
    }

    async fn live_mount_points(system: &Path) -> io::Result<std::collections::HashSet<String>> {
        #[derive(Deserialize)]
        struct Mounts {
            filesystems: Vec<FileSystem>,
        }
        #[derive(Deserialize)]
        struct FileSystem {
            target: String,
        }

        let mut cmd = system_command(system, "wsl.exe");
        cmd.args([
            "--system", "--exec", "findmnt", "--json", "--list", "--output", "TARGET",
        ])
        .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(7), cmd.output())
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "WSL mount inventory timed out")
            })??;
        if !output.status.success() {
            return Err(command_error("read WSL mount inventory", &output));
        }
        let mounts: Mounts =
            serde_json::from_str(&wsl::decode_output(&output.stdout)?).map_err(io::Error::other)?;
        Ok(mounts.filesystems.into_iter().map(|fs| fs.target).collect())
    }

    fn named_state(
        record: &MountedDiskRecord,
        points: &std::collections::HashSet<String>,
    ) -> &'static str {
        if remembered_mount_name(&record.mount_point).is_none() {
            return "unknown";
        }
        if points.contains(&record.mount_point) {
            "mount-point-in-use"
        } else {
            "missing"
        }
    }

    async fn remembered_list() -> io::Result<Value> {
        let config = MountDiskConfig::read()?;
        let rules = wsl::global_physical_rules()?;
        let needs_blocks = config
            .mounted_disks
            .iter()
            .any(|record| record.is_bare && preferred_identity(record, &rules).is_some());
        let needs_mounts = config.mounted_disks.iter().any(|record| !record.is_bare);
        let (blocks, mounts) = tokio::join!(
            async {
                if needs_blocks {
                    wsl::startup_block_inventory().await.map(Some)
                } else {
                    Ok(None)
                }
            },
            async {
                if needs_mounts {
                    live_mount_points(&system_dir()?).await.map(Some)
                } else {
                    Ok(None)
                }
            },
        );
        let records: Vec<_> = config
            .mounted_disks
            .iter()
            .map(|record| {
                let (state, detail) = if !record.is_bare {
                    match &mounts {
                        Ok(Some(points)) => (named_state(record, points), None),
                        Ok(None) => ("unknown", None),
                        Err(error) => ("unknown", Some(error.to_string())),
                    }
                } else if let Some(identity) = preferred_identity(record, &rules) {
                    match &blocks {
                        Ok(Some(stdout)) => match startup::verify_physical(stdout, identity) {
                            Ok(probe) => (probe.status(), None),
                            Err(error) => ("unknown", Some(error.to_string())),
                        },
                        Ok(None) => ("unknown", None),
                        Err(error) => ("unknown", Some(error.to_string())),
                    }
                } else {
                    (
                        "unknown",
                        Some("no stored physical identity for this bare disk".into()),
                    )
                };
                json!({"record":record, "live_status":state, "detail":detail})
            })
            .collect();
        Ok(json!({"kind":"remembered-disks","disks":records}))
    }

    async fn restore(id: &str) -> io::Result<Value> {
        let record = MountDiskConfig::read()?.record(id)?.clone();
        if record.is_bare && record.disk_type == "physical" {
            let rules = wsl::global_physical_rules()?;
            let identity = preferred_identity(&record, &rules).ok_or_else(|| {
                invalid("no stable physical identity; attach and remember this disk explicitly")
            })?;
            wsl::ensure_explicit_physical(&identity.partuuid, &identity.uuid, &identity.filesystem)
                .await?;
        } else if record.disk_type == "vhd" {
            let spec = remembered_vhd_spec(&record)?;
            let system = system_dir()?;
            let target = checked_target(&system, spec.target.clone()).await?;
            if !record.is_bare {
                let points = live_mount_points(&system).await?;
                if named_state(&record, &points) != "missing" {
                    return Err(invalid(
                        "the remembered mount point is in use or is invalid",
                    ));
                }
            }
            let args = mount_args(&MountSpec { target, ..spec })?;
            run_wsl(&system, &args, "restore remembered WSL disk").await?;
        } else {
            return Err(invalid(
                "cannot safely restore this physical filesystem mount from a disk number",
            ));
        }
        let history = MountDiskConfig::edit(|config| {
            let Some(current) = config
                .mounted_disks
                .iter_mut()
                .find(|current| **current == record)
            else {
                return Ok(((), false));
            };
            let changed = !current.is_mounted;
            current.is_mounted = true;
            Ok(((), changed))
        });
        Ok(json!({
            "kind":"remembered-disk-restored",
            "record_id":id,
            "history_error":history.err().map(|error| error.to_string()),
        }))
    }

    async fn remember_physical(number: u32) -> io::Result<Value> {
        let (_, identities) = startup_physical_choices(number).await?;
        let disk_path = path_arg(&DiskTarget::Physical(number))?
            .to_string_lossy()
            .into_owned();
        let record = MountDiskConfig::edit(|config| {
            let mut matches = config
                .mounted_disks
                .iter_mut()
                .filter(|record| record.disk_path.eq_ignore_ascii_case(&disk_path));
            if let Some(record) = matches.next() {
                if matches.next().is_some() || record_physical_number(record)? != number {
                    return Err(invalid(
                        "existing disk record is ambiguous or is not a bare attachment",
                    ));
                }
                let rules = wsl::global_physical_rules()?;
                if let Some(rule) = rules.iter().find(|rule| rule.record_id == record.mount_id) {
                    exact_identity(&identities, &rule.identity)?;
                }
                record.physical_identities = identities;
                record.is_mounted = true;
                return Ok((record.clone(), true));
            }
            let record = MountedDiskRecord {
                mount_id: format!("phys_{:x}", md5::compute(disk_path.as_bytes())),
                disk_path,
                disk_type: "physical".into(),
                mount_point: "/mnt/wsl (bare)".into(),
                mount_time: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
                is_bare: true,
                is_mounted: true,
                partition: None,
                filesystem: None,
                mount_options: None,
                name: None,
                physical_identities: identities,
            };
            if config
                .mounted_disks
                .iter()
                .any(|other| other.mount_id == record.mount_id)
            {
                return Err(invalid("disk record ID is already in use"));
            }
            config.mounted_disks.push(record.clone());
            Ok((record, true))
        })?
        .1;
        Ok(json!({"kind":"remembered-disk","record":record}))
    }

    async fn verify_required(id: Option<&str>) -> io::Result<Value> {
        let rules = wsl::global_physical_rules()?;
        let selected = startup::select_rules(&rules, id)?;
        let results = if selected.is_empty() {
            Vec::new()
        } else {
            let stdout = wsl::startup_block_inventory().await?;
            startup::verify_rules(&stdout, &selected)?
        };
        let ready = results
            .iter()
            .all(|(_, probe)| *probe == startup::Probe::Ready);
        let results: Vec<_> = results
            .into_iter()
            .map(|(rule, probe)| json!({"rule":rule,"status":probe.status()}))
            .collect();
        Ok(json!({"kind":"required-disk-verification","ready":ready,"results":results}))
    }

    pub async fn execute(command: DiskCommand) -> io::Result<Value> {
        match command {
            DiskCommand::DiscoverPhysical(number) => {
                let (label, partitions) = startup_physical_choices(number).await?;
                Ok(
                    json!({"kind":"physical-disk-discovery","index":number,"disk_label":label,"partitions":partitions}),
                )
            }
            DiskCommand::RequiredList => {
                Ok(json!({"kind":"required-disks","rules":wsl::global_physical_rules()?}))
            }
            DiskCommand::RequiredSet {
                record_id,
                partuuid,
                filesystem_uuid,
                filesystem,
            } => {
                startup::Mount::explicit_physical(&partuuid, &filesystem_uuid, &filesystem)?;
                let config = MountDiskConfig::read()?;
                let number = record_physical_number(config.record(&record_id)?)?;
                let (disk_label, choices) = startup_physical_choices(number).await?;
                let identity = exact_identity(
                    &choices,
                    &PhysicalIdentity {
                        partuuid,
                        uuid: filesystem_uuid,
                        filesystem,
                    },
                )?;
                let rule = GlobalPhysical {
                    record_id,
                    disk_label,
                    identity,
                };
                save_required_physical(rule.clone(), number)?;
                Ok(json!({"kind":"required-disk-set","rule":rule}))
            }
            DiskCommand::RequiredClear(id) => {
                wsl::set_global_physical_rule(&id, None)?;
                Ok(json!({"kind":"required-disk-cleared","record_id":id}))
            }
            DiskCommand::RequiredVerify(id) => verify_required(id.as_deref()).await,
            DiskCommand::RememberedList => remembered_list().await,
            DiskCommand::RememberPhysical(number) => remember_physical(number).await,
            DiskCommand::Restore(id) => restore(&id).await,
            DiskCommand::Remove(id) => {
                let record = forget_remembered_disk(&id)?;
                Ok(json!({"kind":"remembered-disk-removed","record":record}))
            }
            DiskCommand::List => {
                let system = system_dir()?;
                let mut disks: Vec<PhysicalDisk> = inventory(&system, DISK_INVENTORY).await?;
                disks.sort_unstable_by_key(|disk| disk.number);
                Ok(
                    json!({"kind":"disk-list", "scope":"windows-inventory-not-wsl-mount-state", "disks":disks}),
                )
            }
            DiskCommand::Mount(mut spec) => {
                // Reject malformed requests before querying users' disk inventory.
                mount_args(&spec)?;
                let system = system_dir()?;
                spec.target = checked_target(&system, spec.target).await?;
                run_wsl(&system, &mount_args(&spec)?, "WSL disk mount").await?;
                Ok(json!({
                    "kind": if spec.bare { "attached" } else { "mounted" },
                    "target": path_arg(&spec.target)?.to_string_lossy(),
                    "name": spec.name, "partition": spec.partition
                }))
            }
            DiskCommand::EnsurePhysical {
                partuuid,
                filesystem_uuid,
                filesystem,
            } => {
                // This path stays in the foreground. It does not read policy
                // files, start a distribution or connect to the daemon.
                super::super::wsl::ensure_explicit_physical(
                    &partuuid,
                    &filesystem_uuid,
                    &filesystem,
                )
                .await?;
                Ok(json!({
                    "kind": "physical-ready",
                    "partuuid": partuuid,
                    "filesystem_uuid": filesystem_uuid,
                    "filesystem": filesystem,
                }))
            }
            DiskCommand::Unmount(target) => {
                unmount_args(&target)?;
                let system = system_dir()?;
                let target = checked_target(&system, target).await?;
                run_wsl(&system, &unmount_args(&target)?, "WSL disk unmount").await?;
                Ok(json!({"kind":"unmounted","target":path_arg(&target)?.to_string_lossy()}))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_selection_matches_the_complete_observed_identity() -> io::Result<()> {
        let observed = PhysicalIdentity {
            partuuid: "40112120-c498-43c1-bb1b-e08cffe76a87".into(),
            uuid: "c47761e7-f52d-42f6-835c-3a0bd5dd4bbf".into(),
            filesystem: "ext4".into(),
        };
        let choices = [observed.clone()];
        let mut requested = PhysicalIdentity {
            partuuid: observed.partuuid.to_ascii_uppercase(),
            uuid: observed.uuid.to_ascii_uppercase(),
            ..observed.clone()
        };
        assert_eq!(exact_identity(&choices, &requested)?, observed);
        requested.filesystem = "xfs".into();
        assert!(exact_identity(&choices, &requested).is_err());
        assert_eq!(physical_number(r"\\.\physicaldrive12"), Some(12));
        assert_eq!(physical_number(r"\\.\PHYSICALDRIVE+12"), None);
        assert_eq!(physical_number("--unmount"), None);
        Ok(())
    }

    #[test]
    fn remembered_vhd_uses_checked_mount_point_and_ignores_legacy_bare_flags() -> io::Result<()> {
        let mut record: MountedDiskRecord = toml::from_str(
            r#"
mount-id = "vhd_example"
disk-path = 'C:\\Disk Images\\Demo.vhdx'
disk-type = "vhd"
mount-point = "/mnt/wsl/demo"
mount-time = "2026-01-01 00:00"
is-bare = false
partition = "1"
filesystem = "ext4"
"#,
        )
        .map_err(io::Error::other)?;
        let spec = remembered_vhd_spec(&record)?;
        assert_eq!(spec.name.as_deref(), Some("demo"));
        assert_eq!(spec.partition, Some(1));
        assert_eq!(spec.filesystem.as_deref(), Some("ext4"));
        record.mount_point = "/mnt/wsl/../wrong".into();
        assert!(remembered_vhd_spec(&record).is_err());
        record.is_bare = true;
        let spec = remembered_vhd_spec(&record)?;
        assert!(spec.bare);
        assert!(spec.name.is_none());
        assert!(spec.partition.is_none());
        assert!(spec.filesystem.is_none());
        Ok(())
    }

    fn data_mount(target: DiskTarget) -> MountSpec {
        MountSpec {
            target,
            bare: false,
            name: Some("data-volume".to_owned()),
            partition: Some(3),
            filesystem: Some("btrfs".to_owned()),
            options: Some("subvol=@dell-home,compress=zstd:1".to_owned()),
        }
    }

    #[test]
    fn builds_physical_mount_with_exact_disk_and_options() -> io::Result<()> {
        let args = mount_args(&data_mount(DiskTarget::Physical(5)))?;
        assert_eq!(
            args,
            [
                "--mount",
                r"\\.\PHYSICALDRIVE5",
                "--name",
                "data-volume",
                "--partition",
                "3",
                "--type",
                "btrfs",
                "--options",
                "subvol=@dell-home,compress=zstd:1",
            ]
            .map(OsString::from)
        );
        Ok(())
    }

    #[test]
    fn vhd_bare_keeps_unicode_spaces_and_metacharacters_one_argument() -> io::Result<()> {
        let target = DiskTarget::Vhd(PathBuf::from(r"C:\My Images\致钛 & Arch.VHDX"));
        let spec = MountSpec {
            target,
            bare: true,
            name: None,
            partition: None,
            filesystem: None,
            options: None,
        };
        assert_eq!(
            mount_args(&spec)?,
            [
                "--mount",
                r"C:\My Images\致钛 & Arch.VHDX",
                "--vhd",
                "--bare"
            ]
            .map(OsString::from)
        );
        Ok(())
    }

    #[test]
    fn never_uses_the_argumentless_unmount_form() -> io::Result<()> {
        assert_eq!(
            unmount_args(&DiskTarget::Physical(42))?,
            ["--unmount", r"\\.\PHYSICALDRIVE42"].map(OsString::from)
        );
        let file = PathBuf::from(r"C:\My Images\致钛 & Arch.VHDX");
        assert_eq!(
            unmount_args(&DiskTarget::Vhd(file))?,
            ["--unmount", r"C:\My Images\致钛 & Arch.VHDX"].map(OsString::from)
        );
        for value in ["", "--all", "..", "/dev/sda", "image.exe"] {
            assert!(unmount_args(&DiskTarget::Vhd(value.into())).is_err());
        }
        Ok(())
    }

    #[test]
    fn rejects_conflicting_bare_and_malformed_flags() {
        let mut spec = data_mount(DiskTarget::Physical(5));
        spec.bare = true;
        assert!(mount_args(&spec).is_err());
        spec.bare = false;
        spec.partition = Some(0);
        assert!(mount_args(&spec).is_err());
        spec.partition = Some(3);
        for name in [
            "",
            "..",
            "../Windows",
            "nested/name",
            "--vhd",
            "two words",
            "a\n",
        ] {
            spec.name = Some(name.to_owned());
            assert!(mount_args(&spec).is_err(), "{name:?}");
        }
        spec.name = None;
        spec.filesystem = Some("--bare".into());
        assert!(mount_args(&spec).is_err());
    }

    #[test]
    fn options_never_select_other_devices_or_rewrite_the_mount_operation() {
        for input in [
            "device=/dev/sdd",
            "bind",
            "remount",
            "rw",
            "strip=1",
            "subvol=/@root --bare",
            "subvol=bad\nvalue",
            "subvol=good,",
        ] {
            assert!(!valid_options(input), "{input:?}");
        }
        assert!(valid_options("subvol=archive/@pve,compress=zstd:1"));
    }

    #[test]
    fn startup_physical_uses_gpt_identity_not_a_configured_disk_number() {
        let guid = "d0d0d0d0-aab1-cb12-d123-111111111111";
        let mut physical = StartupPhysicalInventory {
            disks: vec![disk(8, true, true, false), disk(13, false, false, false)],
            partitions: vec![StartupPartition {
                disk_number: 13,
                partition_number: 3,
                gpt_guid: Some(format!("{{{}}}", guid.to_ascii_uppercase())),
                is_boot: false,
                is_system: false,
                has_windows_mount: false,
            }],
        };
        assert_eq!(resolve_startup_disk(&physical, guid).unwrap(), 13);
        assert!(resolve_startup_disk(&physical, "13").is_err());
        assert_eq!(
            resolve_startup_disk(&physical, "d0d0d0d0-aab1-cb12-d123-111111111112")
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        physical.partitions.push(StartupPartition {
            disk_number: 8,
            partition_number: 3,
            gpt_guid: Some(guid.to_owned()),
            is_boot: true,
            is_system: true,
            has_windows_mount: true,
        });
        assert_eq!(
            resolve_startup_disk(&physical, guid).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        physical.partitions.remove(0);
        assert_eq!(
            resolve_startup_disk(&physical, guid).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn startup_physical_refuses_another_mounted_partition_on_the_same_disk() {
        let guid = "d0d0d0d0-aab1-cb12-d123-111111111111";
        let mut physical = StartupPhysicalInventory {
            disks: vec![disk(8, true, true, false), disk(13, false, false, false)],
            partitions: vec![
                StartupPartition {
                    disk_number: 13,
                    partition_number: 3,
                    gpt_guid: Some(guid.to_owned()),
                    is_boot: false,
                    is_system: false,
                    has_windows_mount: false,
                },
                StartupPartition {
                    disk_number: 13,
                    partition_number: 2,
                    gpt_guid: None,
                    is_boot: false,
                    is_system: false,
                    has_windows_mount: true,
                },
            ],
        };
        assert_eq!(
            resolve_startup_disk(&physical, guid).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        physical.partitions[1].has_windows_mount = false;
        physical.partitions[1].is_system = true;
        assert_eq!(
            resolve_startup_disk(&physical, guid).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        physical.partitions[1].is_system = false;
        physical.disks[1].is_clustered = true;
        assert_eq!(
            resolve_startup_disk(&physical, guid).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    fn disk(number: u32, is_boot: bool, is_system: bool, is_clustered: bool) -> PhysicalDisk {
        PhysicalDisk {
            number,
            model: None,
            size_bytes: None,
            is_boot,
            is_system,
            is_clustered,
            is_offline: None,
        }
    }

    #[test]
    fn physical_inventory_rejects_every_protected_and_ambiguous_disk() -> io::Result<()> {
        let disks = [
            disk(0, true, false, false),
            disk(1, false, true, false),
            disk(2, false, false, true),
            disk(3, false, false, false),
            disk(3, false, false, false),
            disk(4, false, false, false),
        ];
        for number in 0..=3 {
            assert_eq!(
                authorize_physical_target(&disks, number)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        assert_eq!(
            authorize_physical_target(&disks, 99).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        authorize_physical_target(&disks, 4)
    }

    #[test]
    fn missing_protection_inventory_fails_closed() {
        let disks = [disk(0, true, false, false), disk(1, false, false, false)];
        assert_eq!(
            authorize_physical_target(&disks, 1).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let missing_boot_flag = r#"[{"number":0,"is_system":false,"is_clustered":false}]"#;
        assert!(serde_json::from_str::<Vec<PhysicalDisk>>(missing_boot_flag).is_err());
    }
}
