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
        "Use a relative path to a regular JSON file under a non-root MCP working directory, without parent directory components.",
    )
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Export {
    List(Vec<WatchProgress>),
    Wrapped { items: Vec<WatchProgress> },
}

async fn read_file(path: &Path) -> ToolResult<Vec<WatchProgress>> {
    let root = tokio::fs::canonicalize(".").await.map_err(|_| bad_path())?;
    read_file_in(&root, path).await
}

async fn read_file_in(root: &Path, path: &Path) -> ToolResult<Vec<WatchProgress>> {
    if root.parent().is_none()
        || path.is_absolute()
        || path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(bad_path());
    }
    let path = tokio::fs::canonicalize(root.join(path))
        .await
        .map_err(|_| bad_path())?;
    if !path.starts_with(root) || !tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
        return Err(bad_path());
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    {
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(&path).await.map_err(|_| bad_path())?;
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if !opened_path(&file).await?.starts_with(root) {
        return Err(bad_path());
    }
    let meta = file.metadata().await.map_err(|_| bad_path())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(bad_path());
        }
    }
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

#[cfg(target_os = "linux")]
async fn opened_path(file: &tokio::fs::File) -> ToolResult<std::path::PathBuf> {
    use std::os::fd::AsRawFd;

    tokio::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
        .await
        .map_err(|_| bad_path())
}

#[cfg(target_os = "macos")]
async fn opened_path(file: &tokio::fs::File) -> ToolResult<std::path::PathBuf> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};

    let mut buf = [0u8; libc::MAXPATHLEN as usize];
    // SAFETY: the live file owns the descriptor and F_GETPATH writes at most MAXPATHLEN bytes.
    let ret = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) };
    if ret == -1 {
        return Err(bad_path());
    }
    let path = std::ffi::CStr::from_bytes_until_nul(&buf).map_err(|_| bad_path())?;
    if path.to_bytes().is_empty() {
        return Err(bad_path());
    }
    Ok(std::ffi::OsStr::from_bytes(path.to_bytes()).into())
}

#[cfg(windows)]
async fn opened_path(file: &tokio::fs::File) -> ToolResult<std::path::PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::{ffi::OsStringExt, io::AsRawHandle};

    const FILE_NAME_NORMALIZED: u32 = 0x0;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(
            hfile: *mut core::ffi::c_void,
            lpszfilepath: *mut u16,
            cchfilepath: u32,
            dwflags: u32,
        ) -> u32;
    }

    let handle = file.as_raw_handle();
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: `handle` belongs to the live file and `buf` holds `buf.len()` UTF-16 code units.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                FILE_NAME_NORMALIZED,
            )
        };
        if len == 0 {
            return Err(bad_path());
        }
        let len = len as usize;
        if len < buf.len() {
            return Ok(OsString::from_wide(&buf[..len]).into());
        }
        if len > 32_768 {
            return Err(bad_path());
        }
        buf.resize(len + 1, 0);
    }
}

fn with_prefix(imported: usize, start: usize) -> impl Fn(Value) -> Value {
    move |mut e| {
        e["confirmed_imported"] = json!(imported);
        e["batch_start"] = json!(start);
        e
    }
}

async fn prepare_import(args: &Value) -> ToolResult<(Vec<WatchProgress>, Vec<usize>)> {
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
    Ok((items, sizes))
}

impl McpServer {
    pub(crate) async fn import_history(&self, args: &Value) -> ToolResult {
        let (items, sizes) = prepare_import(args).await.map_err(with_prefix(0, 0))?;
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
                let res = self.send(req).await.map_err(with_prefix(imported, start))?;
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
                    })
                    .map_err(with_prefix(imported, start))?;
                imported += count as usize;
                start = end;
            }
        }
        Ok(
            json!({"parsed":items.len(),"imported":imported,"skipped":if dry_run{0}else{items.len()-imported},"dry_run":dry_run}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn history_paths_are_relative_to_a_non_root_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("history.json");
        std::fs::write(&file, "[]").unwrap();
        assert!(
            read_file_in(&root, Path::new("history.json"))
                .await
                .unwrap()
                .is_empty()
        );
        for path in [&file, Path::new("../history.json")] {
            assert_eq!(
                read_file_in(&root, path).await.unwrap_err()["code"],
                "invalid_history_path"
            );
        }
        let fs_root = root.ancestors().last().unwrap();
        assert_eq!(
            read_file_in(fs_root, file.strip_prefix(fs_root).unwrap())
                .await
                .unwrap_err()["code"],
            "invalid_history_path"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn history_verifies_where_the_open_handle_points() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let sandbox = root.join("sandbox");
        std::fs::create_dir(&sandbox).unwrap();
        let outside = root.join("outside.json");
        std::fs::write(&outside, "[]").unwrap();
        std::os::unix::fs::symlink(&outside, sandbox.join("link.json")).unwrap();
        assert_eq!(
            read_file_in(&sandbox, Path::new("link.json"))
                .await
                .unwrap_err()["code"],
            "invalid_history_path"
        );
        let file = tokio::fs::File::open(&outside).await.unwrap();
        assert_eq!(opened_path(&file).await.unwrap(), outside);
    }
}
