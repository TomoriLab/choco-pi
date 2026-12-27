use crate::protocol::{is_granted_hid_request, ok_envelope, BridgeError};
use nix::unistd::Uid;
use serde_json::{Map, Value};
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;
use tokio::time::timeout;

pub trait RequestDispatcher: Send + Sync + 'static {
    fn handle<'a>(
        &'a self,
        request: Map<String, Value>,
        received_at: Instant,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, BridgeError>> + Send + 'a>>;

    fn expire_tick<'a>(
        &'a self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

    fn on_shutdown<'a>(
        &'a self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;
}

struct BoundSocket<'a> {
    path: &'a Path,
    metadata: fs::Metadata,
    listener: UnixListener,
}

fn matches_socket(path: &Path, expected: &fs::Metadata) -> bool {
    fs::symlink_metadata(path).is_ok_and(|current| {
        current.file_type().is_socket()
            && current.dev() == expected.dev()
            && current.ino() == expected.ino()
    })
}

impl<'a> BoundSocket<'a> {
    async fn bind(path: &'a Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        let listener = match UnixListener::bind(path) {
            Ok(listener) => listener,
            Err(error) if error.kind() == ErrorKind::AddrInUse => {
                let metadata = fs::symlink_metadata(path)?;
                if !metadata.file_type().is_socket()
                    || metadata.uid() != Uid::current().as_raw()
                    || !matches!(
                        timeout(Duration::from_millis(500), UnixStream::connect(path)).await,
                        Ok(Err(err)) if err.kind() == ErrorKind::ConnectionRefused
                    )
                    || !matches_socket(path, &metadata)
                {
                    return Err(error);
                }
                fs::remove_file(path)?;
                UnixListener::bind(path)?
            }
            Err(error) => return Err(error),
        };
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.file_type().is_socket() || metadata.uid() != Uid::current().as_raw() {
            return Err(io::Error::new(
                ErrorKind::AddrInUse,
                "socket path changed during bind",
            ));
        }
        let socket = Self {
            path,
            listener,
            metadata,
        };
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(socket)
    }
}

impl Drop for BoundSocket<'_> {
    fn drop(&mut self) {
        if matches_socket(self.path, &self.metadata) {
            let _ = fs::remove_file(self.path);
        }
    }
}

pub async fn run_uds_server<D: RequestDispatcher>(
    socket_path: &Path,
    dispatcher: Arc<D>,
) -> Result<(), String> {
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| format!("sigterm handler: {e}"))?;
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .map_err(|e| format!("sigint handler: {e}"))?;
    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())
        .map_err(|e| format!("sighup handler: {e}"))?;
    let socket = BoundSocket::bind(socket_path)
        .await
        .map_err(|e| format!("bind {}: {e}", socket_path.display()))?;
    let expected_uid = Uid::current().as_raw();
    let expiry_dispatcher = Arc::clone(&dispatcher);
    let expiry_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            expiry_dispatcher.expire_tick().await;
        }
    });

    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = socket.listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        if !stream.peer_cred().is_ok_and(|cred| cred.uid() == expected_uid) {
                            continue;
                        }
                        connections.spawn(handle_connection(stream, Arc::clone(&dispatcher)));
                    }
                    Err(_) => break,
                }
            }
            result = connections.join_next(), if !connections.is_empty() => {
                if matches!(result, Some(Ok(ConnectionEnd::Shutdown))) {
                    break;
                }
            }
            _ = sigterm.recv() => break,
            _ = sigint.recv() => break,
            _ = sighup.recv() => break,
        }
    }

    drop(socket);
    expiry_task.abort();
    timeout(Duration::from_secs(5), async {
        connections.shutdown().await;
        dispatcher.on_shutdown().await;
    })
    .await
    .map_err(|_| "helper cleanup timed out".to_owned())
}

enum ConnectionEnd {
    Closed,
    Shutdown,
}

async fn handle_connection<D: RequestDispatcher>(
    stream: UnixStream,
    dispatcher: Arc<D>,
) -> ConnectionEnd {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    loop {
        line.clear();
        let bytes = match reader.read_line(&mut line).await {
            Ok(n) => n,
            Err(_) => break,
        };
        if bytes == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let received_at = Instant::now();
        let mut shutdown = false;
        let envelope = match serde_json::from_str::<Value>(trimmed) {
            Ok(Value::Object(req)) => {
                let id = req.get("id").and_then(Value::as_str).map(ToOwned::to_owned);
                let granted_hid = is_granted_hid_request(&req);
                let requested_shutdown = req.get("cmd").and_then(Value::as_str) == Some("shutdown");
                match dispatcher.handle(req, received_at).await {
                    Ok(result) => {
                        shutdown = requested_shutdown;
                        ok_envelope(id.as_deref(), result)
                    }
                    Err(err) => err.into_envelope(id.as_deref(), granted_hid),
                }
            }
            _ => BridgeError::new("invalid_args", "Request must be a JSON object")
                .into_envelope(None, false),
        };
        let mut payload = envelope.to_string();
        payload.push('\n');
        if shutdown {
            let _ = timeout(
                Duration::from_secs(1),
                write_half.write_all(payload.as_bytes()),
            )
            .await;
            return ConnectionEnd::Shutdown;
        }
        if write_half.write_all(payload.as_bytes()).await.is_err() {
            break;
        }
    }
    ConnectionEnd::Closed
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[tokio::test]
    async fn listener_preserves_shared_directory_and_only_reclaims_stale_sockets() -> io::Result<()>
    {
        let dir = std::env::temp_dir().join(format!("cu-{}", Uuid::new_v4().simple()));
        let path = dir.join("bridge.sock");
        fs::create_dir(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o750))?;
        fs::write(&path, "existing file")?;
        assert!(BoundSocket::bind(&path).await.is_err());
        assert_eq!(fs::read_to_string(&path)?, "existing file");
        fs::remove_file(&path)?;
        drop(UnixListener::bind(&path)?);
        let socket = BoundSocket::bind(&path).await?;
        assert_eq!(fs::metadata(&dir)?.mode() & 0o777, 0o750);
        assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o600);
        assert!(BoundSocket::bind(&path).await.is_err());
        assert!(matches_socket(&path, &socket.metadata));
        drop(socket);
        assert!(!path.try_exists()?);
        fs::remove_dir(dir)
    }

    #[tokio::test]
    async fn shutdown_does_not_unlink_a_replacement_socket() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("cu-{}", Uuid::new_v4().simple()));
        let path = dir.join("bridge.sock");
        let original = BoundSocket::bind(&path).await?;
        assert_eq!(fs::metadata(&dir)?.mode() & 0o777, 0o700);
        fs::remove_file(&path)?;
        let replacement = BoundSocket::bind(&path).await?;
        drop(original);
        assert!(matches_socket(&path, &replacement.metadata));
        drop(replacement);
        fs::remove_dir(dir)
    }
}
