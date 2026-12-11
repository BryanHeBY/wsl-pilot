// SPDX-License-Identifier: GPL-3.0-only

use std::{
    io,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    time::Duration,
};

use tokio::{net::windows::named_pipe::NamedPipeClient, time};
use windows::{
    Win32::System::RemoteDesktop::{
        WTS_CURRENT_SESSION, WTSFreeMemory, WTSINFOW, WTSQuerySessionInformationW, WTSSessionInfo,
    },
    core::PWSTR,
};

use super::{
    daemon, login_task,
    pipe::Endpoint,
    protocol::{self, Body, Operation, Request, Response, Status},
    wsl,
};

const PIPE_BUSY: i32 = 231;
pub const BACKGROUND_ARGUMENT: &str = "/pilot-background";

async fn connect(endpoint: &Endpoint, wait_for_start: bool) -> io::Result<NamedPipeClient> {
    let deadline = time::Instant::now() + Duration::from_secs(10);
    loop {
        match endpoint.connect() {
            Ok(pipe) => return Ok(pipe),
            Err(error)
                if time::Instant::now() < deadline
                    && (error.raw_os_error() == Some(PIPE_BUSY)
                        || (wait_for_start && error.kind() == io::ErrorKind::NotFound)) => {}
            Err(error) => return Err(error),
        }
        time::sleep(Duration::from_millis(100)).await;
    }
}

pub async fn ensure_background() -> io::Result<()> {
    let endpoint = Endpoint::current_user()?;
    match connect(&endpoint, false).await {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let gui = login_task::gui_executable(&std::env::current_exe()?);
    Command::new(gui)
        .arg(BACKGROUND_ARGUMENT)
        .creation_flags(0x0800_0000)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    connect(&endpoint, true).await.map(|_| ())
}

pub async fn open(request: &Request) -> io::Result<NamedPipeClient> {
    request.validate()?;
    let endpoint = Endpoint::current_user()?;
    let mut pipe = connect(&endpoint, false).await?;
    time::timeout(Duration::from_secs(5), protocol::write(&mut pipe, request))
        .await
        .map_err(io::Error::other)??;
    Ok(pipe)
}

pub async fn reply(pipe: &mut NamedPipeClient, operation: Operation) -> io::Result<Response> {
    let read = protocol::read(pipe);
    let response: Response = if operation == Operation::Compact {
        read.await?
    } else {
        let limit = match operation {
            Operation::Restart | Operation::Shutdown => 120,
            Operation::Start | Operation::Logon { .. } => 75,
            _ => 45,
        };
        time::timeout(Duration::from_secs(limit), read)
            .await
            .map_err(io::Error::other)??
    };
    if response.version != protocol::VERSION {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "incompatible WSL Pilot background process",
        ));
    }
    Ok(response)
}

pub async fn request(distro: &str, operation: Operation) -> io::Result<Response> {
    let request = Request {
        version: protocol::VERSION,
        distro: distro.to_owned(),
        operation,
    };
    request.validate()?;
    if !matches!(
        operation,
        Operation::Status | Operation::Snapshot | Operation::Watch
    ) {
        ensure_background().await?;
    }
    let mut pipe = match open(&request).await {
        Ok(pipe) => pipe,
        Err(error)
            if matches!(operation, Operation::Status | Operation::Snapshot)
                && error.kind() == io::ErrorKind::NotFound =>
        {
            return offline(distro).await;
        }
        Err(error) => return Err(error),
    };
    reply(&mut pipe, operation).await
}

async fn offline(distro: &str) -> io::Result<Response> {
    if !wsl::registered_names()
        .await?
        .iter()
        .any(|name| name == distro)
    {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "distribution is not registered",
        ));
    }
    let status = Status::offline(
        wsl::Native::status(distro).await,
        daemon::saved(distro)?.preferences,
    );
    Ok(Response {
        version: protocol::VERSION,
        body: Body::State { status },
    })
}

pub fn status(response: Response) -> io::Result<(Status, bool)> {
    match response.body {
        Body::State { status } => Ok((status, false)),
        Body::Accepted {
            status,
            keepalive_enabled_by_login,
        } => Ok((status, keepalive_enabled_by_login)),
        Body::Error { code, message } => Err(io::Error::other(format!("{code}: {message}"))),
        Body::Shutdown => Err(io::Error::other("expected distribution state")),
    }
}

pub async fn shutdown() -> io::Result<()> {
    let request = Request {
        version: protocol::VERSION,
        distro: String::new(),
        operation: Operation::Shutdown,
    };
    let mut pipe = match open(&request).await {
        Ok(pipe) => pipe,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return super::distro_cli::native_shutdown().await;
        }
        Err(error) => return Err(error),
    };
    match reply(&mut pipe, request.operation).await?.body {
        Body::Shutdown => Ok(()),
        Body::Error { code, message } => Err(io::Error::other(format!("{code}: {message}"))),
        _ => Err(io::Error::other("expected WSL shutdown response")),
    }
}

pub async fn notify_logon(legacy: bool) -> io::Result<()> {
    use super::controller::Login;
    let source = if legacy { Login::Legacy } else { Login::Pilot };
    let endpoint = Endpoint::current_user()?;
    let session = logon_time()?;
    let mut error = Ok(());
    for distro in wsl::registered_names().await? {
        let saved = match daemon::saved(&distro) {
            Ok(saved) => saved,
            Err(cause) => {
                error = Err(cause);
                continue;
            }
        };
        if !saved.preferences.starts_at_login(source) || saved.last_login == Some(session) {
            continue;
        }
        if legacy {
            ensure_background().await?;
        }
        let operation = Operation::Logon { session, legacy };
        let mut pipe = connect(&endpoint, true).await?;
        let request = Request {
            version: protocol::VERSION,
            distro,
            operation,
        };
        protocol::write(&mut pipe, &request).await?;
        if let Err(cause) = status(reply(&mut pipe, operation).await?) {
            error = Err(cause);
        }
    }
    error
}

fn logon_time() -> io::Result<i64> {
    let mut result = PWSTR::null();
    let mut bytes = 0;
    // SAFETY: Windows allocates the result for the caller; both outputs are writable.
    unsafe {
        WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTSSessionInfo,
            &mut result,
            &mut bytes,
        )
    }
    .map_err(io::Error::other)?;
    // SAFETY: the returned buffer is valid for bytes and is released exactly once.
    let logon = unsafe {
        let logon = if !result.is_null() && bytes as usize >= std::mem::size_of::<WTSINFOW>() {
            result.0.cast::<WTSINFOW>().read_unaligned().LogonTime
        } else {
            0
        };
        WTSFreeMemory(result.0.cast());
        logon
    };
    if logon > 0 {
        Ok(logon)
    } else {
        Err(io::Error::other("Windows logon time is unavailable"))
    }
}
