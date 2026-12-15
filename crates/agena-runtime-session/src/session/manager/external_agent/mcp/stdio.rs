use agena_mcp_server::stdio_relay::{TOKEN_BYTES, TOKEN_ENV, WORKER_ARG};
use futures_util::StreamExt;
use rmcp::{
    model::{ClientJsonRpcMessage, ServerJsonRpcMessage},
    transport::async_rw::JsonRpcMessageCodec,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    net::TcpStream,
    task::JoinSet,
};
use tokio_util::codec::{FramedRead, FramedWrite};

#[cfg(windows)]
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

use super::*;

const MAX_CONNECTIONS: usize = 16;
const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;

enum Listener {
    Loopback(TcpListener),
    #[cfg(unix)]
    Unix(tokio::net::UnixListener),
    #[cfg(windows)]
    Pipe {
        name: String,
        server: NamedPipeServer,
    },
}

enum Socket {
    Loopback(TcpStream),
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    #[cfg(windows)]
    Pipe(NamedPipeServer),
}

impl Listener {
    async fn accept(&mut self) -> std::io::Result<Socket> {
        match self {
            Self::Loopback(listener) => Ok(Socket::Loopback(listener.accept().await?.0)),
            #[cfg(unix)]
            Self::Unix(listener) => Ok(Socket::Unix(listener.accept().await?.0)),
            #[cfg(windows)]
            Self::Pipe { name, server } => {
                server.connect().await?;
                let next = ServerOptions::new()
                    .reject_remote_clients(true)
                    .create(name)?;
                Ok(Socket::Pipe(std::mem::replace(server, next)))
            }
        }
    }
}

/// Long-lived local stdio MCP relay owned by a warm `AcpClient`.
///
/// Reusing the exact same relay address and auth token across warm-reclaimed
/// turns prevents agents like `agy` (which uses ACP v1 stdio MCP rather than
/// HTTP MCP) from seeing a colliding `"agena"` MCP server config on
/// `session/resume`, while per-turn revocation clears `active` so idle tool
/// calls are rejected.
pub(in crate::session::manager::external_agent) struct PersistentStdio {
    descriptor: Value,
    active: ActiveBackendSlot,
    shutdown: CancellationToken,
    server: JoinHandle<std::io::Result<()>>,
}

impl PersistentStdio {
    pub(super) async fn start(
        typed: bool,
        relay_socket: Option<&std::path::Path>,
    ) -> Result<Self, AppError> {
        let command = std::env::current_exe()?
            .into_os_string()
            .into_string()
            .map_err(|_| {
                AppError::Config(
                    "The Agena executable path must be UTF-8 to use ACP stdio MCP.".into(),
                )
            })?;
        let (listener, address) = match relay_socket {
            #[cfg(unix)]
            Some(path) => {
                let address = path.to_str().ok_or_else(|| {
                    AppError::Config("The ACP MCP relay path must be UTF-8.".into())
                })?;
                (
                    Listener::Unix(tokio::net::UnixListener::bind(path)?),
                    format!("{}{address}", agena_mcp_server::stdio_relay::UNIX_PREFIX),
                )
            }
            #[cfg(windows)]
            Some(path) => {
                let name = path.to_str().ok_or_else(|| {
                    AppError::Config("The ACP MCP named pipe must be UTF-8.".into())
                })?;
                let server = ServerOptions::new()
                    .first_pipe_instance(true)
                    .reject_remote_clients(true)
                    .create(name)?;
                (
                    Listener::Pipe {
                        name: name.to_owned(),
                        server,
                    },
                    name.to_owned(),
                )
            }
            #[cfg(not(any(unix, windows)))]
            Some(_) => {
                return Err(AppError::Config(
                    "The ACP MCP path relay needs a supported local IPC transport.".into(),
                ));
            }
            None => {
                let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
                let address = listener.local_addr()?.to_string();
                (Listener::Loopback(listener), address)
            }
        };
        let token = uuid::Uuid::new_v4().simple().to_string();
        let mut descriptor = json!({
            "name": "agena", "command": command, "args": [WORKER_ARG, address],
            "env": [{"name": TOKEN_ENV, "value": token}]
        });
        if typed {
            descriptor["type"] = json!("stdio");
        }
        let shutdown = CancellationToken::new();
        let active: ActiveBackendSlot = Arc::new(std::sync::RwLock::new(None));
        let server = tokio::spawn(serve(
            listener,
            SwitchableBackend(active.clone()),
            token,
            shutdown.clone(),
        ));
        Ok(Self {
            descriptor,
            active,
            shutdown,
            server,
        })
    }

    pub(super) fn attach(&self, backend: Backend) -> PersistentLease {
        *self.active.write().unwrap_or_else(|e| e.into_inner()) = Some(backend);
        PersistentLease {
            descriptor: self.descriptor.clone(),
            active: self.active.clone(),
        }
    }

    pub(in crate::session::manager::external_agent) async fn close(mut self) {
        *self.active.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.shutdown.cancel();
        if tokio::time::timeout(Duration::from_millis(500), &mut self.server)
            .await
            .is_err()
        {
            self.server.abort();
        }
    }
}

impl Drop for PersistentStdio {
    fn drop(&mut self) {
        *self.active.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.shutdown.cancel();
        self.server.abort();
    }
}

async fn serve(
    mut listener: Listener,
    backend: SwitchableBackend,
    token: String,
    closing: CancellationToken,
) -> std::io::Result<()> {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = closing.cancelled() => return Ok(()),
            _ = connections.join_next(), if !connections.is_empty() => {}
            client = listener.accept() => {
                let socket = match client {
                    Ok(socket) => socket,
                    Err(error) => {
                        tracing::warn!(%error, "transient error accepting ACP stdio MCP connection");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                if connections.len() < MAX_CONNECTIONS {
                    let backend = backend.clone();
                    let token = token.clone();
                    let closing = closing.child_token();
                    match socket {
                        Socket::Loopback(socket) => {
                            connections.spawn(connect(socket, backend, token, closing));
                        }
                        #[cfg(unix)]
                        Socket::Unix(socket) => {
                            connections.spawn(connect(socket, backend, token, closing));
                        }
                        #[cfg(windows)]
                        Socket::Pipe(socket) => {
                            connections.spawn(connect(socket, backend, token, closing));
                        }
                    }
                }
            }
        }
    }
}

async fn connect<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    mut socket: T,
    backend: SwitchableBackend,
    token: String,
    closing: CancellationToken,
) {
    let mut received = [0; TOKEN_BYTES];
    if !matches!(
        tokio::time::timeout(Duration::from_secs(5), socket.read_exact(&mut received)).await,
        Ok(Ok(_))
    ) || received != token.as_bytes()
    {
        return;
    }
    let (read, write) = tokio::io::split(socket);
    let incoming = FramedRead::new(
        read,
        JsonRpcMessageCodec::<ClientJsonRpcMessage>::new_with_max_length(MAX_MESSAGE_BYTES),
    )
    .take_while(|message| {
        let ok = match message {
            Ok(_) => true,
            Err(error) => {
                tracing::debug!(%error, "closing ACP stdio MCP connection after invalid frame");
                false
            }
        };
        std::future::ready(ok)
    })
    .filter_map(|message| std::future::ready(message.ok()));
    let outgoing = FramedWrite::new(write, JsonRpcMessageCodec::<ServerJsonRpcMessage>::new());
    if let Err(error) =
        agena_mcp_server::serve_tools_transport(backend, (outgoing, incoming), closing).await
    {
        tracing::debug!(%error, "ACP stdio MCP connection closed");
    }
}
