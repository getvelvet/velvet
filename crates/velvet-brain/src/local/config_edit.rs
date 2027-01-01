//! Atomic, comment-preserving `velvet.toml` editing for `[[local_libraries]]`.
//!
//! All mutations serialize under `config::lock_for_update`, preserve existing
//! comments and unrelated sections via `toml_edit::DocumentMut`, re-validate the
//! full library set against protected directories and overlaps before writing,
//! and return the prior raw bytes so callers can roll back on DB commit failure.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use super::{LocalLibraryConfig, LocalLibraryKind, NfoPrecedence, validate_libraries};
use crate::config;

pub(crate) const MAX_LOCAL_LIBRARIES: usize = 32;
pub(crate) const MAX_LIBRARY_ID_LEN: usize = 64;
pub(crate) const MAX_LIBRARY_NAME_LEN: usize = 128;
pub(crate) const MAX_LIBRARY_PATH_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub(crate) struct LibraryPatch {
    pub name: Option<String>,
    pub path: Option<PathBuf>,
    pub kind: Option<LocalLibraryKind>,
    pub enabled: Option<bool>,
    pub removable: Option<bool>,
    /// `None` = leave unchanged; `Some(None)` = clear sentinel; `Some(Some(s))` = set sentinel.
    pub sentinel: Option<Option<String>>,
    pub nfo_precedence: Option<NfoPrecedence>,
    pub own_tab: Option<bool>,
}

#[derive(Debug)]
pub(crate) enum LibraryEditError {
    NotFileBacked,
    InvalidInput(String),
    PolicyViolation(anyhow::Error),
    AlreadyExists(String),
    NotFound(String),
    LimitReached,
    Storage(String),
}

impl std::fmt::Display for LibraryEditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFileBacked => {
                f.write_str("running brain is not backed by a writable velvet.toml file")
            }
            Self::InvalidInput(msg) => f.write_str(msg),
            Self::PolicyViolation(err) => write!(f, "{err}"),
            Self::AlreadyExists(id) => write!(f, "local library '{id}' already exists"),
            Self::NotFound(id) => write!(f, "local library '{id}' was not found"),
            Self::LimitReached => {
                write!(
                    f,
                    "at most {MAX_LOCAL_LIBRARIES} local libraries are supported"
                )
            }
            Self::Storage(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for LibraryEditError {}

/// Validate an existing library ID (from path parameters for PATCH/DELETE/rescan).
/// Accepts legacy hand-written IDs in `velvet.toml` (up to 128 bytes, no control chars
/// or path separators), while new IDs use the stricter slug validator [`validate_library_id`].
pub(crate) fn validate_existing_library_id(id: &str) -> Result<&str, LibraryEditError> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains(['/', '\\', '\0'])
        || trimmed.chars().any(char::is_control)
    {
        return Err(LibraryEditError::InvalidInput(
            "library id must be 1-128 characters without control characters or path separators"
                .into(),
        ));
    }
    Ok(trimmed)
}

pub(crate) fn validate_library_id(id: &str) -> Result<&str, LibraryEditError> {
    let trimmed = id.trim();
    let mut bytes = trimmed.bytes();
    let first_ok = bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if !first_ok
        || trimmed.len() > MAX_LIBRARY_ID_LEN
        || !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
    {
        return Err(LibraryEditError::InvalidInput(format!(
            "library id must be 1-{MAX_LIBRARY_ID_LEN} lowercase letters, digits, hyphens, or underscores starting with a letter or digit"
        )));
    }
    Ok(trimmed)
}

pub(crate) fn validate_library_name(raw: &str) -> Result<String, LibraryEditError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_LIBRARY_NAME_LEN
        || trimmed.chars().any(is_disallowed_display_char)
    {
        return Err(LibraryEditError::InvalidInput(format!(
            "library name must be 1-{MAX_LIBRARY_NAME_LEN} bytes without control or directional override characters"
        )));
    }
    Ok(trimmed.to_owned())
}

pub(crate) fn validate_library_path_raw(raw: &str) -> Result<PathBuf, LibraryEditError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_LIBRARY_PATH_BYTES
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_control)
    {
        return Err(LibraryEditError::InvalidInput(format!(
            "library path must be a non-empty path up to {MAX_LIBRARY_PATH_BYTES} bytes without NUL or control characters"
        )));
    }
    Ok(PathBuf::from(trimmed))
}

pub(crate) fn validate_sentinel_raw(
    raw: Option<String>,
) -> Result<Option<String>, LibraryEditError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 128
        || !trimmed.starts_with('.')
        || trimmed.contains(['/', '\\', '\0'])
        || trimmed.chars().any(char::is_control)
        || trimmed == "."
        || trimmed == ".."
    {
        return Err(LibraryEditError::InvalidInput(
            "sentinel must be a single dot-prefixed filename (e.g. .velvet-mounted) without path separators".into(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

fn is_disallowed_display_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
        )
}

pub(crate) fn slugify_library_id(name: &str, existing: &[LocalLibraryConfig]) -> String {
    let mut base = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !base.is_empty() && !last_dash {
            base.push('-');
            last_dash = true;
        }
        if base.len() >= 48 {
            break;
        }
    }
    let base = base.trim_matches('-');
    let stem = if base.is_empty() { "library" } else { base };
    let taken = |cand: &str| existing.iter().any(|lib| lib.id == cand);
    if !taken(stem) {
        return stem.to_owned();
    }
    for n in 2..10_000 {
        let suffix = format!("-{n}");
        let prefix_len = stem.len().min(MAX_LIBRARY_ID_LEN - suffix.len());
        let candidate = format!("{}{}", stem[..prefix_len].trim_end_matches('-'), suffix);
        if !taken(&candidate) {
            return candidate;
        }
    }
    format!(
        "library-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    )
}

/// Resolve a configured `velvet.toml` path (following a symlink alias if one
/// exists) so file locks and atomic replacements target the real backing file.
pub(crate) fn resolve_config_target(config_path: &Path) -> PathBuf {
    match fs::canonicalize(config_path) {
        Ok(real) => real,
        Err(_) => config_path.to_path_buf(),
    }
}

#[derive(Debug)]
pub(crate) struct TomlSnapshot {
    pub target_path: PathBuf,
    pub previous_bytes: Option<Vec<u8>>,
    pub libraries: Vec<LocalLibraryConfig>,
    pub affected: Option<LocalLibraryConfig>,
}

pub(crate) enum TomlOp {
    Add(LocalLibraryConfig),
    Patch { id: String, patch: LibraryPatch },
    Remove { id: String },
}

/// Acquire the `velvet.toml` lock, apply a validated `[[local_libraries]]`
/// mutation atomically, and return the lock handle + rollback snapshot so the
/// caller can commit the matching Turso transaction while still holding the lock.
pub(crate) fn commit_toml_edit(
    config_path: &Path,
    protected: &[PathBuf],
    op: TomlOp,
) -> Result<(fs::File, TomlSnapshot), LibraryEditError> {
    let target_path = resolve_config_target(config_path);
    let lock = config::lock_for_update(&target_path)
        .map_err(|e| LibraryEditError::Storage(format!("could not lock config file: {e}")))?;

    let (previous_bytes, mut doc) = match fs::read(&target_path) {
        Ok(raw) => {
            let text = String::from_utf8(raw.clone())
                .map_err(|_| LibraryEditError::Storage("velvet.toml is not valid UTF-8".into()))?;
            let parsed = text.parse::<toml_edit::DocumentMut>().map_err(|_| {
                LibraryEditError::Storage("velvet.toml has invalid TOML syntax".into())
            })?;
            (Some(raw), parsed)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => (None, toml_edit::DocumentMut::new()),
        Err(err) => {
            return Err(LibraryEditError::Storage(format!(
                "could not read velvet.toml: {err}"
            )));
        }
    };

    let current = parse_libraries_from_doc(&doc).map_err(|e| {
        LibraryEditError::Storage(format!("invalid local_libraries in velvet.toml: {e}"))
    })?;

    let affected = match op {
        TomlOp::Add(cfg) => {
            if current.len() >= MAX_LOCAL_LIBRARIES {
                return Err(LibraryEditError::LimitReached);
            }
            if current.iter().any(|l| l.id == cfg.id) {
                return Err(LibraryEditError::AlreadyExists(cfg.id));
            }
            let array = ensure_libraries_array_mut(&mut doc)?;
            array.push(library_to_table(&cfg)?);
            Some(cfg)
        }
        TomlOp::Patch { id, patch } => {
            let Some(prev) = current.iter().find(|l| l.id == id).cloned() else {
                return Err(LibraryEditError::NotFound(id));
            };
            let mut next = prev.clone();
            if let Some(name) = patch.name {
                next.name = name;
            }
            if let Some(path) = patch.path {
                next.path = path;
            }
            if let Some(kind) = patch.kind {
                next.kind = kind;
            }
            if let Some(enabled) = patch.enabled {
                next.enabled = enabled;
            }
            if let Some(removable) = patch.removable {
                next.removable = removable;
            }
            if let Some(sentinel) = patch.sentinel {
                next.sentinel = sentinel;
            }
            if let Some(precedence) = patch.nfo_precedence {
                next.nfo_precedence = precedence;
            }
            if let Some(own_tab) = patch.own_tab {
                next.own_tab = own_tab;
            }
            update_library_in_doc(&mut doc, &id, &next)?;
            Some(next)
        }
        TomlOp::Remove { id } => {
            if !current.iter().any(|l| l.id == id) {
                return Err(LibraryEditError::NotFound(id));
            }
            remove_library_from_doc(&mut doc, &id)?;
            None
        }
    };

    let next_libraries = parse_libraries_from_doc(&doc)
        .map_err(|e| LibraryEditError::Storage(format!("generated invalid TOML: {e}")))?;

    // Validate the COMPLETE library list against protected roots & overlaps before writing!
    if let Err(err) = validate_libraries(&next_libraries, protected) {
        return Err(LibraryEditError::PolicyViolation(err));
    }

    config::write_brain_config_atomic(&target_path, &doc)
        .map_err(|e| LibraryEditError::Storage(format!("could not write velvet.toml: {e}")))?;

    Ok((
        lock,
        TomlSnapshot {
            target_path,
            previous_bytes,
            libraries: next_libraries,
            affected,
        },
    ))
}

/// Restore `velvet.toml` to its prior bytes if the database commit failed.
/// Must be called while still holding the file lock returned by `commit_toml_edit`.
pub(crate) fn rollback_toml_edit(snapshot: &TomlSnapshot) -> Result<()> {
    match &snapshot.previous_bytes {
        Some(bytes) => config::write_atomic(&snapshot.target_path, bytes, false).map(|_| ()),
        None => match fs::remove_file(&snapshot.target_path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.into()),
        },
    }
}

/// Read and validate `[[local_libraries]]` directly from `velvet.toml` while
/// returning the held file lock so the caller can commit DB transitions atomically.
pub(crate) fn read_libraries_from_disk_locked(
    config_path: &Path,
    protected: &[PathBuf],
) -> Result<(fs::File, Vec<LocalLibraryConfig>)> {
    let target_path = resolve_config_target(config_path);
    let lock = config::lock_for_update(&target_path)?;
    let text = match fs::read_to_string(&target_path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok((lock, Vec::new())),
        Err(err) => return Err(err).context("read velvet.toml"),
    };
    let doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|_| anyhow!("invalid velvet.toml syntax"))?;
    let libraries = parse_libraries_from_doc(&doc)?;
    validate_libraries(&libraries, protected)?;
    Ok((lock, libraries))
}

#[derive(serde::Deserialize, Default)]
struct LibrariesOnlyFile {
    #[serde(default)]
    local_libraries: Vec<LocalLibraryConfig>,
}

fn parse_libraries_from_doc(doc: &toml_edit::DocumentMut) -> Result<Vec<LocalLibraryConfig>> {
    let parsed: LibrariesOnlyFile = toml::from_str(&doc.to_string())
        .map_err(|_| anyhow!("TOML syntax or type error in local_libraries"))?;
    Ok(parsed.local_libraries)
}

fn ensure_libraries_array_mut(
    doc: &mut toml_edit::DocumentMut,
) -> Result<&mut toml_edit::ArrayOfTables, LibraryEditError> {
    if let Some(existing) = doc.get("local_libraries") {
        // Accept `local_libraries = []` and upgrade it cleanly to `[[local_libraries]]`.
        if existing.as_array().is_some_and(|arr| arr.is_empty()) {
            doc.remove("local_libraries");
        }
    }
    let item = doc
        .entry("local_libraries")
        .or_insert_with(|| toml_edit::Item::ArrayOfTables(toml_edit::ArrayOfTables::new()));
    item.as_array_of_tables_mut().ok_or_else(|| {
        LibraryEditError::Storage(
            "local_libraries in velvet.toml must be an array of tables ([[local_libraries]])"
                .into(),
        )
    })
}

fn library_to_table(cfg: &LocalLibraryConfig) -> Result<toml_edit::Table, LibraryEditError> {
    let path_str = cfg
        .path
        .to_str()
        .ok_or_else(|| LibraryEditError::InvalidInput("library path must be valid UTF-8".into()))?;
    let mut table = toml_edit::Table::new();
    table.insert("id", toml_edit::value(cfg.id.as_str()));
    table.insert("name", toml_edit::value(cfg.name.as_str()));
    table.insert("path", toml_edit::value(path_str));
    table.insert("kind", toml_edit::value(cfg.kind.as_str()));
    table.insert("enabled", toml_edit::value(cfg.enabled));
    if cfg.removable {
        table.insert("removable", toml_edit::value(true));
    }
    if let Some(sentinel) = &cfg.sentinel {
        table.insert("sentinel", toml_edit::value(sentinel.as_str()));
    }
    if !cfg.nfo_precedence.is_default() {
        table.insert(
            "nfo_precedence",
            toml_edit::value(cfg.nfo_precedence.as_str()),
        );
    }
    if cfg.own_tab {
        table.insert("own_tab", toml_edit::value(true));
    }
    Ok(table)
}

fn set_table_value(table: &mut toml_edit::Table, key: &str, value: impl Into<toml_edit::Value>) {
    let mut val = value.into();
    if let Some(prev) = table.get(key).and_then(toml_edit::Item::as_value) {
        *val.decor_mut() = prev.decor().clone();
    }
    table.insert(key, toml_edit::Item::Value(val));
}

fn update_library_in_doc(
    doc: &mut toml_edit::DocumentMut,
    id: &str,
    next: &LocalLibraryConfig,
) -> Result<(), LibraryEditError> {
    let path_str = next
        .path
        .to_str()
        .ok_or_else(|| LibraryEditError::InvalidInput("library path must be valid UTF-8".into()))?;
    let array = doc
        .get_mut("local_libraries")
        .and_then(toml_edit::Item::as_array_of_tables_mut)
        .ok_or_else(|| LibraryEditError::NotFound(id.to_owned()))?;
    for table in array.iter_mut() {
        if table.get("id").and_then(toml_edit::Item::as_str) == Some(id) {
            set_table_value(table, "name", next.name.as_str());
            set_table_value(table, "path", path_str);
            set_table_value(table, "kind", next.kind.as_str());
            set_table_value(table, "enabled", next.enabled);
            if next.removable || table.contains_key("removable") {
                set_table_value(table, "removable", next.removable);
            }
            match &next.sentinel {
                Some(s) => set_table_value(table, "sentinel", s.as_str()),
                None => {
                    table.remove("sentinel");
                }
            }
            if next.nfo_precedence.is_default() {
                table.remove("nfo_precedence");
            } else {
                set_table_value(table, "nfo_precedence", next.nfo_precedence.as_str());
            }
            // Like `nfo_precedence`: older builds refuse a key they don't know.
            if next.own_tab {
                set_table_value(table, "own_tab", true);
            } else {
                table.remove("own_tab");
            }
            return Ok(());
        }
    }
    Err(LibraryEditError::NotFound(id.to_owned()))
}

fn remove_library_from_doc(
    doc: &mut toml_edit::DocumentMut,
    id: &str,
) -> Result<(), LibraryEditError> {
    let Some(array) = doc
        .get_mut("local_libraries")
        .and_then(toml_edit::Item::as_array_of_tables_mut)
    else {
        return Err(LibraryEditError::NotFound(id.to_owned()));
    };
    let mut found = None;
    for (idx, table) in array.iter().enumerate() {
        if table.get("id").and_then(toml_edit::Item::as_str) == Some(id) {
            found = Some(idx);
            break;
        }
    }
    let Some(idx) = found else {
        return Err(LibraryEditError::NotFound(id.to_owned()));
    };
    array.remove(idx);
    if array.is_empty() {
        doc.remove("local_libraries");
    }
    Ok(())
}

/// Convenience helper for offline CLI `library` edits (no running Brain).
pub(crate) fn apply_offline_edit(
    config_path: &Path,
    protected: &[PathBuf],
    op: TomlOp,
) -> Result<TomlSnapshot, LibraryEditError> {
    let (_lock, snapshot) = commit_toml_edit(config_path, protected, op)?;
    ensure_regular_or_missing(&snapshot.target_path)?;
    Ok(snapshot)
}

fn ensure_regular_or_missing(path: &Path) -> Result<(), LibraryEditError> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(()),
        Ok(_) => Err(LibraryEditError::Storage(
            "config path is not a regular file".into(),
        )),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(LibraryEditError::Storage(format!(
            "stat config failed: {e}"
        ))),
    }
}
