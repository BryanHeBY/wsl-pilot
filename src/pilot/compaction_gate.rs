// SPDX-License-Identifier: GPL-3.0-only

use std::{future::Future, io};

fn require_wsl2(generation: u32) -> io::Result<()> {
    match generation {
        2 => Ok(()),
        1 => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "disk compaction requires WSL 2",
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported WSL execution generation",
        )),
    }
}

/// Validate the exact registered runtime before disk lookup and again before
/// handing the path to the provider. The provider retains the final veto
/// if an external operation races the last successful check.
pub(super) async fn guarded<Disk, Gen, Stop, Compact>(
    mut generation: impl FnMut() -> Gen,
    mut stopped: impl FnMut() -> Stop,
    backing_disk: impl FnOnce() -> io::Result<Disk>,
    compact: impl FnOnce(Disk) -> Compact,
) -> io::Result<()>
where
    Gen: Future<Output = io::Result<u32>>,
    Stop: Future<Output = io::Result<()>>,
    Compact: Future<Output = io::Result<()>>,
{
    require_wsl2(generation().await?)?;
    stopped().await?;
    let disk = backing_disk()?;
    require_wsl2(generation().await?)?;
    stopped().await?;
    compact(disk).await
}

#[cfg(test)]
mod tests {
    use super::super::distro_cli::execution_generation;
    use super::*;
    use std::{cell::RefCell, collections::VecDeque, future::ready};

    fn failed<T>(kind: io::ErrorKind) -> io::Result<T> {
        Err(io::Error::new(kind, "synthetic failure"))
    }

    async fn fixture(
        generations: Vec<io::Result<u32>>,
        stop_results: Vec<io::Result<()>>,
        disk: io::Result<&'static str>,
        backend: io::Result<()>,
    ) -> (io::Result<()>, Vec<&'static str>) {
        let calls = RefCell::new(Vec::new());
        let mut generations = VecDeque::from(generations);
        let mut stop_results = VecDeque::from(stop_results);
        let result = guarded(
            || {
                calls.borrow_mut().push("generation");
                ready(generations.pop_front().expect("unplanned generation probe"))
            },
            || {
                calls.borrow_mut().push("stopped");
                ready(stop_results.pop_front().expect("unplanned stopped probe"))
            },
            || {
                calls.borrow_mut().push("path");
                disk
            },
            |path| {
                assert_eq!(path, "synthetic backing disk");
                calls.borrow_mut().push("provider");
                ready(backend)
            },
        )
        .await;
        (result, calls.into_inner())
    }

    #[tokio::test]
    async fn wsl1_unknown_ambiguous_and_unreadable_never_resolve_disk() {
        use io::ErrorKind::*;
        let names = vec!["Pilot Test".to_owned(), "Other".to_owned()];
        let valid = "  名称  状态  版本\n* Pilot Test   未运行   1\n  Other   未运行   2\n";
        let duplicate =
            "  名称  状态  版本\n* Pilot Test   未运行   2\n  Pilot Test   未运行   1\n";
        for (result, want) in [
            (
                execution_generation(valid, &names, "Pilot Test"),
                Unsupported,
            ),
            (execution_generation(valid, &names, "Pilot"), NotFound),
            (
                execution_generation(duplicate, &names, "Pilot Test"),
                InvalidData,
            ),
            (Ok(3), InvalidData),
            (failed(TimedOut), TimedOut),
            (failed(PermissionDenied), PermissionDenied),
        ] {
            let (err, calls) = fixture(vec![result], vec![], failed(NotFound), failed(Other)).await;
            assert_eq!(err.unwrap_err().kind(), want);
            assert_eq!(calls, ["generation"]);
        }
    }

    #[tokio::test]
    async fn wsl2_stopped_twice_passes_exact_path_to_provider() {
        let (result, calls) = fixture(
            vec![Ok(2), Ok(2)],
            vec![Ok(()), Ok(())],
            Ok("synthetic backing disk"),
            Ok(()),
        )
        .await;
        result.unwrap();
        assert_eq!(
            calls,
            [
                "generation",
                "stopped",
                "path",
                "generation",
                "stopped",
                "provider"
            ]
        );
    }

    #[tokio::test]
    async fn running_or_unknown_on_first_stop_never_resolves_disk() {
        use io::ErrorKind::*;
        for kind in [WouldBlock, TimedOut] {
            let (result, calls) =
                fixture(vec![Ok(2)], vec![failed(kind)], failed(NotFound), Ok(())).await;
            assert_eq!(result.unwrap_err().kind(), kind);
            assert_eq!(calls, ["generation", "stopped"]);
        }
    }

    #[tokio::test]
    async fn missing_backing_disk_does_not_open() {
        use io::ErrorKind::*;
        let (result, calls) = fixture(vec![Ok(2)], vec![Ok(())], failed(NotFound), Ok(())).await;
        assert_eq!(result.unwrap_err().kind(), NotFound);
        assert_eq!(calls, ["generation", "stopped", "path"]);
    }

    #[tokio::test]
    async fn external_conversion_or_late_start_never_opens_resolved_disk() {
        use io::ErrorKind::*;
        for (generation, kind) in [(Ok(1), Unsupported), (failed(InvalidData), InvalidData)] {
            let (result, calls) = fixture(
                vec![Ok(2), generation],
                vec![Ok(())],
                Ok("synthetic backing disk"),
                Ok(()),
            )
            .await;
            assert_eq!(result.unwrap_err().kind(), kind);
            assert_eq!(calls, ["generation", "stopped", "path", "generation"]);
        }
        for kind in [WouldBlock, TimedOut] {
            let (result, calls) = fixture(
                vec![Ok(2), Ok(2)],
                vec![Ok(()), failed(kind)],
                Ok("synthetic backing disk"),
                Ok(()),
            )
            .await;
            assert_eq!(result.unwrap_err().kind(), kind);
            assert_eq!(
                calls,
                ["generation", "stopped", "path", "generation", "stopped"]
            );
        }
    }

    #[tokio::test]
    async fn native_provider_retains_final_veto() {
        use io::ErrorKind::*;
        let (result, calls) = fixture(
            vec![Ok(2), Ok(2)],
            vec![Ok(()), Ok(())],
            Ok("synthetic backing disk"),
            failed(WouldBlock),
        )
        .await;
        assert_eq!(result.unwrap_err().kind(), WouldBlock);
        assert_eq!(calls.last(), Some(&"provider"));
    }
}
