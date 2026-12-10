// SPDX-License-Identifier: GPL-3.0-only

//! Explicit distribution inventory, defaults, and archive operations for the
//! foreground CLI. No managed instance is stopped, restarted, or unregistered.

use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DistroCommand {
    List,
    Detail(String),
    SetDefault(String),
    Export(ExportSpec),
    Import(ImportSpec),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportSpec {
    pub name: String,
    pub file: PathBuf,
    pub vhd: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImportSpec {
    pub name: String,
    pub install: PathBuf,
    pub file: PathBuf,
    pub version: Option<u8>,
    pub vhd: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
struct DistroRow {
    name: String,
    state: String,
    version: u32,
    is_default: bool,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn malformed(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn validate_name(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.trim() != name
        || name.starts_with('-')
        || name.len() > 512
        || name.chars().any(|c| c.is_control() || c == '"')
    {
        return Err(invalid("invalid WSL distribution name"));
    }
    Ok(())
}

fn parse_quiet(output: &str) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for name in output.lines() {
        if name.is_empty() {
            continue;
        }
        validate_name(name).map_err(|_| malformed("invalid WSL inventory name"))?;
        if names.iter().any(|existing| existing == name) {
            return Err(malformed("duplicate WSL distribution name in inventory"));
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

fn parse_verbose(output: &str, names: &[String]) -> io::Result<Vec<DistroRow>> {
    let invalid_row = || malformed("malformed WSL verbose inventory row");
    if names.is_empty() && output.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut lines = output.lines().filter(|line| !line.trim().is_empty());
    if lines.next().is_none() {
        return Err(invalid_row());
    }
    let mut rows = Vec::new();
    for line in lines {
        // Match known names verbatim using the padded WSL name column,
        // rather than splitting on spaces or interpreting localized state.
        let (is_default, remaining) = if let Some(tail) = line.strip_prefix("* ") {
            (true, tail)
        } else if let Some(tail) = line.strip_prefix("  ") {
            (false, tail)
        } else {
            return Err(invalid_row());
        };
        let (prev, version) = split_last(remaining).ok_or_else(invalid_row)?;
        let version = version.parse::<u32>().map_err(|_| invalid_row())?;
        let mut candidates = names.iter().filter_map(|name| {
            let separator = prev.strip_prefix(name.as_str())?;
            if !separator.starts_with("  ") {
                return None;
            }
            let state = separator.trim();
            if state.is_empty() || state.chars().any(char::is_control) {
                return None;
            }
            Some((name, state))
        });
        let (name, state) = candidates.next().ok_or_else(invalid_row)?;
        if candidates.next().is_some()
            || version == 0
            || rows.iter().any(|row: &DistroRow| row.name == *name)
        {
            return Err(invalid_row());
        }
        rows.push(DistroRow {
            name: name.to_owned(),
            state: state.to_owned(),
            version,
            is_default,
        });
    }
    if rows.len() != names.len() || rows.iter().filter(|row| row.is_default).count() > 1 {
        return Err(malformed("WSL inventory changed; run the command again"));
    }
    Ok(rows)
}

fn split_last(input: &str) -> Option<(&str, &str)> {
    let word = input.trim_end();
    let end = word.rfind(char::is_whitespace)?;
    let prev = word[..end].trim_end();
    if prev.is_empty() {
        return None;
    }
    Some((prev, &word[end + 1..]))
}

fn exact<'a>(rows: &'a [DistroRow], name: &str) -> io::Result<&'a DistroRow> {
    validate_name(name)?;
    rows.iter().find(|row| row.name == name).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "distribution name not found (use its exact registered name)",
        )
    })
}

/// Get the execution generation, not the registry's root filesystem format.
pub(super) fn execution_generation(
    output: &str,
    names: &[String],
    distro: &str,
) -> io::Result<u32> {
    let version = exact(&parse_verbose(output, names)?, distro)?.version;
    match version {
        1 | 2 => Ok(version),
        _ => Err(malformed("unsupported WSL execution generation")),
    }
}

fn new_name(rows: &[DistroRow], name: &str) -> io::Result<()> {
    validate_name(name)?;
    let folded = name.to_uppercase();
    if rows.iter().any(|row| row.name.to_uppercase() == folded) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "distribution name already registered",
        ));
    }
    // WSL itself still enforces the check when it registers the distro. No
    // CLI action can overwrite a pre-existing distribution registration.
    Ok(())
}

const LIST_QUIET: &[&str] = &["--list", "--all", "--quiet"];
const LIST_VERBOSE: &[&str] = &["--list", "--verbose"];

const LIST_READY: &[&str] = &["--list", "--quiet"];
const LIST_RUNNING: &[&str] = &["--list", "--running", "--quiet"];

fn confirmed_stopped(name: &str, ready: &[String], running: &[String]) -> io::Result<()> {
    if !ready.iter().any(|n| n == name) || running.iter().any(|n| n == name) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "distribution is running or busy; stop it explicitly before exporting",
        ));
    }
    Ok(())
}

fn default_args(name: &str) -> io::Result<Vec<OsString>> {
    validate_name(name)?;
    Ok(vec!["--set-default".into(), name.into()])
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Archive {
    Tar,
    Gzip,
    Xzip,
    Vhd,
}

fn archive(path: &Path, vhd: bool) -> io::Result<Archive> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if vhd {
        if name.ends_with(".vhdx") {
            return Ok(Archive::Vhd);
        }
        return Err(invalid("--vhd requires a .vhdx path"));
    }
    if name.ends_with(".tar.gz") {
        Ok(Archive::Gzip)
    } else if name.ends_with(".tar.xz") {
        Ok(Archive::Xzip)
    } else if name.ends_with(".tar") {
        Ok(Archive::Tar)
    } else {
        Err(invalid(
            "expected a .tar, .tar.gz or .tar.xz archive (use --vhd for .vhdx)",
        ))
    }
}

fn export_format(spec: &ExportSpec) -> io::Result<()> {
    validate_name(&spec.name)?;
    if !spec.vhd {
        // WSL's native --export invokes _ConversionBegin, which may terminate
        // a distro even after the caller's stopped preflight races a launch.
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "non-disruptive tar export is unavailable; use --vhd with a .vhdx destination",
        ));
    }
    archive(&spec.file, true)?;
    Ok(())
}

fn copy_vhdx(input: &mut impl io::Read, output: &mut impl io::Write) -> io::Result<u64> {
    let mut file_id = [0; 8];
    input.read_exact(&mut file_id)?;
    if &file_id != b"vhdxfile" {
        return Err(malformed(
            "registered disk does not have a valid VHDX identifier",
        ));
    }
    output.write_all(&file_id)?;
    Ok(file_id.len() as u64 + io::copy(input, output)?)
}

fn import_args(spec: &ImportSpec) -> io::Result<Vec<OsString>> {
    validate_name(&spec.name)?;
    let format = archive(&spec.file, spec.vhd)?;
    let version = match (format, spec.version) {
        (Archive::Vhd, None | Some(2)) => Some(2),
        (Archive::Vhd, _) => return Err(invalid("VHDX import requires WSL 2")),
        (_, None) => None,
        (_, Some(1 | 2)) => spec.version,
        (_, _) => return Err(invalid("WSL version must be 1 or 2")),
    };
    let mut args = vec![
        "--import".into(),
        spec.name.as_str().into(),
        spec.install.as_os_str().to_owned(),
        spec.file.as_os_str().to_owned(),
    ];
    if format == Archive::Vhd {
        args.push("--vhd".into());
    }
    if let Some(version) = version {
        args.extend(["--version".into(), version.to_string().into()]);
    }
    Ok(args)
}

fn safe_destination_leaf(leaf: &str) -> bool {
    let stem = leaf
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
        || ["COM", "LPT"].into_iter().any(|kind| {
            stem.strip_prefix(kind).is_some_and(|digit| {
                ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"].contains(&digit)
            })
        });
    !reserved
        && !leaf.is_empty()
        && !leaf.ends_with(['.', ' '])
        && !leaf
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
}

fn missing(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "target path already exists",
        )),
    }
}

struct ExportStage {
    dir: PathBuf,
    file: PathBuf,
}

impl ExportStage {
    fn new(parent: &Path) -> io::Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("wsl-pilot-export-")
            .tempdir_in(parent)?
            .keep();
        let file = dir.join("archive.vhdx");
        Ok(Self { dir, file })
    }

    fn publish(&self, destination: &Path) -> io::Result<u64> {
        let metadata = std::fs::symlink_metadata(&self.file)?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(malformed("staged archive is empty or not a regular file"));
        }
        std::fs::OpenOptions::new()
            .write(true)
            .open(&self.file)?
            .sync_all()?;
        // Commit without replacing a file, including one created during export.
        tempfile::TempPath::try_from_path(&self.file)?
            .persist_noclobber(destination)
            .map_err(|error| error.error)?;
        Ok(metadata.len())
    }
}

impl Drop for ExportStage {
    fn drop(&mut self) {
        // Only remove the exact generated file and the empty staging directory.
        // Never recursively delete staging if an unexpected entry appeared.
        let _ = std::fs::remove_file(&self.file);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

#[cfg(windows)]
pub use windows_backend::execute;

#[cfg(windows)]
mod windows_backend {
    use super::*;
    use serde_json::{Value, json};
    use std::{
        fs::{self, OpenOptions},
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            fs::OpenOptionsExt,
            process::CommandExt,
        },
        path::{Component, Prefix},
        process::{Command, Output, Stdio},
        time::Duration,
    };
    use windows::{
        Win32::{
            Storage::FileSystem::{FILE_SHARE_READ, GetDiskFreeSpaceExW},
            System::SystemInformation::GetSystemDirectoryW,
        },
        core::PCWSTR,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn system_dir() -> io::Result<PathBuf> {
        let mut buffer = [0; 32768];
        // SAFETY: this writable buffer remains valid for the synchronous call.
        let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len >= buffer.len() {
            return Err(io::Error::other("Windows system path is too long"));
        }
        Ok(PathBuf::from(OsString::from_wide(&buffer[..len])))
    }

    fn wsl(system: &Path) -> tokio::process::Command {
        let mut cmd = Command::new(system.join("wsl.exe"));
        cmd.current_dir(system)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        tokio::process::Command::from(cmd)
    }

    fn ensure_success(output: Output, action: &str, has_text_stdout: bool) -> io::Result<Output> {
        if output.status.success() {
            return Ok(output);
        }
        let decode = super::super::wsl::decode_output;
        let stderr = decode(&output.stderr).unwrap_or_default();
        let stdout = if has_text_stdout {
            decode(&output.stdout).unwrap_or_default()
        } else {
            String::new()
        };
        let detail = [stderr.trim(), stdout.trim()]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or("no further details");
        Err(io::Error::other(format!(
            "WSL {action} failed ({}): {detail}",
            output.status
        )))
    }

    async fn query(system: &Path, args: &[&str]) -> io::Result<String> {
        let mut cmd = wsl(system);
        cmd.args(args).kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(15), cmd.output())
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "WSL inventory timed out"))??;
        super::super::wsl::decode_output(&ensure_success(output, "inventory", true)?.stdout)
    }

    async fn read_inventory(system: &Path) -> io::Result<Vec<DistroRow>> {
        let names = parse_quiet(&query(system, LIST_QUIET).await?)?;
        if names.is_empty() {
            return Ok(Vec::new());
        }
        parse_verbose(&query(system, LIST_VERBOSE).await?, &names)
    }

    fn local_path(path: &Path) -> bool {
        path.is_absolute()
            && matches!(path.components().next(),
                Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    }

    fn destination(path: &Path) -> io::Result<PathBuf> {
        if !local_path(path) {
            return Err(invalid("expected an absolute local-drive destination"));
        }
        let leaf = path
            .file_name()
            .and_then(|leaf| leaf.to_str())
            .filter(|leaf| safe_destination_leaf(leaf))
            .ok_or_else(|| invalid("invalid destination file or directory name"))?;
        let parent = fs::canonicalize(
            path.parent()
                .ok_or_else(|| invalid("destination has no parent directory"))?,
        )?;
        if !local_path(&parent) || !fs::metadata(&parent)?.is_dir() {
            return Err(invalid(
                "destination parent must be an existing local-drive directory",
            ));
        }
        let normalized = parent.join(leaf);
        missing(&normalized)?;
        Ok(normalized)
    }

    fn local_source(path: &Path, vhd: bool) -> io::Result<PathBuf> {
        if !local_path(path) {
            return Err(invalid("expected an absolute local-drive archive path"));
        }
        let path = fs::canonicalize(path)?;
        if !local_path(&path)
            || !path
                .file_name()
                .and_then(|leaf| leaf.to_str())
                .is_some_and(safe_destination_leaf)
            || !fs::metadata(&path)?.is_file()
        {
            return Err(invalid(
                "archive must resolve to a regular file on a local drive",
            ));
        }
        archive(&path, vhd)?;
        Ok(path)
    }

    async fn set_default(system: &Path, name: &str) -> io::Result<Value> {
        if !exact(&read_inventory(system).await?, name)?.is_default {
            let output = wsl(system).args(default_args(name)?).output().await?;
            ensure_success(output, "set-default", true)?;
            let verified = read_inventory(system).await.map_err(|error| {
                io::Error::other(format!(
                    "WSL reported success, but default verification failed: {error}"
                ))
            })?;
            if !exact(&verified, name).is_ok_and(|row| row.is_default) {
                return Err(io::Error::other(
                    "WSL reported success, but the requested default could not be verified",
                ));
            }
        }
        Ok(json!({"kind":"distro-default", "name":name}))
    }

    fn lock_source(path: &Path) -> io::Result<fs::File> {
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(path)
    }

    fn require_free_space(parent: &Path, required: u64) -> io::Result<()> {
        let parent: Vec<_> = parent.as_os_str().encode_wide().chain([0]).collect();
        let mut available = 0;
        // SAFETY: parent is NUL-terminated and both buffers outlive the call.
        unsafe { GetDiskFreeSpaceExW(PCWSTR(parent.as_ptr()), Some(&mut available), None, None) }
            .map_err(io::Error::other)?;
        if available < required {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                format!(
                    "would need {required} free bytes for the VHDX copy, only {available} available"
                ),
            ));
        }
        Ok(())
    }

    async fn export(system: &Path, spec: ExportSpec) -> io::Result<Value> {
        export_format(&spec)?;
        let output_path = destination(&spec.file)?;
        let rows = read_inventory(system).await?;
        let selected = exact(&rows, &spec.name)?;
        if selected.version != 2 {
            return Err(invalid("only WSL 2 distributions support VHDX export"));
        }

        let name = selected.name.clone();
        // Names-only inventory is independent of localized verbose state
        // text. Without --all, WSL excludes otherwise busy registrations.
        let ready = parse_quiet(&query(system, LIST_READY).await?)?;
        let running = parse_quiet(&query(system, LIST_RUNNING).await?)?;
        confirmed_stopped(&name, &ready, &running)?;
        let destination = output_path.clone();
        let bytes = tokio::task::spawn_blocking(move || -> io::Result<u64> {
            let source = super::super::disks::registered_disk(&name)?;
            // Keep this handle through publication. Refuse existing writers
            // and prevent new write/delete opens during the copy. Do not run
            // wsl.exe --export, which terminates by design.
            let source = lock_source(&source).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("could not lock the stopped WSL disk for reading: {error}"),
                )
            })?;
            let metadata = source.metadata()?;
            if !metadata.is_file() {
                return Err(invalid("registered disk is not a regular file"));
            }
            let parent = destination.parent().expect("normalized destination parent");
            // A sparse VHDX copy can require the entire logical file length
            // on the destination, not only the blocks the source uses.
            require_free_space(parent, metadata.len())?;
            let stage = ExportStage::new(parent)?;
            let mut staged = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&stage.file)?;
            let bytes = copy_vhdx(
                &mut io::BufReader::with_capacity(1024 * 1024, &source),
                &mut staged,
            )?;
            if bytes != metadata.len() {
                return Err(malformed("VHDX size changed during export"));
            }
            staged.sync_all()?;
            drop(staged);
            stage.publish(&destination)
        })
        .await
        .map_err(io::Error::other)??;
        Ok(
            json!({"kind":"distro-exported","name":spec.name,"file":output_path.to_string_lossy(),"bytes":bytes}),
        )
    }

    async fn import(system: &Path, mut spec: ImportSpec) -> io::Result<Value> {
        import_args(&spec)?;
        spec.install = destination(&spec.install)?;
        spec.file = local_source(&spec.file, spec.vhd)?;
        new_name(&read_inventory(system).await?, &spec.name)?;
        let args = import_args(&spec)?;
        // Hold a read-only handle denying writes/deletes so the validated
        // source cannot be replaced during WSL's own read. No import-in-place.
        let archive_guard = lock_source(&spec.file)?;
        if !archive_guard.metadata()?.is_file() || archive_guard.metadata()?.len() == 0 {
            return Err(invalid("import archive is empty or not a regular file"));
        }
        // Atomically reserve a new empty directory; never reuse a previous
        // failed/imported target, remove contents, or try a second operation.
        fs::create_dir(&spec.install)?;
        // Claim no rollback on failure: leave any resulting files/registration
        // for the operator to inspect rather than deleting a partial import.
        let output = wsl(system).args(args).output().await?;
        ensure_success(output, "import", true).map_err(|error| {
            io::Error::other(format!(
                "{error}; the new directory was left for inspection"
            ))
        })?;
        let verified = read_inventory(system).await.map_err(|error| {
            io::Error::other(format!(
                "WSL reported success, but import verification failed: {error}"
            ))
        })?;
        let entry = exact(&verified, &spec.name).map_err(|error| {
            io::Error::other(format!(
                "WSL reported success, but import verification failed: {error}"
            ))
        })?;
        if (spec.vhd && entry.version != 2)
            || spec
                .version
                .is_some_and(|version| u32::from(version) != entry.version)
        {
            return Err(io::Error::other(
                "WSL reported success, but imported version differs from the request",
            ));
        }
        Ok(
            json!({"kind":"distro-imported","distro":entry,"install":spec.install.to_string_lossy()}),
        )
    }

    #[cfg(test)]
    #[test]
    fn exact_windows_source_handle_blocks_writes_and_deletes() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("disposable.vhdx");
        fs::write(&path, b"vhdxfilefixture")?;
        let holder = lock_source(&path)?;
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        assert!(fs::remove_file(&path).is_err());
        assert_eq!(fs::read(&path)?, b"vhdxfilefixture");
        drop(holder);
        let writer = OpenOptions::new().write(true).open(&path)?;
        assert!(lock_source(&path).is_err());
        drop(writer);
        assert!(lock_source(&path).is_ok());
        Ok(())
    }

    pub async fn execute(command: DistroCommand) -> io::Result<Value> {
        let system = system_dir()?;
        match command {
            DistroCommand::List => {
                Ok(json!({"kind":"distro-list","distributions":read_inventory(&system).await?}))
            }
            DistroCommand::Detail(name) => {
                let rows = read_inventory(&system).await?;
                let entry = exact(&rows, &name)?;
                let vhdx_bytes = (entry.version == 2)
                    .then(|| super::super::wsl::registered_disk_size(&entry.name).ok())
                    .flatten();
                Ok(json!({"kind":"distro-detail","distro":entry,"vhdx_bytes":vhdx_bytes}))
            }
            DistroCommand::SetDefault(name) => set_default(&system, &name).await,
            DistroCommand::Export(spec) => export(&system, spec).await,
            DistroCommand::Import(spec) => import(&system, spec).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn inventory_pauses_on_concurrent_or_ambiguous_results() -> io::Result<()> {
        assert_eq!(LIST_QUIET, ["--list", "--all", "--quiet"]);
        assert_eq!(LIST_VERBOSE, ["--list", "--verbose"]);
        let names = parse_quiet("Arch  实验\r\nUbuntu Pro\r\n")?;
        let rows = parse_verbose(
            "  NAME      STATE       VERSION\r\n* Arch  实验   Running     2\r\n  Ubuntu Pro   Exporting   1\r\n",
            &names,
        )?;
        assert_eq!(exact(&rows, "Arch  实验")?.version, 2);
        assert!(exact(&rows, "Arch  实验")?.is_default);
        assert_eq!(exact(&rows, "Ubuntu Pro")?.state, "Exporting");
        assert!(exact(&rows, "Arch 实验").is_err());
        assert!(new_name(&rows, "ubuntu pro").is_err());
        assert!(new_name(&rows, "Fresh Arch").is_ok());
        assert!(parse_verbose("  NAME STATE VERSION\n  Ubuntu Pro Running 2\n", &names).is_err());
        assert!(parse_quiet("Arch\r\nArch\r\n").is_err());
        Ok(())
    }

    #[test]
    fn startup_policy_uses_exact_cli_execution_generation_and_rejects_unverified() -> io::Result<()>
    {
        let names = parse_quiet("Pilot 零号\r\nPilot Lab\r\n")?;
        let both = "  名称  状态  版本\r\n* Pilot 零号    未运行      1\r\n  Pilot Lab   Not Running   2\r\n";
        assert_eq!(execution_generation(both, &names, "Pilot 零号")?, 1);
        assert_eq!(execution_generation(both, &names, "Pilot Lab")?, 2);
        assert!(execution_generation(both, &names, "pilot lab").is_err());
        for invalid in [
            "",
            "  名称  状态  版本\n* Pilot 零号    未运行      1\n",
            "  名称  状态  版本\n* Pilot 零号    未运行      1\n  Pilot Lab   未运行   3\n",
            "  名称  状态  版本\n* Pilot 零号    未运行      1\n  Pilot Lab   未运行   ?\n",
            "  名称  状态  版本\n* Pilot 零号    未运行      1\n  Pilot Lab   未运行   1\n  Pilot Lab   未运行   2\n",
        ] {
            assert!(execution_generation(invalid, &names, "Pilot Lab").is_err());
        }
        Ok(())
    }

    #[test]
    fn localized_state_text_is_preserved_not_interpreted() -> io::Result<()> {
        let names = parse_quiet("Arch  实验\nUbuntu Pro\n")?;
        let rows = parse_verbose(
            "  名称       状态       版本\n* Arch  实验    正在运行     2\n  Ubuntu Pro    Not Running      1\n",
            &names,
        )?;
        assert_eq!(exact(&rows, "Arch  实验")?.state, "正在运行");
        assert_eq!(exact(&rows, "Ubuntu Pro")?.state, "Not Running");
        let ambiguous = parse_quiet("Arch\nArch  实验\n")?;
        assert!(parse_verbose(
            "  NAME   STATE       VERSION\n* Arch        Stopped     2\n  Arch  实验    Running      2\n",
            &ambiguous,
        ).is_err());
        assert_eq!(LIST_READY, ["--list", "--quiet"]);
        assert_eq!(LIST_RUNNING, ["--list", "--running", "--quiet"]);
        assert!(confirmed_stopped("Arch  实验", &names, &["Arch  实验".into()]).is_err());
        assert!(confirmed_stopped("Arch  实验", &["Ubuntu Pro".into()], &[]).is_err());
        confirmed_stopped("Arch  实验", &names, &["Ubuntu Pro".into()])
    }

    #[test]
    fn shell_like_names_remain_one_argument() -> io::Result<()> {
        assert_eq!(
            default_args("Arch & Lab")?,
            ["--set-default", "Arch & Lab"].map(OsString::from)
        );
        for name in ["", "--terminate", " Arch", "Name\nLab", "\"Name"] {
            assert!(default_args(name).is_err());
        }
        Ok(())
    }

    #[test]
    fn only_guarded_vhdx_export_is_supported_and_raw_copy_is_exact() -> io::Result<()> {
        let mut spec = ExportSpec {
            name: "Arch 实验".into(),
            file: "my file.TAR.GZ".into(),
            vhd: false,
        };
        assert_eq!(
            export_format(&spec).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        spec.vhd = true;
        assert!(export_format(&spec).is_err());
        spec.file = "my-vhdx.VHDX".into();
        export_format(&spec)?;
        let raw = b"vhdxfilefixture contents".as_slice();
        let mut dest = Vec::new();
        let mut input = raw;
        assert_eq!(copy_vhdx(&mut input, &mut dest)?, raw.len() as u64);
        assert_eq!(&dest, raw);
        let mut dest = Vec::new();
        assert!(copy_vhdx(&mut &b"invalid!!!"[..], &mut dest).is_err());
        assert!(dest.is_empty());
        Ok(())
    }

    #[test]
    fn import_is_always_new_and_vhd_requires_wsl2() -> io::Result<()> {
        let mut spec = ImportSpec {
            name: "New Arch".into(),
            install: r"C:\New Dir".into(),
            file: r"C:\Existing Images\Arch 数据.tar".into(),
            version: Some(1),
            vhd: false,
        };
        assert_eq!(
            import_args(&spec)?,
            [
                "--import",
                "New Arch",
                r"C:\New Dir",
                r"C:\Existing Images\Arch 数据.tar",
                "--version",
                "1"
            ]
            .map(OsString::from)
        );
        spec.file = "input.vhdx".into();
        spec.vhd = true;
        assert!(import_args(&spec).is_err());
        spec.version = None;
        assert_eq!(
            import_args(&spec)?,
            [
                "--import",
                "New Arch",
                r"C:\New Dir",
                "input.vhdx",
                "--vhd",
                "--version",
                "2"
            ]
            .map(OsString::from)
        );
        Ok(())
    }

    #[test]
    fn reserved_devices_and_alternate_streams_are_not_destinations() {
        for leaf in [
            "CON",
            "NUL.tar",
            "COM².tar",
            "install ",
            "install.",
            "..",
            "a:stream.tar",
            "a/b",
            "x*",
        ] {
            assert!(!safe_destination_leaf(leaf), "{leaf}");
        }
        assert!(safe_destination_leaf("实验 Archive & 1.tar.gz"));
    }

    #[test]
    fn archive_publish_does_not_clobber_and_cleanup_stays_scoped() -> io::Result<()> {
        let sandbox = tempfile::tempdir()?;
        let destination = sandbox.path().join("output.tar");
        missing(&destination)?;
        let stage = ExportStage::new(sandbox.path())?;
        assert_ne!(stage.file, destination);
        fs::write(&stage.file, b"new archive")?;
        // Simulate a file appearing between preflight and archive completion.
        fs::write(&destination, b"original bytes")?;
        assert_eq!(
            stage.publish(&destination).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&destination)?, b"original bytes");
        let stage_dir = stage.dir.clone();
        drop(stage);
        assert!(!stage_dir.exists());

        let other = sandbox.path().join("other.tar");
        let stage = ExportStage::new(sandbox.path())?;
        fs::write(&stage.file, b"")?;
        assert!(stage.publish(&other).is_err());
        assert!(!other.exists());
        fs::write(&stage.file, b"verified raw bytes")?;
        assert_eq!(stage.publish(&other)?, 18);
        assert_eq!(fs::read(&other)?, b"verified raw bytes");

        let stage = ExportStage::new(sandbox.path())?;
        fs::write(&stage.file, b"export bytes")?;
        let unexpected = stage.dir.join("unrelated");
        fs::write(&unexpected, b"preserved")?;
        let staging_file = stage.file.clone();
        drop(stage);
        assert!(!staging_file.exists());
        assert_eq!(fs::read(&unexpected)?, b"preserved");
        Ok(())
    }
}
