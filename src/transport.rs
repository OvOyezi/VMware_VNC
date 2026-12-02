use crate::config::Endpoint;
use anyhow::{Context, Result, ensure};
use futures_util::{Sink, Stream as FuturesStream};
use native_tls::{Certificate, TlsConnector};
use std::{
    io,
    path::Path,
    pin::Pin,
    task::{Context as Task, Poll, ready},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
};
use tokio_tungstenite::{
    WebSocketStream, client_async,
    tungstenite::{Bytes, Error as WsError, Message, client::IntoClientRequest},
};

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
pub type Socket = Box<dyn Stream>;

pub async fn open(endpoint: &Endpoint, ca: Option<&Path>) -> Result<Socket> {
    let tcp = TcpStream::connect((endpoint.host.as_str(), endpoint.port))
        .await
        .context("endpoint connection failed")?;
    tcp.set_nodelay(true)?;
    let stream: Socket = if matches!(endpoint.kind.as_str(), "tls" | "wss") {
        let mut builder = TlsConnector::builder();
        if let Some(path) = ca {
            for cert in Certificate::stack_from_pem(&tokio::fs::read(path).await?)? {
                builder.add_root_certificate(cert);
            }
        }
        let tls = tokio_native_tls::TlsConnector::from(builder.build()?);
        Box::new(
            tls.connect(&endpoint.host, tcp)
                .await
                .context("TLS peer validation or handshake failed")?,
        )
    } else {
        Box::new(tcp)
    };
    if !matches!(endpoint.kind.as_str(), "ws" | "wss") {
        return Ok(stream);
    }
    let mut request = endpoint
        .url
        .as_ref()
        .unwrap()
        .as_str()
        .into_client_request()
        .map_err(|_| anyhow::anyhow!("invalid WebSocket request"))?;
    request
        .headers_mut()
        .insert("Sec-WebSocket-Protocol", "binary".parse()?);
    let (ws, response) = client_async(request, stream)
        .await
        .map_err(|_| anyhow::anyhow!("WebSocket handshake failed"))?;
    if let Some(protocol) = response.headers().get("Sec-WebSocket-Protocol") {
        ensure!(protocol == "binary", "unsupported WebSocket subprotocol");
    }
    Ok(Box::new(WebSocketIo {
        ws,
        unread: Bytes::new(),
        read_state: ReadState::Open,
    }))
}

struct WebSocketIo {
    ws: WebSocketStream<Socket>,
    unread: Bytes,
    read_state: ReadState,
}

enum ReadState {
    Open,
    Closing,
    Eof,
}
fn ws_error(error: WsError) -> io::Error {
    match error {
        WsError::Io(error) => error,
        other => io::Error::new(io::ErrorKind::InvalidData, other),
    }
}

impl AsyncRead for WebSocketIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Task<'_>,
        dst: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if dst.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        while self.unread.is_empty() {
            match self.read_state {
                ReadState::Eof => return Poll::Ready(Ok(())),
                ReadState::Closing => {
                    ready!(Pin::new(&mut self.ws).poll_flush(cx)).map_err(ws_error)?;
                    self.read_state = ReadState::Eof;
                    return Poll::Ready(Ok(()));
                }
                ReadState::Open => {}
            }
            match ready!(Pin::new(&mut self.ws).poll_next(cx))
                .transpose()
                .map_err(ws_error)?
            {
                Some(Message::Binary(data)) => self.unread = data,
                Some(Message::Close(_)) => self.read_state = ReadState::Closing,
                None => self.read_state = ReadState::Eof,
                Some(Message::Text(_)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "text WebSocket frame",
                    )));
                }
                _ => {}
            }
        }
        let n = self.unread.len().min(dst.remaining());
        dst.put_slice(&self.unread.split_to(n));
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for WebSocketIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Task<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let mut ws = Pin::new(&mut self.ws);
        ready!(ws.as_mut().poll_ready(cx)).map_err(ws_error)?;
        let n = data.len().min(32 * 1024);
        ws.start_send(Message::Binary(Bytes::copy_from_slice(&data[..n])))
            .map_err(ws_error)?;
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Task<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.ws).poll_flush(cx).map_err(ws_error)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Task<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.ws).poll_close(cx).map_err(ws_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
    use tokio_tungstenite::tungstenite::protocol::Role;

    async fn pair() -> (WebSocketIo, WebSocketStream<DuplexStream>) {
        let (a, b) = duplex(128);
        let ws = WebSocketStream::from_raw_socket(Box::new(a) as Socket, Role::Client, None).await;
        let peer = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
        (
            WebSocketIo {
                ws,
                unread: Bytes::new(),
                read_state: ReadState::Open,
            },
            peer,
        )
    }

    #[tokio::test]
    async fn split_binary_reads_control_frames_and_peer_close_preserve_stream_semantics() {
        let (mut io, mut peer) = pair().await;
        let remote = async {
            peer.send(Message::Binary(Bytes::new())).await.unwrap();
            peer.send(Message::binary(vec![1, 2, 3, 4])).await.unwrap();
            peer.send(Message::Ping(Bytes::from_static(b"p")))
                .await
                .unwrap();
            peer.send(Message::binary(vec![5, 6])).await.unwrap();
            assert_eq!(
                peer.next().await.unwrap().unwrap(),
                Message::Pong(Bytes::from_static(b"p"))
            );
            peer.send(Message::Close(None)).await.unwrap();
            assert!(matches!(peer.next().await, Some(Ok(Message::Close(_)))));
        };
        let local = async {
            assert_eq!(io.read_u16().await.unwrap(), 0x0102);
            assert_eq!(io.read_u32().await.unwrap(), 0x03040506);
            assert_eq!(io.read(&mut [0; 1]).await.unwrap(), 0);
            assert_eq!(io.read(&mut [0; 1]).await.unwrap(), 0);
        };
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::join!(local, remote);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn websocket_backpressure_preserves_large_writes_and_drop_closes_the_transport() {
        let (mut io, mut peer) = pair().await;
        let payload: Vec<_> = (0..100_000).map(|i| (i % 251) as u8).collect();
        let local = async {
            io.write_all(&payload).await.unwrap();
            io.flush().await.unwrap();
            drop(io);
        };
        let remote = async {
            let mut received = Vec::new();
            while received.len() < payload.len() {
                let Message::Binary(data) = peer.next().await.unwrap().unwrap() else {
                    panic!("expected binary data")
                };
                received.extend(data);
            }
            assert_eq!(received, payload);
            assert!(matches!(peer.next().await, None | Some(Err(_))));
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(local, remote);
        })
        .await
        .unwrap();
    }
}
