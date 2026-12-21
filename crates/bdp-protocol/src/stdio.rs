//! One prior-knowledge HTTP/2 connection per child. Never dial the logical authority.
use bdp_primitives::BdpError;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http2;
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::sync::{Arc, Mutex};
use std::{process::Stdio, time::Duration};
use tokio::io::AsyncRead;
use tokio::process::Command;

// Keep stdout open while the peer writes its final HTTP/2 frames after stdin EOF.
// Hyper owns the reader and can drop it together with its writer. The supervisor
// holds a second reference until the child exits. Only Hyper ever polls it.
struct ReplyPipe<R>(Arc<Mutex<R>>);

impl<R: AsyncRead + Unpin> AsyncRead for ReplyPipe<R> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut *self.0.lock().unwrap()).poll_read(cx, buf)
    }
}

/// Logical authority for self-links on the private connection.
pub const STDIO_BASE: &str = "http://stdio.invalid";

pub(crate) struct Session {
    sender: http2::SendRequest<Full<Bytes>>,
    // Closing this signal also stops a stuck driver on cancellation or failed discovery.
    shutdown: tokio::sync::oneshot::Sender<()>,
    driver: tokio::task::JoinHandle<Result<(), BdpError>>,
}

fn failure(e: impl std::fmt::Display) -> BdpError {
    BdpError::Backend(format!("child HTTP/2: {e}"))
}

impl Session {
    pub async fn spawn(mut command: Command) -> Result<Self, BdpError> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(failure)?;
        let reader = child.stdout.take().unwrap();
        let writer = child.stdin.take().unwrap();
        Self::start(child, reader, writer).await
    }

    #[cfg(unix)]
    pub async fn spawn_usp(command: Command) -> Result<Self, BdpError> {
        let (child, stream) = crate::usp::launch(command).map_err(failure)?;
        let (reader, writer) = stream.into_split();
        Self::start(child, reader, writer).await
    }

    async fn start<R, W>(
        mut child: tokio::process::Child,
        reader: R,
        writer: W,
    ) -> Result<Self, BdpError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let replies = Arc::new(Mutex::new(reader));
        let pipes = tokio::io::join(ReplyPipe(replies.clone()), writer);
        let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(pipes))
            .await
            .map_err(failure)?;
        let (shutdown, stop) = tokio::sync::oneshot::channel();
        let driver = tokio::spawn(async move {
            let _hold_stdout = replies;
            tokio::select! {
                _ = connection => {},
                _ = stop => {},
            }
            // Dropping the connection closes the write half. Give the peer time to exit on EOF.
            match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
                Ok(Ok(status)) if status.success() => Ok(()),
                Ok(Ok(status)) => Err(failure(format!("provider exited with {status}"))),
                Ok(Err(error)) => Err(failure(error)),
                Err(_) => {
                    child.kill().await.map_err(failure)?;
                    Err(failure("provider failed to exit after EOF"))
                }
            }
        });
        Ok(Self {
            sender,
            shutdown,
            driver,
        })
    }

    pub async fn close(self) -> Result<(), BdpError> {
        drop(self.sender);
        let _ = self.shutdown.send(());
        self.driver.await.map_err(failure)?
    }

    pub async fn send(
        &self,
        request: hyper::Request<Vec<u8>>,
    ) -> Result<reqwest::Response, BdpError> {
        let mut sender = self.sender.clone();
        sender.ready().await.map_err(failure)?;
        let response = sender
            .send_request(request.map(|b| Full::new(Bytes::from(b))))
            .await
            .map_err(failure)?;
        let (parts, body) = response.into_parts();
        let data = body.collect().await.map_err(failure)?.to_bytes();
        Ok(hyper::Response::from_parts(parts, data).into())
    }
}
