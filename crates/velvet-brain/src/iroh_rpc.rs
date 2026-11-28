use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use iroh::endpoint::presets;
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, SecretKey};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use velvet_proto::{
    HomeSnapshot, PairingInfo, StreamResolveRequest, StreamResolveResponse, WatchProgress,
};

use crate::BrainState;

pub const VELVET_ALPN: &[u8] = b"velvet/1";
pub const CODEC_JSON: u8 = b'J';
pub const CODEC_POSTCARD: u8 = b'P';
const MAX_RPC_FRAME: usize = 1024 * 1024;
/// Concurrent RPC streams across all peers.
pub const MAX_GLOBAL_STREAMS: usize = 32;
/// Concurrent RPC streams per peer.
pub const MAX_PEER_STREAMS: usize = 8;
/// Deadline for each frame read/write on an RPC stream.
pub const STREAM_IO_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrainRpcRequest {
    Home,
    Pairing,
    Resolve { request: StreamResolveRequest },
    Progress { progress: WatchProgress },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrainRpcResponse {
    Home { snapshot: HomeSnapshot },
    Pairing { pairing: PairingInfo },
    Resolve { response: StreamResolveResponse },
    Progress { ok: bool },
    Error { message: String },
}

pub struct IrohService {
    endpoint: Endpoint,
    router: Router,
}

impl IrohService {
    pub async fn start(state: Arc<BrainState>) -> Result<Self> {
        Self::start_with_preset(state, presets::N0).await
    }

    pub async fn start_with_preset(
        state: Arc<BrainState>,
        preset: impl iroh::endpoint::presets::Preset,
    ) -> Result<Self> {
        let key = load_or_create_secret_key(&state.config.data_dir.join("iroh.key"))?;
        let endpoint = Endpoint::builder(preset)
            .secret_key(key)
            .alpns(vec![VELVET_ALPN.to_vec()])
            .bind()
            .await
            .map_err(|err| anyhow!("failed to bind iroh endpoint: {err}"))?;
        state.set_iroh_endpoint_id(endpoint.id().to_string());
        if state.config.iroh_allow_any_peer {
            tracing::warn!("iroh_allow_any_peer is set: ANY iroh peer may call the brain RPC");
        }
        let protocol = VelvetProtocol {
            state,
            global_streams: Arc::new(Semaphore::new(MAX_GLOBAL_STREAMS)),
            peer_streams: Arc::new(Mutex::new(HashMap::new())),
        };
        let router = Router::builder(endpoint.clone())
            .accept(VELVET_ALPN, protocol)
            .spawn();
        Ok(Self { endpoint, router })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn endpoint_id(&self) -> String {
        self.endpoint.id().to_string()
    }

    pub async fn shutdown(self) -> Result<()> {
        self.router
            .shutdown()
            .await
            .map_err(|err| anyhow!("iroh router shutdown failed: {err}"))?;
        self.endpoint.close().await;
        Ok(())
    }
}

fn load_or_create_secret_key(path: &Path) -> Result<SecretKey> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if path.exists() {
        crate::config::ensure_private_file(path);
        let bytes =
            std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
        let bytes: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
            anyhow!(
                "{} does not contain a 32-byte iroh secret key",
                path.display()
            )
        })?;
        return Ok(SecretKey::from_bytes(&bytes));
    }
    let key = SecretKey::generate();
    // Create atomically with 0600 so the key is never briefly world-readable.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("failed to create {}", path.display()))?;
    std::io::Write::write_all(&mut file, &key.to_bytes())
        .with_context(|| format!("failed to write {}", path.display()))?;
    file.sync_all().ok();
    Ok(key)
}

#[derive(Clone)]
struct VelvetProtocol {
    state: Arc<BrainState>,
    global_streams: Arc<Semaphore>,
    peer_streams: Arc<Mutex<HashMap<String, Arc<Semaphore>>>>,
}

impl VelvetProtocol {
    fn peer_semaphore(&self, peer: &str) -> Arc<Semaphore> {
        let mut map = self.peer_streams.lock().unwrap();
        // Forget idle peers so the map cannot grow without bound.
        if map.len() > 256 {
            map.retain(|_, sem| sem.available_permits() < MAX_PEER_STREAMS);
        }
        map.entry(peer.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(MAX_PEER_STREAMS)))
            .clone()
    }
}

/// A peer may use the RPC only if explicitly allowed (config), enrolled via
/// the pairing exchange, or the operator set `iroh_allow_any_peer`.
pub async fn iroh_peer_authorized(state: &BrainState, peer: &str) -> bool {
    if state.config.iroh_allow_any_peer {
        return true;
    }
    if state.config.iroh_allowed_peers.iter().any(|p| p == peer) {
        return true;
    }
    state
        .db
        .enrolled_iroh_peers()
        .await
        .map(|peers| peers.iter().any(|p| p == peer))
        .unwrap_or(false)
}

impl std::fmt::Debug for VelvetProtocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VelvetProtocol").finish_non_exhaustive()
    }
}

impl ProtocolHandler for VelvetProtocol {
    async fn accept(&self, connection: iroh::endpoint::Connection) -> Result<(), AcceptError> {
        let peer = connection.remote_id().to_string();
        if !iroh_peer_authorized(&self.state, &peer).await {
            tracing::warn!(%peer, "rejecting unenrolled iroh peer");
            connection.close(403u32.into(), b"unauthorized");
            return Ok(());
        }
        let peer_streams = self.peer_semaphore(&peer);
        loop {
            let stream = connection.accept_bi().await;
            let (mut send, recv) = match stream {
                Ok(stream) => stream,
                Err(_) => return Ok(()),
            };
            let (Ok(global), Ok(per_peer)) = (
                self.global_streams.clone().try_acquire_owned(),
                peer_streams.clone().try_acquire_owned(),
            ) else {
                tracing::debug!(%peer, "iroh stream limit reached; refusing stream");
                let _ = send.reset(1u32.into());
                continue;
            };
            let state = self.state.clone();
            let connection = connection.clone();
            tokio::spawn(async move {
                let _permits = (global, per_peer);
                if let Err(err) = handle_rpc_stream(state, send, recv).await {
                    tracing::debug!(error = %err, "iroh RPC stream ended with error");
                    connection.close(1u32.into(), b"rpc-error");
                }
            });
        }
    }
}

async fn handle_rpc_stream(
    state: Arc<BrainState>,
    mut send: iroh::endpoint::SendStream,
    mut recv: iroh::endpoint::RecvStream,
) -> Result<()> {
    loop {
        let mut header = [0u8; 5];
        match tokio::time::timeout(STREAM_IO_TIMEOUT, recv.read_exact(&mut header)).await {
            Ok(Ok(_)) => {}
            Ok(Err(_)) => return Ok(()),
            Err(_) => return Err(anyhow!("iroh RPC stream idle for {STREAM_IO_TIMEOUT:?}")),
        }
        let codec = header[0];
        let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
        if len == 0 || len > MAX_RPC_FRAME {
            return Err(anyhow!("invalid iroh RPC frame length {len}"));
        }
        if codec != CODEC_JSON && codec != CODEC_POSTCARD {
            return Err(anyhow!("unsupported iroh RPC codec byte {codec}"));
        }
        let mut payload = vec![0u8; len];
        tokio::time::timeout(STREAM_IO_TIMEOUT, recv.read_exact(&mut payload))
            .await
            .map_err(|_| anyhow!("iroh RPC frame read timed out"))??;
        let request = decode_request(codec, &payload)?;
        let response = process_request(&state, request).await;
        let encoded = encode_response(codec, &response)?;
        tokio::time::timeout(STREAM_IO_TIMEOUT, write_frame(&mut send, codec, &encoded))
            .await
            .map_err(|_| anyhow!("iroh RPC frame write timed out"))??;
    }
}

pub async fn process_request(
    state: &Arc<BrainState>,
    request: BrainRpcRequest,
) -> BrainRpcResponse {
    match request {
        BrainRpcRequest::Home => match state.home_snapshot().await {
            Ok(snapshot) => BrainRpcResponse::Home { snapshot },
            Err(err) => BrainRpcResponse::Error {
                message: err.to_string(),
            },
        },
        BrainRpcRequest::Pairing => BrainRpcResponse::Pairing {
            pairing: state.pairing_info(),
        },
        BrainRpcRequest::Resolve { request } => match state.resolve_streams(request).await {
            Ok(response) => BrainRpcResponse::Resolve { response },
            Err(err) => BrainRpcResponse::Error {
                message: err.to_string(),
            },
        },
        BrainRpcRequest::Progress { progress } => match state.upsert_progress(progress).await {
            Ok(()) => BrainRpcResponse::Progress { ok: true },
            Err(err) => BrainRpcResponse::Error {
                message: err.to_string(),
            },
        },
    }
}

pub fn encode_request(codec: u8, request: &BrainRpcRequest) -> Result<Vec<u8>> {
    match codec {
        CODEC_JSON => serde_json::to_vec(request).context("failed to encode JSON RPC request"),
        CODEC_POSTCARD => {
            postcard::to_allocvec(request).context("failed to encode postcard RPC request")
        }
        _ => Err(anyhow!("unsupported codec")),
    }
}

pub fn decode_request(codec: u8, bytes: &[u8]) -> Result<BrainRpcRequest> {
    match codec {
        CODEC_JSON => serde_json::from_slice(bytes).context("invalid JSON RPC request"),
        CODEC_POSTCARD => postcard::from_bytes(bytes).context("invalid postcard RPC request"),
        _ => Err(anyhow!("unsupported codec")),
    }
}

pub fn encode_response(codec: u8, response: &BrainRpcResponse) -> Result<Vec<u8>> {
    match codec {
        CODEC_JSON => serde_json::to_vec(response).context("failed to encode JSON RPC response"),
        CODEC_POSTCARD => {
            postcard::to_allocvec(response).context("failed to encode postcard RPC response")
        }
        _ => Err(anyhow!("unsupported codec")),
    }
}

pub fn decode_response(codec: u8, bytes: &[u8]) -> Result<BrainRpcResponse> {
    match codec {
        CODEC_JSON => serde_json::from_slice(bytes).context("invalid JSON RPC response"),
        CODEC_POSTCARD => postcard::from_bytes(bytes).context("invalid postcard RPC response"),
        _ => Err(anyhow!("unsupported codec")),
    }
}

pub async fn write_frame<W>(writer: &mut W, codec: u8, payload: &[u8]) -> Result<()>
where
    W: AsyncWriteExt + Unpin,
{
    if payload.len() > MAX_RPC_FRAME {
        return Err(anyhow!("RPC frame too large"));
    }
    let len = payload.len() as u32;
    writer
        .write_all(&[
            codec,
            (len >> 24) as u8,
            (len >> 16) as u8,
            (len >> 8) as u8,
            len as u8,
        ])
        .await?;
    writer.write_all(payload).await?;
    Ok(())
}

pub async fn read_frame<R>(reader: &mut R) -> Result<(u8, Vec<u8>)>
where
    R: AsyncReadExt + Unpin,
{
    let mut header = [0u8; 5];
    reader.read_exact(&mut header).await?;
    let codec = header[0];
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len == 0 || len > MAX_RPC_FRAME {
        return Err(anyhow!("invalid RPC frame length {len}"));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    Ok((codec, payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BrainConfig;
    use chrono::Utc;
    use std::time::{SystemTime, UNIX_EPOCH};
    use velvet_plugins::SecretConfig;
    use velvet_proto::{MediaKind, WatchProgress};

    async fn test_state(name: &str) -> (Arc<BrainState>, std::path::PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "velvet-iroh-test-{name}-{}-{nanos}",
            std::process::id()
        ));
        let config = BrainConfig {
            data_dir: dir.clone(),
            plugins_dir: dir.join("plugins"),
            enable_iroh_quic: false,
            ..Default::default()
        };
        let state = Arc::new(
            BrainState::new(config, SecretConfig::default())
                .await
                .unwrap(),
        );
        (state, dir)
    }

    #[test]
    fn json_and_postcard_frames_round_trip() {
        let progress = WatchProgress {
            media_id: "movie:693134".into(),
            kind: MediaKind::Movie,
            title: "Dune: Part Two".into(),
            season: None,
            episode: None,
            position_secs: 2400.0,
            duration_secs: Some(9960.0),
            percent: 24.0,
            watched: false,
            last_played: Utc::now(),
        };
        for request in [
            BrainRpcRequest::Pairing,
            BrainRpcRequest::Progress { progress },
        ] {
            for codec in [CODEC_JSON, CODEC_POSTCARD] {
                let bytes = encode_request(codec, &request).unwrap();
                let decoded = decode_request(codec, &bytes).unwrap();
                match (&request, &decoded) {
                    (BrainRpcRequest::Pairing, BrainRpcRequest::Pairing) => {}
                    (
                        BrainRpcRequest::Progress { progress: expected },
                        BrainRpcRequest::Progress { progress: actual },
                    ) => {
                        assert_eq!(actual.media_id, expected.media_id);
                        assert_eq!(actual.position_secs, expected.position_secs);
                    }
                    _ => panic!("RPC request changed variant after codec {codec} round trip"),
                }
            }
        }
    }

    #[tokio::test]
    async fn iroh_endpoint_binds_and_persists_endpoint_id() {
        let (state, dir) = test_state("bind").await;
        let service = IrohService::start_with_preset(state.clone(), presets::Minimal)
            .await
            .unwrap();
        let first_id = service.endpoint_id();
        assert!(!first_id.is_empty());
        service.shutdown().await.unwrap();

        let service = IrohService::start_with_preset(state, presets::Minimal)
            .await
            .unwrap();
        assert_eq!(service.endpoint_id(), first_id);
        service.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn iroh_pairing_rpc_round_trips_over_quic() {
        let (state, dir) = test_state("rpc").await;
        let service = IrohService::start_with_preset(state.clone(), presets::Minimal)
            .await
            .unwrap();
        let client = Endpoint::bind(presets::Minimal).await.unwrap();
        state
            .db
            .enroll_device("test-token-hash", "test client", Some(&client.id().to_string()))
            .await
            .unwrap();
        let conn = client
            .connect(service.endpoint().addr(), VELVET_ALPN)
            .await
            .unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        let payload = encode_request(CODEC_JSON, &BrainRpcRequest::Pairing).unwrap();
        write_frame(&mut send, CODEC_JSON, &payload).await.unwrap();
        send.finish().unwrap();
        let (codec, response_bytes) = read_frame(&mut recv).await.unwrap();
        assert_eq!(codec, CODEC_JSON);
        let response = decode_response(codec, &response_bytes).unwrap();
        match response {
            BrainRpcResponse::Pairing { pairing } => {
                assert_eq!(pairing.iroh_endpoint_id, service.endpoint_id())
            }
            other => panic!("unexpected response {other:?}"),
        }
        conn.close(0u32.into(), b"done");
        client.close().await;
        service.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn unenrolled_iroh_peer_is_rejected() {
        let (state, dir) = test_state("reject").await;
        let service = IrohService::start_with_preset(state.clone(), presets::Minimal)
            .await
            .unwrap();
        let client = Endpoint::bind(presets::Minimal).await.unwrap();
        assert!(!iroh_peer_authorized(&state, &client.id().to_string()).await);
        let outcome = async {
            let conn = client.connect(service.endpoint().addr(), VELVET_ALPN).await?;
            let (mut send, mut recv) = conn.open_bi().await?;
            let payload = encode_request(CODEC_JSON, &BrainRpcRequest::Pairing)?;
            write_frame(&mut send, CODEC_JSON, &payload).await?;
            send.finish()?;
            read_frame(&mut recv).await
        };
        let result = tokio::time::timeout(Duration::from_secs(10), outcome).await;
        assert!(
            !matches!(result, Ok(Ok(_))),
            "an unenrolled peer must never receive an RPC response"
        );
        client.close().await;
        service.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn secret_key_is_created_0600_and_repaired_on_load() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("velvet-iroh-key-{}", std::process::id()));
        let path = dir.join("iroh.key");
        let _ = std::fs::remove_file(&path);
        let key = load_or_create_secret_key(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let again = load_or_create_secret_key(&path).unwrap();
        assert_eq!(key.to_bytes(), again.to_bytes());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(dir);
    }
}
