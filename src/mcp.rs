use crate::service::Service;
use anyhow::Result;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt, model::*, service::RequestContext,
};
use serde_json::Value;
use std::sync::Arc;
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, ReadBuf};
struct Server(Arc<Service>);
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_instructions(concat!(
                "Use a distinct session_id for each desktop and its returned connection_id on each action. ",
                "View the screenshot or its image attachment before choosing coordinates. ",
                "Use native pixel coordinates and add the crop origin for regional images. ",
                "Verify the screen after input. A failed action may already have sent input."
            ))
            .with_server_info(Implementation::new("vmware-vnc", env!("CARGO_PKG_VERSION")))
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let items = self
            .0
            .tools
            .iter()
            .map(|(k, v)| Tool::new(k.clone(), v.description, v.input_schema()))
            .collect();
        Ok(ListToolsResult::with_all_items(items))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        if !self.0.tools.contains_key(request.name.as_ref()) {
            return Err(McpError::invalid_params("unknown tool", None));
        }
        let structured = context
            .protocol_version()
            .is_some_and(|v| v >= ProtocolVersion::V_2025_06_18);
        let runtime = self.0.clone();
        let task = tokio::spawn(async move {
            runtime
                .call(
                    &request.name,
                    Value::Object(request.arguments.unwrap_or_default()),
                    context.ct,
                )
                .await
        });
        let result =
            match task.await {
                Ok(Ok(reply)) => {
                    let mut items = vec![];
                    for block in reply.content() {
                        items.push(serde_json::from_value(block).map_err(|_| {
                            McpError::internal_error("invalid response block", None)
                        })?);
                    }
                    let mut result = CallToolResult::success(items);
                    if structured {
                        result.structured_content = Some(reply.data);
                    }
                    result
                }
                Ok(Err(e)) => CallToolResult::error(vec![ContentBlock::text(format!("{e:#}"))]),
                Err(_) => CallToolResult::error(vec![ContentBlock::text(
                    "operation stopped unexpectedly",
                )]),
            };
        Ok(result.into())
    }
}
struct HostInput<R> {
    reader: R,
    service: Arc<Service>,
}
impl<R: AsyncRead + Unpin> AsyncRead for HostInput<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let remaining = buf.remaining();
        let result = Pin::new(&mut self.reader).poll_read(cx, buf);
        match &result {
            Poll::Ready(Ok(())) if remaining != 0 && remaining == buf.remaining() => {
                self.service.stop_requests()
            }
            Poll::Ready(Err(error)) if error.kind() != io::ErrorKind::Interrupted => {
                self.service.stop_requests()
            }
            _ => {}
        }
        result
    }
}
pub async fn serve(engine: Arc<Service>) -> Result<()> {
    let (reader, writer) = rmcp::transport::stdio();
    let input = HostInput {
        reader,
        service: engine.clone(),
    };
    let running = Server(engine.clone()).serve((input, writer)).await?;
    let result = running.waiting().await;
    engine.shutdown().await?;
    result?;
    Ok(())
}
