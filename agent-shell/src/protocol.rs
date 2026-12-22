//! Supervisor wire protocol: shim <-> agent-shell parent over a unix socket.
//!
//! One immutable request (tier, argv, cwd, reason) is the single source of
//! truth: the parent derives the gate detail from it and spawns exactly
//! that argv. Framing is a 5-byte header (kind, u32 big-endian length)
//! followed by the payload. Data frames multiplex stdin/stdout/stderr.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const MAX_FRAME: usize = 1 << 20;
pub const MAX_REQUEST: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Native,
    Sudo,
    Sandbox,
}

impl Tier {
    pub fn label(self) -> &'static str {
        match self {
            Tier::Native => "native",
            Tier::Sudo => "sudo",
            Tier::Sandbox => "sandbox",
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "native" => Some(Tier::Native),
            "sudo" => Some(Tier::Sudo),
            "sandbox" => Some(Tier::Sandbox),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub tier: Tier,
    pub argv: Vec<String>,
    pub cwd: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    Request = 1,
    Data = 2,
    Eof = 3,
    Exit = 4,
    Error = 5,
}

impl FrameKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(FrameKind::Request),
            2 => Some(FrameKind::Data),
            3 => Some(FrameKind::Eof),
            4 => Some(FrameKind::Exit),
            5 => Some(FrameKind::Error),
            _ => None,
        }
    }
}

pub const STREAM_STDIN: u8 = 0;
pub const STREAM_STDOUT: u8 = 1;
pub const STREAM_STDERR: u8 = 2;

pub fn data_payload(stream: u8, bytes: &[u8]) -> Vec<u8> {
    let mut p = Vec::with_capacity(bytes.len() + 1);
    p.push(stream);
    p.extend_from_slice(bytes);
    p
}

pub fn eof_payload(stream: u8) -> Vec<u8> {
    vec![stream]
}

pub fn exit_payload(code: i32) -> Vec<u8> {
    code.to_be_bytes().to_vec()
}

pub fn error_payload(code: u8, message: &str) -> Vec<u8> {
    let mut p = Vec::with_capacity(message.len() + 1);
    p.push(code);
    p.extend_from_slice(message.as_bytes());
    p
}

pub fn write_frame_sync<W: Write>(w: &mut W, kind: FrameKind, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut header = [0u8; 5];
    header[0] = kind as u8;
    header[1..].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    w.write_all(&header)?;
    w.write_all(payload)?;
    w.flush()
}

pub fn read_frame_sync<R: Read>(r: &mut R) -> io::Result<(FrameKind, Vec<u8>)> {
    let mut header = [0u8; 5];
    r.read_exact(&mut header)?;
    let kind = FrameKind::from_u8(header[0]).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unknown frame kind"))?;
    let len = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok((kind, payload))
}

pub mod async_io {
    use super::*;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

    pub async fn write_frame<W: AsyncWrite + Unpin>(
        w: &mut W,
        kind: FrameKind,
        payload: &[u8],
    ) -> io::Result<()> {
        if payload.len() > MAX_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
        }
        let mut header = [0u8; 5];
        header[0] = kind as u8;
        header[1..].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        w.write_all(&header).await?;
        w.write_all(payload).await?;
        w.flush().await
    }

    pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<(FrameKind, Vec<u8>)> {
        let mut header = [0u8; 5];
        r.read_exact(&mut header).await?;
        let kind = FrameKind::from_u8(header[0]).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unknown frame kind"))?;
        let len = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
        if len > MAX_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
        }
        let mut payload = vec![0u8; len];
        r.read_exact(&mut payload).await?;
        Ok((kind, payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip_sync() {
        let mut buf = Vec::new();
        write_frame_sync(&mut buf, FrameKind::Data, &data_payload(STREAM_STDOUT, b"hi")).unwrap();
        let mut cur = &buf[..];
        let (kind, payload) = read_frame_sync(&mut cur).unwrap();
        assert_eq!(kind, FrameKind::Data);
        assert_eq!(payload, data_payload(STREAM_STDOUT, b"hi"));
    }

    #[test]
    fn request_json_roundtrip() {
        let r = Request {
            tier: Tier::Sudo,
            argv: vec!["systemctl".into(), "restart".into(), "nginx".into()],
            cwd: "/home/u/proj".into(),
            reason: "restart".into(),
        };
        let bytes = serde_json::to_vec(&r).unwrap();
        assert_eq!(serde_json::from_slice::<Request>(&bytes).unwrap().tier, Tier::Sudo);
    }

    #[test]
    fn oversize_frame_rejected() {
        let mut buf = Vec::new();
        let big = vec![0u8; MAX_FRAME + 1];
        assert!(write_frame_sync(&mut buf, FrameKind::Data, &big).is_err());
    }
}
