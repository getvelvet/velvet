//! Stremio `catalog` resource support: opaque discovery feed ids, catalog
//! HTTP fetches under the same SSRF / size / redirect caps as streams, and
//! bounded mapping of Meta Preview objects into Velvet [`MediaItem`]s.
//!
//! Feed ids are `addoncat:<addon_id>:<type>:<catalog_id>` — never an addon
//! URL. When that would not fit [`MAX_ADDON_CATALOG_FEED_BYTES`], the catalog
//! id is replaced by `~` and a digest of it. Only catalogs advertised by a
//! currently configured addon's cached manifest are served.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use sha2::{Digest, Sha256};
use velvet_proto::{AdaptivePalette, DiscoveryCategory, ExternalIds, MediaItem, MediaKind};

use crate::addon_caps::{
    CatalogDescriptor, MAX_ADDON_CATALOG_SELECTION, ManifestCaps, valid_catalog_id,
    valid_catalog_type,
};
use crate::addons::{
    AddonError, LenientStr, StremioAddon, drain_map, drain_seq, get_body, lenient_visitor,
    sanitize_label, valid_addon_id, valid_imdb_id,
};
use crate::transport::HttpTransport;

/// Prefixed feed ids for Stremio addon catalogs in `/api/v1/discovery`.
pub const ADDON_CATALOG_FEED_PREFIX: &str = "addoncat:";
/// Stremio's usual catalog page step when `skip` is supported.
pub const CATALOG_PAGE_SIZE: u32 = 100;
/// Catalog JSON responses are typically small; keep the same hard cap as
/// stream scrapes so a hostile body cannot grow past the transport limit.
pub(crate) const MAX_CATALOG_BYTES: usize = crate::transport::MAX_RESPONSE_BYTES;
/// Metas kept per catalog page (same ceiling as guest catalog lists).
const MAX_METAS: usize = crate::MAX_GUEST_LIST_ITEMS;
/// Longest addon-catalog feed id. TV builds copy feed ids into 96-byte
/// buffers (`pending_feed_key_buf` in `client-tv/engine/src/core/state.zig`)
/// and would silently ask for a truncated id beyond that.
pub const MAX_ADDON_CATALOG_FEED_BYTES: usize = 96;
/// Marks a digested catalog id. Never valid in a real catalog id, so the two
/// forms cannot collide.
const DIGEST_MARK: char = '~';
/// Hex digits of a digested catalog id (128 bits).
const DIGEST_HEX: usize = 32;

/// One configured, enabled catalog shelf, resolved from its feed id. Label,
/// source and the addon that answers all come from the same configuration,
/// even if the addon is edited while a page is being fetched.
#[derive(Debug, Clone)]
pub struct AddonCatalogFeed {
    pub label: String,
    /// Velvet discovery section: `movies`, `tv`, or `anime`.
    pub section: String,
    /// Names the addon configuration the pages come from
    /// ([`crate::PluginHost::addon_catalog_sources`]).
    pub source: String,
    pub(crate) addon: Arc<StremioAddon>,
    pub(crate) catalog: CatalogDescriptor,
}

/// What a feed id in the addon-catalog namespace names right now.
#[derive(Debug, Clone)]
pub enum AddonCatalogLookup {
    /// A shelf that is configured and enabled.
    Found(AddonCatalogFeed),
    /// The addon is configured, but its manifest cannot be read right now, so
    /// nobody knows whether it still offers the shelf.
    Unavailable(UnreadAddonCatalog),
    /// No such addon, no such catalog in its manifest, or a shelf that is
    /// switched off.
    Unknown,
}

/// A shelf whose addon does not answer. Pages cached from its `source` may
/// still be shown.
#[derive(Debug, Clone)]
pub struct UnreadAddonCatalog {
    /// The addon's name: the shelf's own is in the manifest.
    pub label: String,
    pub section: String,
    pub source: String,
    pub(crate) addon: Arc<StremioAddon>,
}

/// Which cached pages of one configured addon are still good
/// ([`crate::PluginHost::addon_catalog_sources`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddonCatalogSource {
    source: String,
    /// The shelves the user picked; `None` without an explicit choice.
    picked: Option<Vec<String>>,
}

impl AddonCatalogSource {
    pub(crate) fn of(addon: &StremioAddon) -> Self {
        Self {
            source: addon.source_tag(),
            picked: addon.catalogs.as_ref().map(|keys| {
                keys.iter()
                    .filter_map(|key| key.split_once(':'))
                    .filter_map(|(type_, id)| addon_catalog_feed_id(&addon.id, type_, id))
                    .collect()
            }),
        }
    }

    /// Whether a page of `feed` that came from `source` may be kept.
    pub fn keeps(&self, feed: &str, source: &str) -> bool {
        self.source == source && self.offers(feed)
    }

    /// False only for a shelf the user switched off.
    pub(crate) fn offers(&self, feed: &str) -> bool {
        self.picked
            .as_ref()
            .is_none_or(|feeds| feeds.iter().any(|kept| kept == feed))
    }
}

/// The enabled addon shelves for discovery.
#[derive(Debug, Clone, Default)]
pub struct AddonShelves {
    pub categories: Vec<DiscoveryCategory>,
    /// Some addon's manifest is still being fetched: asking again shortly may
    /// return more shelves.
    pub warming: bool,
}

/// True when `feed` uses the addon-catalog feed namespace.
pub fn is_addon_catalog_feed(feed: &str) -> bool {
    feed.starts_with(ADDON_CATALOG_FEED_PREFIX)
}

/// Parse `addoncat:<addon_id>:<type>:<catalog>` into its parts.
///
/// `catalog` may itself contain `:` (Stremio allows any unique string), so
/// everything after the third segment belongs to it. It is the catalog id, or
/// `~<digest>` for a long one; `resolve_catalog` finds the catalog either way.
pub fn parse_addon_catalog_feed(feed: &str) -> Option<(&str, &str, &str)> {
    if feed.len() > MAX_ADDON_CATALOG_FEED_BYTES {
        return None;
    }
    let rest = feed.strip_prefix(ADDON_CATALOG_FEED_PREFIX)?;
    let (addon_id, rest) = rest.split_once(':')?;
    let (type_, catalog) = rest.split_once(':')?;
    let known = valid_catalog_id(catalog)
        || catalog.strip_prefix(DIGEST_MARK).is_some_and(|hex| {
            hex.len() == DIGEST_HEX
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        });
    (valid_addon_id(addon_id) && valid_catalog_type(type_) && known)
        .then_some((addon_id, type_, catalog))
}

/// Build an opaque feed id for one catalog of a configured addon: at most
/// [`MAX_ADDON_CATALOG_FEED_BYTES`], and the same for the same catalog always.
pub fn addon_catalog_feed_id(addon_id: &str, type_: &str, catalog_id: &str) -> Option<String> {
    if !valid_addon_id(addon_id) || !valid_catalog_type(type_) || !valid_catalog_id(catalog_id) {
        return None;
    }
    let prefix = format!("{ADDON_CATALOG_FEED_PREFIX}{addon_id}:{type_}:");
    let plain = format!("{prefix}{catalog_id}");
    if plain.len() <= MAX_ADDON_CATALOG_FEED_BYTES {
        return Some(plain);
    }
    let digest = Sha256::digest(catalog_id.as_bytes());
    let hex: String = digest[..DIGEST_HEX / 2]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Some(format!("{prefix}{DIGEST_MARK}{hex}"))
        .filter(|feed| feed.len() <= MAX_ADDON_CATALOG_FEED_BYTES)
}

/// The advertised catalog of `addon_id` that `feed` names.
pub(crate) fn resolve_catalog<'a>(
    addon_id: &str,
    caps: &'a ManifestCaps,
    feed: &str,
) -> Option<&'a CatalogDescriptor> {
    caps.catalogs
        .iter()
        .find(|c| addon_catalog_feed_id(addon_id, &c.type_, &c.id).as_deref() == Some(feed))
}

/// Map a Stremio catalog `type` onto a Velvet discovery section.
pub fn section_for_catalog_type(type_: &str) -> Option<&'static str> {
    match type_ {
        "movie" => Some("movies"),
        "series" | "tv" => Some("tv"),
        "anime" => Some("anime"),
        _ => None,
    }
}

/// The stored key of one catalog shelf: `<type>:<catalog_id>`.
pub fn catalog_key(type_: &str, catalog_id: &str) -> String {
    format!("{type_}:{catalog_id}")
}

/// True when the addon serves neither streams nor subtitles.
pub fn catalog_only(caps: &ManifestCaps) -> bool {
    caps.stream.is_none() && caps.subtitles.is_none() && caps.offers_catalog
}

/// Whether a shelf is shown under Lists.
///
/// An explicit selection (from `secrets.toml` or the setup API) wins. Without
/// one, catalog-only addons show every shelf and addons that also serve
/// streams or subtitles show none, so existing stream setups stay unchanged
/// until the user opts in.
pub fn catalog_enabled(
    selection: Option<&[String]>,
    caps: &ManifestCaps,
    catalog: &CatalogDescriptor,
) -> bool {
    match selection {
        Some(keys) => {
            let key = catalog_key(&catalog.type_, &catalog.id);
            keys.contains(&key)
        }
        None => catalog_only(caps),
    }
}

/// True when `key` is a well-formed `<type>:<catalog_id>` selection key.
pub fn valid_catalog_key(key: &str) -> bool {
    key.split_once(':').is_some_and(|(type_, id)| {
        valid_catalog_type(type_)
            && section_for_catalog_type(type_).is_some()
            && valid_catalog_id(id)
    })
}

/// Trim, check and dedupe a catalog selection from `secrets.toml` or the
/// setup API. The error never repeats a value.
pub fn clean_catalog_selection(keys: Vec<String>) -> Result<Vec<String>, String> {
    if keys.len() > MAX_ADDON_CATALOG_SELECTION {
        return Err(format!(
            "catalogs can list at most {MAX_ADDON_CATALOG_SELECTION} entries"
        ));
    }
    let mut cleaned: Vec<String> = Vec::with_capacity(keys.len());
    for key in keys {
        let key = key.trim();
        if !valid_catalog_key(key) {
            return Err(
                "catalogs must be <type>:<catalog_id> keys, with type movie, series, tv, or anime"
                    .into(),
            );
        }
        if !cleaned.iter().any(|kept| kept == key) {
            cleaned.push(key.to_string());
        }
    }
    Ok(cleaned)
}

/// Discovery categories for the catalogs `addon` has enabled, from `caps`.
pub fn discovery_categories_for(
    addon: &StremioAddon,
    caps: &ManifestCaps,
) -> Vec<DiscoveryCategory> {
    let usable: Vec<&CatalogDescriptor> = caps
        .catalogs
        .iter()
        .filter(|c| section_for_catalog_type(&c.type_).is_some() && valid_catalog_id(&c.id))
        .collect();
    let selection = addon.catalogs.as_deref();
    let usable: Vec<&CatalogDescriptor> = usable
        .into_iter()
        .filter(|c| catalog_enabled(selection, caps, c))
        .collect();
    let multi = usable.len() > 1;
    usable
        .into_iter()
        .filter_map(|c| {
            let section = section_for_catalog_type(&c.type_)?;
            let id = addon_catalog_feed_id(&addon.id, &c.type_, &c.id)?;
            let label = catalog_label(&addon.name, &c.name, multi);
            Some(DiscoveryCategory {
                id,
                label,
                group: "list".into(),
                section: section.into(),
            })
        })
        .collect()
}

/// Every shelf `addon` advertises, with whether it is shown under Lists.
pub(crate) fn catalog_choices(
    addon: &StremioAddon,
    caps: &ManifestCaps,
) -> Vec<velvet_proto::AddonCatalogChoice> {
    caps.catalogs
        .iter()
        .filter_map(|c| {
            Some(velvet_proto::AddonCatalogChoice {
                key: catalog_key(&c.type_, &c.id),
                name: sanitize_label(&c.name).unwrap_or_else(|| c.id.clone()),
                section: section_for_catalog_type(&c.type_)?.into(),
                enabled: catalog_enabled(addon.catalogs.as_deref(), caps, c),
            })
        })
        .collect()
}

fn catalog_label(addon_name: &str, catalog_name: &str, multi: bool) -> String {
    let catalog = sanitize_label(catalog_name)
        .or_else(|| sanitize_label(addon_name))
        .unwrap_or_else(|| "Catalog".into());
    if multi {
        let addon = sanitize_label(addon_name).unwrap_or_else(|| "Addon".into());
        if !starts_with_name(&catalog, &addon) {
            return format!("{addon}: {catalog}");
        }
    }
    catalog
}

/// Whether `label` already opens with `name` as whole words, in any case:
/// "MDBList: Top 50" does for "mdblist", "Topical" does not for "Top".
fn starts_with_name(label: &str, name: &str) -> bool {
    let mut rest = label.chars().flat_map(char::to_lowercase);
    name.chars()
        .flat_map(char::to_lowercase)
        .all(|c| rest.next() == Some(c))
        && !rest.next().is_some_and(char::is_alphanumeric)
}

/// One fetched catalog page.
#[derive(Debug, Default)]
pub struct CatalogPage {
    pub items: Vec<MediaItem>,
    pub has_more: bool,
    /// Metas the addon returned, before malformed and unusable ones are
    /// dropped. This is the addon's page size, which later pages use as their
    /// `skip` step. Only a page without any is an empty catalog.
    pub raw_count: u32,
}

impl CatalogPage {
    /// Kitsu-only entries (`anime:kitsu-<id>`), which Velvet cannot open yet.
    pub fn kitsu_only_ids(&self) -> impl Iterator<Item = &str> {
        self.items
            .iter()
            .map(|item| item.id.as_str())
            .filter(|id| id.starts_with(KITSU_ONLY_PREFIX))
    }
}

/// Card id prefix of a Kitsu-only catalog entry.
pub const KITSU_ONLY_PREFIX: &str = "anime:kitsu-";

async fn fetch_raw_page(
    transport: &dyn HttpTransport,
    addon: &StremioAddon,
    catalog: &CatalogDescriptor,
    skip: Option<u32>,
) -> Result<(Vec<MediaItem>, u32), AddonError> {
    let url = addon.url.catalog_url(&catalog.type_, &catalog.id, skip);
    let body = get_body(
        transport,
        url,
        addon.scope,
        addon.timeout.max(Duration::from_secs(6)),
        MAX_CATALOG_BYTES,
    )
    .await?;
    // Only a real `metas` list may say that a catalog is empty.
    let WireMetas { metas, listed } = decode_catalog(&body)?
        .metas
        .ok_or(AddonError::InvalidResponse)?;
    drop(body);
    let raw_count = u32::try_from(listed).unwrap_or(u32::MAX);
    let kind = media_kind_for_type(&catalog.type_).unwrap_or(MediaKind::Movie);
    let items: Vec<_> = metas
        .into_iter()
        .filter_map(|meta| meta_to_media_item(meta, kind))
        .collect();
    // Titles nobody can read are a broken answer, not an empty catalog.
    if items.is_empty() && raw_count > 0 {
        return Err(AddonError::InvalidResponse);
    }
    Ok((items, raw_count))
}

/// Fetch one page of a Stremio catalog and map metas into [`MediaItem`]s.
///
/// Stremio addons choose their own page size (often 20 to 50, not 100), so
/// page N > 1 asks for `skip = (N - 1) * step`, where `step` is how many metas
/// page 1 returned. A page that comes back as full as page 1 may have more.
pub async fn fetch_catalog_page(
    transport: &dyn HttpTransport,
    addon: &StremioAddon,
    catalog: &CatalogDescriptor,
    page: u32,
) -> Result<CatalogPage, AddonError> {
    let page = page.max(1);
    if !catalog.supports_skip {
        if page > 1 {
            return Ok(CatalogPage::default());
        }
        let (items, raw_count) = fetch_raw_page(transport, addon, catalog, None).await?;
        return Ok(CatalogPage {
            items,
            has_more: false,
            raw_count,
        });
    }
    let (first, step) = fetch_raw_page(transport, addon, catalog, None).await?;
    if page == 1 {
        return Ok(CatalogPage {
            items: first,
            has_more: step > 0,
            raw_count: step,
        });
    }
    if step == 0 {
        return Ok(CatalogPage::default());
    }
    let skip = (page - 1).saturating_mul(step);
    let (items, raw_count) = fetch_raw_page(transport, addon, catalog, Some(skip)).await?;
    // An addon that ignores `skip` answers with page 1 again; stop there.
    if raw_count == step && items.iter().map(|i| &i.id).eq(first.iter().map(|i| &i.id)) {
        return Ok(CatalogPage::default());
    }
    Ok(CatalogPage {
        has_more: raw_count >= step && raw_count > 0,
        items,
        raw_count,
    })
}

fn media_kind_for_type(type_: &str) -> Option<MediaKind> {
    match type_ {
        "movie" => Some(MediaKind::Movie),
        "series" | "tv" => Some(MediaKind::Series),
        "anime" => Some(MediaKind::Anime),
        _ => None,
    }
}

#[derive(Debug, Default)]
struct WireCatalogResponse {
    /// `None` when the answer has no `metas` list at all.
    metas: Option<WireMetas>,
}

#[derive(Debug, Default)]
struct WireMetas {
    metas: Vec<WireMeta>,
    /// Entries read for `metas`, malformed ones included.
    listed: usize,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct WireMeta {
    id: Option<String>,
    type_: Option<String>,
    name: Option<String>,
    poster: Option<String>,
    background: Option<String>,
    logo: Option<String>,
    description: Option<String>,
    release_info: Option<String>,
    imdb_rating: Option<String>,
    genres: Vec<String>,
    runtime: Option<String>,
}

fn decode_catalog(body: &[u8]) -> Result<WireCatalogResponse, AddonError> {
    serde_json::from_slice(body).map_err(|_| AddonError::InvalidResponse)
}

impl<'de> Deserialize<'de> for WireCatalogResponse {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireCatalogResponse;
            lenient_visitor!(WireCatalogResponse);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(WireCatalogResponse::default())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(WireCatalogResponse::default())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(WireCatalogResponse::default())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(WireCatalogResponse::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|_| WireCatalogResponse::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = WireCatalogResponse::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "metas" => out.metas = map.next_value::<MaybeMetas>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_any(V)
    }
}

struct MaybeMetas(Option<WireMetas>);

impl<'de> Deserialize<'de> for MaybeMetas {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<WireMetas>;
            lenient_visitor!(Option<WireMetas>);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map).map(|_| None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = WireMetas::default();
                while let Some(MaybeMeta(meta)) = seq.next_element()? {
                    if out.metas.len() < MAX_METAS {
                        out.listed += 1;
                        out.metas.extend(meta);
                    }
                }
                Ok(Some(out))
            }
        }
        d.deserialize_any(V).map(MaybeMetas)
    }
}

struct MaybeMeta(Option<WireMeta>);

impl<'de> Deserialize<'de> for MaybeMeta {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<WireMeta>;
            lenient_visitor!(Option<WireMeta>);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|_| None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut meta = WireMeta::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "id" => meta.id = map.next_value::<LenientStr>()?.0,
                        "type" => meta.type_ = map.next_value::<LenientStr>()?.0,
                        "name" => meta.name = map.next_value::<LenientStr>()?.0,
                        "poster" => meta.poster = map.next_value::<LenientStr>()?.0,
                        "background" => meta.background = map.next_value::<LenientStr>()?.0,
                        "logo" => meta.logo = map.next_value::<LenientStr>()?.0,
                        "description" => meta.description = map.next_value::<LenientStr>()?.0,
                        "releaseInfo" => meta.release_info = map.next_value::<LenientStr>()?.0,
                        "imdbRating" => meta.imdb_rating = map.next_value::<LenientStr>()?.0,
                        "runtime" => meta.runtime = map.next_value::<LenientStr>()?.0,
                        "genres" => meta.genres = map.next_value::<WireGenreList>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(Some(meta))
            }
        }
        d.deserialize_any(V).map(MaybeMeta)
    }
}

struct WireGenreList(Vec<String>);

impl<'de> Deserialize<'de> for WireGenreList {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Vec<String>;
            lenient_visitor!(Vec<String>);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map).map(|_| Vec::new())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(LenientStr(value)) = seq.next_element()? {
                    if let Some(g) = value.filter(|s| !s.is_empty())
                        && out.len() < 32
                    {
                        out.push(g.chars().take(64).collect());
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_any(V).map(WireGenreList)
    }
}

/// Map one Stremio meta into a Velvet card, or `None` when it has no usable id
/// or no name: an id for a title would replace that of a card Velvet knows.
pub(crate) fn meta_to_media_item(meta: WireMeta, fallback_kind: MediaKind) -> Option<MediaItem> {
    let raw_id = meta.id.as_deref()?.trim();
    if raw_id.is_empty() {
        return None;
    }
    let kind = meta
        .type_
        .as_deref()
        .and_then(media_kind_for_type)
        .unwrap_or(fallback_kind);
    let (ids, media_id) = normalize_meta_ids(raw_id, kind)?;
    let title = meta
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .chars()
        .take(256)
        .collect();
    let year = meta.release_info.as_deref().and_then(parse_release_year);
    let overview = meta
        .description
        .unwrap_or_default()
        .chars()
        .take(4_096)
        .collect();
    let rating = meta
        .imdb_rating
        .as_deref()
        .and_then(|s| s.parse::<f32>().ok());
    let runtime_mins = meta.runtime.as_deref().and_then(parse_runtime_mins);
    let poster = cap_http_url(meta.poster);
    let backdrop = cap_http_url(meta.background);
    let clearlogo = cap_http_url(meta.logo);
    Some(MediaItem {
        id: media_id,
        ids,
        kind,
        title,
        year,
        premiered: None,
        overview,
        rating,
        rating_source: None,
        mdblist_score: None,
        runtime_mins,
        certification: None,
        director: None,
        genres: meta.genres,
        poster_path: poster,
        landscape_path: backdrop.clone(),
        backdrop_path: backdrop,
        clearlogo_path: clearlogo,
        trailer_youtube_key: None,
        original_language: None,
        palette: AdaptivePalette::default(),
        progress: None,
        up_next: None,
        work_id: None,
        airing: None,
        poster_has_title: true,
        backdrop_is_composed: false,
        connections: Vec::new(),
        run: None,
        print_ready: None,
        owned: None,
        ended: None,
        saved: false,
        watched: false,
    })
}

/// Prefer TMDb / IMDb / Kitsu ids so detail & scrape follow Velvet's normal
/// identity paths. Unknown shapes are dropped rather than inventing ids.
fn normalize_meta_ids(raw_id: &str, kind: MediaKind) -> Option<(ExternalIds, String)> {
    let prefix = kind.as_str();
    if valid_imdb_id(raw_id) {
        return Some((
            ExternalIds {
                tmdb: None,
                imdb: Some(raw_id.to_string()),
                trakt: None,
            },
            format!("{prefix}:{raw_id}"),
        ));
    }
    if let Some(tmdb) = raw_id.strip_prefix("tmdb:").and_then(parse_positive_id) {
        return Some((
            ExternalIds {
                tmdb: Some(tmdb),
                imdb: None,
                trakt: None,
            },
            format!("{prefix}:{tmdb}"),
        ));
    }
    if let Some(kitsu) = raw_id.strip_prefix("kitsu:").and_then(parse_positive_id) {
        // Kitsu-only cards stay browseable; stream scrapes still learn the
        // kitsu id from work-identity when the title is linked later.
        return Some((
            ExternalIds {
                tmdb: None,
                imdb: None,
                trakt: None,
            },
            format!("anime:kitsu-{kitsu}"),
        ));
    }
    None
}

fn parse_positive_id(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().filter(|&id| id > 0)
}

fn parse_release_year(info: &str) -> Option<u16> {
    let digits: String = info.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() == 4 {
        digits
            .parse::<u16>()
            .ok()
            .filter(|y| (1870..=2100).contains(y))
    } else {
        None
    }
}

fn parse_runtime_mins(runtime: &str) -> Option<u16> {
    let digits: String = runtime
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u16>().ok().filter(|&m| m > 0 && m < 24 * 60)
}

fn cap_http_url(raw: Option<String>) -> Option<String> {
    let url = raw?.trim().to_string();
    if url.is_empty() || url.len() > crate::MAX_GUEST_STRING_BYTES {
        return None;
    }
    let parsed = url::Url::parse(&url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    Some(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::addons::{NetworkScope, normalize_addon_url};
    use crate::transport::{HttpTransport, OutboundRequest, OutboundResponse};
    use futures::future::BoxFuture;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[test]
    fn feed_ids_round_trip_and_reject_urls() {
        let id = addon_catalog_feed_id("indiastreams", "movie", "trending").unwrap();
        assert_eq!(id, "addoncat:indiastreams:movie:trending");
        assert_eq!(
            parse_addon_catalog_feed(&id),
            Some(("indiastreams", "movie", "trending"))
        );
        assert!(addon_catalog_feed_id("x", "movie", "https://evil").is_none());
        // MDBList-style ids contain ':'.
        let mdblist = addon_catalog_feed_id("mdb", "movie", "mdblist:12345").unwrap();
        assert_eq!(mdblist, "addoncat:mdb:movie:mdblist:12345");
        assert_eq!(
            parse_addon_catalog_feed(&mdblist),
            Some(("mdb", "movie", "mdblist:12345"))
        );
        assert!(valid_catalog_key("movie:mdblist:12345"));
        assert!(!valid_catalog_key("channel:live"));
        assert!(parse_addon_catalog_feed("addoncat:x:movie:a/b").is_none());
        assert!(parse_addon_catalog_feed("trending_movies").is_none());
    }

    #[test]
    fn long_feed_ids_fit_the_tv_buffer_and_resolve_back_to_their_catalog() {
        let addon_id = "a".repeat(32);
        let catalog = |id: String| CatalogDescriptor {
            type_: "series".into(),
            name: id.clone(),
            id,
            supports_skip: true,
        };
        // Two 64-byte ids that share their first 63 bytes (truncation would
        // merge them), one at the exact limit, and one a byte over it.
        let room = 96 - format!("addoncat:{addon_id}:series:").len();
        let caps = ManifestCaps {
            stream: None,
            subtitles: None,
            offers_catalog: true,
            catalogs: vec![
                catalog(format!("{}1", "x".repeat(63))),
                catalog(format!("{}2", "x".repeat(63))),
                catalog("y".repeat(room)),
                catalog("y".repeat(room + 1)),
                catalog("top".into()),
            ],
        };
        let feeds: Vec<String> = caps
            .catalogs
            .iter()
            .map(|c| addon_catalog_feed_id(&addon_id, &c.type_, &c.id).unwrap())
            .collect();
        for (feed, c) in feeds.iter().zip(&caps.catalogs) {
            assert!(feed.len() <= MAX_ADDON_CATALOG_FEED_BYTES, "{feed}");
            let (addon, type_, _) = parse_addon_catalog_feed(feed).unwrap();
            assert_eq!((addon, type_), (addon_id.as_str(), "series"));
            assert_eq!(resolve_catalog(&addon_id, &caps, feed), Some(c));
        }
        let distinct: std::collections::HashSet<_> = feeds.iter().collect();
        assert_eq!(distinct.len(), feeds.len());
        assert_eq!(feeds[2].len(), 96);
        assert!(!feeds[2].contains('~') && feeds[3].contains(":~"));
        // Clients and caches keep these ids, so the digest must never change.
        assert_eq!(
            addon_catalog_feed_id(&addon_id, "movie", &"z".repeat(64)).unwrap(),
            format!("addoncat:{addon_id}:movie:~72996563049cc84daa2c3f31fd5c3d10")
        );
        // The digest form is not a catalog id, so no manifest can claim it.
        let digest = feeds[0].rsplit(':').next().unwrap();
        assert!(!valid_catalog_id(digest));
        assert!(!valid_catalog_key(&format!("series:{digest}")));
        assert!(parse_addon_catalog_feed(&format!("{}y", feeds[2])).is_none());
        assert!(parse_addon_catalog_feed("addoncat:x:series:~abc").is_none());
    }

    #[test]
    fn path_traversal_is_never_a_catalog_type_or_id() {
        for bad in [
            ".", "..", "", "a/b", "../x", "a\\b", "..\\x", "%2e%2e", "%2E.", "a%2fb", "a b", "a?b",
            "a#b", "~x",
        ] {
            assert!(!valid_catalog_id(bad) && !valid_catalog_type(bad), "{bad}");
            assert!(addon_catalog_feed_id("x", "movie", bad).is_none(), "{bad}");
            assert!(addon_catalog_feed_id("x", bad, "top").is_none(), "{bad}");
            assert!(!valid_catalog_key(&format!("movie:{bad}")), "{bad}");
            assert!(!valid_catalog_key(&format!("{bad}:top")), "{bad}");
            assert!(
                parse_addon_catalog_feed(&format!("addoncat:x:movie:{bad}")).is_none(),
                "{bad}"
            );
            let manifest = serde_json::json!({"resources": ["catalog"], "catalogs": [
                {"type": "movie", "id": bad, "name": "Bad id"},
                {"type": bad, "id": "top", "name": "Bad type"},
                {"type": "movie", "id": "v1.2..final", "name": "Dots inside are fine"},
            ]});
            let caps = serde_json::from_str::<crate::addons::WireManifest>(&manifest.to_string())
                .unwrap()
                .caps()
                .unwrap();
            let ids: Vec<&str> = caps.catalogs.iter().map(|c| c.id.as_str()).collect();
            assert_eq!(ids, ["v1.2..final"], "{bad}");
        }
        assert!(!valid_catalog_type("movie:x") && valid_catalog_id("mdblist:1"));
    }

    #[test]
    fn meta_ids_normalize_imdb_tmdb_and_kitsu() {
        let imdb = meta_to_media_item(
            WireMeta {
                id: Some("tt0111161".into()),
                name: Some("The Shawshank Redemption".into()),
                release_info: Some("1994".into()),
                poster: Some("https://cdn.example/p.jpg".into()),
                description: Some("Hope".into()),
                ..Default::default()
            },
            MediaKind::Movie,
        )
        .unwrap();
        assert_eq!(imdb.id, "movie:tt0111161");
        assert_eq!(imdb.ids.imdb.as_deref(), Some("tt0111161"));
        assert_eq!(imdb.year, Some(1994));

        let tmdb = meta_to_media_item(
            WireMeta {
                id: Some("tmdb:603".into()),
                type_: Some("movie".into()),
                name: Some("The Matrix".into()),
                ..Default::default()
            },
            MediaKind::Series,
        )
        .unwrap();
        assert_eq!(tmdb.id, "movie:603");
        assert_eq!(tmdb.ids.tmdb, Some(603));
        assert_eq!(tmdb.kind, MediaKind::Movie);

        let kitsu = meta_to_media_item(
            WireMeta {
                id: Some("kitsu:7442".into()),
                type_: Some("anime".into()),
                name: Some("Attack on Titan".into()),
                ..Default::default()
            },
            MediaKind::Anime,
        )
        .unwrap();
        assert_eq!(kitsu.id, "anime:kitsu-7442");
        // An entry without a name would replace the title of a known card.
        for (id, name) in [
            ("junk", Some("Junk")),
            ("tmdb:603", None),
            ("tmdb:603", Some(" ")),
        ] {
            let meta = WireMeta {
                id: Some(id.into()),
                name: name.map(Into::into),
                ..Default::default()
            };
            assert!(meta_to_media_item(meta, MediaKind::Movie).is_none(), "{id}");
        }
    }

    #[test]
    fn discovery_categories_use_list_group_and_skip_unknown_types() {
        let addon = Arc::new(StremioAddon {
            id: "cinemeta".into(),
            name: "Cinemeta".into(),
            url: normalize_addon_url("https://v3-cinemeta.strem.io", NetworkScope::Public).unwrap(),
            scope: NetworkScope::Public,
            timeout: Duration::from_secs(5),
            from_env: false,
            allow_p2p_engine: false,
            catalogs: None,
            incarnation: 1,
            catalog_epoch: 1,
        });
        let caps = ManifestCaps {
            stream: None,
            subtitles: None,
            offers_catalog: true,
            catalogs: vec![
                CatalogDescriptor {
                    type_: "movie".into(),
                    id: "top".into(),
                    name: "Top Movies".into(),
                    supports_skip: true,
                },
                CatalogDescriptor {
                    type_: "channel".into(),
                    id: "live".into(),
                    name: "Live".into(),
                    supports_skip: false,
                },
                CatalogDescriptor {
                    type_: "series".into(),
                    id: "top".into(),
                    name: "Top Series".into(),
                    supports_skip: true,
                },
            ],
        };
        let cats = discovery_categories_for(&addon, &caps);
        assert_eq!(cats.len(), 2);
        assert!(cats.iter().all(|c| c.group == "list"));
        assert_eq!(cats[0].section, "movies");
        assert_eq!(cats[1].section, "tv");
        assert!(cats[0].label.contains("Top Movies"));
        assert!(!format!("{cats:?}").contains("strem.io"));
    }

    struct Script {
        replies: HashMap<String, (u16, String)>,
        seen: Arc<Mutex<Vec<String>>>,
    }

    impl HttpTransport for Script {
        fn send(
            &self,
            req: OutboundRequest,
        ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
            let path = req.url.path().to_string();
            self.seen.lock().unwrap().push(path.clone());
            let (status, body) = self
                .replies
                .get(&path)
                .cloned()
                .unwrap_or((404, "{}".into()));
            Box::pin(async move {
                Ok(OutboundResponse {
                    status,
                    headers: Vec::new(),
                    body: body.into_bytes(),
                })
            })
        }
    }

    #[tokio::test]
    async fn catalog_fetch_paginates_with_skip_and_maps_metas() {
        let url =
            normalize_addon_url("https://catalog.example.com/cfg", NetworkScope::Public).unwrap();
        let addon = StremioAddon {
            id: "demo".into(),
            name: "Demo".into(),
            url: url.clone(),
            scope: NetworkScope::Public,
            timeout: Duration::from_secs(5),
            from_env: false,
            allow_p2p_engine: false,
            catalogs: None,
            incarnation: 1,
            catalog_epoch: 1,
        };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut replies = HashMap::new();
        replies.insert(
            "/cfg/catalog/movie/top.json".into(),
            (
                200,
                r#"{"metas":[{"id":"tt0111161","type":"movie","name":"Shawshank","releaseInfo":"1994","poster":"https://cdn.example/a.jpg"}]}"#
                    .into(),
            ),
        );
        replies.insert(
            "/cfg/catalog/movie/top/skip=1.json".into(),
            (
                200,
                r#"{"metas":[{"id":"tmdb:603","type":"movie","name":"Matrix"}]}"#.into(),
            ),
        );
        let transport = Script {
            replies,
            seen: seen.clone(),
        };
        let catalog = CatalogDescriptor {
            type_: "movie".into(),
            id: "top".into(),
            name: "Top".into(),
            supports_skip: true,
        };
        let page1 = fetch_catalog_page(&transport, &addon, &catalog, 1)
            .await
            .unwrap();
        assert_eq!(page1.items.len(), 1);
        assert!(
            page1.has_more,
            "a non-empty page may be followed by another"
        );
        assert_eq!(page1.items[0].ids.imdb.as_deref(), Some("tt0111161"));

        // Page 1 returned one meta, so page 2 asks for skip=1, not skip=100.
        let page2 = fetch_catalog_page(&transport, &addon, &catalog, 2)
            .await
            .unwrap();
        assert_eq!(page2.items[0].id, "movie:603");
        let paths = seen.lock().unwrap().clone();
        assert!(paths.iter().any(|p| p.ends_with("/catalog/movie/top.json")));
        assert!(
            paths
                .iter()
                .any(|p| p.ends_with("/catalog/movie/top/skip=1.json"))
        );
        assert!(!format!("{page1:?}{page2:?}").contains("catalog.example.com/cfg"));
    }

    #[tokio::test]
    async fn plugin_host_exposes_catalog_shelves_and_never_leaks_urls() {
        use crate::transport::{HttpTransport, OutboundRequest, OutboundResponse};
        use crate::{AddonSecret, PluginHost, SecretConfig};

        #[derive(Clone)]
        struct CatalogMock {
            seen: Arc<Mutex<Vec<String>>>,
        }

        impl HttpTransport for CatalogMock {
            fn send(
                &self,
                req: OutboundRequest,
            ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
                let path = req.url.path().to_string();
                self.seen.lock().unwrap().push(path.clone());
                let body = if path.ends_with("/manifest.json") {
                    r#"{"id":"demo","name":"IndiaStreams","resources":["catalog"],"catalogs":[{"type":"movie","id":"trending","name":"Trending in India","extra":[{"name":"skip"}]},{"type":"series","id":"hot","name":"Hot Shows","extraSupported":["skip"]}]}"#
                } else if path.ends_with("/catalog/movie/trending.json") {
                    r#"{"metas":[{"id":"tt0111161","type":"movie","name":"Shawshank","poster":"https://cdn.example/p.jpg","releaseInfo":"1994"}]}"#
                } else {
                    r#"{"metas":[]}"#
                };
                let body = body.to_string();
                Box::pin(async move {
                    Ok(OutboundResponse {
                        status: 200,
                        headers: Vec::new(),
                        body: body.into_bytes(),
                    })
                })
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "velvet-addon-catalog-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let secrets = SecretConfig {
            addons: [(
                "indiastreams".into(),
                AddonSecret {
                    url: "https://catalog.example.com/SECRET_PATH_abc/manifest.json".into(),
                    name: Some("IndiaStreams".into()),
                    ..Default::default()
                },
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let mock = CatalogMock {
            seen: Arc::new(Mutex::new(Vec::new())),
        };
        let host = PluginHost::load_from_dir_with_transport(&dir, secrets, Arc::new(mock.clone()))
            .await
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        // Discovery reads cached manifests only; a cold addon is warmed in the
        // background and shows up on a later call.
        let cold = host.addon_catalog_shelves().await;
        assert!(cold.categories.is_empty() && cold.warming);
        let mut cats = Vec::new();
        for _ in 0..100 {
            cats = host.addon_catalog_shelves().await.categories;
            if !cats.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(cats.len(), 2);
        assert!(cats.iter().all(|c| c.group == "list"));
        assert_eq!(cats[0].id, "addoncat:indiastreams:movie:trending");
        assert_eq!(cats[0].section, "movies");
        assert_eq!(cats[1].section, "tv");
        let cats_json = serde_json::to_string(&cats).unwrap();
        assert!(!cats_json.contains("SECRET_PATH"));
        assert!(!cats_json.contains("catalog.example.com/SECRET"));

        assert!(!host.addon_catalog_shelves().await.warming);

        let AddonCatalogLookup::Found(feed) = host.addon_catalog_feed(&cats[0].id).await else {
            panic!("a listed shelf can be found");
        };
        assert!(host.addon_catalog_sources()["indiastreams"].keeps(&cats[0].id, &feed.source));
        assert!(host.addon_catalog_is_current(&feed));
        let items = host.fetch_addon_catalog_page(&feed, 1).await.unwrap().items;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "movie:tt0111161");
        assert_eq!(items[0].ids.imdb.as_deref(), Some("tt0111161"));
        let items_json = serde_json::to_string(&items).unwrap();
        assert!(!items_json.contains("SECRET_PATH"));

        for unknown in [
            "addoncat:missing:movie:top",
            "addoncat:indiastreams:movie:missing",
            "trending_movies",
        ] {
            assert!(
                matches!(
                    host.addon_catalog_feed(unknown).await,
                    AddonCatalogLookup::Unknown
                ),
                "{unknown}"
            );
        }
    }

    #[tokio::test]
    async fn short_first_page_still_paginates_by_its_own_size() {
        let url =
            normalize_addon_url("https://catalog.example.com/cfg", NetworkScope::Public).unwrap();
        let addon = StremioAddon {
            id: "demo".into(),
            name: "Demo".into(),
            url,
            scope: NetworkScope::Public,
            timeout: Duration::from_secs(5),
            from_env: false,
            allow_p2p_engine: false,
            catalogs: None,
            incarnation: 1,
            catalog_epoch: 1,
        };
        let metas = |range: std::ops::Range<u32>| {
            let items: Vec<String> = range
                .map(|n| format!(r#"{{"id":"tt{n:07}","type":"movie","name":"M{n}"}}"#))
                .collect();
            format!(r#"{{"metas":[{}]}}"#, items.join(","))
        };
        let mut replies = HashMap::new();
        replies.insert("/cfg/catalog/movie/list.json".into(), (200, metas(1..41)));
        replies.insert(
            "/cfg/catalog/movie/list/skip=40.json".into(),
            (200, metas(41..61)),
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let transport = Script {
            replies,
            seen: seen.clone(),
        };
        let catalog = CatalogDescriptor {
            type_: "movie".into(),
            id: "list".into(),
            name: "List".into(),
            supports_skip: true,
        };
        let page1 = fetch_catalog_page(&transport, &addon, &catalog, 1)
            .await
            .unwrap();
        assert_eq!(page1.items.len(), 40);
        assert!(page1.has_more, "a 40 item page is not necessarily the last");
        let page2 = fetch_catalog_page(&transport, &addon, &catalog, 2)
            .await
            .unwrap();
        assert_eq!(page2.items.len(), 20);
        assert_eq!(page2.items[0].ids.imdb.as_deref(), Some("tt0000041"));
        assert!(!page2.has_more, "a shorter page ends the catalog");
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|p| p.ends_with("/skip=40.json"))
        );
    }

    #[tokio::test]
    async fn an_addon_that_repeats_page_one_ends_there_with_no_items() {
        let addon = StremioAddon {
            id: "demo".into(),
            name: "Demo".into(),
            url: normalize_addon_url("https://catalog.example.com/cfg", NetworkScope::Public)
                .unwrap(),
            scope: NetworkScope::Public,
            timeout: Duration::from_secs(5),
            from_env: false,
            allow_p2p_engine: false,
            catalogs: None,
            incarnation: 1,
            catalog_epoch: 1,
        };
        let same = r#"{"metas":[{"id":"tt0000001","name":"One"},{"id":"tt0000002","name":"Two"}]}"#
            .to_string();
        let transport = Script {
            replies: [
                ("/cfg/catalog/movie/top.json".into(), (200, same.clone())),
                ("/cfg/catalog/movie/top/skip=2.json".into(), (200, same)),
            ]
            .into(),
            seen: Arc::default(),
        };
        let catalog = CatalogDescriptor {
            type_: "movie".into(),
            id: "top".into(),
            name: "Top".into(),
            supports_skip: true,
        };
        let first = fetch_catalog_page(&transport, &addon, &catalog, 1).await;
        assert_eq!(first.unwrap().items.len(), 2);
        let second = fetch_catalog_page(&transport, &addon, &catalog, 2)
            .await
            .unwrap();
        assert!(second.items.is_empty() && !second.has_more);
    }

    #[tokio::test]
    async fn only_a_list_without_entries_is_an_empty_catalog() {
        let addon = StremioAddon {
            id: "demo".into(),
            name: "Demo".into(),
            url: normalize_addon_url("https://catalog.example.com/cfg", NetworkScope::Public)
                .unwrap(),
            scope: NetworkScope::Public,
            timeout: Duration::from_secs(5),
            from_env: false,
            allow_p2p_engine: false,
            catalogs: None,
            incarnation: 1,
            catalog_epoch: 1,
        };
        let catalog = CatalogDescriptor {
            type_: "movie".into(),
            id: "top".into(),
            name: "Top".into(),
            supports_skip: true,
        };
        let fetch = |body: &str| {
            let transport = Script {
                replies: [("/cfg/catalog/movie/top.json".into(), (200, body.into()))].into(),
                seen: Arc::default(),
            };
            let (addon, catalog) = (&addon, &catalog);
            async move { fetch_catalog_page(&transport, addon, catalog, 1).await }
        };
        let empty = fetch(r#"{"metas":[]}"#).await.unwrap();
        assert!(empty.items.is_empty() && empty.raw_count == 0 && !empty.has_more);
        for broken in [
            r#"{"metas":[null]}"#,
            r#"{"metas":[null,7,"tt0000001",[]]}"#,
            r#"{"metas":[{}]}"#,
            r#"{"metas":[{"id":null,"name":"No id"},{"id":"junk","name":"Junk"}]}"#,
            r#"{"metas":[{"id":"tt0000001"}]}"#,
        ] {
            let page = fetch(broken).await;
            assert!(matches!(page, Err(AddonError::InvalidResponse)), "{broken}");
        }
        // One readable title makes a page, and the whole list is its size.
        let mixed =
            fetch(r#"{"metas":[null,{"id":"tt0000001","name":"One"},{"id":"junk"}]}"#).await;
        let mixed = mixed.unwrap();
        assert_eq!((mixed.items.len(), mixed.raw_count), (1, 3));
    }

    #[test]
    fn a_label_never_names_the_addon_twice() {
        for (addon, catalog, label) in [
            ("MDBList", "MDBList: Top 50", "MDBList: Top 50"),
            ("MDBList", "mdblist top 50", "mdblist top 50"),
            ("MDBList", "MDBList", "MDBList"),
            ("MDBList", "Top 50", "MDBList: Top 50"),
            ("Top", "Topical", "Top: Topical"),
        ] {
            assert_eq!(catalog_label(addon, catalog, true), label);
        }
        assert_eq!(catalog_label("MDBList", "Top 50", false), "Top 50");
    }

    #[test]
    fn catalogs_that_need_a_parameter_are_not_shelves() {
        let kept = |catalogs: &str| -> Vec<(String, bool)> {
            let manifest = format!(r#"{{"resources":["catalog"],"catalogs":[{catalogs}]}}"#);
            let manifest: crate::addons::WireManifest = serde_json::from_str(&manifest).unwrap();
            let caps = manifest.caps().unwrap();
            caps.catalogs
                .into_iter()
                .map(|c| (c.id, c.supports_skip))
                .collect()
        };
        for required in [
            r#""extra":[{"name":"search","isRequired":true}]"#,
            r#""extra":[{"name":"skip"},{"isRequired":true,"name":"genre","options":["A"]}]"#,
            r#""extraRequired":["search"]"#,
            r#""extraSupported":["search","skip"],"extraRequired":["search"]"#,
            r#""extraRequired":["genre"],"extra":[{"name":"skip"}]"#,
        ] {
            let catalog = format!(r#"{{"type":"movie","id":"x","name":"X",{required}}}"#);
            assert!(kept(&catalog).is_empty(), "{required}");
        }
        for (optional, skip) in [
            (r#""extra":[{"name":"search","isRequired":false}]"#, false),
            (r#""extra":[{"name":"genre"},{"name":"skip"}]"#, true),
            (
                r#""extraSupported":["search","skip"],"extraRequired":[]"#,
                true,
            ),
            (
                r#""extra":[{"name":"skip","isRequired":null}],"extraRequired":null"#,
                true,
            ),
        ] {
            let catalog = format!(r#"{{"type":"movie","id":"x","name":"X",{optional}}}"#);
            assert_eq!(kept(&catalog), [("x".to_string(), skip)], "{optional}");
        }
        // They do not use up room for the shelves behind them either.
        let mut many = vec![r#"{"type":"movie","id":"s","extraRequired":["search"]}"#; 40];
        many.push(r#"{"type":"movie","id":"last"}"#);
        assert_eq!(kept(&many.join(",")), [("last".to_string(), false)]);
    }

    #[test]
    fn catalog_selection_defaults_depend_on_addon_kind() {
        let movie = |id: &str| CatalogDescriptor {
            type_: "movie".into(),
            id: id.into(),
            name: id.into(),
            supports_skip: false,
        };
        let catalog_only = ManifestCaps {
            stream: None,
            subtitles: None,
            offers_catalog: true,
            catalogs: vec![movie("top")],
        };
        let combined = ManifestCaps {
            stream: Some(crate::addon_caps::ResourceCaps { rules: Vec::new() }),
            ..catalog_only.clone()
        };
        assert!(catalog_enabled(None, &catalog_only, &movie("top")));
        if combined.stream.is_some() {
            assert!(!catalog_enabled(None, &combined, &movie("top")));
        }
        let picked = vec!["movie:top".to_string()];
        assert!(catalog_enabled(Some(&picked), &combined, &movie("top")));
        assert!(!catalog_enabled(Some(&[]), &catalog_only, &movie("top")));
    }

    #[tokio::test]
    async fn catalog_without_skip_rejects_later_pages() {
        let url =
            normalize_addon_url("https://catalog.example.com/cfg", NetworkScope::Public).unwrap();
        let addon = StremioAddon {
            id: "demo".into(),
            name: "Demo".into(),
            url,
            scope: NetworkScope::Public,
            timeout: Duration::from_secs(5),
            from_env: false,
            allow_p2p_engine: false,
            catalogs: None,
            incarnation: 1,
            catalog_epoch: 1,
        };
        let transport = Script {
            replies: HashMap::new(),
            seen: Arc::new(Mutex::new(Vec::new())),
        };
        let catalog = CatalogDescriptor {
            type_: "movie".into(),
            id: "top".into(),
            name: "Top".into(),
            supports_skip: false,
        };
        let page = fetch_catalog_page(&transport, &addon, &catalog, 2)
            .await
            .unwrap();
        assert!(page.items.is_empty() && !page.has_more);
        assert!(transport.seen.lock().unwrap().is_empty());
    }
}
