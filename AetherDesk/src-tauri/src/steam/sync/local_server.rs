//! Ephemeral loopback HTTP server delivering verified Steam client packages.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Semaphore};

use super::manifest::{is_safe_package_name, MANIFEST_FILE_NAME};

/// Ephemeral `127.0.0.1:0` HTTP/1.1 server serving only the verified manifest
/// and package allowlist to Steam's bootstrapper.
pub struct LocalPackageServer {
    port: u16,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl LocalPackageServer {
    pub async fn start(
        manifest_path: PathBuf,
        allowed_files: HashMap<String, PathBuf>,
        log_cat: &'static str,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("Failed to bind local Steam sync HTTP server: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to read local server port: {e}"))?
            .port();

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let manifest = Arc::new(manifest_path);
        let allowed = Arc::new(allowed_files);

        crate::desk_log_info!(
            log_cat,
            "Local package server listening on http://127.0.0.1:{} ({} verified packages)",
            port,
            allowed.len()
        );

        let connection_limit = Arc::new(Semaphore::new(16));
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        crate::desk_log_info!(log_cat, "Local package server shutting down (port {})", port);
                        break;
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let Ok(permit) = Arc::clone(&connection_limit).try_acquire_owned() else {
                                    crate::desk_log_warn!(log_cat, "Local server rejected connection: max concurrency reached");
                                    continue;
                                };
                                let manifest = Arc::clone(&manifest);
                                let allowed = Arc::clone(&allowed);
                                tokio::spawn(async move {
                                    let _permit = permit;
                                    if let Err(err) = handle_http_connection(stream, &manifest, &allowed, log_cat).await {
                                        crate::desk_log_warn!(log_cat, "Local server connection error: {}", err);
                                    }
                                });
                            }
                            Err(err) => {
                                crate::desk_log_warn!(log_cat, "Local server accept error: {}", err);
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            port,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for LocalPackageServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn handle_http_connection(
    mut stream: TcpStream,
    manifest_path: &Path,
    allowed_files: &HashMap<String, PathBuf>,
    log_cat: &'static str,
) -> Result<(), String> {
    let mut header_buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];

    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
            .await
            .map_err(|_| "header read timed out".to_string())?
            .map_err(|e| format!("read failed: {e}"))?;
        if n == 0 {
            return Ok(());
        }
        header_buf.extend_from_slice(&chunk[..n]);
        if header_buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if header_buf.len() >= 8192 {
            let _ = stream
                .write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            return Ok(());
        }
    }

    let request_text = String::from_utf8_lossy(&header_buf);
    let request_line = request_text.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("");

    let is_head = method.eq_ignore_ascii_case("HEAD");
    if !method.eq_ignore_ascii_case("GET") && !is_head {
        let _ = stream
            .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return Ok(());
    }

    let path_only = raw_target.split('?').next().unwrap_or("");
    let requested_name = path_only.trim_start_matches('/');

    let resolved: Option<&Path> = if !is_safe_package_name(requested_name) {
        None
    } else if requested_name.starts_with(MANIFEST_FILE_NAME) {
        Some(manifest_path)
    } else {
        allowed_files.get(requested_name).map(PathBuf::as_path)
    };

    let Some(file_path) = resolved else {
        crate::desk_log_warn!(
            log_cat,
            "Local server: {} {} -> 404 Not Found",
            method,
            raw_target
        );
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return Ok(());
    };

    let meta = tokio::fs::metadata(file_path)
        .await
        .map_err(|e| format!("metadata failed for '{}': {e}", file_path.display()))?;
    let len = meta.len();

    let headers = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(headers.as_bytes())
        .await
        .map_err(|e| format!("write headers failed: {e}"))?;

    if !is_head {
        let mut file = tokio::fs::File::open(file_path)
            .await
            .map_err(|e| format!("open failed for '{}': {e}", file_path.display()))?;
        tokio::io::copy(&mut file, &mut stream)
            .await
            .map_err(|e| format!("stream body failed: {e}"))?;
    }

    let _ = stream.shutdown().await;
    crate::desk_log_info!(
        log_cat,
        "Local server: {} {} -> 200 OK ({} bytes)",
        method,
        requested_name,
        len
    );
    Ok(())
}
