use crate::config::Endpoint;
use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use native_tls::{Certificate, TlsConnector};
use std::path::Path;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
};
use tokio_tungstenite::{
    client_async,
    tungstenite::{Message, client::IntoClientRequest},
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
            for cert in Certificate::stack_from_pem(&std::fs::read(path)?)? {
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
    let (mut writer, mut reader) = ws.split();
    let (socket, bridge) = tokio::io::duplex(128 * 1024);
    let (mut from_app, mut to_app) = tokio::io::split(bridge);
    tokio::spawn(async move {
        let up = async {
            let mut buf = vec![0; 32768];
            loop {
                let n = from_app.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                writer
                    .send(Message::Binary(buf[..n].to_vec().into()))
                    .await?;
            }
            writer.close().await?;
            Ok::<_, anyhow::Error>(())
        };
        let down = async {
            while let Some(message) = reader.next().await {
                match message? {
                    Message::Binary(bytes) => to_app.write_all(&bytes).await?,
                    Message::Close(_) => break,
                    Message::Text(_) => anyhow::bail!("text WebSocket frame"),
                    _ => {}
                }
            }
            to_app.shutdown().await?;
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {_ = up=>{},_ = down=>{}}
    });
    Ok(Box::new(socket))
}
