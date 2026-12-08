//! Hardened SHA256SUMS parser and exact-allowlist release archive extractor
//! for `.tar.gz` (Linux/macOS) and `.zip` (Windows).
//!
//! Security invariants:
//! - Archive entry names are NEVER joined onto a destination filesystem path.
//!   Only an exact allowlist of release files is extracted into memory/staging.
//! - Rejects path traversal, symlinks (other than the expected `velvet` alias in
//!   Unix tarballs, which is ignored and recreated locally), hardlinks, encrypted
//!   zip entries, duplicate entries (case-insensitively on zip), oversized archives,
//!   and trailing non-zero tar data.
//! - Pure-Rust ZIP central-directory reader using `flate2` + `crc32fast`, verified
//!   on all platforms in unit tests.

use std::collections::{BTreeMap, HashSet};
use std::io::{Cursor, Read};

use anyhow::{Context, Result, bail, ensure};
use flate2::read::{DeflateDecoder, MultiGzDecoder};
use velvet_plugins::{MAX_PLUGIN_FILE_BYTES, MAX_PLUGINS};

pub(crate) const MAX_SHA256SUMS_BYTES: usize = 64 * 1024;
const MAX_SHA256SUMS_LINES: usize = 256;
pub(super) const MAX_ARCHIVE_DOWNLOAD_BYTES: u64 = 200 * 1024 * 1024;
pub(super) const MAX_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const MAX_PLUGIN_UNPACKED_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_PLUGIN_ARCHIVE_ENTRIES: usize = 256;
const MAX_BINARY_BYTES: u64 = 160 * 1024 * 1024;
const MAX_VERSION_FILE_BYTES: u64 = 256;
const MAX_ARCHIVE_ENTRIES: usize = 64;
pub(crate) const PLUGIN_SUFFIX: &str = ".component.wasm";
/// Wasm Component Model binary preamble (`\0asm` + version `0x0001_000d` little-endian).
pub(crate) const WASM_COMPONENT_MAGIC: &[u8; 8] = b"\0asm\x0d\x00\x01\x00";

pub(crate) fn checked_plugin_id(id: &str) -> Result<&str> {
    let mut bytes = id.bytes();
    let first_ok = bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    ensure!(
        first_ok
            && id.len() <= 64
            && bytes
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')),
        "plugin id must start with a lowercase letter or digit and contain only lowercase letters, digits, hyphens, or underscores"
    );
    Ok(id)
}

pub(crate) fn checked_plugin_filename(name: &str) -> Result<&str> {
    let id = name
        .strip_suffix(PLUGIN_SUFFIX)
        .context("expected a .component.wasm filename")?;
    checked_plugin_id(id)?;
    Ok(name)
}

fn checked_id(id: &str) -> Result<&str> {
    checked_plugin_id(id)
}

#[derive(Debug)]
pub(super) struct ExtractedRelease {
    pub primary_binary: Vec<u8>,
    pub windowless_binary: Option<Vec<u8>>,
    pub version_file: Option<String>,
    pub plugins: BTreeMap<String, Vec<u8>>,
}

/// Strictly parse `SHA256SUMS.txt` and return the unique 32-byte SHA-256 digest for `asset_name`.
///
/// Rejects malformed lines, NUL bytes, path separators in names, duplicate filenames anywhere
/// in the manifest, or missing/duplicate entries for `asset_name`.
pub(crate) fn parse_sha256sums(raw: &[u8], asset_name: &str) -> Result<[u8; 32]> {
    ensure!(
        raw.len() <= MAX_SHA256SUMS_BYTES,
        "SHA256SUMS.txt exceeds {MAX_SHA256SUMS_BYTES} bytes"
    );
    ensure!(
        !raw.contains(&0),
        "SHA256SUMS.txt contains invalid NUL bytes"
    );
    let text = std::str::from_utf8(raw).context("SHA256SUMS.txt must be valid UTF-8")?;

    let mut seen_names = HashSet::new();
    let mut matched: Option<[u8; 32]> = None;
    let mut line_count = 0usize;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        line_count += 1;
        ensure!(
            line_count <= MAX_SHA256SUMS_LINES,
            "SHA256SUMS.txt has too many entries"
        );
        // Expected standard coreutils / shasum format:
        //   <64 hex><two spaces><filename>
        // or binary-mode:
        //   <64 hex> *<filename>
        ensure!(
            line.is_ascii() && line.len() >= 67,
            "malformed line in SHA256SUMS.txt"
        );
        let hex_part = &line[..64];
        ensure!(
            hex_part.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid hex digest in SHA256SUMS.txt"
        );
        let sep = &line[64..66];
        ensure!(
            sep == "  " || sep == " *",
            "malformed separator in SHA256SUMS.txt"
        );
        let name = &line[66..];
        ensure!(
            !name.is_empty()
                && name.len() <= 128
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')),
            "unsafe filename in SHA256SUMS.txt"
        );
        ensure!(
            seen_names.insert(name.to_owned()),
            "duplicate entry in SHA256SUMS.txt"
        );
        if name == asset_name {
            let mut digest = [0u8; 32];
            hex::decode_to_slice(hex_part, &mut digest)
                .context("invalid hex digest in SHA256SUMS.txt")?;
            matched = Some(digest);
        }
    }

    matched.with_context(|| format!("SHA256SUMS.txt has no entry for {asset_name}"))
}

/// Extract allowlisted release files from a `.tar.gz` archive (Linux/macOS).
pub(super) fn extract_release_tar_gz(bytes: &[u8], pkg_root: &str) -> Result<ExtractedRelease> {
    let decoder = MultiGzDecoder::new(bytes).take(MAX_UNPACKED_BYTES + 1);
    let mut archive = tar::Archive::new(decoder);

    let mut primary_binary: Option<Vec<u8>> = None;
    let mut version_file: Option<String> = None;
    let mut plugins: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut seen_paths = HashSet::new();
    let mut total_extracted: u64 = 0;

    let expected_bin = format!("{pkg_root}/velvet-brain");
    let expected_alias = format!("{pkg_root}/velvet");
    let expected_version = format!("{pkg_root}/VERSION");
    let plugins_prefix = format!("{pkg_root}/plugins/");

    for (index, entry) in archive.entries()?.raw(true).enumerate() {
        ensure!(
            index < MAX_ARCHIVE_ENTRIES,
            "release archive has too many entries"
        );
        let entry = entry.context("corrupt tar entry")?;
        let kind = entry.header().entry_type();
        // macOS BSD `tar` emits PAX `x` headers for `com.apple.provenance` / xattrs.
        // Permit metadata-only PAX `x` headers (xattr/timestamps only), while still
        // rejecting any `path`/`linkpath`/`size` override or GNU/global extensions.
        if kind == tar::EntryType::XHeader {
            validate_pax_metadata_only(entry)?;
            continue;
        }
        ensure!(
            !matches!(
                kind,
                tar::EntryType::GNULongName
                    | tar::EntryType::GNULongLink
                    | tar::EntryType::XGlobalHeader
            ),
            "unsupported extended tar header in release archive"
        );

        let raw_path = entry.path_bytes();
        let path = std::str::from_utf8(&raw_path).context("archive path must be UTF-8")?;
        let norm = path.trim_end_matches('/');

        // macOS `tar` also emits AppleDouble `._*` regular files (including top-level
        // `._<pkg_root>`) when files carry macOS xattrs. Skip them safely.
        if kind.is_file() && is_apple_double_entry(norm, pkg_root) {
            continue;
        }

        validate_archive_path(norm, pkg_root)?;

        if kind.is_dir() {
            continue;
        }
        if kind.is_symlink() {
            // Release tarballs include `velvet-brain-<target>/velvet -> velvet-brain`.
            // We validate it strictly and recreate the symlink ourselves locally.
            let link = entry
                .link_name_bytes()
                .context("missing symlink target in release archive")?;
            let link = std::str::from_utf8(&link).context("symlink target must be UTF-8")?;
            ensure!(
                norm == expected_alias && link == "velvet-brain",
                "unexpected symlink in release archive"
            );
            ensure!(
                seen_paths.insert(norm.to_owned()),
                "duplicate entry in release archive"
            );
            continue;
        }
        ensure!(kind.is_file(), "unsupported entry type in release archive");
        ensure!(
            seen_paths.insert(norm.to_owned()),
            "duplicate entry in release archive"
        );

        let declared_size = entry.size();
        if norm == expected_bin {
            ensure!(
                declared_size > 0 && declared_size <= MAX_BINARY_BYTES,
                "velvet-brain binary size out of bounds"
            );
            let data = read_exact_bounded(entry, declared_size, MAX_BINARY_BYTES)?;
            total_extracted = total_extracted.saturating_add(data.len() as u64);
            ensure!(
                total_extracted <= MAX_UNPACKED_BYTES,
                "release archive exceeds unpacked size limit"
            );
            primary_binary = Some(data);
        } else if norm == expected_version {
            ensure!(
                declared_size <= MAX_VERSION_FILE_BYTES,
                "VERSION file exceeds size limit"
            );
            let data = read_exact_bounded(entry, declared_size, MAX_VERSION_FILE_BYTES)?;
            let text = std::str::from_utf8(&data)
                .context("VERSION file must be UTF-8")?
                .trim()
                .to_owned();
            ensure!(!text.is_empty(), "VERSION file is empty");
            version_file = Some(text);
        } else if let Some(file_name) = norm.strip_prefix(&plugins_prefix)
            && !file_name.contains('/')
            && let Some(id) = file_name.strip_suffix(PLUGIN_SUFFIX)
        {
            checked_id(id)?;
            let file_name = file_name.to_owned();
            ensure!(
                declared_size <= MAX_PLUGIN_FILE_BYTES,
                "plugin {file_name} exceeds size limit"
            );
            let data = read_exact_bounded(entry, declared_size, MAX_PLUGIN_FILE_BYTES)?;
            ensure!(
                data.starts_with(b"\0asm"),
                "plugin {file_name} is missing Wasm magic bytes"
            );
            total_extracted = total_extracted.saturating_add(data.len() as u64);
            ensure!(
                total_extracted <= MAX_UNPACKED_BYTES,
                "release archive exceeds unpacked size limit"
            );
            plugins.insert(file_name, data);
        }
    }

    // Read the gzip trailer and ensure no trailing payload follows the tar EOF marker.
    let mut reader = archive.into_inner();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ensure!(
            buf[..n].iter().all(|&b| b == 0),
            "unexpected data after tar end marker"
        );
    }
    ensure!(
        reader.limit() > 0,
        "release archive exceeds {MAX_UNPACKED_BYTES} unpacked bytes"
    );

    let primary_binary =
        primary_binary.with_context(|| format!("release archive is missing {expected_bin}"))?;

    Ok(ExtractedRelease {
        primary_binary,
        windowless_binary: None,
        version_file,
        plugins,
    })
}

/// Extract allowlisted release files from a `.zip` archive (Windows).
///
/// Parses the ZIP Central Directory directly (preventing local-header spoofing),
/// rejects encrypted entries, Unix symlinks, case-insensitive duplicates, and
/// zip bombs, and verifies CRC-32 and exact uncompressed byte counts.
pub(super) fn extract_release_zip(bytes: &[u8], pkg_root: &str) -> Result<ExtractedRelease> {
    const EOCD_SIG: u32 = 0x0605_4b50;
    const CD_SIG: u32 = 0x0201_4b50;
    const LFH_SIG: u32 = 0x0403_4b50;

    ensure!(bytes.len() >= 22, "zip archive is too small");

    // Locate End of Central Directory record (within last 64 KiB + 22 bytes).
    let min_pos = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    for pos in (min_pos..=bytes.len() - 22).rev() {
        if read_u32_le(bytes, pos)? == EOCD_SIG {
            let comment_len = usize::from(read_u16_le(bytes, pos + 20)?);
            if pos + 22 + comment_len == bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd_pos = eocd_pos.context("zip archive is missing End of Central Directory record")?;

    let disk_num = read_u16_le(bytes, eocd_pos + 4)?;
    let cd_disk = read_u16_le(bytes, eocd_pos + 6)?;
    let entries_on_disk = read_u16_le(bytes, eocd_pos + 8)?;
    let total_entries = read_u16_le(bytes, eocd_pos + 10)?;
    let cd_size = read_u32_le(bytes, eocd_pos + 12)? as usize;
    let cd_offset = read_u32_le(bytes, eocd_pos + 16)? as usize;

    ensure!(
        disk_num == 0 && cd_disk == 0 && entries_on_disk == total_entries,
        "multi-disk zip archives are not supported"
    );
    ensure!(
        total_entries != 0xFFFF && cd_size != 0xFFFF_FFFF && cd_offset != 0xFFFF_FFFF,
        "zip64 archives are not supported"
    );
    ensure!(
        usize::from(total_entries) <= MAX_ARCHIVE_ENTRIES,
        "release zip archive has too many entries"
    );
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&end| end <= eocd_pos)
        .context("corrupt zip central directory bounds")?;

    let expected_bin = format!("{pkg_root}/velvet-brain.exe");
    let expected_win_bin = format!("{pkg_root}/velvet-brainw.exe");
    let expected_version = format!("{pkg_root}/VERSION");
    let plugins_prefix = format!("{pkg_root}/plugins/");

    let mut primary_binary: Option<Vec<u8>> = None;
    let mut windowless_binary: Option<Vec<u8>> = None;
    let mut version_file: Option<String> = None;
    let mut plugins: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut seen_lower = HashSet::new();
    let mut data_ranges: Vec<(usize, usize)> = Vec::new();
    let mut total_extracted: u64 = 0;

    let mut cursor = cd_offset;
    for _ in 0..total_entries {
        ensure!(
            cursor + 46 <= cd_end,
            "truncated zip central directory entry"
        );
        ensure!(
            read_u32_le(bytes, cursor)? == CD_SIG,
            "corrupt zip central directory signature"
        );

        let version_made_by = read_u16_le(bytes, cursor + 4)?;
        let flags = read_u16_le(bytes, cursor + 8)?;
        let method = read_u16_le(bytes, cursor + 10)?;
        let expected_crc = read_u32_le(bytes, cursor + 16)?;
        let comp_size = read_u32_le(bytes, cursor + 20)? as usize;
        let uncomp_size = u64::from(read_u32_le(bytes, cursor + 24)?);
        let name_len = usize::from(read_u16_le(bytes, cursor + 28)?);
        let extra_len = usize::from(read_u16_le(bytes, cursor + 30)?);
        let comment_len = usize::from(read_u16_le(bytes, cursor + 32)?);
        let external_attr = read_u32_le(bytes, cursor + 38)?;
        let local_offset = read_u32_le(bytes, cursor + 42)? as usize;

        ensure!(
            (flags & 0x0001) == 0,
            "encrypted zip entries are not supported"
        );
        // Reject Unix symlinks encoded in external file attributes (version_made_by host == 3).
        let unix_mode = (external_attr >> 16) & 0o170000;
        if (version_made_by >> 8) == 3 && unix_mode == 0o120000 {
            bail!("symlinks are not permitted in Windows release zip");
        }

        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        let entry_end = name_end + extra_len + comment_len;
        ensure!(
            entry_end <= cd_end,
            "truncated zip central directory metadata"
        );
        let name = std::str::from_utf8(&bytes[name_start..name_end])
            .context("zip entry name must be UTF-8")?;
        cursor = entry_end;

        let is_dir = name.ends_with('/');
        let norm = name.trim_end_matches('/');
        validate_archive_path(norm, pkg_root)?;
        ensure!(
            seen_lower.insert(norm.to_ascii_lowercase()),
            "duplicate entry in release zip archive"
        );
        if is_dir {
            continue;
        }

        enum Target {
            PrimaryBin,
            WindowlessBin,
            Version,
            Plugin(String),
            Skip,
        }

        let target = if norm == expected_bin {
            Target::PrimaryBin
        } else if norm == expected_win_bin {
            Target::WindowlessBin
        } else if norm == expected_version {
            Target::Version
        } else if let Some(file_name) = norm.strip_prefix(&plugins_prefix)
            && !file_name.contains('/')
            && let Some(id) = file_name.strip_suffix(PLUGIN_SUFFIX)
        {
            checked_id(id)?;
            Target::Plugin(file_name.to_owned())
        } else {
            Target::Skip
        };

        if matches!(target, Target::Skip) {
            continue;
        }

        let entry_cap = match target {
            Target::PrimaryBin | Target::WindowlessBin => MAX_BINARY_BYTES,
            Target::Version => MAX_VERSION_FILE_BYTES,
            Target::Plugin(_) => MAX_PLUGIN_FILE_BYTES,
            Target::Skip => unreachable!(),
        };
        ensure!(
            uncomp_size <= entry_cap,
            "zip entry {norm} exceeds size limit"
        );

        // Read & verify Local File Header matches Central Directory before decompressing.
        ensure!(
            local_offset + 30 <= cd_offset,
            "corrupt zip local header offset"
        );
        ensure!(
            read_u32_le(bytes, local_offset)? == LFH_SIG,
            "corrupt zip local file header signature"
        );
        let lfh_flags = read_u16_le(bytes, local_offset + 6)?;
        let lfh_method = read_u16_le(bytes, local_offset + 8)?;
        ensure!(
            (lfh_flags & 0x0001) == 0 && lfh_method == method,
            "zip local header flags or compression method mismatch"
        );
        let lfh_name_len = usize::from(read_u16_le(bytes, local_offset + 26)?);
        let lfh_extra_len = usize::from(read_u16_le(bytes, local_offset + 28)?);
        let lfh_name_start = local_offset + 30;
        let lfh_name_end = lfh_name_start
            .checked_add(lfh_name_len)
            .filter(|&end| end <= cd_offset)
            .context("zip local header name out of bounds")?;
        ensure!(
            &bytes[lfh_name_start..lfh_name_end] == name.as_bytes(),
            "zip local file header name does not match central directory"
        );
        let data_start = lfh_name_end
            .checked_add(lfh_extra_len)
            .context("zip local header overflow")?;
        let data_end = data_start
            .checked_add(comp_size)
            .filter(|&end| end <= cd_offset)
            .context("zip entry data out of bounds")?;
        // Reject overlapping zip entry ranges (zip-bomb technique).
        ensure!(
            !data_ranges
                .iter()
                .any(|&(s, e)| local_offset < e && s < data_end),
            "overlapping zip entry data ranges"
        );
        data_ranges.push((local_offset, data_end));
        let compressed = &bytes[data_start..data_end];

        let remaining_budget = MAX_UNPACKED_BYTES.saturating_sub(total_extracted);
        let effective_cap = entry_cap.min(remaining_budget);

        let unpacked = match method {
            0 => {
                ensure!(
                    comp_size as u64 == uncomp_size && uncomp_size <= effective_cap,
                    "stored zip entry size mismatch or budget exceeded"
                );
                compressed.to_vec()
            }
            8 => {
                let mut decoder = DeflateDecoder::new(Cursor::new(compressed));
                let out = read_exact_bounded(&mut decoder, uncomp_size, effective_cap)?;
                ensure!(
                    decoder.total_out() == uncomp_size && decoder.total_in() == comp_size as u64,
                    "deflate zip stream length mismatch"
                );
                out
            }
            other => bail!("unsupported zip compression method {other}"),
        };

        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&unpacked);
        ensure!(
            hasher.finalize() == expected_crc,
            "CRC-32 mismatch for zip entry {norm}"
        );

        total_extracted = total_extracted.saturating_add(unpacked.len() as u64);
        ensure!(
            total_extracted <= MAX_UNPACKED_BYTES,
            "release zip archive exceeds unpacked size limit"
        );

        match target {
            Target::PrimaryBin => {
                ensure!(!unpacked.is_empty(), "velvet-brain.exe is empty");
                primary_binary = Some(unpacked);
            }
            Target::WindowlessBin => {
                ensure!(!unpacked.is_empty(), "velvet-brainw.exe is empty");
                windowless_binary = Some(unpacked);
            }
            Target::Version => {
                let text = std::str::from_utf8(&unpacked)
                    .context("VERSION file must be UTF-8")?
                    .trim()
                    .to_owned();
                ensure!(!text.is_empty(), "VERSION file is empty");
                version_file = Some(text);
            }
            Target::Plugin(file_name) => {
                ensure!(
                    unpacked.starts_with(b"\0asm"),
                    "plugin {file_name} is missing Wasm magic bytes"
                );
                plugins.insert(file_name, unpacked);
            }
            Target::Skip => unreachable!(),
        }
    }

    ensure!(
        cursor == cd_end,
        "zip central directory has trailing unparsed bytes"
    );

    let primary_binary =
        primary_binary.with_context(|| format!("release zip archive is missing {expected_bin}"))?;

    Ok(ExtractedRelease {
        primary_binary,
        windowless_binary,
        version_file,
        plugins,
    })
}

/// Extract `.component.wasm` files from a plugin pack `.tar.gz` / `.tgz` archive.
///
/// Reuses the hardened tar/PAX/AppleDouble/trailer checks from release extraction:
/// archive paths are never joined onto the destination filesystem; only validated
/// leaf `*.component.wasm` regular files with Component Model magic bytes are extracted.
pub(crate) fn extract_plugin_tar_gz(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    let decoder = MultiGzDecoder::new(bytes).take(MAX_PLUGIN_UNPACKED_BYTES + 1);
    let mut archive = tar::Archive::new(decoder);
    let mut components: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut seen_lower = HashSet::new();
    let mut total_extracted: u64 = 0;

    for (index, entry) in archive.entries()?.raw(true).enumerate() {
        ensure!(
            index < MAX_PLUGIN_ARCHIVE_ENTRIES,
            "plugin archive has too many entries"
        );
        let entry = entry.context("corrupt tar entry")?;
        let kind = entry.header().entry_type();
        if kind == tar::EntryType::XHeader {
            validate_pax_metadata_only(entry)?;
            continue;
        }
        ensure!(
            !matches!(
                kind,
                tar::EntryType::GNULongName
                    | tar::EntryType::GNULongLink
                    | tar::EntryType::XGlobalHeader
            ),
            "unsupported extended tar header in plugin archive"
        );
        let raw_path = entry.path_bytes();
        let path = std::str::from_utf8(&raw_path).context("archive path must be UTF-8")?;
        let norm = path.trim_end_matches('/');
        if norm.is_empty() || norm == "." {
            continue;
        }
        validate_plugin_archive_path(norm)?;
        if is_macos_metadata_path(norm) {
            continue;
        }
        ensure!(
            kind.is_file() || kind.is_dir(),
            "unsupported entry type in plugin archive"
        );
        if kind.is_dir() {
            continue;
        }
        let leaf = norm.rsplit('/').next().expect("nonempty path");
        if !leaf.ends_with(PLUGIN_SUFFIX) {
            continue;
        }
        let leaf = checked_plugin_filename(leaf)?.to_owned();
        ensure!(
            seen_lower.insert(leaf.to_ascii_lowercase()),
            "duplicate component {leaf} in plugin archive"
        );
        ensure!(
            components.len() < MAX_PLUGINS,
            "plugin archive exceeds {MAX_PLUGINS} components"
        );
        let declared_size = entry.size();
        ensure!(
            declared_size <= MAX_PLUGIN_FILE_BYTES,
            "plugin {leaf} exceeds size limit"
        );
        let remaining = MAX_PLUGIN_UNPACKED_BYTES.saturating_sub(total_extracted);
        let cap = MAX_PLUGIN_FILE_BYTES.min(remaining);
        let data = read_exact_bounded(entry, declared_size, cap)?;
        ensure!(
            data.starts_with(b"\0asm"),
            "{leaf} is missing Wasm magic bytes"
        );
        total_extracted = total_extracted.saturating_add(data.len() as u64);
        components.insert(leaf, data);
    }

    let mut reader = archive.into_inner();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ensure!(
            buf[..n].iter().all(|&b| b == 0),
            "unexpected data after tar end marker"
        );
    }
    ensure!(
        reader.limit() > 0,
        "plugin archive exceeds {MAX_PLUGIN_UNPACKED_BYTES} unpacked bytes"
    );
    Ok(components)
}

/// Extract `.component.wasm` files from a plugin pack `.zip` archive using the
/// hardened Central Directory parser (zip-slip, symlink, overlap, encryption,
/// CRC-32, and decompression-bomb resistant).
pub(crate) fn extract_plugin_zip(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    const EOCD_SIG: u32 = 0x0605_4b50;
    const CD_SIG: u32 = 0x0201_4b50;
    const LFH_SIG: u32 = 0x0403_4b50;

    ensure!(bytes.len() >= 22, "zip archive is too small");
    let min_pos = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    for pos in (min_pos..=bytes.len() - 22).rev() {
        if read_u32_le(bytes, pos)? == EOCD_SIG {
            let comment_len = usize::from(read_u16_le(bytes, pos + 20)?);
            if pos + 22 + comment_len == bytes.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd_pos = eocd_pos.context("zip archive is missing End of Central Directory record")?;

    let disk_num = read_u16_le(bytes, eocd_pos + 4)?;
    let cd_disk = read_u16_le(bytes, eocd_pos + 6)?;
    let entries_on_disk = read_u16_le(bytes, eocd_pos + 8)?;
    let total_entries = read_u16_le(bytes, eocd_pos + 10)?;
    let cd_size = read_u32_le(bytes, eocd_pos + 12)? as usize;
    let cd_offset = read_u32_le(bytes, eocd_pos + 16)? as usize;

    ensure!(
        disk_num == 0 && cd_disk == 0 && entries_on_disk == total_entries,
        "multi-disk zip archives are not supported"
    );
    ensure!(
        total_entries != 0xFFFF && cd_size != 0xFFFF_FFFF && cd_offset != 0xFFFF_FFFF,
        "zip64 archives are not supported"
    );
    ensure!(
        usize::from(total_entries) <= MAX_PLUGIN_ARCHIVE_ENTRIES,
        "plugin zip archive has too many entries"
    );
    let cd_end = cd_offset
        .checked_add(cd_size)
        .filter(|&end| end <= eocd_pos)
        .context("corrupt zip central directory bounds")?;

    let mut components: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut seen_paths = HashSet::new();
    let mut seen_leaves = HashSet::new();
    let mut data_ranges: Vec<(usize, usize)> = Vec::new();
    let mut total_extracted: u64 = 0;

    let mut cursor = cd_offset;
    for _ in 0..total_entries {
        ensure!(
            cursor + 46 <= cd_end,
            "truncated zip central directory entry"
        );
        ensure!(
            read_u32_le(bytes, cursor)? == CD_SIG,
            "corrupt zip central directory signature"
        );

        let version_made_by = read_u16_le(bytes, cursor + 4)?;
        let flags = read_u16_le(bytes, cursor + 8)?;
        let method = read_u16_le(bytes, cursor + 10)?;
        let expected_crc = read_u32_le(bytes, cursor + 16)?;
        let comp_size = read_u32_le(bytes, cursor + 20)? as usize;
        let uncomp_size = u64::from(read_u32_le(bytes, cursor + 24)?);
        let name_len = usize::from(read_u16_le(bytes, cursor + 28)?);
        let extra_len = usize::from(read_u16_le(bytes, cursor + 30)?);
        let comment_len = usize::from(read_u16_le(bytes, cursor + 32)?);
        let external_attr = read_u32_le(bytes, cursor + 38)?;
        let local_offset = read_u32_le(bytes, cursor + 42)? as usize;

        ensure!(
            (flags & 0x0001) == 0,
            "encrypted zip entries are not supported"
        );
        let unix_mode = (external_attr >> 16) & 0o170000;
        if (version_made_by >> 8) == 3 && unix_mode == 0o120000 {
            bail!("symlinks are not permitted in plugin zip");
        }

        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        let entry_end = name_end + extra_len + comment_len;
        ensure!(
            entry_end <= cd_end,
            "truncated zip central directory metadata"
        );
        let name = std::str::from_utf8(&bytes[name_start..name_end])
            .context("zip entry name must be UTF-8")?;
        cursor = entry_end;

        let is_dir = name.ends_with('/');
        let norm = name.trim_end_matches('/');
        if norm.is_empty() {
            continue;
        }
        validate_plugin_archive_path(norm)?;
        ensure!(
            seen_paths.insert(norm.to_ascii_lowercase()),
            "duplicate entry in plugin zip archive"
        );
        if is_dir || is_macos_metadata_path(norm) {
            continue;
        }
        let leaf = norm.rsplit('/').next().expect("nonempty path");
        if !leaf.ends_with(PLUGIN_SUFFIX) {
            continue;
        }
        let leaf = checked_plugin_filename(leaf)?.to_owned();
        ensure!(
            seen_leaves.insert(leaf.to_ascii_lowercase()),
            "duplicate component {leaf} in plugin zip archive"
        );
        ensure!(
            components.len() < MAX_PLUGINS,
            "plugin zip archive exceeds {MAX_PLUGINS} components"
        );
        ensure!(
            uncomp_size <= MAX_PLUGIN_FILE_BYTES,
            "plugin {leaf} exceeds size limit"
        );

        ensure!(
            local_offset + 30 <= cd_offset,
            "corrupt zip local header offset"
        );
        ensure!(
            read_u32_le(bytes, local_offset)? == LFH_SIG,
            "corrupt zip local file header signature"
        );
        let lfh_flags = read_u16_le(bytes, local_offset + 6)?;
        let lfh_method = read_u16_le(bytes, local_offset + 8)?;
        ensure!(
            (lfh_flags & 0x0001) == 0 && lfh_method == method,
            "zip local header flags or compression method mismatch"
        );
        let lfh_name_len = usize::from(read_u16_le(bytes, local_offset + 26)?);
        let lfh_extra_len = usize::from(read_u16_le(bytes, local_offset + 28)?);
        let lfh_name_start = local_offset + 30;
        let lfh_name_end = lfh_name_start
            .checked_add(lfh_name_len)
            .filter(|&end| end <= cd_offset)
            .context("zip local header name out of bounds")?;
        ensure!(
            &bytes[lfh_name_start..lfh_name_end] == name.as_bytes(),
            "zip local file header name does not match central directory"
        );
        let data_start = lfh_name_end
            .checked_add(lfh_extra_len)
            .context("zip local header overflow")?;
        let data_end = data_start
            .checked_add(comp_size)
            .filter(|&end| end <= cd_offset)
            .context("zip entry data out of bounds")?;
        ensure!(
            !data_ranges
                .iter()
                .any(|&(s, e)| local_offset < e && s < data_end),
            "overlapping zip entry data ranges"
        );
        data_ranges.push((local_offset, data_end));
        let compressed = &bytes[data_start..data_end];

        let remaining_budget = MAX_PLUGIN_UNPACKED_BYTES.saturating_sub(total_extracted);
        let effective_cap = MAX_PLUGIN_FILE_BYTES.min(remaining_budget);

        let unpacked = match method {
            0 => {
                ensure!(
                    comp_size as u64 == uncomp_size && uncomp_size <= effective_cap,
                    "stored zip entry size mismatch or budget exceeded"
                );
                compressed.to_vec()
            }
            8 => {
                let mut decoder = DeflateDecoder::new(Cursor::new(compressed));
                let out = read_exact_bounded(&mut decoder, uncomp_size, effective_cap)?;
                ensure!(
                    decoder.total_out() == uncomp_size && decoder.total_in() == comp_size as u64,
                    "deflate zip stream length mismatch"
                );
                out
            }
            other => bail!("unsupported zip compression method {other}"),
        };

        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&unpacked);
        ensure!(
            hasher.finalize() == expected_crc,
            "CRC-32 mismatch for zip entry {norm}"
        );
        ensure!(
            unpacked.starts_with(b"\0asm"),
            "{leaf} is missing Wasm magic bytes"
        );
        total_extracted = total_extracted.saturating_add(unpacked.len() as u64);
        ensure!(
            total_extracted <= MAX_PLUGIN_UNPACKED_BYTES,
            "plugin zip archive exceeds unpacked size limit"
        );
        components.insert(leaf, unpacked);
    }

    ensure!(
        cursor == cd_end,
        "zip central directory has trailing unparsed bytes"
    );
    Ok(components)
}

fn is_macos_metadata_path(norm: &str) -> bool {
    let stripped = norm.strip_prefix("./").unwrap_or(norm);
    stripped == "__MACOSX"
        || stripped.starts_with("__MACOSX/")
        || stripped
            .rsplit('/')
            .next()
            .is_some_and(|leaf| leaf.starts_with("._"))
}

fn validate_plugin_archive_path(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty()
            && !path.starts_with('/')
            && !path.contains(['\\', ':', '\0'])
            && !path.chars().any(char::is_control),
        "unsafe archive entry path"
    );
    let trimmed = path.strip_prefix("./").unwrap_or(path);
    ensure!(!trimmed.is_empty(), "unsafe archive entry path");
    for seg in trimmed.split('/') {
        ensure!(
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && !seg.ends_with('.')
                && !seg.ends_with(' ')
                && !is_windows_reserved_name(seg),
            "unsafe archive path segment"
        );
    }
    Ok(())
}

/// True for macOS AppleDouble `._*` sidecar entries (`._<pkg_root>` or `<pkg_root>/.../._*`).
fn is_apple_double_entry(norm: &str, pkg_root: &str) -> bool {
    if norm.contains(['\\', ':', '\0']) || norm.starts_with('/') {
        return false;
    }
    if norm == format!("._{pkg_root}") {
        return true;
    }
    if let Some(rest) = norm.strip_prefix(&format!("{pkg_root}/")) {
        return !rest
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
            && rest
                .rsplit('/')
                .next()
                .is_some_and(|leaf| leaf.starts_with("._"));
    }
    false
}

/// Validate that a PAX `x` extended header contains ONLY harmless timestamp or xattr
/// metadata records (`mtime`, `atime`, `ctime`, `LIBARCHIVE.xattr.*`, `SCHILY.xattr.*`).
/// Rejects any `path`, `linkpath`, `size`, or unknown override records.
fn validate_pax_metadata_only<R: Read>(entry: tar::Entry<'_, R>) -> Result<()> {
    const MAX_PAX_BYTES: u64 = 16 * 1024;
    let size = entry.size();
    let data =
        read_exact_bounded(entry, size, MAX_PAX_BYTES).context("PAX header exceeds size limit")?;
    let mut pos = 0usize;
    while pos < data.len() {
        let rest = &data[pos..];
        let space = rest
            .iter()
            .position(|&b| b == b' ')
            .context("malformed PAX header record")?;
        let len_str = std::str::from_utf8(&rest[..space]).context("invalid PAX length")?;
        let rec_len: usize = len_str.parse().context("invalid PAX length integer")?;
        ensure!(
            rec_len > space + 2 && pos + rec_len <= data.len(),
            "corrupt PAX record bounds"
        );
        let record = &data[pos + space + 1..pos + rec_len];
        ensure!(record.ends_with(b"\n"), "PAX record missing newline");
        let eq = record
            .iter()
            .position(|&b| b == b'=')
            .context("PAX record missing '='")?;
        let key = std::str::from_utf8(&record[..eq]).context("PAX key must be UTF-8")?;
        let allowed = matches!(key, "mtime" | "atime" | "ctime")
            || key.starts_with("LIBARCHIVE.xattr.")
            || key.starts_with("SCHILY.xattr.");
        ensure!(
            allowed,
            "unsupported PAX header override key {key:?} in release archive"
        );
        pos += rec_len;
    }
    Ok(())
}

fn validate_archive_path(path: &str, pkg_root: &str) -> Result<()> {
    ensure!(
        !path.is_empty()
            && !path.starts_with('/')
            && !path.contains(['\\', ':', '\0'])
            && !path.chars().any(char::is_control),
        "unsafe archive entry path"
    );
    ensure!(
        path == pkg_root || path.starts_with(&format!("{pkg_root}/")),
        "unexpected archive entry outside {pkg_root}/"
    );
    for seg in path.split('/') {
        ensure!(
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && !seg.ends_with('.')
                && !seg.ends_with(' ')
                && !is_windows_reserved_name(seg),
            "unsafe archive path segment"
        );
    }
    Ok(())
}

fn is_windows_reserved_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT0"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn read_exact_bounded(mut reader: impl Read, expected: u64, cap: u64) -> Result<Vec<u8>> {
    ensure!(expected <= cap, "archive entry exceeds {cap} bytes");
    let mut out = Vec::with_capacity(expected.min(1024 * 1024) as usize);
    reader.by_ref().take(cap + 1).read_to_end(&mut out)?;
    ensure!(out.len() as u64 <= cap, "archive entry exceeds {cap} bytes");
    ensure!(
        out.len() as u64 == expected,
        "archive entry size mismatch (expected {expected}, got {})",
        out.len()
    );
    Ok(out)
}

fn read_u16_le(buf: &[u8], offset: usize) -> Result<u16> {
    let slice: [u8; 2] = buf
        .get(offset..offset + 2)
        .context("unexpected EOF in zip header")?
        .try_into()
        .unwrap();
    Ok(u16::from_le_bytes(slice))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Result<u32> {
    let slice: [u8; 4] = buf
        .get(offset..offset + 4)
        .context("unexpected EOF in zip header")?
        .try_into()
        .unwrap();
    Ok(u32::from_le_bytes(slice))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::DeflateEncoder, write::GzEncoder};
    use std::io::Write;

    #[test]
    fn sha256sums_parser_enforces_strict_single_entry() {
        let digest_a = "a".repeat(64);
        let digest_b = "b".repeat(64);
        let manifest = format!(
            "{digest_a}  velvet-brain-aarch64-apple-darwin.tar.gz\n{digest_b} *velvet-brain-x86_64-pc-windows-msvc.zip\n"
        );
        let parsed = parse_sha256sums(
            manifest.as_bytes(),
            "velvet-brain-aarch64-apple-darwin.tar.gz",
        )
        .unwrap();
        assert_eq!(hex::encode(parsed), digest_a);

        // Missing asset fails
        assert!(parse_sha256sums(manifest.as_bytes(), "missing.tar.gz").is_err());

        // Duplicate entry anywhere in file fails
        let dup = format!("{manifest}{digest_b}  velvet-brain-aarch64-apple-darwin.tar.gz\n");
        assert!(
            parse_sha256sums(dup.as_bytes(), "velvet-brain-x86_64-pc-windows-msvc.zip").is_err()
        );

        // Path traversal / slash fails
        let bad = format!("{digest_a}  ../velvet-brain-aarch64-apple-darwin.tar.gz\n");
        assert!(
            parse_sha256sums(
                bad.as_bytes(),
                "../velvet-brain-aarch64-apple-darwin.tar.gz"
            )
            .is_err()
        );

        // Non-ASCII line must return Err (never panic on UTF-8 byte boundary!)
        let non_ascii = "€".repeat(30);
        assert!(parse_sha256sums(non_ascii.as_bytes(), "a.tar.gz").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn host_native_tar_archive_with_macos_pax_xattrs_extracts_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg_root = "velvet-brain-aarch64-apple-darwin";
        let stage = tmp.path().join(pkg_root);
        std::fs::create_dir_all(stage.join("plugins")).unwrap();
        std::fs::write(stage.join("velvet-brain"), b"NATIVE-TAR-BIN").unwrap();
        std::fs::write(stage.join("VERSION"), b"0.2.0\n").unwrap();
        std::fs::write(
            stage.join("plugins/tmdb.component.wasm"),
            b"\0asm\x0d\x00\x01\x00",
        )
        .unwrap();
        std::os::unix::fs::symlink("velvet-brain", stage.join("velvet")).unwrap();

        let out_tar = tmp.path().join("release.tar.gz");
        let status = std::process::Command::new("tar")
            .args([
                "-C",
                tmp.path().to_str().unwrap(),
                "-czf",
                out_tar.to_str().unwrap(),
                pkg_root,
            ])
            .status()
            .unwrap();
        assert!(status.success());
        let bytes = std::fs::read(&out_tar).unwrap();
        let extracted = extract_release_tar_gz(&bytes, pkg_root).unwrap();
        assert_eq!(extracted.primary_binary, b"NATIVE-TAR-BIN");
        assert_eq!(extracted.version_file.as_deref(), Some("0.2.0"));
        assert!(extracted.plugins.contains_key("tmdb.component.wasm"));
    }

    fn build_tar_gz(entries: &[(&str, tar::EntryType, &[u8], Option<&str>)]) -> Vec<u8> {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut gz);
            for (path, kind, data, link) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(*kind);
                header.set_size(data.len() as u64);
                header.set_mode(0o755);
                if let Some(target) = link {
                    builder.append_link(&mut header, path, target).unwrap();
                } else {
                    builder.append_data(&mut header, path, *data).unwrap();
                }
            }
            builder.finish().unwrap();
        }
        gz.finish().unwrap()
    }

    #[test]
    fn tar_gz_extracts_allowlisted_files_and_rejects_traversal_and_duplicates() {
        let root = "velvet-brain-aarch64-apple-darwin";
        let archive = build_tar_gz(&[
            (
                &format!("{root}/velvet-brain"),
                tar::EntryType::Regular,
                b"FAKE-BIN",
                None,
            ),
            (
                &format!("{root}/velvet"),
                tar::EntryType::Symlink,
                b"",
                Some("velvet-brain"),
            ),
            (
                &format!("{root}/VERSION"),
                tar::EntryType::Regular,
                b"0.2.0\n",
                None,
            ),
            (
                &format!("{root}/plugins/tmdb.component.wasm"),
                tar::EntryType::Regular,
                b"\0asm\x0d\x00\x01\x00",
                None,
            ),
            (
                &format!("{root}/README.md"),
                tar::EntryType::Regular,
                b"ignored",
                None,
            ),
        ]);
        let extracted = extract_release_tar_gz(&archive, root).unwrap();
        assert_eq!(extracted.primary_binary, b"FAKE-BIN");
        assert_eq!(extracted.version_file.as_deref(), Some("0.2.0"));
        assert_eq!(extracted.plugins.len(), 1);
        assert!(extracted.plugins.contains_key("tmdb.component.wasm"));

        // Duplicate binary rejected
        let dup = build_tar_gz(&[
            (
                &format!("{root}/velvet-brain"),
                tar::EntryType::Regular,
                b"A",
                None,
            ),
            (
                &format!("{root}/velvet-brain"),
                tar::EntryType::Regular,
                b"B",
                None,
            ),
        ]);
        assert!(extract_release_tar_gz(&dup, root).is_err());

        // Unexpected symlink rejected
        let bad_link = build_tar_gz(&[
            (
                &format!("{root}/velvet-brain"),
                tar::EntryType::Regular,
                b"A",
                None,
            ),
            (
                &format!("{root}/evil"),
                tar::EntryType::Symlink,
                b"",
                Some("/etc/passwd"),
            ),
        ]);
        assert!(extract_release_tar_gz(&bad_link, root).is_err());
    }

    /// Minimal test helper to write a valid Deflate/Stored ZIP archive in memory.
    fn build_zip(entries: &[(&str, &[u8], bool, u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, data, deflate, ext_attr) in entries {
            let local_offset = out.len() as u32;
            let mut hasher = crc32fast::Hasher::new();
            hasher.update(data);
            let crc = hasher.finalize();
            let (method, payload): (u16, Vec<u8>) = if *deflate {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                enc.write_all(data).unwrap();
                (8, enc.finish().unwrap())
            } else {
                (0, data.to_vec())
            };
            // Local file header
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // mod time
            out.extend_from_slice(&0u16.to_le_bytes()); // mod date
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&payload);

            // Central directory entry
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&((3u16 << 8) | 20).to_le_bytes()); // version made by (Unix)
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&ext_attr.to_le_bytes());
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);
        // EOCD
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn zip_extracts_windows_release_and_rejects_symlinks_and_case_duplicates() {
        let root = "velvet-brain-x86_64-pc-windows-msvc";
        let zip = build_zip(&[
            (&format!("{root}/velvet-brain.exe"), b"MZ-MAIN", true, 0),
            (&format!("{root}/velvet-brainw.exe"), b"MZ-GUI", true, 0),
            (&format!("{root}/VERSION"), b"0.2.0\r\n", false, 0),
            (
                &format!("{root}/plugins/tmdb.component.wasm"),
                b"\0asm\x0d\x00\x01\x00",
                true,
                0,
            ),
            (&format!("{root}/LICENSE"), b"AGPL", true, 0),
        ]);
        let extracted = extract_release_zip(&zip, root).unwrap();
        assert_eq!(extracted.primary_binary, b"MZ-MAIN");
        assert_eq!(extracted.windowless_binary.as_deref(), Some(&b"MZ-GUI"[..]));
        assert_eq!(extracted.version_file.as_deref(), Some("0.2.0"));
        assert_eq!(extracted.plugins.len(), 1);

        // Case-insensitive duplicate rejected
        let dup = build_zip(&[
            (&format!("{root}/velvet-brain.exe"), b"A", false, 0),
            (&format!("{root}/VELVET-BRAIN.EXE"), b"B", false, 0),
        ]);
        assert!(extract_release_zip(&dup, root).is_err());

        // Unix symlink attribute rejected
        let sym = build_zip(&[(
            &format!("{root}/velvet-brain.exe"),
            b"A",
            false,
            0o120777 << 16,
        )]);
        assert!(extract_release_zip(&sym, root).is_err());

        // Zip slip rejected
        let slip = build_zip(&[("../evil.exe", b"A", false, 0)]);
        assert!(extract_release_zip(&slip, root).is_err());
    }

    #[test]
    fn plugin_tar_and_zip_extract_components_and_block_traversal_symlinks_and_dupes() {
        let valid_wasm = b"\0asm\x0d\x00\x01\x00";
        let tar = build_tar_gz(&[
            (
                "pack/nyaa.component.wasm",
                tar::EntryType::Regular,
                valid_wasm,
                None,
            ),
            (
                "pack/._nyaa.component.wasm",
                tar::EntryType::Regular,
                b"appledouble",
                None,
            ),
            (
                "__MACOSX/pack/._nyaa.component.wasm",
                tar::EntryType::Regular,
                b"appledouble",
                None,
            ),
            ("pack/README.md", tar::EntryType::Regular, b"docs", None),
        ]);
        let extracted = extract_plugin_tar_gz(&tar).unwrap();
        assert_eq!(extracted.len(), 1);
        assert_eq!(
            extracted.get("nyaa.component.wasm").map(Vec::as_slice),
            Some(&valid_wasm[..])
        );

        let bad_tar_link = build_tar_gz(&[(
            "pack/nyaa.component.wasm",
            tar::EntryType::Symlink,
            b"",
            Some("/etc/passwd"),
        )]);
        assert!(extract_plugin_tar_gz(&bad_tar_link).is_err());

        let bad_tar_dup = build_tar_gz(&[
            (
                "a/nyaa.component.wasm",
                tar::EntryType::Regular,
                valid_wasm,
                None,
            ),
            (
                "b/nyaa.component.wasm",
                tar::EntryType::Regular,
                valid_wasm,
                None,
            ),
        ]);
        assert!(extract_plugin_tar_gz(&bad_tar_dup).is_err());

        let zip = build_zip(&[
            ("pack/nyaa.component.wasm", valid_wasm, true, 0),
            ("__MACOSX/pack/._nyaa.component.wasm", b"meta", false, 0),
            ("pack/README.md", b"ignored", true, 0),
        ]);
        let zip_out = extract_plugin_zip(&zip).unwrap();
        assert_eq!(zip_out.len(), 1);
        assert_eq!(
            zip_out.get("nyaa.component.wasm").map(Vec::as_slice),
            Some(&valid_wasm[..])
        );

        let bad_zip_slip = build_zip(&[("../nyaa.component.wasm", valid_wasm, false, 0)]);
        assert!(extract_plugin_zip(&bad_zip_slip).is_err());

        let bad_zip_symlink =
            build_zip(&[("nyaa.component.wasm", valid_wasm, false, 0o120777 << 16)]);
        assert!(extract_plugin_zip(&bad_zip_symlink).is_err());

        let bad_zip_dup = build_zip(&[
            ("a/nyaa.component.wasm", valid_wasm, false, 0),
            ("b/nyaa.component.wasm", valid_wasm, false, 0),
        ]);
        assert!(extract_plugin_zip(&bad_zip_dup).is_err());
    }
}
