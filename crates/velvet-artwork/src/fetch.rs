//! Concurrent work is scoped to one cache directory and one Brain.
//! Share the original bytes across variants, never the resized outputs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use tokio::sync::OnceCell;

use super::{
    ArtworkVariant, CachedArtwork, CachedProbe, MAX_ARTWORK_BYTES, artwork_cache_key_bytes,
    artwork_cache_path, cache_image_bytes, download_capped, inspect_cached_artwork, known_cached,
    remember_cached, sha256_hex, upgrade_legacy_artwork, validate_artwork_url,
};

type SharedResult<T> = Arc<OnceCell<Result<T, String>>>;

// Store both success and failure for the current callers. OnceCell leaves
// the cell empty if the initializer is cancelled, so a waiter can retry.
async fn share<T: Clone>(
    cell: &SharedResult<T>,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    cell.get_or_init(|| async { work.await.map_err(|err| format!("{err:#}")) })
        .await
        .clone()
        .map_err(anyhow::Error::msg)
}

#[derive(Default)]
struct Pending {
    users: usize,
    bytes: SharedResult<Arc<Vec<u8>>>,
    outputs: HashMap<ArtworkVariant, SharedResult<CachedArtwork>>,
}

/// Keys are exact source URLs. The data directory and transport belong to one
/// Brain, so separate instances never serve one another's files or requests.
pub struct ArtworkCache {
    dir: PathBuf,
    pending: Mutex<HashMap<String, Pending>>,
}

struct Request<'a> {
    cache: &'a ArtworkCache,
    url: &'a str,
}

impl Drop for Request<'_> {
    fn drop(&mut self) {
        let mut pending = self.cache.pending.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = pending.get_mut(self.url) {
            entry.users -= 1;
            if entry.users == 0 {
                pending.remove(self.url);
            }
        }
    }
}

impl ArtworkCache {
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_owned(),
            pending: Mutex::new(HashMap::new()),
        }
    }

    pub async fn fetch(
        &self,
        client: &reqwest::Client,
        variant: ArtworkVariant,
        url: &str,
    ) -> Result<CachedArtwork> {
        self.fetch_with(variant, url, |parsed| {
            download_capped(client, parsed, MAX_ARTWORK_BYTES)
        })
        .await
    }

    /// Use the same cache, URL validation and encoding with a supplied byte
    /// transport. Even a cold disk probe runs once per variant. The map is
    /// unlocked before any filesystem work, download or encoding starts.
    pub async fn fetch_with<F, Fut>(
        &self,
        variant: ArtworkVariant,
        url: &str,
        download: F,
    ) -> Result<CachedArtwork>
    where
        F: FnOnce(reqwest::Url) -> Fut,
        Fut: Future<Output = Result<Vec<u8>>>,
    {
        let key = artwork_cache_key_bytes(variant, url);
        let hash = sha256_hex(&key);
        let path = artwork_cache_path(&self.dir, variant, &hash);
        // The warm path needs neither a syscall nor the pending map.
        if let Some((width, height)) = known_cached(&path) {
            return Ok(CachedArtwork {
                variant,
                sha256: hash,
                path,
                width,
                height,
            });
        }
        let (bytes, output) = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            let entry = pending.entry(url.to_owned()).or_default();
            entry.users += 1;
            (
                entry.bytes.clone(),
                entry.outputs.entry(variant).or_default().clone(),
            )
        };
        // Keep the source available until the last output finishes, including
        // variants whose disk probe outlives a fast network response. Failed
        // results are shared only by this group and are immediately retryable.
        let _request = Request { cache: self, url };
        share(&output, async {
            if let Some((width, height)) = probe(path.clone(), variant).await? {
                return Ok(CachedArtwork {
                    variant,
                    sha256: hash,
                    path,
                    width,
                    height,
                });
            }
            let body = share(&bytes, async {
                download(validate_artwork_url(url)?).await.map(Arc::new)
            })
            .await?;
            let dir = self.dir.clone();
            tokio::task::spawn_blocking(move || cache_image_bytes(&dir, variant, &key, &body))
                .await
                .context("artwork decode task panicked")?
        })
        .await
    }
}

// One open checks container integrity without decoding pixels. An older
// lossless opaque file gets a one-time local transcode.
async fn probe(path: PathBuf, variant: ArtworkVariant) -> Result<Option<(u32, u32)>> {
    tokio::task::spawn_blocking(move || match inspect_cached_artwork(&path, variant) {
        CachedProbe::Valid(w, h) => {
            remember_cached(&path, (w, h));
            Some((w, h))
        }
        CachedProbe::Legacy => upgrade_legacy_artwork(&path, variant).ok().flatten(),
        CachedProbe::Invalid => None,
    })
    .await
    .context("artwork cache probe task panicked")
}

/// Standalone fetch. Long-lived callers should share an [ArtworkCache].
pub async fn fetch_and_cache(
    client: &reqwest::Client,
    data_dir: &Path,
    variant: ArtworkVariant,
    url: &str,
) -> Result<CachedArtwork> {
    ArtworkCache::new(data_dir)
        .fetch(client, variant, url)
        .await
}
