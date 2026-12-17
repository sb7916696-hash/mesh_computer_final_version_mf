//! IPC module for desktop <-> daemon communication.
//!
//! Provides length-prefixed JSON framing over a Unix socket (Unix) or a TCP
//! localhost fallback (Windows), plus request/response types and async
//! client/server helpers.

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_FRAME_SIZE: usize = 16 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("connection closed")]
    ConnectionClosed,
    #[error("invalid frame")]
    InvalidFrame,
}

pub async fn write_frame<W, T>(w: &mut W, value: &T) -> Result<(), IpcError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_FRAME_SIZE {
        return Err(IpcError::InvalidFrame);
    }
    let len = bytes.len() as u32;
    w.write_all(&len.to_be_bytes()).await?;
    w.write_all(&bytes).await?;
    w.flush().await?;
    Ok(())
}

pub async fn read_frame<R, T>(r: &mut R) -> Result<T, IpcError>
where
    R: AsyncRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut header = [0u8; 4];
    match r.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(IpcError::ConnectionClosed)
        }
        Err(e) => return Err(IpcError::Io(e)),
    }
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_FRAME_SIZE {
        return Err(IpcError::InvalidFrame);
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    let v = serde_json::from_slice(&buf)?;
    Ok(v)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    GetStatus,
    ListPeers,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcResponse {
    Pong,
    Status {
        daemon_id: String,
        version: String,
    },
    Peers {
        count: usize,
    },
    Ok,
    Error {
        message: String,
    },
}

// ---- Client ----

pub struct IpcClient {
    #[cfg(unix)]
    stream: tokio::net::UnixStream,
    #[cfg(windows)]
    stream: tokio::net::TcpStream,
}

impl IpcClient {
    pub async fn connect(path: &str) -> Result<Self, IpcError> {
        #[cfg(unix)]
        {
            let stream = tokio::net::UnixStream::connect(path).await?;
            Ok(Self { stream })
        }
        #[cfg(windows)]
        {
            let addr = if path.contains(':') {
                path.to_string()
            } else {
                "127.0.0.1:7878".to_string()
            };
            let stream = tokio::net::TcpStream::connect(addr).await?;
            Ok(Self { stream })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(IpcError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "unsupported platform",
            )))
        }
    }

    pub async fn send(&mut self, req: &IpcRequest) -> Result<IpcResponse, IpcError> {
        write_frame(&mut self.stream, req).await?;
        read_frame(&mut self.stream).await
    }
}

// ---- Server ----

pub struct IpcServer {
    #[cfg(unix)]
    listener: tokio::net::UnixListener,
    #[cfg(windows)]
    listener: tokio::net::TcpListener,
}

impl IpcServer {
    pub async fn bind(path: &str) -> Result<Self, IpcError> {
        tracing::debug!(path = %path, "binding ipc server");
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(path);
            let listener = tokio::net::UnixListener::bind(path)?;
            Ok(Self { listener })
        }
        #[cfg(windows)]
        {
            let addr = if path.contains(':') {
                path.to_string()
            } else {
                "127.0.0.1:7878".to_string()
            };
            let listener = tokio::net::TcpListener::bind(addr).await?;
            Ok(Self { listener })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(IpcError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "unsupported platform",
            )))
        }
    }

    pub async fn accept(&self) -> Result<IpcConnection, IpcError> {
        #[cfg(unix)]
        {
            let (stream, _) = self.listener.accept().await?;
            Ok(IpcConnection { stream })
        }
        #[cfg(windows)]
        {
            let (stream, _) = self.listener.accept().await?;
            Ok(IpcConnection { stream })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(IpcError::Io(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "unsupported platform",
            )))
        }
    }
}

pub struct IpcConnection {
    #[cfg(unix)]
    stream: tokio::net::UnixStream,
    #[cfg(windows)]
    stream: tokio::net::TcpStream,
}

impl IpcConnection {
    pub async fn recv_request(&mut self) -> Result<IpcRequest, IpcError> {
        read_frame(&mut self.stream).await
    }
    pub async fn send_response(&mut self, resp: &IpcResponse) -> Result<(), IpcError> {
        write_frame(&mut self.stream, resp).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[tokio::test]
    async fn framing_request_roundtrip() {
        let (mut a, mut b) = duplex(4096);
        let req = IpcRequest::Ping;
        write_frame(&mut a, &req).await.unwrap();
        let got: IpcRequest = read_frame(&mut b).await.unwrap();
        assert_eq!(got, IpcRequest::Ping);
    }

    #[tokio::test]
    async fn framing_response_roundtrip() {
        let (mut a, mut b) = duplex(4096);
        let resp = IpcResponse::Status {
            daemon_id: "d".into(),
            version: "1".into(),
        };
        write_frame(&mut a, &resp).await.unwrap();
        let got: IpcResponse = read_frame(&mut b).await.unwrap();
        assert_eq!(
            got,
            IpcResponse::Status {
                daemon_id: "d".into(),
                version: "1".into()
            }
        );
    }

    #[tokio::test]
    async fn connection_closed() {
        let (_w, mut r) = duplex(4096);
        drop(_w);
        let res: Result<IpcRequest, _> = read_frame(&mut r).await;
        assert!(matches!(res, Err(IpcError::ConnectionClosed)));
    }

    #[tokio::test]
    async fn oversized_frame_rejected() {
        let (mut a, mut b) = duplex(4096);
        // write a header claiming huge size
        a.write_all(&( (MAX_FRAME_SIZE + 1) as u32).to_be_bytes())
            .await
            .unwrap();
        let res: Result<IpcRequest, _> = read_frame(&mut b).await;
        assert!(matches!(res, Err(IpcError::InvalidFrame)));
    }
}
