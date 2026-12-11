// SPDX-License-Identifier: GPL-3.0-only

//! Versioned local IPC messages shared by the daemon and both front ends.
//! No operating-system operations are performed by the decoder.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const VERSION: u16 = 2;
const MAX_FRAME: usize = 64 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u16,
    pub distro: String,
    pub operation: Operation,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    Status,
    Snapshot,
    Watch,
    Start,
    Stop,
    Restart,
    Keepalive(bool),
    LoginStartup(bool),
    Compact,
    Shutdown,
    Logon { session: i64, legacy: bool },
}

impl Request {
    pub fn validate(&self) -> io::Result<()> {
        if self.version != VERSION {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "unsupported WSL Pilot IPC version",
            ));
        }
        if self.operation == Operation::Shutdown && self.distro.is_empty() {
            return Ok(());
        }
        if self.distro.trim() != self.distro
            || self.distro.is_empty()
            || self.distro.contains(char::is_control)
            || self.distro.len() > 512
            || self.operation == Operation::Shutdown
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid distribution scope for operation",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Response {
    pub version: u16,
    #[serde(flatten)]
    pub body: Body,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Body {
    Shutdown,
    State {
        status: Status,
    },
    Accepted {
        status: Status,
        keepalive_enabled_by_login: bool,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Status {
    pub actual: Actual,
    pub keepalive_enabled: bool,
    pub keepalive: Keepalive,
    pub login_startup: bool,
    pub background_running: bool,
    pub operation: Activity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_percent: Option<u8>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compact_failed: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Actual {
    Running,
    Stopped,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Keepalive {
    Disabled,
    Waiting,
    Starting,
    Running,
    Retrying,
    BackgroundNotRunning,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Activity {
    Idle,
    Starting,
    Stopping,
    Compacting,
}

impl Status {
    pub fn offline(actual: Actual, preferences: super::controller::Preferences) -> Self {
        Self {
            actual,
            keepalive_enabled: preferences.keepalive,
            keepalive: Keepalive::BackgroundNotRunning,
            login_startup: preferences.login != super::controller::Login::Off,
            background_running: false,
            operation: Activity::Idle,
            compact_percent: None,
            compact_failed: false,
        }
    }
}

/// A bounded length prefix followed by exactly one UTF-8 JSON document.
/// Check the length before allocating or waiting for payload bytes.
pub async fn read<T: DeserializeOwned>(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<T> {
    let length = reader.read_u32().await? as usize;
    if length == 0 || length > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid IPC frame length",
        ));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

pub async fn write<T: Serialize>(
    writer: &mut (impl AsyncWrite + Unpin),
    message: &T,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(message).map_err(io::Error::other)?;
    if bytes.is_empty() || bytes.len() > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid IPC frame length",
        ));
    }
    let length = u32::try_from(bytes.len()).map_err(io::Error::other)?;
    writer.write_u32(length).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_status_without_compaction_fields_remains_readable() -> io::Result<()> {
        let default = Status::offline(Actual::Stopped, Default::default());
        let encoded = serde_json::to_value(default)?;
        assert!(encoded.get("compact_percent").is_none());
        assert!(encoded.get("compact_failed").is_none());
        let decoded: Status = serde_json::from_value(encoded)?;
        assert_eq!(decoded, default);
        let encoded = serde_json::to_value(Status {
            compact_percent: Some(54),
            ..default
        })?;
        assert_eq!(
            encoded.get("compact_percent").and_then(|v| v.as_u64()),
            Some(54)
        );
        Ok(())
    }

    #[tokio::test]
    async fn framed_request_and_state_round_trip() -> io::Result<()> {
        let (mut client, mut daemon) = tokio::io::duplex(4096);
        let command = Request {
            version: VERSION,
            distro: "Arch".into(),
            operation: Operation::Stop,
        };
        write(&mut client, &command).await?;
        assert_eq!(read::<Request>(&mut daemon).await?, command);
        let reply = Response {
            version: VERSION,
            body: Body::Accepted {
                status: Status::offline(Actual::Unknown, Default::default()),
                keepalive_enabled_by_login: false,
            },
        };
        write(&mut daemon, &reply).await?;
        assert_eq!(read::<Response>(&mut client).await?, reply);
        Ok(())
    }

    #[test]
    fn restart_preserves_version_and_uses_an_explicit_wire_operation() -> io::Result<()> {
        let request = Request {
            version: VERSION,
            distro: "Arch Test".into(),
            operation: Operation::Restart,
        };
        let encoded = serde_json::to_value(&request).map_err(io::Error::other)?;
        assert_eq!(encoded["operation"], "restart");
        assert_eq!(encoded["version"], VERSION);
        assert_eq!(
            serde_json::from_value::<Request>(encoded).map_err(io::Error::other)?,
            request
        );
        Ok(())
    }

    #[tokio::test]
    async fn oversized_message_is_rejected_before_reading_a_payload() -> io::Result<()> {
        let (mut client, mut daemon) = tokio::io::duplex(8);
        client.write_u32(u32::MAX).await?;
        let error = read::<Request>(&mut daemon).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        Ok(())
    }

    #[test]
    fn unknown_version_and_control_characters_are_rejected() {
        let mut request = Request {
            version: VERSION + 1,
            distro: "Arch".into(),
            operation: Operation::Start,
        };
        assert_eq!(
            request.validate().unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        request.version = VERSION;
        request.distro = "Arch\0".into();
        assert_eq!(
            request.validate().unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
