// SPDX-License-Identifier: GPL-3.0-only

//! A release succeeds only for an observed process exit. Bounded forced cleanup
//! after an abnormal wait never silently changes that attempt's verdict.

use std::{future::Future, io, time::Duration};
use tokio::time::{self, error::Elapsed};

pub(super) async fn finish_wait<T>(
    waited: Result<io::Result<T>, Elapsed>,
    cleanup: impl Future<Output = io::Result<()>>,
) -> io::Result<()> {
    let first_error = match waited {
        Ok(Ok(_exit)) => return Ok(()),
        Ok(Err(error)) => error,
        Err(_) => io::Error::new(
            io::ErrorKind::TimedOut,
            "WSL keepalive did not exit after stdin closed",
        ),
    };
    match time::timeout(Duration::from_secs(3), cleanup).await {
        Ok(Ok(())) => Err(first_error),
        Ok(Err(cleanup_error)) => Err(io::Error::new(
            first_error.kind(),
            format!("{first_error}; forced keepalive cleanup failed: {cleanup_error}"),
        )),
        Err(_) => Err(io::Error::new(
            first_error.kind(),
            format!("{first_error}; forced keepalive cleanup timed out"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::{pending, ready};

    #[tokio::test]
    async fn already_exited_process_does_not_run_forced_cleanup() -> io::Result<()> {
        finish_wait(Ok(Ok(())), async {
            panic!("must not force cleanup of an observed exit")
        })
        .await
    }

    #[tokio::test(start_paused = true)]
    async fn foreground_wait_io_error_is_not_success_even_after_cleanup() {
        let error = finish_wait(
            Ok(Err::<(), _>(io::Error::from_raw_os_error(6))),
            ready(Ok(())),
        )
        .await
        .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(6));
    }

    #[tokio::test(start_paused = true)]
    async fn timeout_cannot_be_promoted_to_a_successful_release() {
        let timed = time::timeout(Duration::from_secs(3), pending::<io::Result<()>>()).await;
        let error = finish_wait(timed, ready(Ok(()))).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_or_stalled_forced_cleanup_is_bounded_and_visible() {
        let original = || Ok(Err::<(), _>(io::Error::other("wait error")));
        let error = finish_wait(original(), ready(Err(io::Error::other("kill error"))))
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("forced keepalive cleanup failed: kill error")
        );
        let error = finish_wait(original(), pending()).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("forced keepalive cleanup timed out")
        );
    }
}
