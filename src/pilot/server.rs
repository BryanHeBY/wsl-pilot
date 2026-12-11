// SPDX-License-Identifier: GPL-3.0-only

use std::{collections::HashMap, io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    sync::RwLock,
    time::timeout,
};

use super::{
    actor::Client,
    protocol::{self, Body, Operation, Request, Response},
};

const IO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Registry {
    pub(super) distributions: RwLock<HashMap<String, Client>>,
    lifecycle: RwLock<()>,
}

impl Registry {
    pub async fn handle(&self, mut stream: impl AsyncRead + AsyncWrite + Unpin) -> io::Result<()> {
        let req = match timeout(IO_TIMEOUT, protocol::read::<Request>(&mut stream)).await {
            Ok(Ok(req)) => req,
            Ok(Err(error)) if error.kind() == io::ErrorKind::InvalidData => {
                return send(&mut stream, failure("bad-request", "invalid request frame")).await;
            }
            Ok(Err(error)) => return Err(error),
            Err(error) => return Err(io::Error::new(io::ErrorKind::TimedOut, error)),
        };
        if let Err(error) = req.validate() {
            return send(&mut stream, failure("bad-request", &error.to_string())).await;
        }
        if req.operation == Operation::Shutdown {
            #[cfg(windows)]
            let body = match self
                .shutdown_with(super::distro_cli::native_shutdown())
                .await
            {
                Ok(()) => Body::Shutdown,
                Err(error) => failure("cannot-shutdown", &error.to_string()),
            };
            #[cfg(not(windows))]
            let body = failure("cannot-shutdown", "WSL shutdown requires Windows");
            return send(&mut stream, body).await;
        }

        let _lifecycle = match req.operation {
            Operation::Watch | Operation::Snapshot => None,
            _ => Some(self.lifecycle.read().await),
        };
        let actor = self.distributions.read().await.get(&req.distro).cloned();
        let Some(actor) = actor else {
            return send(
                &mut stream,
                failure("unknown-distribution", "distribution is not registered"),
            )
            .await;
        };

        let mut states = actor.subscribe();
        if req.operation == Operation::Watch {
            drop(actor);
            loop {
                let status = *states.borrow_and_update();
                send(&mut stream, Body::State { status }).await?;
                tokio::select! {
                    change = states.changed() => {
                        if change.is_err() { return Ok(()); }
                    }
                    _ = stream.read_u8() => return Ok(()),
                }
            }
        }

        let result = if matches!(req.operation, Operation::Status | Operation::Snapshot) {
            let idle = states.borrow().operation == protocol::Activity::Idle;
            if req.operation == Operation::Status && idle {
                actor.apply(Operation::Status).await?;
            }
            let status = *states.borrow();
            Body::State { status }
        } else {
            match actor.apply(req.operation).await {
                Ok(keepalive_enabled_by_login) => {
                    let status = *states.borrow();
                    Body::Accepted {
                        status,
                        keepalive_enabled_by_login,
                    }
                }
                Err(error) => failure("cannot-apply", &error.to_string()),
            }
        };
        send(&mut stream, result).await
    }

    #[cfg(any(windows, test))]
    pub(super) async fn shutdown_with(
        &self,
        native: impl std::future::Future<Output = io::Result<()>>,
    ) -> io::Result<()> {
        use protocol::{Activity, Actual};
        use tokio::task::JoinSet;

        let _lifecycle = self.lifecycle.write().await;
        let actors = self.distributions.read().await;
        for (name, actor) in &*actors {
            if actor.subscribe().borrow().operation == Activity::Compacting {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("{name} is being compacted"),
                ));
            }
        }
        let mut stops = JoinSet::new();
        for (name, actor) in &*actors {
            let name = name.clone();
            let actor = actor.clone();
            stops.spawn(async move {
                actor.apply(Operation::Stop).await?;
                if actor.subscribe().borrow().actual == Actual::Stopped {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "Windows did not confirm {name} stopped"
                    )))
                }
            });
        }
        let mut stopped = Ok(());
        while let Some(result) = stops.join_next().await {
            if stopped.is_ok() {
                stopped = result.map_err(io::Error::other).and_then(|result| result);
            }
        }
        stopped?;
        native.await
    }
}

fn failure(code: &str, message: &str) -> Body {
    Body::Error {
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

async fn send(stream: &mut (impl AsyncWrite + Unpin), body: Body) -> io::Result<()> {
    let reply = Response {
        version: protocol::VERSION,
        body,
    };
    timeout(IO_TIMEOUT, protocol::write(stream, &reply))
        .await
        .map_err(|error| io::Error::new(io::ErrorKind::TimedOut, error))?
}
