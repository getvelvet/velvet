use crate::{
    McpServer,
    tools::{ToolResult, error},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Component, Path};
use tokio::io::AsyncReadExt;
use velvet_proto::WatchProgress;

const MAX_FILE: u64 = 50 * 1024 * 1024;
const MAX_BATCH_BYTES: usize = 1024 * 1024;

fn bad_history() -> Value {
    error(
        "invalid_history",
        "Invalid canonical watch history",
        "Check the export format, timestamps, media IDs and progress values.",
    )
}
fn bad_path() -> Value {
    error(
        "invalid_history_path",
        "Cannot read this history file",
        "Use a regular JSON file under the MCP working directory, without parent directory components.",
    )
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Export {
    List(Vec<WatchProgress>),
    Wrapped { items: Vec<WatchProgress> },
}

async fn read_file(path: &Path) -> ToolResult<Vec<WatchProgress>> {
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(bad_path());
    }
    let root = tokio::fs::canonicalize(".").await.map_err(|_| bad_path())?;
    let path = tokio::fs::canonicalize(path)
        .await
        .map_err(|_| bad_path())?;
    if !path.starts_with(&root) || !tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
        return Err(bad_path());
    }
    let file = tokio::fs::File::open(&path).await.map_err(|_| bad_path())?;
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let opened = tokio::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .await
            .map_err(|_| bad_path())?;
        if !opened.starts_with(root) {
            return Err(bad_path());
        }
    }
    let meta = file.metadata().await.map_err(|_| bad_path())?;
    if !meta.is_file() {
        return Err(bad_path());
    }
    let oversized = || {
        error(
            "history_too_large",
            "History file exceeds 50 MiB",
            "Split the export before importing.",
        )
    };
    if meta.len() > MAX_FILE {
        return Err(oversized());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| bad_path())?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(oversized());
    }
    match serde_json::from_slice(&bytes).map_err(|_| bad_history())? {
        Export::List(items) | Export::Wrapped { items } => Ok(items),
    }
}

impl McpServer {
    pub(crate) async fn import_history(&self, args: &Value) -> ToolResult {
        let items: Vec<WatchProgress> = if let Some(path) = args["path"].as_str() {
            read_file(Path::new(path)).await?
        } else {
            serde_json::from_value(args["entries"].clone()).map_err(|_| bad_history())?
        };
        // Validate the entire export before writing the first batch.
        let mut sizes = Vec::with_capacity(items.len());
        for item in &items {
            if item.media_id.trim().is_empty()
                || item.title.trim().is_empty()
                || !(0.0..=100.0).contains(&item.percent)
                || item.position_secs < 0.0
                || item.duration_secs.is_some_and(|d| d < 0.0)
            {
                return Err(bad_history());
            }
            let size = serde_json::to_vec(item).map_err(|_| bad_history())?.len() + 1;
            if size + 2 > MAX_BATCH_BYTES {
                return Err(bad_history());
            }
            sizes.push(size);
        }
        let dry_run = args["dry_run"] == true;
        let mut imported = 0;
        if !dry_run {
            let mut start = 0;
            while start < items.len() {
                let mut end = start;
                let mut bytes = 2;
                while end < items.len()
                    && end - start < 500
                    && bytes + sizes[end] <= MAX_BATCH_BYTES
                {
                    bytes += sizes[end];
                    end += 1;
                }
                let req = self
                    .request(reqwest::Method::POST, "api/v1/progress/batch")
                    .json(&items[start..end]);
                let res = self.send(req).await.map_err(|mut e| {
                    e["confirmed_imported"] = json!(imported);
                    e["batch_start"] = json!(start);
                    e
                })?;
                let count = res["upserted"]
                    .as_u64()
                    .filter(|n| {
                        *n <= (end - start) as u64
                            && res["received"] == end - start
                            && res["ok"] == true
                    })
                    .ok_or_else(|| {
                        error(
                            "invalid_import_receipt",
                            "Unrecognized import receipt",
                            "Check watch history before retrying.",
                        )
                    })?;
                imported += count as usize;
                start = end;
            }
        }
        Ok(
            json!({"parsed":items.len(),"imported":imported,"skipped":if dry_run{0}else{items.len()-imported},"dry_run":dry_run}),
        )
    }
}
