use std::collections::HashMap;
use std::path::{Path, PathBuf};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use velvet_proto::{ExternalIds, MediaItem, MediaKind, StreamCandidate};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SecretConfig {
    pub tmdb_api_key: Option<String>,
    pub trakt_client_id: Option<String>,
    pub mdblist_api_key: Option<String>,
    pub premiumize_api_key: Option<String>,
    pub realdebrid_api_key: Option<String>,
    pub extra_slots: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadedPluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub roles: Vec<String>,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ResolvedPlayback {
    pub direct_url: String,
    pub filename: Option<String>,
    pub size_bytes: Option<u64>,
    pub headers: Vec<(String, String)>,
}

pub struct PluginHost {
    _secrets: SecretConfig,
}

impl PluginHost {
    pub async fn load_from_dir(_dir: &Path, secrets: SecretConfig) -> Result<Self> {
        Ok(Self { _secrets: secrets })
    }

    pub fn loaded_plugins(&self) -> Vec<LoadedPluginInfo> {
        Vec::new()
    }

    pub async fn fetch_feed(&self, _feed: &str, _page: u32) -> Result<Vec<MediaItem>> {
        Ok(Vec::new())
    }

    pub async fn search(&self, _query: &str, _kind: Option<MediaKind>) -> Result<Vec<MediaItem>> {
        Ok(Vec::new())
    }

    pub async fn scrape_all(
        &self,
        _ids: &ExternalIds,
        _kind: MediaKind,
        _title: &str,
        _year: Option<u16>,
        _season: Option<u16>,
        _episode: Option<u16>,
    ) -> Vec<StreamCandidate> {
        Vec::new()
    }

    pub async fn check_debrid_cache(
        &self,
        _info_hashes: &[String],
    ) -> HashMap<String, String> {
        HashMap::new()
    }

    pub async fn resolve_debrid(
        &self,
        _debrid_id: Option<&str>,
        _info_hash: &str,
        _file_idx: Option<u32>,
        _season: Option<u16>,
        _episode: Option<u16>,
    ) -> Result<ResolvedPlayback> {
        anyhow::bail!("plugin host not yet implemented")
    }
}
