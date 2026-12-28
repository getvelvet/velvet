//! Host-side client for user-configured Stremio-protocol scraper addons
//! (AIOStreams, self-hosted Comet, MediaFusion, private Torrentio instances).
//!
//! Why this lives in the host and not in a Wasm plugin: addon URLs are
//! operator configuration *and* secrets — AIOStreams, Comet, Torrentio and
//! MediaFusion encode debrid API keys and private config blobs in the URL
//! path. A parameterized guest would have to hold that URL in its linear
//! memory to build requests (breaking "credentials never enter plugin
//! memory"), and LAN addons would need holes in the plugin URL policy
//! (https-only, port 443, no IP literals). Keeping the client here leaves the
//! Wasm sandbox untouched; this module applies its own, stricter-by-default
//! network policy to the few URL shapes it ever requests:
//! `GET <base>/stream/<type>/<id>.json`, `GET <base>/subtitles/<type>/<id>.json`
//! (ids are the `(type, id)` pairs the addon's manifest accepts, see
//! [`crate::addon_caps`]) and `<base>/manifest.json` (validation and
//! capabilities).
//!
//! Secret handling rules enforced here:
//! - the URL is only held by [`AddonSecret`] / [`AddonUrl`], whose `Debug`
//!   impls print the origin only;
//! - every error is a closed enum with fixed text (no URL, no upstream body,
//!   no transport error string);
//! - streams never carry the addon's `url` field (`direct_url`), because an
//!   addon's playback URL embeds the same debrid key or config blob. Addons
//!   in debrid mode (url-only streams) are played through *playback
//!   tickets*: the link stays in a brain-side [`PlaybackTickets`] store, the
//!   candidate carries only an opaque ticket id, and at play time the brain
//!   classifies the link one request at a time ([`classify_playback`]) and
//!   hands out only a redirect to another public host (the debrid CDN
//!   file). A stream the addon serves itself from its own origin is relayed
//!   instead ([`crate::relay`]): its link is a key to the addon's account,
//!   so the brain gets a handle and bytes, never the URL. Anything else is
//!   a failure of that one link, never of the addon;
//! - subtitle URLs stay behind host-side subtitle tickets the same way
//!   ([`crate::addon_subtitles`]);
//! - the only display surface is [`velvet_proto::AddonInfo`]
//!   (id, label, `scheme://host[:port]`).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use url::{Host, Url};
use velvet_proto::net::{is_local_hostname, is_public_ip};
use velvet_proto::{AddonInfo, AddonPlayResult, MediaKind, ProviderStatus};

pub mod aiomanager;
mod stream_data;
use stream_data::{LenientObject, Signal, StreamData};

use crate::bindings::wit_types;
use crate::transport::{HttpTransport, MAX_RESPONSE_BYTES, OutboundRequest, identity_encoded};

/// Maximum number of custom addons that are loaded.
pub const MAX_ADDONS: usize = 16;
/// Default per-addon scrape budget. Aggregators such as AIOStreams fan out
/// to many upstream scrapers, so this is a little above the plugin budget.
pub const DEFAULT_ADDON_TIMEOUT: Duration = Duration::from_millis(5_000);
pub const MIN_ADDON_TIMEOUT_MS: u64 = 500;
pub const MAX_ADDON_TIMEOUT_MS: u64 = 15_000;
/// Manifest fetches (validation and probes) get a fixed budget.
pub const MANIFEST_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_ADDON_URL_BYTES: usize = 4096;
const MAX_ADDON_ID_BYTES: usize = 32;
const MAX_ADDON_NAME_CHARS: usize = 64;
/// Streams kept per addon response (same cap as guest lists).
const MAX_ADDON_STREAMS: usize = crate::MAX_GUEST_LIST_ITEMS;
/// Debrid-mode (url-only) streams kept per addon response.
const MAX_ADDON_LINKS: usize = 200;
/// One deadline for a whole playback resolve: the wait for a resolve slot
/// and every request the classifier makes share it (debrid addons may add
/// and cache the torrent before answering; a Usenet engine may fetch a
/// release). It stays under the TV's 45 s API read timeout.
pub const PLAYBACK_TIMEOUT: Duration = Duration::from_secs(40);
/// Redirects followed after the first request to a playback link, so one
/// resolve makes at most four requests. Each may cost the user a download.
const MAX_PLAYBACK_FOLLOWS: usize = 3;
/// A file smaller than this is an error clip or a stub, never a film
/// (AIOStreams' clips are 15-31 KB).
const MIN_MEDIA_BYTES: u64 = 1024 * 1024;
/// A stream that advertised [`LARGE_ADVERTISED_BYTES`] or more and turns out
/// smaller than this is not the file it claimed to be.
const MIN_LARGE_MEDIA_BYTES: u64 = 8 * 1024 * 1024;
const LARGE_ADVERTISED_BYTES: u64 = 100 * 1024 * 1024;
/// The largest file a `Content-Range` may claim: 1 TiB. No video is longer,
/// and a total near `u64::MAX` is a server testing the arithmetic.
pub(crate) const MAX_MEDIA_BYTES: u64 = 1 << 40;
/// Playback tickets live this long after the resolve that minted them.
const TICKET_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// Upper bound on stored tickets (oldest evicted first).
const MAX_TICKETS: usize = 16_384;
/// Longest playback link or redirect target accepted (also once parsed,
/// which can percent-encode a raw string to ~3x its length).
const MAX_LINK_BYTES: usize = 4096;
/// Filenames kept on a ticket.
const MAX_TICKET_FILENAME_CHARS: usize = 512;

/// Ids an addon may never take: bundled plugin ids and credential slots, so
/// provider attribution can never be confused with a shipped provider.
const RESERVED_ADDON_IDS: &[&str] = &[
    "torrentio",
    "comet",
    "torz",
    "seadex",
    "nyaa",
    "anilist",
    "builtin",
    "velvet",
    "all",
    "none",
    "addon",
    "addons",
];

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// One user-configured addon as stored in `secrets.toml` (`[addons.<id>]`).
///
/// Parsing is lenient on purpose: a typo in one addon must never make the
/// whole secrets file (and every other credential) fail to load. The brain's
/// config loader records per-addon problems in [`AddonSecret::problem`].
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddonSecret {
    /// Base, `manifest.json`, or `stremio://` URL. Secret.
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Host-only opt-in: allow http and LAN/loopback/CGNAT/ULA addresses.
    /// Never settable through the HTTP setup API.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_private_network: bool,
    /// Host-only opt-in: play a torrent that the addon's own engine would
    /// download on the addon's connection (`docs/AIOSTREAMS.md`, section
    /// 9). Never settable through the HTTP setup API.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_p2p_engine: bool,
    /// A sample returned a playback link, or the host declared that this
    /// configuration provides them. Only a setup hint, never a network grant.
    #[serde(default, skip_serializing_if = "is_false")]
    pub playback_links: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Came from `VELVET_ADDON_*` environment variables; never persisted.
    #[serde(skip)]
    pub from_env: bool,
    /// Configuration problem found while loading (fixed text, never the
    /// URL); the addon is listed but not scraped. Never persisted.
    #[serde(skip)]
    pub problem: Option<String>,
    /// The original value of an `[addons.<id>]` entry that failed to parse
    /// (any TOML shape, encoded by the brain's config loader), written back
    /// verbatim so saving another credential never destroys a hand-edited
    /// (secret) entry. Secret; never shown.
    #[serde(skip)]
    pub preserved_toml: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl std::fmt::Debug for AddonSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddonSecret")
            .field("name", &self.name)
            .field("allow_private_network", &self.allow_private_network)
            .field("allow_p2p_engine", &self.allow_p2p_engine)
            .field("timeout_ms", &self.timeout_ms)
            .field("from_env", &self.from_env)
            .field("problem", &self.problem)
            .finish_non_exhaustive()
    }
}

impl AddonSecret {
    pub fn scope(&self) -> NetworkScope {
        if self.allow_private_network {
            NetworkScope::PrivateOptIn
        } else {
            NetworkScope::Public
        }
    }

    /// Only the brain host may change env-sourced, private-network,
    /// torrent-engine, or malformed (hand-edited) addons: a setting given
    /// on the host for one addon must not pass to whatever URL the setup
    /// page puts under its id.
    pub fn managed_on_host(&self) -> bool {
        self.from_env
            || self.allow_private_network
            || self.allow_p2p_engine
            || self.preserved_toml.is_some()
            || self.problem.is_some()
    }
}

/// Which destinations an addon may reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NetworkScope {
    /// https only; DNS answers and IP literals must be globally routable.
    Public,
    /// Operator opt-in for self-hosted addons: http or https, LAN, loopback,
    /// CGNAT/Tailscale and ULA addresses. Link-local (cloud metadata),
    /// unspecified, multicast and reserved addresses stay forbidden.
    PrivateOptIn,
}

/// True when `id` is a well-formed addon id: 1-32 of `[a-z0-9-]`, starting
/// with a letter or digit.
pub fn valid_addon_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ADDON_ID_BYTES
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// True when `id` collides with a bundled plugin id or credential slot.
pub fn is_reserved_addon_id(id: &str) -> bool {
    RESERVED_ADDON_IDS.contains(&id) || crate::policy::is_known_slot(id)
}

/// Slug an addon id from a display name ("My AIOStreams" -> "my-aiostreams").
pub fn addon_id_from_name(name: &str) -> Option<String> {
    let mut out = String::new();
    let mut dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(c.to_ascii_lowercase());
            if out.len() >= MAX_ADDON_ID_BYTES {
                break;
            }
        } else {
            dash = true;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    valid_addon_id(&out).then_some(out)
}

/// Invisible formatting characters (Unicode Cf subset) that can reorder or
/// hide text in a terminal or UI: bidi overrides/isolates, zero-width
/// characters, word joiners, BOM, soft hyphen, Arabic letter mark.
fn is_format_char(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
}

/// Trim, strip control and invisible formatting characters, collapse
/// whitespace, and cap a label.
pub fn sanitize_label(raw: &str) -> Option<String> {
    let visible: String = raw.chars().filter(|c| !is_format_char(*c)).collect();
    let collapsed = visible
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let capped: String = collapsed.chars().take(MAX_ADDON_NAME_CHARS).collect();
    let capped = capped.trim().to_string();
    (!capped.is_empty()).then_some(capped)
}

/// Clamp a configured timeout into the supported range.
pub fn addon_timeout(timeout_ms: Option<u64>) -> Duration {
    timeout_ms
        .map(|ms| Duration::from_millis(ms.clamp(MIN_ADDON_TIMEOUT_MS, MAX_ADDON_TIMEOUT_MS)))
        .unwrap_or(DEFAULT_ADDON_TIMEOUT)
}

// ---------------------------------------------------------------------------
// URL normalization + network policy
// ---------------------------------------------------------------------------

/// A validated, normalized addon base URL (no trailing slash, no
/// `manifest.json`, no query/fragment/userinfo). `Debug` prints the origin.
#[derive(Clone, PartialEq, Eq)]
pub struct AddonUrl {
    base: Url,
}

impl std::fmt::Debug for AddonUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AddonUrl({}/…)", self.origin())
    }
}

impl AddonUrl {
    /// The normalized base URL, for storing in `secrets.toml`. Secret.
    pub fn expose_secret(&self) -> &str {
        self.base.as_str()
    }

    /// `scheme://host[:port]` — the only part of the URL that is displayed.
    pub fn origin(&self) -> String {
        self.base.origin().ascii_serialization()
    }

    /// The normalized base URL. Secret: only for requests and redaction.
    pub(crate) fn secret_str(&self) -> &str {
        self.base.as_str()
    }

    /// The normalized base path (secret part of the URL), without the
    /// trailing slash.
    pub(crate) fn secret_path(&self) -> &str {
        self.base.path().trim_end_matches('/')
    }

    pub(crate) fn manifest_url(&self) -> Url {
        self.join(&["manifest.json"])
    }

    pub(crate) fn stream_url(&self, target: &StremioTarget) -> Url {
        self.join(&["stream", target.kind, &format!("{}.json", target.id)])
    }

    pub(crate) fn subtitles_url(&self, target: &StremioTarget) -> Url {
        self.join(&["subtitles", target.kind, &format!("{}.json", target.id)])
    }

    fn join(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(segments);
        }
        url
    }
}

/// Why a configured URL was refused. Messages are fixed and never echo input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddonUrlError {
    Empty,
    TooLong,
    Whitespace,
    Unparseable,
    Scheme,
    InsecureScheme,
    Userinfo,
    Query,
    NoHost,
    /// Port 0 is not a destination.
    Port,
    LocalHostname,
    PrivateAddress,
    ForbiddenAddress,
}

impl std::fmt::Display for AddonUrlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Empty => "addon URL is empty",
            Self::TooLong => "addon URL is longer than 4096 bytes",
            Self::Whitespace => "addon URL contains spaces or control characters",
            Self::Unparseable => "addon URL is not a valid URL",
            Self::Scheme => "addon URL must start with https:// (or stremio://)",
            Self::InsecureScheme => {
                "addon URL must use https; plain http needs allow_private_network on the brain host"
            }
            Self::Userinfo => "addon URL must not contain a username or password",
            Self::Query => "addon URL must not contain a ?query string",
            Self::NoHost => "addon URL has no host",
            Self::Port => "addon URL must not use port 0",
            Self::LocalHostname => {
                "local or single-label hostnames need allow_private_network on the brain host"
            }
            Self::PrivateAddress => {
                "private, loopback, or reserved addresses need allow_private_network on the brain host"
            }
            Self::ForbiddenAddress => {
                "link-local, cloud-metadata, multicast, and unspecified addresses are never allowed"
            }
        })
    }
}

impl std::error::Error for AddonUrlError {}

/// Normalize a user-pasted addon URL into its base URL under `scope`.
///
/// Accepts a base URL, a `.../manifest.json` URL, a `.../configure` page
/// URL, or a `stremio://` install link; strips trailing slashes and the
/// fragment.
pub fn normalize_addon_url(raw: &str, scope: NetworkScope) -> Result<AddonUrl, AddonUrlError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(AddonUrlError::Empty);
    }
    if raw.len() > MAX_ADDON_URL_BYTES {
        return Err(AddonUrlError::TooLong);
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(AddonUrlError::Whitespace);
    }
    // `stremio://` is a non-special scheme whose host the url crate would not
    // normalize; rewrite it *before* parsing so IPv4 forms are canonicalized.
    let rewritten;
    let raw = match raw.get(..10) {
        Some(prefix) if prefix.eq_ignore_ascii_case("stremio://") => {
            rewritten = format!("https://{}", &raw[10..]);
            rewritten.as_str()
        }
        _ => raw,
    };
    let mut url = Url::parse(raw).map_err(|_| AddonUrlError::Unparseable)?;
    match (url.scheme(), scope) {
        ("https", _) | ("http", NetworkScope::PrivateOptIn) => {}
        ("http", NetworkScope::Public) => return Err(AddonUrlError::InsecureScheme),
        _ => return Err(AddonUrlError::Scheme),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(AddonUrlError::Userinfo);
    }
    match url.query() {
        Some("") => url.set_query(None),
        Some(_) => return Err(AddonUrlError::Query),
        None => {}
    }
    url.set_fragment(None);
    if url.port() == Some(0) {
        return Err(AddonUrlError::Port);
    }
    check_host(&url, scope)?;
    if url.cannot_be_a_base() {
        return Err(AddonUrlError::Unparseable);
    }
    let mut path = url.path().trim_end_matches('/').to_string();
    for suffix in ["/manifest.json", "/configure"] {
        if let Some(start) = path.len().checked_sub(suffix.len())
            && path
                .get(start..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
        {
            path.truncate(start);
            break;
        }
    }
    let path = path.trim_end_matches('/');
    url.set_path(if path.is_empty() { "/" } else { path });
    Ok(AddonUrl { base: url })
}

/// Validate the URL host against `scope`. Re-checked before every request:
/// reqwest never consults the DNS resolver for IP-literal hosts.
pub(crate) fn check_host(url: &Url, scope: NetworkScope) -> Result<(), AddonUrlError> {
    match url.host() {
        None => Err(AddonUrlError::NoHost),
        Some(Host::Domain(domain)) => {
            // One trailing dot is the DNS root. Anything left ending in a
            // dot has an empty label: not a name to hand to a resolver, and
            // never the same host as its dotless spelling.
            let domain = domain
                .strip_suffix('.')
                .unwrap_or(domain)
                .to_ascii_lowercase();
            if domain.is_empty() || domain.ends_with('.') {
                Err(AddonUrlError::NoHost)
            } else if scope == NetworkScope::Public && is_local_hostname(&domain) {
                Err(AddonUrlError::LocalHostname)
            } else {
                Ok(())
            }
        }
        Some(Host::Ipv4(ip)) => check_ip(IpAddr::V4(ip), scope),
        Some(Host::Ipv6(ip)) => check_ip(IpAddr::V6(ip), scope),
    }
}

fn check_ip(ip: IpAddr, scope: NetworkScope) -> Result<(), AddonUrlError> {
    if scope_allows_ip(scope, ip) {
        Ok(())
    } else if scope == NetworkScope::Public && private_scope_ip_allowed(ip) {
        Err(AddonUrlError::PrivateAddress)
    } else {
        Err(AddonUrlError::ForbiddenAddress)
    }
}

/// Whether a resolved or literal address is reachable under `scope`.
pub(crate) fn scope_allows_ip(scope: NetworkScope, ip: IpAddr) -> bool {
    match scope {
        NetworkScope::Public => public_scope_ip_allowed(ip),
        NetworkScope::PrivateOptIn => private_scope_ip_allowed(ip),
    }
}

/// `is_public_ip`, minus IPv6 transition and deprecated forms that can
/// carry a non-public target: 6to4 (judged by its embedded IPv4), Teredo
/// (2001::/32), site-local fec0::/10, and the discard prefix 100::/64.
fn public_scope_ip_allowed(ip: IpAddr) -> bool {
    if !is_public_ip(ip) {
        return false;
    }
    let IpAddr::V6(v6) = ip else { return true };
    let seg = v6.segments();
    if seg[0] == 0x2002 {
        let [a, b] = seg[1].to_be_bytes();
        let [c, d] = seg[2].to_be_bytes();
        return is_public_ip(IpAddr::V4(std::net::Ipv4Addr::new(a, b, c, d)));
    }
    !((seg[0] == 0x2001 && seg[1] == 0)
        || (seg[0] & 0xffc0) == 0xfec0
        || seg[..4] == [0x0100, 0, 0, 0])
}

/// Cloud metadata endpoints that live inside otherwise-private ranges:
/// Alibaba Cloud (100.100.100.200, inside CGNAT) and AWS IMDS over IPv6
/// (fd00:ec2::254, inside ULA).
const METADATA_V4: [u8; 4] = [100, 100, 100, 200];
const METADATA_V6: [u16; 8] = [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254];

/// Private-network opt-in still refuses link-local (169.254/16 cloud
/// metadata, fe80::/10), known metadata addresses, unspecified, multicast,
/// broadcast and reserved space, and IPv6 forms that can smuggle those
/// (IPv4-compatible, IPv4-translated `::ffff:0:0/96`, NAT64, Teredo; 6to4
/// is judged by its embedded IPv4), plus deprecated site-local `fec0::/10`
/// and the discard prefix `100::/64`.
pub(crate) fn private_scope_ip_allowed(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || o[0] == 0
                || o[0] >= 240
                || o == METADATA_V4)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return private_scope_ip_allowed(IpAddr::V4(v4));
            }
            if v6.is_loopback() {
                return true;
            }
            let seg = v6.segments();
            if seg[0] == 0x2002 {
                let [a, b] = seg[1].to_be_bytes();
                let [c, d] = seg[2].to_be_bytes();
                return private_scope_ip_allowed(IpAddr::V4(std::net::Ipv4Addr::new(a, b, c, d)));
            }
            !(v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xffc0) == 0xfe80
                || (seg[0] & 0xffc0) == 0xfec0
                || seg[..6] == [0; 6]
                || seg[..6] == [0, 0, 0, 0, 0xffff, 0]
                || seg[..4] == [0x0100, 0, 0, 0]
                || (seg[0] == 0x64 && seg[1] == 0xff9b)
                || (seg[0] == 0x2001 && seg[1] == 0)
                || seg == METADATA_V6)
        }
    }
}

// ---------------------------------------------------------------------------
// Resolved addons
// ---------------------------------------------------------------------------

/// A validated addon ready to scrape. `Debug` never shows the URL.
#[derive(Debug, Clone)]
pub(crate) struct StremioAddon {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) url: AddonUrl,
    pub(crate) scope: NetworkScope,
    pub(crate) timeout: Duration,
    pub(crate) from_env: bool,
    /// The host allowed this addon's own engine to stream torrents.
    pub(crate) allow_p2p_engine: bool,
    /// Which configuration of this addon id this is ([`Incarnations`]).
    /// Zero until the addon is published in a host's routes.
    pub(crate) incarnation: u64,
}

/// Numbers each configured addon, so that what was made for one
/// configuration of an addon dies with it.
///
/// An addon keeps its number for as long as its id, its normalized URL,
/// its network scope and its torrent-engine setting stay as they are: a
/// reload of other credentials, a new label or a new timeout changes
/// nothing. Removing it, pointing it at another URL or changing its
/// private-network or torrent-engine setting ends that number for good,
/// and adding the same URL back gets a new one. Comparing URLs
/// could not tell a re-added addon from the one that was removed, so a
/// ticket or a relay from before the removal would have come back to life.
///
/// Secret (holds addon base URLs).
#[derive(Default)]
pub(crate) struct Incarnations {
    /// Addon id -> its base URL, what the host allowed it, and its number.
    live: HashMap<String, (Arc<str>, HostGrants, u64)>,
    /// Completed ticket resolutions per incarnation, newest first. Only
    /// fixed codes and the monotonic time of the answer belong here.
    recent: HashMap<u64, VecDeque<(tokio::time::Instant, &'static str)>>,
    /// The last number handed out. Numbers start at 1 and are never reused.
    last: u64,
}

/// What only the brain host can allow an addon: changing either one is a
/// new incarnation, so nothing made under the old setting outlives it.
type HostGrants = (NetworkScope, bool);

impl std::fmt::Debug for Incarnations {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Incarnations")
            .field("live", &self.live.len())
            .field("last", &self.last)
            .finish()
    }
}

impl Incarnations {
    const HISTORY_SIZE: usize = 6;
    const HISTORY_WINDOW: Duration = Duration::from_secs(3600);

    /// Number `addons`, the complete set about to be published, and forget
    /// every addon that is not among them.
    pub(crate) fn assign(&mut self, addons: &[Arc<StremioAddon>]) -> Vec<Arc<StremioAddon>> {
        let mut live = HashMap::with_capacity(addons.len());
        let numbered = addons
            .iter()
            .map(|addon| {
                let base = addon.url.secret_str();
                let grants: HostGrants = (addon.scope, addon.allow_p2p_engine);
                let (base, number) = match self.live.get(&addon.id) {
                    Some((kept, granted, number)) if &**kept == base && *granted == grants => {
                        (kept.clone(), *number)
                    }
                    _ => {
                        self.last += 1;
                        (Arc::from(base), self.last)
                    }
                };
                live.insert(addon.id.clone(), (base, grants, number));
                Arc::new(StremioAddon {
                    incarnation: number,
                    ..(**addon).clone()
                })
            })
            .collect();
        self.recent
            .retain(|number, _| live.values().any(|(_, _, n)| n == number));
        self.live = live;
        numbered
    }

    pub(crate) fn record_play(
        &mut self,
        addon: &StremioAddon,
        error: Option<PlaybackError>,
    ) -> Result<(), PlaybackError> {
        if !matches!(self.live.get(&addon.id), Some((_, _, n)) if *n == addon.incarnation) {
            return Err(PlaybackError::AddonChanged);
        }
        let plays = self.recent.entry(addon.incarnation).or_default();
        plays.truncate(Self::HISTORY_SIZE - 1);
        plays.push_front((
            tokio::time::Instant::now(),
            error.map_or("RESOLVED", PlaybackError::code),
        ));
        Ok(())
    }

    pub(crate) fn describe_plays(&self, active: &[Arc<StremioAddon>], listing: &mut [AddonInfo]) {
        let now = tokio::time::Instant::now();
        for addon in active {
            if let Some(plays) = self.recent.get(&addon.incarnation)
                && let Some(info) = listing.iter_mut().find(|info| info.id == addon.id)
            {
                info.recent_plays = plays
                    .iter()
                    .take_while(|(at, _)| now.duration_since(*at) < Self::HISTORY_WINDOW)
                    .map(|(at, code)| AddonPlayResult {
                        age_secs: now.duration_since(*at).as_secs(),
                        code: (*code).into(),
                    })
                    .collect();
            }
        }
    }
}

impl StremioAddon {
    pub(crate) fn info(&self, status: ProviderStatus) -> AddonInfo {
        AddonInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            origin: Some(self.url.origin()),
            private_network: self.scope == NetworkScope::PrivateOptIn,
            from_env: self.from_env,
            managed_on_host: self.from_env
                || self.scope == NetworkScope::PrivateOptIn
                || self.allow_p2p_engine,
            timeout_ms: self.timeout.as_millis() as u64,
            status,
            problem: None,
            sample_note: None,
            playback_links: false,
            recent_plays: Vec::new(),
        }
    }
}

/// Validated addons plus a display-safe entry for every configured addon
/// (including the ones skipped because of a configuration problem).
#[derive(Debug, Default)]
pub(crate) struct ResolvedAddons {
    pub(crate) active: Vec<Arc<StremioAddon>>,
    pub(crate) listing: Vec<AddonInfo>,
}

/// Validate every configured addon. Invalid entries are logged by id (never
/// by URL) and listed with a fixed `problem`; `taken_ids` holds loaded plugin
/// ids so provider attribution stays unambiguous.
pub(crate) fn resolve_addons(
    addons: &BTreeMap<String, AddonSecret>,
    taken_ids: &HashSet<String>,
) -> ResolvedAddons {
    let mut out = ResolvedAddons::default();
    let mut invalid_ids = 0usize;
    for (raw_id, secret) in addons {
        // `#` can never appear in a valid id, so placeholders cannot collide.
        let id = if valid_addon_id(raw_id) {
            raw_id.clone()
        } else {
            invalid_ids += 1;
            format!("#invalid-{invalid_ids}")
        };
        let name = secret
            .name
            .as_deref()
            .and_then(sanitize_label)
            .unwrap_or_else(|| id.clone());
        let timeout = addon_timeout(secret.timeout_ms);
        let problem = if let Some(problem) = &secret.problem {
            Some(problem.clone())
        } else if !valid_addon_id(raw_id) {
            Some("addon id must be 1-32 lowercase letters, digits, or dashes".to_string())
        } else if is_reserved_addon_id(raw_id) || taken_ids.contains(raw_id) {
            Some("addon id collides with a bundled provider; choose another id".to_string())
        } else if out.active.len() >= MAX_ADDONS {
            Some(format!("only {MAX_ADDONS} custom addons are supported"))
        } else {
            None
        };
        let normalized = normalize_addon_url(&secret.url, secret.scope());
        match (problem, normalized) {
            (None, Ok(url)) => out.active.push(Arc::new(StremioAddon {
                id,
                name,
                url,
                scope: secret.scope(),
                timeout,
                from_env: secret.from_env,
                allow_p2p_engine: secret.allow_p2p_engine,
                incarnation: 0,
            })),
            (problem, normalized) => {
                let problem = problem.unwrap_or_else(|| match &normalized {
                    Err(err) => err.to_string(),
                    Ok(_) => unreachable!(),
                });
                tracing::warn!(addon = %id, %problem, "custom addon skipped");
                out.listing.push(AddonInfo {
                    id,
                    name,
                    origin: normalized.ok().map(|url| url.origin()),
                    private_network: secret.allow_private_network,
                    from_env: secret.from_env,
                    managed_on_host: secret.managed_on_host() || !valid_addon_id(raw_id),
                    timeout_ms: timeout.as_millis() as u64,
                    status: ProviderStatus::Invalid,
                    problem: Some(problem),
                    sample_note: None,
                    playback_links: false,
                    recent_plays: Vec::new(),
                });
                continue;
            }
        }
        if let Some(addon) = out.active.last() {
            let mut info = addon.info(ProviderStatus::Unchecked);
            info.playback_links = secret.playback_links;
            out.listing.push(info);
        }
    }
    out
}

/// Strings that must be scrubbed from anything reflected into plugin memory:
/// the configured URL, its normalized form, and its secret path. A root URL
/// (`https://addon.example.com/`) carries no secret and is skipped, so a
/// public addon host never scrubs unrelated plugin responses.
/// Shortest decoded token treated as a credential (debrid keys are 16+).
const MIN_DECODED_SECRET: usize = 16;

/// Credential-shaped values inside an addon's config segment, as an echo
/// could spell them decoded: the percent-decoded segment, its long
/// `[A-Za-z0-9._-]` tokens (`realdebrid=<key>|...`), and every long string
/// value of a base64(url) JSON config (and their tokens). Nothing is
/// dropped: the segment's own length bounds how many values it can hold
/// (each is at least 16 bytes of it).
fn decoded_config_values(segment: &str) -> Vec<String> {
    fn keep(value: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
        if value.len() >= MIN_DECODED_SECRET && seen.insert(value.to_string()) {
            out.push(value.to_string());
        }
    }
    fn tokens(text: &str, out: &mut Vec<String>, seen: &mut HashSet<String>) {
        for token in
            text.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
        {
            keep(token, out, seen);
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::from([segment.to_string()]);
    let decoded = percent_decode(segment);
    keep(&decoded, &mut out, &mut seen);
    tokens(&decoded, &mut out, &mut seen);
    if let Some(json) = base64_decode(decoded.trim_end_matches('='))
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    {
        // Iterative walk: serde's own recursion limit bounds the depth.
        let mut stack = vec![&json];
        while let Some(value) = stack.pop() {
            match value {
                serde_json::Value::String(s) => {
                    keep(s, &mut out, &mut seen);
                    tokens(s, &mut out, &mut seen);
                }
                serde_json::Value::Array(items) => stack.extend(items),
                serde_json::Value::Object(map) => stack.extend(map.values()),
                _ => {}
            }
        }
    }
    out
}

pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (
            bytes[i],
            bytes.get(i + 1).copied().and_then(hex),
            bytes.get(i + 2).copied().and_then(hex),
        ) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Standard or URL-safe base64 without padding; `None` on any other byte.
pub(crate) fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in s.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

pub(crate) fn redaction_values(addons: &BTreeMap<String, AddonSecret>) -> Vec<String> {
    let mut values = Vec::new();
    for secret in addons.values() {
        let raw = secret.url.trim();
        if raw.is_empty() {
            continue;
        }
        match normalize_addon_url(raw, NetworkScope::PrivateOptIn) {
            Ok(url) if url.secret_path().is_empty() => {}
            Ok(url) => {
                values.push(raw.to_string());
                values.push(url.secret_str().to_string());
                // Short paths ("/stremio") are not secret on their own.
                let path = url.secret_path();
                if path.len() >= 16 {
                    values.push(path.to_string());
                }
                // A config blob or key is one long segment, and an echo can
                // spell it alone (`?config=<segment>`), or decoded.
                for segment in path.split('/').filter(|s| s.len() >= 16) {
                    values.push(segment.to_string());
                    values.extend(decoded_config_values(segment));
                }
            }
            // Unparseable entries are still redacted verbatim, unless too
            // short to be anything but a common word.
            Err(_) if raw.len() >= 16 => values.push(raw.to_string()),
            Err(_) => {}
        }
    }
    values
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Why an addon request failed. Fixed messages: never a URL, never an
/// upstream body, never a formatted transport error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddonError {
    /// No `(type, id)` pair of the title is one the addon's manifest accepts
    /// (or the title has no usable id at all).
    MissingId,
    NeedsEpisode,
    Blocked,
    Timeout(u64),
    Network,
    Status(u16),
    TooLarge,
    InvalidResponse,
    NotStremioAddon,
}

impl std::fmt::Display for AddonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingId => f.write_str("no id this addon accepts"),
            Self::NeedsEpisode => f.write_str("series/anime scrape requires an episode reference"),
            Self::Blocked => f.write_str("destination refused by the addon network policy"),
            Self::Timeout(ms) => write!(f, "timed out after {ms} ms"),
            Self::Network => {
                f.write_str("request failed (DNS, TLS, connection, blocked address, or redirect)")
            }
            Self::Status(code) => write!(f, "HTTP {code}"),
            Self::TooLarge => write!(f, "response exceeds {MAX_RESPONSE_BYTES} bytes"),
            Self::InvalidResponse => f.write_str("response is not valid JSON"),
            Self::NotStremioAddon => {
                f.write_str("manifest does not describe a Stremio stream or subtitles addon")
            }
        }
    }
}

impl std::error::Error for AddonError {}

impl AddonError {
    /// Diagnostic classification shared with credential probes. A policy
    /// refusal reads as `Unreachable`, like a host that does not resolve.
    pub fn provider_status(self) -> ProviderStatus {
        match self {
            Self::Status(400 | 401 | 403 | 404 | 410)
            | Self::NotStremioAddon
            | Self::InvalidResponse => ProviderStatus::Invalid,
            _ => ProviderStatus::Unreachable,
        }
    }

    /// The error as shown to HTTP/MCP callers: a DNS answer refused by the
    /// network policy is reported exactly like any other network failure,
    /// so probes cannot be used to learn which names resolve to internal
    /// addresses. The brain host's CLI keeps the precise error.
    pub fn for_remote(self) -> Self {
        match self {
            Self::Blocked => Self::Network,
            other => other,
        }
    }
}

/// `movie/tt0133093.json`, `series/tt0944947:1:2.json` or
/// `anime/kitsu:7442:6.json` (the id is a path segment, so it is
/// percent-encoded by the url crate if needed; every component is digits or
/// `tt` + digits, see [`crate::addon_caps::candidates`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StremioTarget {
    pub(crate) kind: &'static str,
    pub(crate) id: String,
}

/// The IMDb pair: a mirror of `stremio_path` in `plugins/common/stremio.mbt`,
/// with a strict IMDb id check (the id comes from the client request and
/// becomes a path segment).
pub(crate) fn stremio_target(
    imdb: Option<&str>,
    kind: MediaKind,
    season: Option<u16>,
    episode: Option<u16>,
) -> Result<StremioTarget, AddonError> {
    let imdb = imdb
        .map(str::trim)
        .filter(|id| valid_imdb_id(id))
        .ok_or(AddonError::MissingId)?;
    let episode = match (season, episode) {
        (Some(season), Some(episode)) => Some((season, episode)),
        (None, Some(episode)) => Some((1, episode)),
        _ => None,
    };
    match (episode, kind) {
        (Some((season, episode)), _) => Ok(StremioTarget {
            kind: "series",
            id: format!("{imdb}:{season}:{episode}"),
        }),
        (None, MediaKind::Movie) => Ok(StremioTarget {
            kind: "movie",
            id: imdb.to_string(),
        }),
        (None, _) => Err(AddonError::NeedsEpisode),
    }
}

fn valid_imdb_id(id: &str) -> bool {
    id.strip_prefix("tt").is_some_and(|digits| {
        (1..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

/// Largest manifest accepted (manifests are a few KiB; the cap bounds the
/// cost of a hostile one). Enforced by the transport while streaming.
pub(crate) const MAX_MANIFEST_BYTES: usize = 1024 * 1024;

/// GET `url` under `scope` and return the (size-capped) JSON body bytes with
/// lone surrogate escapes repaired.
pub(crate) async fn get_body(
    transport: &dyn HttpTransport,
    url: Url,
    scope: NetworkScope,
    timeout: Duration,
    max_bytes: usize,
) -> Result<Vec<u8>, AddonError> {
    let body = get_raw(
        transport,
        url,
        scope,
        timeout,
        max_bytes,
        "application/json",
    )
    .await?;
    Ok(match replace_lone_surrogates(&body) {
        std::borrow::Cow::Borrowed(_) => body,
        std::borrow::Cow::Owned(fixed) => fixed,
    })
}

/// GET `url` under `scope` and return the raw body. Caps below the
/// transport-wide [`MAX_RESPONSE_BYTES`] go through
/// [`HttpTransport::send_capped`], so a small-capped body (a manifest, a
/// subtitle file) is refused while streaming instead of after an 8 MiB read.
pub(crate) async fn get_raw(
    transport: &dyn HttpTransport,
    url: Url,
    scope: NetworkScope,
    timeout: Duration,
    max_bytes: usize,
    accept: &str,
) -> Result<Vec<u8>, AddonError> {
    check_host(&url, scope).map_err(|_| AddonError::Blocked)?;
    let request = OutboundRequest {
        method: "GET".into(),
        url,
        headers: vec![("accept".into(), accept.into())],
        body: None,
        timeout,
    };
    let sent = if max_bytes < MAX_RESPONSE_BYTES {
        transport.send_capped(request, max_bytes)
    } else {
        transport.send(request)
    };
    let response = match tokio::time::timeout(timeout, sent).await {
        Ok(Ok(response)) => response,
        // Transport errors are URL-stripped already, but they are never
        // surfaced: a closed classification is all callers get.
        Ok(Err(err)) if err.starts_with("response exceeds") => return Err(AddonError::TooLarge),
        Ok(Err(err)) if err == crate::transport::ADDON_POLICY_REFUSAL => {
            return Err(AddonError::Blocked);
        }
        Ok(Err(_)) => return Err(AddonError::Network),
        Err(_) => return Err(AddonError::Timeout(timeout.as_millis() as u64)),
    };
    if !(200..300).contains(&response.status) {
        return Err(AddonError::Status(response.status));
    }
    if response.body.len() > max_bytes {
        return Err(AddonError::TooLarge);
    }
    Ok(response.body)
}

/// Replace `\uD800`-`\uDFFF` escapes that are not part of a valid surrogate
/// pair with `\uFFFD`. JavaScript addons that cut a title mid-emoji emit
/// these (`JSON.stringify` escapes lone surrogates), serde_json rejects them,
/// and one bad title must not discard the whole response. Borrows the input
/// when no surrogate escape is present.
fn replace_lone_surrogates(body: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    fn escape_at(b: &[u8], i: usize) -> Option<u16> {
        let hex = b.get(i..i + 6)?;
        if hex[0] != b'\\' || hex[1] != b'u' {
            return None;
        }
        u16::from_str_radix(std::str::from_utf8(&hex[2..]).ok()?, 16).ok()
    }
    let is_high = |u: u16| (0xD800..0xDC00).contains(&u);
    let is_low = |u: u16| (0xDC00..0xE000).contains(&u);
    let mut out: Option<Vec<u8>> = None;
    let mut i = 0;
    let mut copied = 0;
    while let Some(off) = memchr::memchr(b'\\', &body[i..]) {
        let at = i + off;
        match escape_at(body, at) {
            Some(u) if is_high(u) && escape_at(body, at + 6).is_some_and(is_low) => i = at + 12,
            Some(u) if is_high(u) || is_low(u) => {
                let buf = out.get_or_insert_with(|| Vec::with_capacity(body.len()));
                buf.extend_from_slice(&body[copied..at]);
                buf.extend_from_slice(b"\\uFFFD");
                i = at + 6;
                copied = i;
            }
            // Any other escape (including `\\`) is two bytes or more; skip
            // past the escaped byte so `\\uD800` stays literal text.
            _ => i = (at + 2).min(body.len()),
        }
    }
    match out {
        Some(mut buf) => {
            buf.extend_from_slice(&body[copied..]);
            std::borrow::Cow::Owned(buf)
        }
        None => std::borrow::Cow::Borrowed(body),
    }
}

impl StremioAddon {
    /// Scrape streams for `target`.
    ///
    /// Every returned stream has `direct_url: None` (the addon's playback URL
    /// embeds its secret) and `cached_hint: None`: an addon's `[RD+]`/`⚡`
    /// marker describes *its* debrid account, not Velvet's, and must not make
    /// a stream auto-play eligible. Velvet's own debrid check decides.
    ///
    /// `episode` selects episode size semantics (a pack's size is not the
    /// episode's file size).
    pub(crate) async fn scrape(
        &self,
        transport: &dyn HttpTransport,
        target: &StremioTarget,
        episode: bool,
    ) -> Result<AddonScrape, AddonError> {
        let body = get_body(
            transport,
            self.url.stream_url(target),
            self.scope,
            self.timeout,
            MAX_RESPONSE_BYTES,
        )
        .await?;
        let decoded = decode_streams(&body)?;
        drop(body);
        let mut torrents = parse_streams(&self.id, &decoded, episode);
        for stream in &mut torrents {
            stream.direct_url = None;
            stream.cached_hint = None;
        }
        // A debrid-mode stream plays through this addon's own debrid
        // account, so its cached marker *is* meaningful and is kept.
        let links = parse_playback_links(&self.id, &decoded, &self.url, self.scope, episode);
        Ok(AddonScrape { torrents, links })
    }
}

/// One addon response: torrents (resolved through Velvet's debrid plugins)
/// and debrid-mode playback links (played through tickets).
#[derive(Debug, Default)]
pub(crate) struct AddonScrape {
    pub(crate) torrents: Vec<wit_types::RawStream>,
    pub(crate) links: Vec<PlaybackLink>,
}

/// Well-known title used to sample an addon's stream output during
/// validation (The Shawshank Redemption).
const SAMPLE_IMDB: &str = "tt0111161";

/// Stream counts from a sample scrape: `torrents` carry an info hash Velvet
/// resolves through its own debrid plugins; `links` are debrid-mode
/// playback links played through the addon (tickets); anything else
/// (notices, unreachable links) is not playable.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StreamSample {
    pub streams: usize,
    pub torrents: usize,
    pub links: usize,
    pub nzb_only: usize,
    pub login: usize,
    pub base_url_mismatch: usize,
    pub no_size: usize,
    /// Includes malformed and overlong links. No DNS lookup is attempted.
    pub unreachable: usize,
}

impl StreamSample {
    /// Share advice across validation, the host CLI and diagnostics. A mixed
    /// sample can point to more than one fix even if some links still work.
    pub fn unplayable_warning(&self) -> Option<String> {
        let mut advice = Vec::new();
        if self.nzb_only > 0 {
            advice.push("In AIOStreams, use the AIOStreams service instead of NNTP.");
        }
        if self.base_url_mismatch > 0 {
            advice.push(
                "Add the addon to Velvet under the address AIOStreams itself uses (its BASE_URL).",
            );
        }
        if self.login > 0 {
            advice.push("Turn on AIOStreams' proxy for that service, so AIOStreams serves it.");
        }
        if !advice.is_empty() {
            return Some(advice.join(" "));
        }
        if self.streams == 0 || self.torrents > 0 || self.links > 0 {
            return None;
        }
        Some(format!(
            "None of the {} sampled streams are playable in Velvet. Check the addon for torrents or reachable video links with a known size.",
            self.streams
        ))
    }
}

/// Count streams for [`SAMPLE_IMDB`] without requesting a playback URL.
pub(crate) async fn sample_streams(
    transport: &dyn HttpTransport,
    url: &AddonUrl,
    scope: NetworkScope,
    timeout: Duration,
) -> Result<StreamSample, AddonError> {
    let target = StremioTarget {
        kind: "movie",
        id: SAMPLE_IMDB.to_string(),
    };
    let body = get_body(
        transport,
        url.stream_url(&target),
        scope,
        timeout,
        MAX_RESPONSE_BYTES,
    )
    .await?;
    let response = decode_streams(&body)?;
    drop(body);
    let mut sample = StreamSample {
        streams: response.total,
        torrents: response.streams.len(),
        nzb_only: response.nzb_only,
        ..Default::default()
    };
    for stream in &response.links {
        match playback_link("sample", stream, url, scope, false) {
            Ok(_) => sample.links += 1,
            Err(LinkDrop::Login) => sample.login += 1,
            Err(LinkDrop::BaseUrlMismatch) => sample.base_url_mismatch += 1,
            Err(LinkDrop::NoSize) => sample.no_size += 1,
            Err(LinkDrop::Unreachable) => sample.unreachable += 1,
        }
    }
    Ok(sample)
}

/// Outcome of a manifest probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestProbe {
    /// Sanitized manifest name, when present.
    pub name: Option<String>,
    /// Subtitle-only manifests are valid, but never supply playback.
    pub has_streams: bool,
}

/// A fetched manifest: what probes report and what scrapes route by.
#[derive(Debug)]
pub(crate) struct FetchedManifest {
    pub(crate) probe: ManifestProbe,
    /// `None` when the manifest has no `resources` array (not a manifest).
    pub(crate) caps: Option<crate::addon_caps::ManifestCaps>,
}

impl FetchedManifest {
    /// A usable addon offers `stream` or `subtitles` (subtitle-only addons
    /// are valid).
    pub(crate) fn usable(&self) -> Result<ManifestProbe, AddonError> {
        match &self.caps {
            Some(caps) if caps.stream.is_some() || caps.subtitles.is_some() => {
                Ok(self.probe.clone())
            }
            _ => Err(AddonError::NotStremioAddon),
        }
    }
}

/// Fetch and decode `<base>/manifest.json` (capped at 1 MiB by the
/// transport) into its name and capabilities.
pub(crate) async fn fetch_manifest(
    transport: &dyn HttpTransport,
    url: &AddonUrl,
    scope: NetworkScope,
) -> Result<FetchedManifest, AddonError> {
    let body = get_body(
        transport,
        url.manifest_url(),
        scope,
        MANIFEST_TIMEOUT,
        MAX_MANIFEST_BYTES,
    )
    .await?;
    let manifest: WireManifest =
        serde_json::from_slice(&body).map_err(|_| AddonError::InvalidResponse)?;
    drop(body);
    if !manifest.is_object {
        return Err(AddonError::NotStremioAddon);
    }
    let caps = manifest.caps();
    Ok(FetchedManifest {
        probe: ManifestProbe {
            name: manifest.name.as_deref().and_then(sanitize_label),
            has_streams: caps.as_ref().is_some_and(|caps| caps.stream.is_some()),
        },
        caps,
    })
}

/// Fetch `<base>/manifest.json` and require a Stremio manifest that offers
/// the `stream` or the `subtitles` resource.
pub(crate) async fn probe_manifest(
    transport: &dyn HttpTransport,
    url: &AddonUrl,
    scope: NetworkScope,
) -> Result<ManifestProbe, AddonError> {
    fetch_manifest(transport, url, scope).await?.usable()
}

// ---------------------------------------------------------------------------
// Bounded, lenient JSON decoding
//
// Addon responses are decoded straight into the handful of fields the parser
// reads instead of a `serde_json::Value` tree, which costs ~17x the body size
// for hostile input (`{"streams":[0,0,...]}`). Semantics match the forgiving
// MoonBit accessors over a JSON tree: wrong-typed fields read as absent,
// duplicate keys keep the last value, non-object entries are skipped, and
// collection stops after MAX_ADDON_STREAMS info-hash entries (the rest are
// only counted).
// ---------------------------------------------------------------------------

/// The fields of one Stremio stream object that `parse_streams` reads.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct WireStream {
    name: Option<String>,
    title: Option<String>,
    description: Option<String>,
    info_hash: Option<String>,
    url: Option<WireLink>,
    has_nzb: bool,
    has_servers: bool,
    data: StreamData,
    file_idx: Option<f64>,
    hint_filename: Option<String>,
    hint_video_size: Option<f64>,
}

#[derive(Debug, Default)]
pub(crate) struct WireResponse {
    /// Up to MAX_ADDON_STREAMS entries that carry a non-empty `infoHash`.
    streams: Vec<WireStream>,
    /// Up to MAX_ADDON_LINKS url-only entries (debrid playback links).
    links: Vec<WireStream>,
    nzb_only: usize,
    /// Every element of the `streams` array.
    total: usize,
}

pub(crate) fn decode_streams(body: &[u8]) -> Result<WireResponse, AddonError> {
    serde_json::from_slice(body).map_err(|_| AddonError::InvalidResponse)
}

/// Skip whatever value a visitor was handed.
pub(crate) fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

pub(crate) fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

/// Implements every non-target `visit_*` as "absent" (`Default`).
macro_rules! lenient_visitor {
    ($ty:ty) => {
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("any JSON value")
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<$ty, E> {
            Ok(Default::default())
        }
        fn visit_unit<E: de::Error>(self) -> Result<$ty, E> {
            Ok(Default::default())
        }
        fn visit_none<E: de::Error>(self) -> Result<$ty, E> {
            Ok(Default::default())
        }
    };
}
pub(crate) use lenient_visitor;

/// A string field: `Some` only for a non-empty JSON string (`get_str`).
pub(crate) struct LenientStr(pub(crate) Option<String>);

impl<'de> Deserialize<'de> for LenientStr {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<String>;
            lenient_visitor!(Option<String>);
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Option<String>, E> {
                Ok((!v.is_empty()).then(|| v.to_string()))
            }
            fn visit_string<E: de::Error>(self, v: String) -> Result<Option<String>, E> {
                Ok((!v.is_empty()).then_some(v))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Option<String>, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Option<String>, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Option<String>, E> {
                Ok(None)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Option<String>, A::Error> {
                drain_seq(seq).map(|_| None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Option<String>, A::Error> {
                drain_map(map).map(|_| None)
            }
        }
        d.deserialize_any(V).map(LenientStr)
    }
}

/// A numeric field: numbers or numeric strings, finite only (`as_num`).
struct LenientNum(Option<f64>);

impl<'de> Deserialize<'de> for LenientNum {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<f64>;
            lenient_visitor!(Option<f64>);
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Option<f64>, E> {
                Ok(Some(v as f64))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<Option<f64>, E> {
                Ok(Some(v as f64))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> Result<Option<f64>, E> {
                Ok(v.is_finite().then_some(v))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<Option<f64>, E> {
                Ok(v.parse::<f64>().ok().filter(|n| n.is_finite()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Option<f64>, A::Error> {
                drain_seq(seq).map(|_| None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Option<f64>, A::Error> {
                drain_map(map).map(|_| None)
            }
        }
        d.deserialize_any(V).map(LenientNum)
    }
}

/// `behaviorHints`: `(filename, videoSize)`; anything but an object is absent.
struct WireHints(Option<String>, Option<f64>);

impl<'de> Deserialize<'de> for WireHints {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = (Option<String>, Option<f64>);
            lenient_visitor!((Option<String>, Option<f64>));
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok((None, None))
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok((None, None))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok((None, None))
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok((None, None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|_| (None, None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = (None, None);
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "filename" => out.0 = map.next_value::<LenientStr>()?.0,
                        "videoSize" => out.1 = map.next_value::<LenientNum>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_any(V).map(|(f, v)| WireHints(f, v))
    }
}

/// One element of `streams`: `Some` for objects, `None` for anything else.
struct MaybeStream(Option<WireStream>);

impl<'de> Deserialize<'de> for MaybeStream {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<WireStream>;
            lenient_visitor!(Option<WireStream>);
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
                let mut s = WireStream::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "name" => s.name = map.next_value::<LenientStr>()?.0,
                        "title" => s.title = map.next_value::<LenientStr>()?.0,
                        "description" => s.description = map.next_value::<LenientStr>()?.0,
                        "infoHash" => s.info_hash = map.next_value::<LenientStr>()?.0,
                        "url" => {
                            s.url = map
                                .next_value::<LenientStr>()?
                                .0
                                .map(|raw| WireLink(parse_link(&raw, MAX_LINK_BYTES)))
                        }
                        "nzbUrl" => s.has_nzb = map.next_value::<Signal>()?.is_string(),
                        "servers" => {
                            s.has_servers = matches!(map.next_value()?, Signal::NonemptyArray)
                        }
                        "streamData" => s.data = map.next_value::<LenientObject<StreamData>>()?.0,
                        "fileIdx" => s.file_idx = map.next_value::<LenientNum>()?.0,
                        "behaviorHints" => {
                            let WireHints(filename, size) = map.next_value()?;
                            (s.hint_filename, s.hint_video_size) = (filename, size);
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(Some(s))
            }
        }
        d.deserialize_any(V).map(MaybeStream)
    }
}

/// The `streams` array; anything but an array is an empty list.
struct WireStreamList(WireResponse);

impl<'de> Deserialize<'de> for WireStreamList {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireResponse;
            lenient_visitor!(WireResponse);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<WireResponse, E> {
                Ok(WireResponse::default())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<WireResponse, E> {
                Ok(WireResponse::default())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<WireResponse, E> {
                Ok(WireResponse::default())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<WireResponse, E> {
                Ok(WireResponse::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<WireResponse, A::Error> {
                drain_map(map).map(|_| WireResponse::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<WireResponse, A::Error> {
                let mut out = WireResponse::default();
                loop {
                    // Torrent entries fill their own cap independently of
                    // links, so torrent parsing matches stremio.mbt exactly.
                    if out.streams.len() >= MAX_ADDON_STREAMS && out.links.len() >= MAX_ADDON_LINKS
                    {
                        if seq.next_element::<IgnoredAny>()?.is_none() {
                            break;
                        }
                    } else {
                        match seq.next_element::<MaybeStream>()? {
                            None => break,
                            Some(MaybeStream(Some(stream))) if stream.info_hash.is_some() => {
                                if out.streams.len() < MAX_ADDON_STREAMS {
                                    out.streams.push(stream);
                                }
                            }
                            Some(MaybeStream(Some(stream))) if stream.url.is_some() => {
                                if out.links.len() < MAX_ADDON_LINKS {
                                    out.links.push(stream);
                                }
                            }
                            Some(MaybeStream(Some(stream))) if stream.has_nzb => {
                                out.nzb_only += 1;
                            }
                            Some(_) => {}
                        }
                    }
                    out.total += 1;
                }
                Ok(out)
            }
        }
        d.deserialize_any(V).map(WireStreamList)
    }
}

impl<'de> Deserialize<'de> for WireResponse {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireResponse;
            lenient_visitor!(WireResponse);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<WireResponse, E> {
                Ok(WireResponse::default())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<WireResponse, E> {
                Ok(WireResponse::default())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<WireResponse, E> {
                Ok(WireResponse::default())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<WireResponse, E> {
                Ok(WireResponse::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<WireResponse, A::Error> {
                drain_seq(seq).map(|_| WireResponse::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<WireResponse, A::Error> {
                let mut out = WireResponse::default();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "streams" {
                        out = map.next_value::<WireStreamList>()?.0;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(out)
            }
        }
        d.deserialize_any(V)
    }
}

/// A manifest: whether it is an object, its `name`, the top-level `types` /
/// `idPrefixes`, and its `resources` (see [`crate::addon_caps`]).
/// Inheritance is resolved in [`WireManifest::caps`], after the whole object
/// has been read, because key order is arbitrary. Duplicate keys keep the
/// last value, like a JSON object.
#[derive(Default)]
pub(crate) struct WireManifest {
    is_object: bool,
    name: Option<String>,
    /// Any `resources` entry is the stream resource.
    offers_streams: bool,
    /// Any `resources` entry is the subtitles resource.
    offers_subtitles: bool,
    types: Option<Vec<String>>,
    id_prefixes: Option<crate::addon_caps::Prefixes>,
    resources: Option<crate::addon_caps::WireResources>,
}

impl WireManifest {
    /// Per-resource rules after top-level inheritance; `None` without a
    /// `resources` array.
    pub(crate) fn caps(&self) -> Option<crate::addon_caps::ManifestCaps> {
        let resources = self.resources.as_ref().filter(|_| self.is_object)?;
        Some(resources.resolve(self.types.as_deref(), self.id_prefixes.as_ref()))
    }
}

impl<'de> Deserialize<'de> for WireManifest {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WireManifest;
            lenient_visitor!(WireManifest);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<WireManifest, E> {
                Ok(WireManifest::default())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<WireManifest, E> {
                Ok(WireManifest::default())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<WireManifest, E> {
                Ok(WireManifest::default())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<WireManifest, E> {
                Ok(WireManifest::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<WireManifest, A::Error> {
                drain_seq(seq).map(|_| WireManifest::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<WireManifest, A::Error> {
                use crate::addon_caps::{MaybeResources, WirePrefixes, WireTypes};
                let mut out = WireManifest {
                    is_object: true,
                    ..Default::default()
                };
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "name" => out.name = map.next_value::<LenientStr>()?.0,
                        "types" => out.types = map.next_value::<WireTypes>()?.0,
                        "idPrefixes" => out.id_prefixes = map.next_value::<WirePrefixes>()?.0,
                        "resources" => out.resources = map.next_value::<MaybeResources>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                out.offers_streams = out.resources.as_ref().is_some_and(|r| r.stream.is_some());
                out.offers_subtitles = out
                    .resources
                    .as_ref()
                    .is_some_and(|r| r.subtitles.is_some());
                Ok(out)
            }
        }
        d.deserialize_any(V)
    }
}

// ---------------------------------------------------------------------------
// Stream parsing — a faithful port of `plugins/common/stremio.mbt` (and the
// helpers it uses from text.mbt / json.mbt). Keep the two in lockstep; the
// parity test in `tests/plugin_host.rs` runs both over the same fixtures.
// ---------------------------------------------------------------------------

/// MoonBit's `String::trim` default set.
fn mbt_trim(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, '\t' | '\n' | '\r' | ' '))
}

/// `get_u64` / `get_uint` over an already-decoded number.
fn non_negative(n: Option<f64>) -> Option<f64> {
    n.filter(|n| *n >= 0.0)
}

fn split_lines(s: &str) -> impl Iterator<Item = &str> {
    s.split('\n').map(mbt_trim).filter(|line| !line.is_empty())
}

fn first_line(s: &str) -> Option<&str> {
    split_lines(s).next()
}

fn line_with<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    split_lines(text).find_map(|line| {
        line.strip_prefix(marker)
            .map(mbt_trim)
            .filter(|t| !t.is_empty())
    })
}

/// `number_at`: skip spaces, read digits and dots (commas are skipped).
fn number_at(s: &str, start: usize) -> Option<(f64, usize)> {
    let rest = s.get(start..)?;
    let rest_trimmed = rest.trim_start_matches(' ');
    let mut end = start + (rest.len() - rest_trimmed.len());
    let mut token = String::new();
    for c in rest_trimmed.chars() {
        match c {
            '0'..='9' | '.' => token.push(c),
            ',' => {}
            _ => break,
        }
        end += c.len_utf8();
    }
    if token.is_empty() {
        return None;
    }
    token
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .map(|n| (n, end))
}

fn number_after(s: &str, marker: &str) -> Option<f64> {
    let pos = s.find(marker)?;
    number_at(s, pos + marker.len()).map(|(n, _)| n)
}

fn size_after(s: &str, marker: &str) -> Option<u64> {
    let pos = s.find(marker)?;
    let (n, end) = number_at(s, pos + marker.len())?;
    let rest = mbt_trim(&s[end..]).to_ascii_lowercase();
    let mult = if rest.starts_with("tb") || rest.starts_with("tib") {
        1_099_511_627_776.0
    } else if rest.starts_with("gb") || rest.starts_with("gib") {
        1_073_741_824.0
    } else if rest.starts_with("mb") || rest.starts_with("mib") {
        1_048_576.0
    } else if rest.starts_with("kb") || rest.starts_with("kib") {
        1024.0
    } else {
        1.0
    };
    Some((n * mult) as u64)
}

fn lang_suffix(title_field: Option<&str>, desc_field: Option<&str>) -> String {
    let mut meta_parts: Vec<String> = Vec::new();
    if let Some(t) = title_field {
        let lines: Vec<&str> = split_lines(t).collect();
        if lines.len() > 1 {
            meta_parts.push(lines[1..].join(" "));
        }
    }
    if let Some(d) = desc_field {
        if let Some(audio_line) = line_with(d, "🎙️") {
            meta_parts.push(audio_line.to_string());
        } else {
            let lines: Vec<&str> = split_lines(d).collect();
            if lines.len() > 1 {
                meta_parts.push(lines[1..].join(" "));
            }
        }
    }
    if meta_parts.is_empty() {
        return String::new();
    }
    let meta = meta_parts.join(" ");
    let lower = meta.to_lowercase();
    if lower.contains("multi audio") || lower.contains("dual audio") || meta.contains('🌐') {
        return " [MULTI]".to_string();
    }
    let mut langs: Vec<&'static str> = Vec::new();
    if meta.contains("🇬🇧") || meta.contains("🇺🇸") || meta.contains("🇦🇺") || meta.contains("🇨🇦")
    {
        langs.push("en");
    }
    if meta.contains("🇨🇳") || meta.contains("🇹🇼") || meta.contains("🇭🇰") {
        langs.push("zh");
    }
    if meta.contains("🇯🇵") {
        langs.push("ja");
    }
    if meta.contains("🇰🇷") {
        langs.push("ko");
    }
    if meta.contains("🇷🇺") {
        langs.push("ru");
    }
    if meta.contains("🇫🇷") {
        langs.push("fr");
    }
    if meta.contains("🇪🇸") || meta.contains("🇲🇽") {
        langs.push("es");
    }
    if meta.contains("🇮🇹") {
        langs.push("it");
    }
    if meta.contains("🇩🇪") {
        langs.push("de");
    }
    if meta.contains("🇵🇹") || meta.contains("🇧🇷") {
        langs.push("pt");
    }
    if meta.contains("🇵🇱") {
        langs.push("pl");
    }
    if meta.contains("🇮🇳") {
        langs.push("hi");
    }
    if langs.is_empty() {
        String::new()
    } else {
        format!(" [LANG:{}]", langs.join(","))
    }
}

fn tag_suffix(name: &str) -> String {
    let tags: Vec<&str> = split_lines(name).skip(1).collect();
    if tags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", tags.join(" "))
    }
}

/// Describe one decoded stream exactly like the body of `parse_streams` in
/// `stremio.mbt` (title, filename, size, seeders, cached marker).
/// The second value records size evidence for identifying playable links.
fn describe(provider: &str, s: &WireStream, episode: bool) -> (wit_types::RawStream, bool) {
    let name = s.name.as_deref().unwrap_or("");
    let title_field = s.title.as_deref();
    let desc_field = s.description.as_deref();
    let text = format!(
        "{}\n{}",
        title_field.unwrap_or(""),
        desc_field.unwrap_or("")
    );
    let filename = s
        .hint_filename
        .as_deref()
        .or_else(|| line_with(&text, "📄"))
        .map(str::to_string);
    let release = match line_with(&text, "📄") {
        Some(r) => Some(r.to_string()),
        None => match title_field {
            Some(t) => first_line(t).map(str::to_string),
            None => filename
                .clone()
                .or_else(|| first_line(desc_field.unwrap_or("")).map(str::to_string)),
        },
    };
    let file_size = non_negative(s.hint_video_size)
        .map(|n| n as u64)
        .or_else(|| size_after(&text, "💾"));
    let reported_size = file_size.or_else(|| size_after(&text, "📦"));
    let size_bytes = if episode { file_size } else { reported_size };
    let seeders = number_after(&text, "👤").map(|n| n as u32);
    let cached_hint = if name.contains("+]") || name.contains('⚡') {
        Some(true)
    } else if name.to_ascii_lowercase().contains("download") {
        Some(false)
    } else {
        None
    };
    let base_title = release.unwrap_or_else(|| first_line(name).unwrap_or(provider).to_string());
    let title = base_title + &lang_suffix(title_field, desc_field) + &tag_suffix(name);
    let raw = wit_types::RawStream {
        provider: provider.to_string(),
        title,
        filename,
        info_hash: s.info_hash.as_deref().map(str::to_ascii_lowercase),
        file_idx: non_negative(s.file_idx).map(|n| n as u32),
        direct_url: s
            .url
            .as_ref()
            .and_then(|link| link.0.as_ref().ok())
            .map(Url::to_string),
        size_bytes,
        seeders,
        cached_hint,
        sources: Vec::new(),
    };
    (raw, reported_size.is_some())
}

/// Parse decoded Stremio streams exactly like `parse_streams` in
/// `stremio.mbt` (url-only entries without an `infoHash` are handled by
/// [`parse_playback_links`] instead). `sources` are not read: candidates
/// never use them (and private-tracker announce URLs carry passkeys).
pub(crate) fn parse_streams(
    provider: &str,
    body: &WireResponse,
    episode: bool,
) -> Vec<wit_types::RawStream> {
    body.streams
        .iter()
        .filter(|s| s.info_hash.is_some())
        .map(|s| describe(provider, s, episode).0)
        .collect()
}

/// A debrid-mode stream: its description plus the addon playback link
/// (secret; it embeds the addon's debrid key or config).
pub(crate) struct PlaybackLink {
    pub(crate) raw: wit_types::RawStream,
    pub(crate) url: Url,
}

impl std::fmt::Debug for PlaybackLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaybackLink")
            .field("title", &self.raw.title)
            .finish_non_exhaustive()
    }
}

/// The scope a playback link is held to. Only a link on the addon's own
/// origin (scheme, host and port) inherits a private-network opt-in: an
/// aggregator passing through an upstream addon's link (or a hostile one
/// naming a router or `127.0.0.1`) never turns the opt-in into a LAN-wide
/// GET, and an https addon never gets a plain http link on its own port.
pub(crate) fn link_scope(base: &AddonUrl, scope: NetworkScope, link: &Url) -> NetworkScope {
    if scope == NetworkScope::PrivateOptIn && same_origin(link, &base.base) {
        NetworkScope::PrivateOptIn
    } else {
        NetworkScope::Public
    }
}

/// Same scheme, host ([`host_key`]) and effective port.
pub(crate) fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && host_key(a).is_some()
        && host_key(a) == host_key(b)
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Lower-cased host without its trailing root dot, for same-host
/// comparisons. At most one dot is dropped: `host..` has an empty label and
/// is never the same host as `host`.
pub(crate) fn host_key(url: &Url) -> Option<String> {
    url.host_str()
        .map(|h| h.strip_suffix('.').unwrap_or(h).to_ascii_lowercase())
}

/// An addon-supplied link (playback or subtitle) the host may request later:
/// an absolute http(s) URL without userinfo, at most `max_bytes` raw and once
/// parsed, reachable under its [`link_scope`] (plain http only on the addon's
/// own host and port under a private-network opt-in).
pub(crate) fn admit_link(
    base: &AddonUrl,
    scope: NetworkScope,
    raw: &str,
    max_bytes: usize,
) -> Option<Url> {
    let url = parse_link(raw, max_bytes).ok()?;
    link_reachable(&url, link_scope(base, scope, &url)).then_some(url)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum LinkDrop {
    Login,
    BaseUrlMismatch,
    Unreachable,
    NoSize,
}

#[derive(Clone, PartialEq)]
struct WireLink(Result<Url, LinkDrop>);

impl std::fmt::Debug for WireLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WireLink(..)")
    }
}

// Discard userinfo even on hash entries, before retaining a wire stream.
fn parse_link(raw: &str, max_bytes: usize) -> Result<Url, LinkDrop> {
    if raw.len() > max_bytes {
        return Err(LinkDrop::Unreachable);
    }
    let url = Url::parse(raw).map_err(|_| LinkDrop::Unreachable)?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(LinkDrop::Login);
    }
    if url.as_str().len() > max_bytes {
        return Err(LinkDrop::Unreachable);
    }
    Ok(url)
}

/// Scheme, userinfo, port and host checks for a link held to `scope`.
pub(crate) fn link_reachable(url: &Url, scope: NetworkScope) -> bool {
    let scheme_ok =
        url.scheme() == "https" || (url.scheme() == "http" && scope == NetworkScope::PrivateOptIn);
    scheme_ok
        && url.username().is_empty()
        && url.password().is_none()
        && url.port() != Some(0)
        && check_host(url, scope).is_ok()
}

/// Url-only streams that can be played through a ticket: an admitted link
/// ([`admit_link`], at most [`MAX_LINK_BYTES`]) with size evidence. A pack
/// size can distinguish an episode link from a notice without becoming its
/// file size.
pub(crate) fn parse_playback_links(
    provider: &str,
    body: &WireResponse,
    base: &AddonUrl,
    scope: NetworkScope,
    episode: bool,
) -> Vec<PlaybackLink> {
    body.links
        .iter()
        .filter_map(|s| playback_link(provider, s, base, scope, episode).ok())
        .collect()
}

fn playback_link(
    provider: &str,
    stream: &WireStream,
    base: &AddonUrl,
    scope: NetworkScope,
    episode: bool,
) -> Result<PlaybackLink, LinkDrop> {
    let url = stream
        .url
        .as_ref()
        .ok_or(LinkDrop::Unreachable)?
        .0
        .as_ref()
        .map_err(|reason| *reason)?;
    if url.host().is_some()
        && host_key(url) != host_key(&base.base)
        && aiostreams_self_served_path(url)
    {
        return Err(LinkDrop::BaseUrlMismatch);
    }
    if !link_reachable(url, link_scope(base, scope, url)) {
        return Err(LinkDrop::Unreachable);
    }
    let (mut raw, has_size_evidence) = describe(provider, stream, episode);
    if !has_size_evidence {
        return Err(LinkDrop::NoSize);
    }
    raw.info_hash = None;
    raw.direct_url = None;
    raw.cached_hint = stream.data.link_hint(raw.cached_hint);
    // Cutting a filename can keep part of an unrecognizable credential.
    raw.filename = raw
        .filename
        .filter(|f| f.chars().count() <= MAX_TICKET_FILENAME_CHARS);
    Ok(PlaybackLink {
        raw,
        url: url.clone(),
    })
}

// ---------------------------------------------------------------------------
// Playback tickets
// ---------------------------------------------------------------------------

/// What a candidate's ticket id stands for. Secret (holds the link).
#[derive(Clone)]
pub(crate) struct TicketEntry {
    pub(crate) addon_id: String,
    /// The addon's incarnation when the ticket was minted: a ticket only
    /// resolves while that incarnation is the configured one.
    pub(crate) incarnation: u64,
    /// The addon's normalized base URL when the ticket was minted. What a
    /// failed play may cost is counted per base URL ([`PlaybackLimits`]).
    pub(crate) addon_base: Arc<str>,
    pub(crate) url: Url,
    pub(crate) filename: Option<String>,
    pub(crate) size_bytes: Option<u64>,
    /// The title this link was last scraped for (the addon's own
    /// `<type>/<id>` for it). Failed plays are budgeted per addon and title.
    pub(crate) title: Arc<str>,
    /// What this ticket's last play left behind: the one attempt in
    /// flight, the file to reuse, or the failure to repeat. Shared by every
    /// copy of the entry, so TV retries and repeated presses never ask the
    /// addon twice.
    pub(crate) play: Arc<std::sync::Mutex<TicketPlay>>,
    /// On Tokio's clock, like everything else a play is timed by, so a
    /// test that moves the clock moves the ticket's six hours too.
    created: tokio::time::Instant,
}

/// The answer one play attempt shares with every play that joined it.
pub(crate) type PlayAnswer = Result<Played, PlaybackError>;

/// What a play attempt found. Secret (may hold a URL).
#[derive(Clone)]
pub(crate) enum Played {
    /// The file to hand out.
    Direct(Url),
    /// The relay that was started for a stream the addon serves itself.
    Relay(crate::relay::RelayId),
}

/// What a ticket's last play left behind. Secret (may hold a URL).
#[derive(Default)]
pub(crate) enum TicketPlay {
    #[default]
    Idle,
    /// An attempt is running. Plays that arrive now wait for its answer,
    /// its failure included, instead of starting another.
    Flying(tokio::sync::watch::Receiver<Option<PlayAnswer>>),
    /// What the play found, reused for a few minutes: the same file, or
    /// the same relay while it can still be played.
    Resolved {
        played: Played,
        at: tokio::time::Instant,
    },
    /// The failure to repeat without asking the addon again, until `until`
    /// (`None`: as long as the ticket lives).
    Failed {
        error: PlaybackError,
        until: Option<tokio::time::Instant>,
    },
}

impl std::fmt::Debug for TicketEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TicketEntry")
            .field("addon_id", &self.addon_id)
            .finish_non_exhaustive()
    }
}

/// Brain-side store mapping ticket ids to addon playback links, bounded by
/// [`MAX_TICKETS`] (oldest first) and [`TICKET_TTL`]. Ticket ids are an
/// HMAC of the link under a per-boot key: the same link always gets the
/// same id (stable across resolves, deduplicated, one entry), and ids
/// reveal nothing and cannot be predicted without the key. The addon's
/// incarnation is part of the id, so an addon that was removed and added
/// back mints new ids and its old ones stay dead.
pub(crate) struct PlaybackTickets {
    key: [u8; 32],
    entries: std::collections::HashMap<String, TicketEntry>,
    /// Insertion/refresh records; stale records are skipped when pruning.
    order: std::collections::VecDeque<(String, tokio::time::Instant)>,
}

impl std::fmt::Debug for PlaybackTickets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaybackTickets")
            .field("len", &self.entries.len())
            .finish()
    }
}

const TICKET_MARKER: &str = ":play:";

/// `<addon id>:play:<32 hex>` — the candidate id of a ticketed stream.
pub(crate) fn ticket_stream_id(addon_id: &str, ticket: &str) -> String {
    format!("{addon_id}{TICKET_MARKER}{ticket}")
}

/// The ticket inside a ticketed candidate id, if `stream_id` is one.
pub(crate) fn ticket_from_stream_id(stream_id: &str) -> Option<&str> {
    ticket_parts(stream_id).map(|(_, ticket)| ticket)
}

/// `(addon id, ticket)` of a ticketed candidate id, if `stream_id` is one.
pub(crate) fn ticket_parts(stream_id: &str) -> Option<(&str, &str)> {
    let (addon_id, ticket) = stream_id.split_once(TICKET_MARKER)?;
    (valid_addon_id(addon_id)
        && ticket.len() == 32
        && ticket
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    .then_some((addon_id, ticket))
}

/// HMAC-SHA256 (RFC 2104), with each part length-prefixed.
pub(crate) fn hmac_sha256(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut block = [0u8; 64];
    block[..32].copy_from_slice(key);
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    for part in parts {
        inner.update((part.len() as u64).to_be_bytes());
        inner.update(part);
    }
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

impl PlaybackTickets {
    /// A store with a fresh per-boot key; `None` without system randomness.
    pub(crate) fn new() -> Option<Self> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).ok()?;
        Some(Self {
            key,
            entries: Default::default(),
            order: Default::default(),
        })
    }

    fn prune(&mut self, now: tokio::time::Instant) {
        while let Some((id, at)) = self.order.front() {
            match self.entries.get(id) {
                // A newer record exists for this ticket (it was refreshed).
                Some(entry) if entry.created != *at => {}
                Some(entry)
                    if now.duration_since(entry.created) < TICKET_TTL
                        && self.entries.len() <= MAX_TICKETS =>
                {
                    break;
                }
                Some(_) => {
                    self.entries.remove(id);
                }
                None => {}
            }
            self.order.pop_front();
        }
        // Refresh records can outnumber tickets; compact when they do.
        if self.order.len() > 4 * MAX_TICKETS {
            let mut live: Vec<_> = self
                .entries
                .iter()
                .map(|(id, e)| (id.clone(), e.created))
                .collect();
            live.sort_by_key(|(_, at)| *at);
            self.order = live.into();
        }
    }

    /// The ticket id for `link` (minting or refreshing its entry), scraped
    /// for `title`.
    pub(crate) fn mint(
        &mut self,
        addon: &StremioAddon,
        link: &PlaybackLink,
        title: &Arc<str>,
    ) -> String {
        let base = addon.url.secret_str();
        // The title is part of the identity: an addon that lists one link
        // under two titles gets two tickets, so a failed play is charged to
        // the title it was listed for.
        let mac = hmac_sha256(
            &self.key,
            &[
                addon.id.as_bytes(),
                &addon.incarnation.to_be_bytes(),
                base.as_bytes(),
                link.url.as_str().as_bytes(),
                title.as_bytes(),
            ],
        );
        let ticket: String = mac[..16].iter().map(|b| format!("{b:02x}")).collect();
        let now = tokio::time::Instant::now();
        match self.entries.get_mut(&ticket) {
            Some(entry) => {
                // An expired ticket starts over: what it remembered about a
                // failed play may no longer be true.
                if now.duration_since(entry.created) >= TICKET_TTL {
                    entry.play = Default::default();
                }
                entry.created = now;
            }
            None => {
                let addon_base = self
                    .entries
                    .values()
                    .find(|e| &*e.addon_base == base)
                    .map(|e| e.addon_base.clone())
                    .unwrap_or_else(|| Arc::from(base));
                self.entries.insert(
                    ticket.clone(),
                    TicketEntry {
                        addon_id: addon.id.clone(),
                        incarnation: addon.incarnation,
                        addon_base,
                        url: link.url.clone(),
                        filename: link.raw.filename.clone(),
                        size_bytes: link.raw.size_bytes,
                        title: title.clone(),
                        play: Default::default(),
                        created: now,
                    },
                );
            }
        }
        self.order.push_back((ticket.clone(), now));
        self.prune(now);
        ticket
    }

    pub(crate) fn get(&self, ticket: &str) -> Option<TicketEntry> {
        let now = tokio::time::Instant::now();
        self.entries
            .get(ticket)
            .filter(|e| now.duration_since(e.created) < TICKET_TTL)
            .cloned()
    }

    /// Drop the tickets of addon incarnations that are gone: `live(addon
    /// id, incarnation)` says which are still configured. Their links leave
    /// memory with them.
    pub(crate) fn retain(&mut self, live: impl Fn(&str, u64) -> bool) {
        self.entries
            .retain(|_, entry| live(&entry.addon_id, entry.incarnation));
        let entries = &self.entries;
        self.order.retain(|(id, _)| entries.contains_key(id));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// What an addon said when it refused to play a link: by redirecting to
/// one of its error clips, by serving a stub, or with an HTTP status. The
/// reason picks a fixed message; the clip's name is never shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Refusal {
    /// The addon is still fetching or unpacking this.
    NotReady,
    /// The addon or its provider hit a limit.
    RateLimited,
    /// The addon's account was rejected.
    Account,
    /// The source is missing or incomplete.
    SourceGone,
    /// The entry is an action the addon lists as a stream, not a video.
    NotAVideo,
    Failed,
}

/// Why Velvet does not play a stream the addon did answer for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unsupported {
    /// The addon serves this stream itself, in a way Velvet does not relay:
    /// from another address than the one it was configured with, or from a
    /// route that can charge for a download every time it is asked. The
    /// only playable URL carries the addon's secret and is never handed
    /// out.
    SelfServed,
    /// The link answered with a whole body and ignored the range request.
    NotSeekable,
}

/// Why a ticketed stream could not be played. Fixed messages: never a URL,
/// a clip name or an upstream body. Every variant is about one link; none
/// of them disables an addon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackError {
    Expired,
    AddonChanged,
    /// The addon answered that it cannot play this link.
    Refused(Refusal),
    /// Velvet does not play this stream as the addon serves it.
    Unsupported(Unsupported),
    /// The addon serves this stream from its own server, at a different
    /// address than the one Velvet was given for the addon.
    BaseUrlMismatch,
    /// The addon's own engine would download this stream as a torrent, on
    /// the connection the addon runs on, and the host has not allowed
    /// that for this addon.
    P2pRefused,
    /// The addon redirected to its own host (or ran out of redirect hops).
    NoRedirect,
    /// The redirect target is not an allowed destination.
    UnsafeTarget,
    /// The redirect target still carries the addon's secret config.
    LeaksSecret,
    /// Too many playback resolutions are already in flight.
    Busy,
    /// This addon just failed twice for this title: further resolves for
    /// the pair are answered here, without asking the addon, for a while.
    RetryPaused,
    /// The file behind a relayed stream is no longer the one that was being
    /// played: another size, another `ETag`, another server. The relay is
    /// over; two different files are never joined.
    SourceChanged,
    Addon(AddonError),
}

impl std::fmt::Display for PlaybackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Expired => f.write_str("this stream link has expired; resolve streams again"),
            Self::AddonChanged => f.write_str(
                "the addon behind this stream was changed or removed; resolve streams again",
            ),
            Self::Refused(Refusal::NotReady) => {
                f.write_str("the addon is still fetching this stream")
            }
            Self::Refused(Refusal::RateLimited) => {
                f.write_str("the addon or its provider hit a limit")
            }
            Self::Refused(Refusal::Account) => f.write_str("the addon's account was rejected"),
            Self::Refused(Refusal::SourceGone) => {
                f.write_str("this source is missing or incomplete")
            }
            Self::Refused(Refusal::NotAVideo) => f.write_str("that entry isn't a video"),
            Self::Refused(Refusal::Failed) => f.write_str("the addon couldn't play this"),
            Self::Unsupported(Unsupported::SelfServed) => {
                f.write_str("Velvet can't relay video from this address")
            }
            Self::Unsupported(Unsupported::NotSeekable) => f.write_str("this stream can't seek"),
            Self::BaseUrlMismatch => f.write_str(
                "this addon serves video from a different address than the one Velvet was given",
            ),
            Self::P2pRefused => {
                f.write_str("this stream would download a torrent on the addon's own connection")
            }
            Self::NoRedirect => f.write_str("the addon did not redirect to a playable file"),
            Self::UnsafeTarget => {
                f.write_str("the addon redirected to a destination Velvet does not play")
            }
            Self::LeaksSecret => f.write_str(
                "the addon's playback link would expose its key; Velvet will not hand it out",
            ),
            Self::Busy => f.write_str("too many addon streams are starting at once; try again"),
            Self::RetryPaused => f.write_str(
                "this addon just failed twice for this title; retries are paused for a few minutes",
            ),
            Self::SourceChanged => {
                f.write_str("the file behind this stream changed; pick the stream again")
            }
            Self::Addon(err) => write!(f, "addon playback failed: {err}"),
        }
    }
}

impl std::error::Error for PlaybackError {}

impl PlaybackError {
    /// The same closed set of codes for the HTTP response and diagnostics.
    pub fn code(self) -> &'static str {
        match self {
            Self::Expired | Self::AddonChanged => "PLAYBACK_EXPIRED",
            Self::Busy => "ADDON_PLAYBACK_BUSY",
            Self::Refused(Refusal::NotReady) => "ADDON_NOT_READY",
            Self::Refused(Refusal::RateLimited) => "ADDON_RATE_LIMITED",
            Self::RetryPaused => "ADDON_RETRY_PAUSED",
            Self::Refused(Refusal::Account) => "ADDON_ACCOUNT",
            Self::Refused(Refusal::SourceGone) | Self::SourceChanged => "ADDON_SOURCE_GONE",
            Self::Unsupported(_) | Self::Refused(Refusal::NotAVideo) => "ADDON_STREAM_UNSUPPORTED",
            Self::BaseUrlMismatch => "ADDON_BASE_URL_MISMATCH",
            Self::P2pRefused => "ADDON_P2P_REFUSED",
            Self::Refused(Refusal::Failed)
            | Self::NoRedirect
            | Self::UnsafeTarget
            | Self::LeaksSecret
            | Self::Addon(_) => "ADDON_PLAYBACK_FAILED",
        }
    }

    /// As shown to HTTP/MCP callers (see [`AddonError::for_remote`]).
    pub fn for_remote(self) -> Self {
        match self {
            Self::Addon(err) => Self::Addon(err.for_remote()),
            other => other,
        }
    }

    /// How long a ticket repeats this failure without asking the addon
    /// again. `None` for failures that say nothing about the link: the
    /// request never reached the addon, or never got an answer back.
    ///
    /// A failure that is remembered is also one the addon was asked for,
    /// which may have cost a download: it counts against the title's
    /// budget ([`PlaybackLimits`]). Network errors and expired tickets do
    /// not.
    pub(crate) fn memory(self) -> Option<FailureMemory> {
        use FailureMemory::{For, TicketLife};
        match self {
            // The addon may be done fetching soon.
            Self::Refused(Refusal::NotReady) => Some(For(Duration::from_secs(30))),
            // The addon's answer for this link, as far as it can be told.
            Self::Refused(Refusal::SourceGone | Refusal::Failed)
            | Self::NoRedirect
            | Self::UnsafeTarget
            | Self::LeaksSecret
            | Self::Addon(AddonError::Status(_)) => Some(For(Duration::from_secs(60))),
            Self::Refused(Refusal::Account | Refusal::RateLimited) => {
                Some(For(Duration::from_secs(120)))
            }
            // Nothing about these can change while the ticket lives. The
            // torrent-engine setting cannot either: changing it is a new
            // incarnation of the addon, with new tickets.
            Self::Refused(Refusal::NotAVideo)
            | Self::Unsupported(_)
            | Self::BaseUrlMismatch
            | Self::P2pRefused => Some(TicketLife),
            // Only a relay that is already playing ends this way.
            Self::Expired
            | Self::AddonChanged
            | Self::Busy
            | Self::RetryPaused
            | Self::SourceChanged
            | Self::Addon(_) => None,
        }
    }
}

/// How long a failed play is remembered on its ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FailureMemory {
    For(Duration),
    TicketLife,
}

/// A rate-limited addon's unresolved tickets answer locally for this long
/// when the addon named no `Retry-After`.
const DEFAULT_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(30);
/// Bounds on an upstream `Retry-After`.
const MIN_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(10);
const MAX_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(300);
/// Refused or timed-out resolves allowed for one title from one addon
/// inside [`RETRY_BUDGET_WINDOW`].
const RETRY_BUDGET: usize = 2;
const RETRY_BUDGET_WINDOW: Duration = Duration::from_secs(5 * 60);
/// Upper bound on budgeted `(addon, title)` pairs (stalest dropped first).
const MAX_BUDGET_ENTRIES: usize = 4096;

/// What failed plays may cost, kept per addon (by its base URL, so a
/// re-pointed addon starts clean). One press on a dead release can cost
/// several indexer downloads or debrid additions, and older TV apps retry
/// blindly: the brain is the only place that can hold them back.
///
/// - **Cool-down.** After a rate limit, the addon's unresolved tickets
///   answer locally until the cool-down ends.
/// - **Budget.** After [`RETRY_BUDGET`] refused or timed-out resolves for
///   one title inside [`RETRY_BUDGET_WINDOW`], further resolves for that
///   title answer locally until the window passes.
///
/// Secret (keyed by addon base URLs).
#[derive(Default)]
pub(crate) struct PlaybackLimits {
    cooldowns: std::collections::HashMap<Arc<str>, tokio::time::Instant>,
    /// `(addon base, title)` -> when its recent resolves failed, oldest first.
    budget: std::collections::HashMap<(Arc<str>, Arc<str>), Vec<tokio::time::Instant>>,
}

impl std::fmt::Debug for PlaybackLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaybackLimits")
            .field("cooldowns", &self.cooldowns.len())
            .field("budget", &self.budget.len())
            .finish()
    }
}

impl PlaybackLimits {
    /// Whether a new resolve for `title` may be sent to the addon at
    /// `base` now.
    pub(crate) fn admit(
        &mut self,
        base: &Arc<str>,
        title: &Arc<str>,
        now: tokio::time::Instant,
    ) -> Result<(), PlaybackError> {
        match self.cooldowns.get(base) {
            Some(until) if now < *until => {
                return Err(PlaybackError::Refused(Refusal::RateLimited));
            }
            Some(_) => {
                self.cooldowns.remove(base);
            }
            None => {}
        }
        let key = (base.clone(), title.clone());
        if let Some(failures) = self.budget.get_mut(&key) {
            failures.retain(|at| now.duration_since(*at) < RETRY_BUDGET_WINDOW);
            if failures.len() >= RETRY_BUDGET {
                return Err(PlaybackError::RetryPaused);
            }
            if failures.is_empty() {
                self.budget.remove(&key);
            }
        }
        Ok(())
    }

    /// Account for a resolve that was sent to the addon and failed with
    /// `error`. `retry_after` is the addon's own `Retry-After`, if any.
    pub(crate) fn record(
        &mut self,
        base: &Arc<str>,
        title: &Arc<str>,
        error: PlaybackError,
        retry_after: Option<Duration>,
        now: tokio::time::Instant,
    ) {
        if error == PlaybackError::Refused(Refusal::RateLimited) {
            let cooldown = retry_after.map_or(DEFAULT_RATE_LIMIT_COOLDOWN, |wait| {
                wait.clamp(MIN_RATE_LIMIT_COOLDOWN, MAX_RATE_LIMIT_COOLDOWN)
            });
            // A later, shorter answer never shortens a cool-down already set.
            let until = now + cooldown;
            let kept = self.cooldowns.entry(base.clone()).or_insert(until);
            *kept = (*kept).max(until);
        }
        // A cool-down that has run out says nothing any more. `admit` only
        // drops the one it is asked about, and an addon nobody plays again
        // is never asked about.
        self.cooldowns.retain(|_, until| now < *until);
        if error.memory().is_some() {
            self.charge(base, title, now);
        }
    }

    /// Count one failed resolve against `title`'s budget, whatever it
    /// failed with. For what [`Self::record`] does not see as a failure of
    /// the link: a relay whose file turned out to be another one.
    pub(crate) fn charge(&mut self, base: &Arc<str>, title: &Arc<str>, now: tokio::time::Instant) {
        self.budget.retain(|_, failures| {
            failures
                .last()
                .is_some_and(|at| now.duration_since(*at) < RETRY_BUDGET_WINDOW)
        });
        let key = (base.clone(), title.clone());
        // Only a new pair needs room: an update never costs anyone's history.
        if !self.budget.contains_key(&key)
            && self.budget.len() >= MAX_BUDGET_ENTRIES
            && let Some(stalest) = self
                .budget
                .iter()
                .min_by_key(|(_, failures)| failures.last().copied())
                .map(|(key, _)| key.clone())
        {
            self.budget.remove(&stalest);
        }
        let failures = self.budget.entry(key).or_default();
        failures.retain(|at| now.duration_since(*at) < RETRY_BUDGET_WINDOW);
        failures.push(now);
    }

    /// Account for a relayed stream of `title` that resolved and then would
    /// not start: its first range was refused with `error`, or not answered
    /// in time. Whatever it failed with, pressing play on the title again
    /// costs what the first press cost, so it counts like a failed resolve.
    /// A rate limit also starts the addon's cool-down, as it would have on
    /// the playback link.
    pub(crate) fn record_failed_start(
        &mut self,
        base: &Arc<str>,
        title: &Arc<str>,
        error: PlaybackError,
        retry_after: Option<Duration>,
        now: tokio::time::Instant,
    ) {
        if error == PlaybackError::Refused(Refusal::RateLimited) {
            // Counts as well: a rate limit is a failure that is remembered.
            self.record(base, title, error, retry_after, now);
        } else {
            self.charge(base, title, now);
        }
    }

    /// Forget addons that are no longer configured with a base URL `live`
    /// accepts.
    pub(crate) fn retain(&mut self, live: impl Fn(&str) -> bool) {
        self.cooldowns.retain(|base, _| live(base));
        self.budget.retain(|(base, _), _| live(base));
    }

    /// How many cool-downs and budgeted titles are held.
    #[cfg(test)]
    pub(crate) fn held(&self) -> (usize, usize) {
        (self.cooldowns.len(), self.budget.len())
    }
}

/// Query parameters that carry account credentials in a URL.
const CREDENTIAL_PARAMS: &[&str] = &[
    "token",
    "apikey",
    "api_key",
    "api_password",
    "password",
    "oauth_token",
    "access_token",
    "key",
    "secret",
];

/// Percent-decoded, lower-cased pieces of a URL's path, query and fragment,
/// split on the delimiters addons use inside config segments.
fn url_tokens(url: &Url) -> Vec<String> {
    let mut text = url.path().to_string();
    for part in [url.query(), url.fragment()].into_iter().flatten() {
        text.push('/');
        text.push_str(part);
    }
    let decoded = url::form_urlencoded::parse(text.replace('+', "%2B").as_bytes())
        .map(|(k, v)| {
            if v.is_empty() {
                k.into_owned()
            } else {
                format!("{k}={v}")
            }
        })
        .collect::<Vec<_>>()
        .join("&");
    decoded
        .to_ascii_lowercase()
        .split(['/', '=', '|', '@', ':', ',', ';', '&', '?', '#', ' ', '\\'])
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// A token long or mixed enough to be a key or config blob rather than a
/// word (`realdebrid`, `streaming_provider`).
fn secret_like(token: &str) -> bool {
    let has_digit = token.bytes().any(|b| b.is_ascii_digit());
    let has_alpha = token.bytes().any(|b| b.is_ascii_alphabetic());
    token.len() >= 16 || (token.len() >= 10 && has_digit && has_alpha)
}

/// Whether `target` still carries the addon's secret config: any key-like
/// token of the addon base URL, or of the link that also occurs in the base
/// (compared percent-decoded and case-insensitively, query and fragment
/// included), or a credential-named query parameter. Best effort: an addon
/// whose config is encrypted (AIOStreams, MediaFusion) never shows its
/// plaintext key in the base URL, so only the parameter rule applies.
fn leaks_secret(base: &Url, link: &Url, target: &Url) -> bool {
    if target
        .query_pairs()
        .any(|(k, _)| CREDENTIAL_PARAMS.contains(&k.to_ascii_lowercase().as_str()))
    {
        return true;
    }
    let base_tokens: Vec<String> = url_tokens(base)
        .into_iter()
        .filter(|t| secret_like(t))
        .collect();
    let base_text = base_tokens.join("/");
    let mut secrets = base_tokens.clone();
    secrets.extend(
        url_tokens(link)
            .into_iter()
            .filter(|t| secret_like(t) && base_text.contains(t.as_str())),
    );
    // The target's host counts too: a key can sit in a subdomain, where
    // the URL parser has lower-cased it (as `url_tokens` does the rest).
    let mut target_tokens = url_tokens(target);
    if let Some(host) = target.host_str() {
        target_tokens.extend(
            host.to_ascii_lowercase()
                .split('.')
                .filter(|label| !label.is_empty())
                .map(str::to_string),
        );
    }
    let target_text = target_tokens.join("/");
    secrets
        .iter()
        .any(|secret| target_text.contains(secret.as_str()))
}

// ---------------------------------------------------------------------------
// Playback link classification
// ---------------------------------------------------------------------------

/// Why a playback link did not classify, plus the addon's own
/// `Retry-After` when it answered with a rate limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClassifyFailure {
    pub(crate) error: PlaybackError,
    pub(crate) retry_after: Option<Duration>,
    /// The brain answered by itself (a cool-down, a spent budget, no time
    /// left, an addon that is gone) and the link was not asked: nothing new
    /// to remember or to count.
    pub(crate) local: bool,
    /// Repeat this answer from the ticket for this long, whatever its kind
    /// would be remembered for.
    pub(crate) hold: Option<Duration>,
}

impl From<PlaybackError> for ClassifyFailure {
    fn from(error: PlaybackError) -> Self {
        Self {
            error,
            retry_after: None,
            local: false,
            hold: None,
        }
    }
}

/// `Retry-After`, as a number of seconds or an HTTP date. The caller
/// clamps it.
pub(crate) fn retry_after(headers: &[(String, String)]) -> Option<Duration> {
    crate::policy::retry_after_secs(headers).map(|secs| Duration::from_secs(secs.into()))
}

/// Where a playback link ends up.
pub(crate) enum Classified {
    /// A file on another public https host (a debrid CDN): the URL is
    /// handed to the client and never fetched by the brain.
    Direct(Url),
    /// Seekable video served from the addon's own configured origin, which
    /// only the brain can play, by relaying it.
    SelfServed(SelfServed),
}

/// What a relay of a self-served stream needs. Secret: `target` is a key to
/// whatever account the addon streams from, and never leaves this crate.
pub(crate) struct SelfServed {
    /// Where the video is. Every byte range is asked of this URL, never of
    /// the playback link, which can cost a download each time it is asked.
    pub(crate) target: Url,
    pub(crate) identity: FileIdentity,
    pub(crate) via: ServedVia,
    /// Network scope for range requests to `target` (always `Public` for a
    /// cross-origin CDN redirect, even when the addon itself is `PrivateOptIn`).
    pub(crate) target_scope: NetworkScope,
    /// The address that answered `target` (for same-origin `PrivateOptIn`
    /// streams; `None` for public CDN targets).
    pub(crate) peer: Option<IpAddr>,
    /// The address that answered the addon's playback link (kept separately so
    /// a `PrivateOptIn` addon stays pinned to its own LAN address on refresh
    /// even when `target` lives on a public CDN).
    pub(crate) link_pin: Option<IpAddr>,
}

/// What must stay the same for two answers to be the same file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileIdentity {
    /// The file's exact size, from `Content-Range`.
    pub(crate) total: NonZeroU64,
    /// SHA-256 of the strong `ETag` the file was served with, when it had
    /// one. Only the digest is kept: a tag can embed a token.
    pub(crate) etag: Option<[u8; 32]>,
}

impl std::fmt::Debug for FileIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileIdentity")
            .field("total", &self.total)
            .field("etag", &self.etag.is_some())
            .finish()
    }
}

/// How a playback link came to serve video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ServedVia {
    /// The link answered with the video itself, so every seek goes to the
    /// link.
    Link,
    /// The link redirected, inside the addon's origin, to where the video
    /// is.
    Redirect,
    /// The link redirected to a validated credential-bearing CDN (such as
    /// TorBox `*.tb-cdn.*`): probed on Public scope and relayed through the
    /// Brain so `?token=` never leaves the plugin host.
    CdnRedirect,
}

/// Prints no part of a URL: any of it can carry a key.
impl std::fmt::Debug for Classified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // Not even the host: nothing has checked it for a key yet.
            Self::Direct(_) => f.write_str("Direct(..)"),
            Self::SelfServed(served) => write!(f, "{served:?}"),
        }
    }
}

impl std::fmt::Debug for SelfServed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SelfServed")
            .field("identity", &self.identity)
            .field("via", &self.via)
            .finish_non_exhaustive()
    }
}

/// The reason behind an AIOStreams error clip. The name only picks the
/// message; it never decides whether something is a video.
fn clip_refusal(name: &str) -> Refusal {
    match name {
        "downloading" => Refusal::NotReady,
        "429" | "store_limit_exceeded" | "content_proxy_limit_reached" => Refusal::RateLimited,
        "401" | "403" | "payment_required" => Refusal::Account,
        "download_failed" | "no_matching_file" | "unavailable_for_legal_reasons" => {
            Refusal::SourceGone
        }
        // AIOStreams lists actions such as "refresh library" as streams.
        "200" => Refusal::NotAVideo,
        _ => Refusal::Failed,
    }
}

/// `<name>` when `path` is exactly `/static/<name>.mp4`.
fn clip_name(path: &str) -> Option<&str> {
    let name = path.strip_prefix("/static/")?.strip_suffix(".mp4")?;
    (!name.is_empty() && !name.contains('/')).then_some(name)
}

/// `<name>` when the path is exactly `/static/<name>.mp4`: where AIOStreams
/// keeps the clips it redirects a failed play to.
fn static_clip(url: &Url) -> Option<&str> {
    clip_name(url.path())
}

/// The AIOStreams routes a playback can touch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AioRoute {
    /// Its Usenet and torrent engine (`/api/v1/usenet/stream/` is the
    /// engine's older address). One route serves both kinds.
    Engine,
    /// Its built-in proxy.
    Proxy,
    /// Its playback route: resolving it can cost an indexer download or a
    /// debrid addition every time.
    Playback,
    /// One of its error clips.
    Clip,
}

pub(crate) const AIO_PLAYBACK_PREFIX: &str = "/api/v1/debrid/playback/";

/// Which AIOStreams route `url`'s path is on, read the way its router
/// reads it: without regard to case, percent-decoded.
pub(crate) fn aiostreams_route(url: &Url) -> Option<AioRoute> {
    let path = percent_decode(url.path()).to_ascii_lowercase();
    if path.starts_with("/api/v1/engine/stream/") || path.starts_with("/api/v1/usenet/stream/") {
        Some(AioRoute::Engine)
    } else if path.starts_with("/api/v1/proxy/") {
        Some(AioRoute::Proxy)
    } else if path.starts_with(AIO_PLAYBACK_PREFIX) {
        Some(AioRoute::Playback)
    } else {
        clip_name(&path).map(|_| AioRoute::Clip)
    }
}

/// A path AIOStreams serves media or clips from itself: its Usenet and
/// torrent engine, its built-in proxy, and its error clips.
fn aiostreams_self_served_path(url: &Url) -> bool {
    matches!(
        aiostreams_route(url),
        Some(AioRoute::Engine | AioRoute::Proxy | AioRoute::Clip)
    )
}

fn header_values<'a>(
    headers: &'a [(String, String)],
    name: &'a str,
) -> impl Iterator<Item = &'a str> {
    headers
        .iter()
        .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The value of a header that must appear at most once.
fn single_header<'a>(
    headers: &'a [(String, String)],
    name: &'a str,
) -> Result<Option<&'a str>, ()> {
    let mut values = header_values(headers, name);
    match (values.next(), values.next()) {
        (value, None) => Ok(value),
        _ => Err(()),
    }
}

/// The target of a redirect response, joined against the URL that returned
/// it. Exactly one `Location`, at most [`MAX_LINK_BYTES`] raw and parsed, an
/// http(s) URL with no login and a real port.
fn redirect_target(current: &Url, headers: &[(String, String)]) -> Result<Url, PlaybackError> {
    let raw = match single_header(headers, "location") {
        Ok(Some(raw)) => raw,
        Ok(None) => return Err(PlaybackError::NoRedirect),
        Err(()) => return Err(PlaybackError::UnsafeTarget),
    };
    // Measured as sent: padding must not smuggle an oversized value past
    // the limit.
    if raw.len() > MAX_LINK_BYTES {
        return Err(PlaybackError::UnsafeTarget);
    }
    // Only the space and tab HTTP allows around a header value come off.
    // `str::trim` would also strip control characters and exotic spaces
    // before the check below could see them.
    let raw = raw.trim_matches([' ', '\t']);
    if raw.is_empty() {
        return Err(PlaybackError::NoRedirect);
    }
    // A control character or a byte that was not text has no place in a
    // URL; the parser would quietly drop some of them.
    if raw.chars().any(|c| c.is_control() || c == '\u{FFFD}') {
        return Err(PlaybackError::UnsafeTarget);
    }
    let target = current.join(raw).map_err(|_| PlaybackError::UnsafeTarget)?;
    if target.as_str().len() > MAX_LINK_BYTES
        || !matches!(target.scheme(), "http" | "https")
        || !target.username().is_empty()
        || target.password().is_some()
        || target.port() == Some(0)
    {
        return Err(PlaybackError::UnsafeTarget);
    }
    Ok(target)
}

/// What a redirect in answer to a byte-range request from `current` stands
/// for. Nothing is followed and nothing is fetched: a redirect to one of
/// the addon's own error clips is that clip's reason, and any other
/// redirect is a plain failure.
pub(crate) fn range_redirect_refusal(current: &Url, headers: &[(String, String)]) -> Refusal {
    match redirect_target(current, headers) {
        Ok(target) if same_origin(&target, current) => {
            static_clip(&target).map_or(Refusal::Failed, clip_refusal)
        }
        _ => Refusal::Failed,
    }
}

/// The one `Content-Length` a response declares, if any. More than one, or
/// one that is not a plain number, is an error.
pub(crate) fn declared_length(headers: &[(String, String)]) -> Result<Option<u64>, ()> {
    match single_header(headers, "content-length")? {
        None => Ok(None),
        Some(value) => {
            let value = value.trim();
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(());
            }
            value.parse().map(Some).map_err(|_| ())
        }
    }
}

enum Hop {
    /// Same origin: request it next (fragment already removed).
    Follow(Url),
    /// Another host that may be handed to a client.
    Direct(Url),
    /// A validated TorBox CDN target carrying `?token=`: never handed to a
    /// client; probed once on Public scope and relayed through the Brain.
    RelayCdn(Url),
}

/// What a redirect from `current` to `target` means. Rules in order; the
/// first that matches decides.
fn judge_redirect(
    addon: &StremioAddon,
    link: &Url,
    current: &Url,
    target: Url,
    scope: NetworkScope,
) -> Result<Hop, PlaybackError> {
    if same_origin(&target, current) {
        // An error clip is recognized by where it lives and is not fetched.
        if let Some(name) = static_clip(&target) {
            return Err(PlaybackError::Refused(clip_refusal(name)));
        }
        check_host(&target, scope).map_err(|_| PlaybackError::Addon(AddonError::Blocked))?;
        let mut next = target;
        next.set_fragment(None);
        return Ok(Hop::Follow(next));
    }
    // `[::ffff:a.b.c.d]` is the IPv4 host `a.b.c.d` under another name,
    // which the same-host rule below cannot see. No CDN is addressed this
    // way.
    if matches!(target.host(), Some(url::Host::Ipv6(v6)) if v6.to_ipv4_mapped().is_some()) {
        return Err(PlaybackError::UnsafeTarget);
    }
    // The link's or the addon's own host on another scheme or port is the
    // addon pointing back at itself: not followed (the scope and any private
    // opt-in belong to one origin) and never handed out.
    let host = host_key(&target);
    if host == host_key(link) || host == host_key(&addon.url.base) {
        return Err(PlaybackError::NoRedirect);
    }
    // AIOStreams serving the stream itself, from an address other than the
    // one it was added under. Handing that URL out would hand out its key.
    if aiostreams_self_served_path(&target) {
        return Err(PlaybackError::BaseUrlMismatch);
    }
    // Anything else is a hand-off, held to the public scope: the TV only
    // plays public https URLs besides the brain itself.
    if target.scheme() != "https" || check_host(&target, NetworkScope::Public).is_err() {
        return Err(PlaybackError::UnsafeTarget);
    }
    // TorBox's live CDN links (`*.tb-cdn.*`) carry `?token=<api_key>`. Never
    // hand them directly to a player; admit them to the Brain's public-scope
    // relay only when the rest of the URL leaks no secret.
    if let Some(split) = crate::policy::split_torbox_cdn_url(&target) {
        if leaks_secret(&addon.url.base, link, &split.scrubbed) {
            return Err(PlaybackError::LeaksSecret);
        }
        return Ok(Hop::RelayCdn(target));
    }
    if leaks_secret(&addon.url.base, link, &target) {
        return Err(PlaybackError::LeaksSecret);
    }
    Ok(Hop::Direct(target))
}

/// False for a declared type that cannot be a video file: a playlist, HTML,
/// JSON, XML, text or a multipart body. A missing or generic type passes;
/// the size rules judge those.
fn media_type_plausible(headers: &[(String, String)]) -> bool {
    let Ok(value) = single_header(headers, "content-type") else {
        return false;
    };
    let Some(value) = value else { return true };
    let essence = value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    !(essence.starts_with("text/")
        || essence.starts_with("multipart/")
        || essence == "application/json"
        || essence == "application/xml"
        || essence.ends_with("+json")
        || essence.ends_with("+xml")
        || essence.contains("mpegurl"))
}

/// True for a declared type a video file is actually served with: `video/*`
/// or a generic download type. A missing type passes. Stricter than
/// [`media_type_plausible`]: it decides whether a `200` is a video that
/// cannot seek or just not a video.
fn media_type_video_like(headers: &[(String, String)]) -> bool {
    let Ok(value) = single_header(headers, "content-type") else {
        return false;
    };
    let Some(value) = value else { return true };
    let essence = value
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    essence.starts_with("video/")
        || matches!(
            essence.as_str(),
            "application/octet-stream"
                | "binary/octet-stream"
                | "application/x-matroska"
                | "application/mp4"
                | "application/force-download"
        )
}

/// `(first, last, total)` from the one `Content-Range: bytes
/// first-last/total` a `206` must carry: plain digits, with `first <= last <
/// total` and a total of at most [`MAX_MEDIA_BYTES`]. Every total read from
/// a response comes through here, so none is ever larger.
pub(crate) fn content_range(headers: &[(String, String)]) -> Option<(u64, u64, NonZeroU64)> {
    let value = single_header(headers, "content-range").ok()??.trim();
    let (unit, range) = value.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (span, total) = range.trim().split_once('/')?;
    let (first, last) = span.split_once('-')?;
    let number = |text: &str| -> Option<u64> {
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        text.parse().ok()
    };
    let (first, last, total) = (number(first)?, number(last)?, number(total)?);
    if first > last || last >= total || total > MAX_MEDIA_BYTES {
        return None;
    }
    Some((first, last, NonZeroU64::new(total)?))
}

/// `N` from the `Content-Range: bytes 0-0/N` a `206` to `bytes=0-0` must
/// carry.
fn partial_total(headers: &[(String, String)]) -> Option<NonZeroU64> {
    match content_range(headers)? {
        (0, 0, total) => Some(total),
        _ => None,
    }
}

/// A response whose `ETag` cannot be read as one validator: more than one
/// header, or a value that is not an entity-tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UnreadableEtag;

/// The response's strong validator: SHA-256 of its `ETag`, when that is one
/// strong entity-tag (`"..."`).
///
/// `Ok(None)` is a response that makes no promise about its bytes: it has
/// no `ETag`, or a weak one (`W/"..."`). That is not the same as an `ETag`
/// that cannot be read, which is an error: taking two tags, an unquoted
/// one or a broken one for "no validator" would let the file change
/// unnoticed.
///
/// The digest is of the value as the transport handed it over. The
/// production transport renders header bytes one-to-one
/// ([`crate::transport::header_text`]), so two tags that differ in any
/// byte, text or not, have different digests. A replacement character can
/// only come from a transport that did lose bytes, and is refused.
pub(crate) fn strong_etag(
    headers: &[(String, String)],
) -> Result<Option<[u8; 32]>, UnreadableEtag> {
    use sha2::{Digest, Sha256};
    let Some(value) = single_header(headers, "etag").map_err(|()| UnreadableEtag)? else {
        return Ok(None);
    };
    // Only the space and tab HTTP allows around a header value come off.
    let value = value.trim_matches([' ', '\t']);
    let (weak, quoted) = match value.strip_prefix("W/") {
        Some(quoted) => (true, quoted),
        None => (false, value),
    };
    let tag = quoted
        .strip_prefix('"')
        .and_then(|tag| tag.strip_suffix('"'))
        .ok_or(UnreadableEtag)?;
    if tag.contains('"') {
        return Err(UnreadableEtag);
    }
    if weak {
        return Ok(None);
    }
    if tag.contains('\u{FFFD}') {
        return Err(UnreadableEtag);
    }
    Ok(Some(Sha256::digest(value.as_bytes()).into()))
}

/// Validate the `206` headers shared by same-origin self-served streams and
/// validated cross-origin CDN targets: seekable total size, identity encoding,
/// plausible media type, size floors, and a readable validator.
fn validate_partial_identity(
    headers: &[(String, String)],
    advertised_size: Option<u64>,
) -> Result<FileIdentity, PlaybackError> {
    let failed = PlaybackError::Refused(Refusal::Failed);
    let total = partial_total(headers).ok_or(failed)?;
    if !identity_encoded(headers) || !media_type_plausible(headers) {
        return Err(failed);
    }
    // The size that matters is the file's, never the one byte returned.
    if total.get() < MIN_MEDIA_BYTES
        || (total.get() < MIN_LARGE_MEDIA_BYTES
            && advertised_size.is_some_and(|n| n >= LARGE_ADVERTISED_BYTES))
    {
        return Err(failed);
    }
    // A relay is held to this validator for as long as it plays: one that
    // cannot be read is no start for it.
    let etag = strong_etag(headers).map_err(|_| failed)?;
    Ok(FileIdentity { total, etag })
}

/// Validate a `206` answer from `current` on the addon's own origin.
fn classify_partial_identity(
    addon: &StremioAddon,
    current: &Url,
    headers: &[(String, String)],
    advertised_size: Option<u64>,
) -> Result<FileIdentity, PlaybackError> {
    let identity = validate_partial_identity(headers, advertised_size)?;
    // Only the exact origin the addon was configured with may be relayed
    // later: otherwise a hostile addon could make the brain fetch any file
    // it names.
    if !same_origin(current, &addon.url.base) {
        return Err(if aiostreams_self_served_path(current) {
            PlaybackError::BaseUrlMismatch
        } else {
            PlaybackError::Unsupported(Unsupported::SelfServed)
        });
    }
    // AIOStreams' playback route answering with the video itself: every
    // seek would have to go back through the route that may charge for a
    // download each time it is asked.
    if aiostreams_route(current) == Some(AioRoute::Playback) {
        return Err(PlaybackError::Unsupported(Unsupported::SelfServed));
    }
    Ok(identity)
}

/// Probe a validated direct-debrid CDN link (such as a sealed TorBox CDN URL)
/// once with `Range: bytes=0-0` on Public scope before admitting it to the
/// Brain relay. Never follows redirects and never echoes the URL.
pub(crate) async fn probe_debrid_cdn(
    public_transport: &dyn HttpTransport,
    target: &Url,
    expected_size: Option<u64>,
    deadline: tokio::time::Instant,
) -> Result<FileIdentity, crate::DebridFailure> {
    if !link_reachable(target, NetworkScope::Public) {
        return Err(crate::DebridFailure::Host(
            "TorBox CDN target is not a reachable public HTTPS host".into(),
        ));
    }
    let (response, _) = match probe_link(public_transport, target, None, deadline).await {
        Ok(probed) => probed,
        Err(Unanswered::NotSent) => {
            return Err(crate::DebridFailure::Upstream(
                "TorBox CDN probe timed out before dispatch".into(),
            ));
        }
        Err(Unanswered::Failed(PlaybackError::Refused(Refusal::NotReady))) => {
            return Err(crate::DebridFailure::Upstream(
                "TorBox CDN probe timed out".into(),
            ));
        }
        Err(Unanswered::Failed(PlaybackError::Addon(AddonError::Blocked))) => {
            return Err(crate::DebridFailure::Host(
                "TorBox CDN target blocked by public egress policy".into(),
            ));
        }
        Err(Unanswered::Failed(_)) => {
            return Err(crate::DebridFailure::Upstream(
                "TorBox CDN probe failed".into(),
            ));
        }
    };
    match response.status {
        206 => {
            if !identity_encoded(&response.headers) || !media_type_plausible(&response.headers) {
                return Err(crate::DebridFailure::Host(
                    "TorBox CDN response is not a valid streamable video".into(),
                ));
            }
            let total = partial_total(&response.headers).ok_or_else(|| {
                crate::DebridFailure::Host(
                    "TorBox CDN response is missing a valid Content-Range".into(),
                )
            })?;
            if let Some(expected) = expected_size
                && expected > 0
                && total.get() != expected
            {
                return Err(crate::DebridFailure::SelectionMismatch);
            }
            let etag = strong_etag(&response.headers).map_err(|_| {
                crate::DebridFailure::Host("TorBox CDN response has an unreadable ETag".into())
            })?;
            Ok(FileIdentity { total, etag })
        }
        401 | 403 => Err(crate::DebridFailure::AuthFailed),
        404 | 410 => Err(crate::DebridFailure::NotCached),
        429 => Err(crate::DebridFailure::RateLimited {
            retry_after: retry_after(&response.headers),
        }),
        301 | 302 | 303 | 307 | 308 => Err(crate::DebridFailure::Host(
            "TorBox CDN unexpectedly redirected".into(),
        )),
        200 => Err(crate::DebridFailure::Host(
            "TorBox CDN stream is not seekable".into(),
        )),
        status => Err(crate::DebridFailure::Upstream(format!(
            "TorBox CDN returned HTTP {status}"
        ))),
    }
}

/// A `200`: the range request was ignored, so the stream cannot seek. A
/// small body or a type that is not a video is an error clip or an error
/// page (Comet serves its clip this way).
fn classify_full(headers: &[(String, String)]) -> PlaybackError {
    let small = matches!(single_header(headers, "content-length"), Ok(Some(n))
        if n.trim().parse::<u64>().is_ok_and(|n| n < MIN_MEDIA_BYTES));
    if small || !media_type_video_like(headers) {
        PlaybackError::Refused(Refusal::Failed)
    } else {
        PlaybackError::Unsupported(Unsupported::NotSeekable)
    }
}

/// Why a classifier request got no answer.
enum Unanswered {
    /// The deadline had passed before the request could be sent: nothing
    /// was asked of anyone.
    NotSent,
    Failed(PlaybackError),
}

/// One classifier request: `GET` with `Range: bytes=0-0` and
/// `Accept-Encoding: identity`, nothing followed, no body read. AIOStreams
/// answers `HEAD` with 405 on its playback route. With `pin`, the request
/// goes to that address or nowhere.
async fn probe_link(
    transport: &dyn HttpTransport,
    url: &Url,
    pin: Option<IpAddr>,
    deadline: tokio::time::Instant,
) -> Result<(crate::OutboundResponse, Option<IpAddr>), Unanswered> {
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    if remaining.is_zero() {
        return Err(Unanswered::NotSent);
    }
    let request = OutboundRequest {
        method: "GET".into(),
        url: url.clone(),
        headers: vec![
            ("range".into(), "bytes=0-0".into()),
            ("accept-encoding".into(), "identity".into()),
        ],
        body: None,
        // The shared deadline below always fires first, so a slow addon
        // reads as "still working", never as a transport failure.
        timeout: remaining + crate::transport::TRANSPORT_GRACE,
    };
    let sent = match pin {
        Some(pin) => transport.send_headers_no_redirect_pinned(request, pin),
        None => transport.send_headers_no_redirect_with_peer(request),
    };
    match tokio::time::timeout_at(deadline, sent).await {
        Ok(Ok(probed)) => Ok(probed),
        Ok(Err(err)) if err == crate::transport::ADDON_POLICY_REFUSAL => Err(Unanswered::Failed(
            PlaybackError::Addon(AddonError::Blocked),
        )),
        Ok(Err(_)) => Err(Unanswered::Failed(PlaybackError::Addon(
            AddonError::Network,
        ))),
        // The addon is probably still fetching the release.
        Err(_) => Err(Unanswered::Failed(PlaybackError::Refused(
            Refusal::NotReady,
        ))),
    }
}

/// Classify an addon playback link: one request, then at most
/// [`MAX_PLAYBACK_FOLLOWS`] same-origin follows, all inside `deadline`.
/// Nothing is followed by the HTTP client and no body is read.
///
/// A redirect to another public https host is the file to hand out
/// ([`Classified::Direct`]; it is not fetched). Seekable video on the
/// addon's own origin is [`Classified::SelfServed`]. Everything else is a
/// failure of this one link.
///
/// **Engine torrents.** A redirect that would take a link made for a
/// torrent to the addon's own engine is refused with
/// [`PlaybackError::P2pRefused`] before it is followed, unless the host
/// allowed that for the addon: the engine gets no request at all, on a
/// first resolve and on a relay's refresh alike.
///
/// A failure is `local` when the link was never asked: it could not be, or
/// the deadline had passed before the first request was sent. That costs
/// the addon nothing, so it is not remembered and not counted.
///
/// **One address.** An addon under the private-network opt-in that is
/// configured by name can be made to resolve to another machine on the
/// home network between one request and the next. The link is a key to
/// the addon's account, so every request after the first goes to the
/// address that answered the first, or is not sent. `pin` names that
/// address from the start: a relay's refresh is held to the one its range
/// requests go to, first request included.
#[cfg(test)]
pub(crate) async fn classify_playback(
    transport: &dyn HttpTransport,
    addon: &StremioAddon,
    link: &Url,
    advertised_size: Option<u64>,
    pin: Option<IpAddr>,
    deadline: tokio::time::Instant,
) -> Result<Classified, ClassifyFailure> {
    classify_playback_with_cdn(
        transport,
        transport,
        addon,
        link,
        advertised_size,
        pin,
        deadline,
        |_| true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn classify_playback_with_cdn(
    transport: &dyn HttpTransport,
    public_transport: &dyn HttpTransport,
    addon: &StremioAddon,
    link: &Url,
    advertised_size: Option<u64>,
    pin: Option<IpAddr>,
    deadline: tokio::time::Instant,
    allow_cdn_target: impl Fn(&Url) -> bool,
) -> Result<Classified, ClassifyFailure> {
    let unasked = |error| ClassifyFailure {
        error,
        retry_after: None,
        local: true,
        hold: None,
    };
    let scope = link_scope(&addon.url, addon.scope, link);
    if !link_reachable(link, scope) {
        return Err(unasked(PlaybackError::Addon(AddonError::Blocked)));
    }
    // Every followed hop is on the link's own origin, so on its host.
    let named = scope == NetworkScope::PrivateOptIn && matches!(link.host(), Some(Host::Domain(_)));
    if pin.is_some() && !named {
        // Only a named host is ever pinned: this is a mistake, not a link.
        return Err(unasked(PlaybackError::Addon(AddonError::Blocked)));
    }
    let mut pin = pin;
    let mut current = link.clone();
    current.set_fragment(None);
    let mut requested: Vec<Url> = Vec::with_capacity(MAX_PLAYBACK_FOLLOWS + 1);
    loop {
        requested.push(current.clone());
        let (response, peer) = match probe_link(transport, &current, pin, deadline).await {
            Ok(probed) => probed,
            // The brain ran out of time before asking the link anything.
            Err(Unanswered::NotSent) if requested.len() == 1 => {
                return Err(unasked(PlaybackError::Busy));
            }
            // The addon was asked, and is probably still working on it.
            Err(Unanswered::NotSent) => {
                return Err(PlaybackError::Refused(Refusal::NotReady).into());
            }
            Err(Unanswered::Failed(error)) => return Err(error.into()),
        };
        if named && pin.is_none() {
            pin = peer;
        }
        match response.status {
            301 | 302 | 303 | 307 | 308 => {
                let target = redirect_target(&current, &response.headers)?;
                match judge_redirect(addon, link, &current, target, scope)? {
                    Hop::Direct(target) => return Ok(Classified::Direct(target)),
                    Hop::RelayCdn(target) => {
                        if !allow_cdn_target(&target) {
                            return Err(PlaybackError::LeaksSecret.into());
                        }
                        if named && pin.is_none() {
                            return Err(PlaybackError::Addon(AddonError::Network).into());
                        }
                        let (cdn_response, _) =
                            match probe_link(public_transport, &target, None, deadline).await {
                                Ok(probed) => probed,
                                Err(Unanswered::NotSent) => {
                                    return Err(PlaybackError::Refused(Refusal::NotReady).into());
                                }
                                Err(Unanswered::Failed(error)) => return Err(error.into()),
                            };
                        return match cdn_response.status {
                            206 => {
                                let identity = validate_partial_identity(
                                    &cdn_response.headers,
                                    advertised_size,
                                )?;
                                Ok(Classified::SelfServed(SelfServed {
                                    target,
                                    identity,
                                    via: ServedVia::CdnRedirect,
                                    target_scope: NetworkScope::Public,
                                    peer: None,
                                    link_pin: pin,
                                }))
                            }
                            301 | 302 | 303 | 307 | 308 => Err(PlaybackError::UnsafeTarget.into()),
                            200 => Err(classify_full(&cdn_response.headers).into()),
                            429 => Err(ClassifyFailure {
                                error: PlaybackError::Refused(Refusal::RateLimited),
                                retry_after: retry_after(&cdn_response.headers),
                                local: false,
                                hold: None,
                            }),
                            401 | 403 => Err(PlaybackError::Refused(Refusal::Account).into()),
                            status => Err(PlaybackError::Addon(AddonError::Status(status)).into()),
                        };
                    }
                    // The link says torrent and the redirect leads to the
                    // addon's own engine: following it is what would start
                    // the download. Both facts are in hand here, so the
                    // answer is given here, and the engine is never asked
                    // (`docs/AIOSTREAMS.md`, section 9). The playback link
                    // was asked, so this counts like any refused resolve.
                    Hop::Follow(next)
                        if crate::relay::refused_engine_torrent(addon, link, &next) =>
                    {
                        return Err(PlaybackError::P2pRefused.into());
                    }
                    // Out of follows, or a loop: the addon never handed off.
                    Hop::Follow(next)
                        if requested.len() > MAX_PLAYBACK_FOLLOWS || requested.contains(&next) =>
                    {
                        return Err(PlaybackError::NoRedirect.into());
                    }
                    // The transport cannot say which address answered, so
                    // the next request cannot be held to it.
                    Hop::Follow(_) if named && pin.is_none() => {
                        return Err(PlaybackError::Addon(AddonError::Network).into());
                    }
                    Hop::Follow(next) => current = next,
                }
            }
            206 => {
                // Nothing was followed when the link is the only request.
                let via = if requested.len() == 1 {
                    ServedVia::Link
                } else {
                    ServedVia::Redirect
                };
                let identity =
                    classify_partial_identity(addon, &current, &response.headers, advertised_size)?;
                return Ok(Classified::SelfServed(SelfServed {
                    target: current,
                    identity,
                    via,
                    target_scope: scope,
                    peer,
                    link_pin: pin,
                }));
            }
            200 => return Err(classify_full(&response.headers).into()),
            429 => {
                return Err(ClassifyFailure {
                    error: PlaybackError::Refused(Refusal::RateLimited),
                    retry_after: retry_after(&response.headers),
                    local: false,
                    hold: None,
                });
            }
            401 | 403 => return Err(PlaybackError::Refused(Refusal::Account).into()),
            status => return Err(PlaybackError::Addon(AddonError::Status(status)).into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn parse_json(provider: &str, body: &Value) -> Vec<wit_types::RawStream> {
        parse_streams(
            provider,
            &decode_streams(&serde_json::to_vec(body).unwrap()).unwrap(),
            false,
        )
    }

    fn public(raw: &str) -> Result<String, AddonUrlError> {
        normalize_addon_url(raw, NetworkScope::Public).map(|u| u.secret_str().to_string())
    }

    fn private(raw: &str) -> Result<String, AddonUrlError> {
        normalize_addon_url(raw, NetworkScope::PrivateOptIn).map(|u| u.secret_str().to_string())
    }

    #[test]
    fn normalizes_manifest_configure_trailing_slashes_and_stremio_links() {
        let base = "https://aio.example.com/stremio/0d3c/eyJjb25maWciOiJ4In0";
        for raw in [
            base.to_string(),
            format!("{base}/"),
            format!("{base}///"),
            format!("{base}/manifest.json"),
            format!("{base}/MANIFEST.JSON"),
            format!("{base}/manifest.json/"),
            format!("{base}/configure"),
            format!("  {base}/manifest.json  "),
            format!("{base}/manifest.json#fragment"),
            format!("{base}/manifest.json?"),
            base.replacen("https://", "stremio://", 1) + "/manifest.json",
            base.replacen("https://", "STREMIO://", 1),
        ] {
            assert_eq!(public(&raw).as_deref(), Ok(base), "{raw}");
        }
        assert_eq!(
            public("https://addon.example.com/manifest.json").as_deref(),
            Ok("https://addon.example.com/")
        );
        assert_eq!(
            public("https://ADDON.Example.COM.").as_deref(),
            Ok("https://addon.example.com./")
        );
        // Torrentio-style option paths keep their encoding.
        assert_eq!(
            public("https://torrentio.example.org/providers=yts%7Ceztv|debridoptions=nodownloadlinks/manifest.json")
                .as_deref(),
            Ok("https://torrentio.example.org/providers=yts%7Ceztv|debridoptions=nodownloadlinks")
        );
        assert_eq!(
            public("https://addon.example.com:8443/x").as_deref(),
            Ok("https://addon.example.com:8443/x")
        );
    }

    #[test]
    fn stream_and_manifest_urls_append_protocol_segments() {
        let url = normalize_addon_url(
            "https://a.example.com/cfg/manifest.json",
            NetworkScope::Public,
        )
        .unwrap();
        let movie = stremio_target(Some("tt0133093"), MediaKind::Movie, None, None).unwrap();
        assert_eq!(
            url.stream_url(&movie).as_str(),
            "https://a.example.com/cfg/stream/movie/tt0133093.json"
        );
        let ep = stremio_target(Some(" tt0944947 "), MediaKind::Series, Some(1), Some(2)).unwrap();
        assert_eq!(
            url.stream_url(&ep).as_str(),
            "https://a.example.com/cfg/stream/series/tt0944947:1:2.json"
        );
        assert_eq!(
            url.manifest_url().as_str(),
            "https://a.example.com/cfg/manifest.json"
        );
        let root = normalize_addon_url("https://a.example.com", NetworkScope::Public).unwrap();
        assert_eq!(
            root.stream_url(&movie).as_str(),
            "https://a.example.com/stream/movie/tt0133093.json"
        );
        assert_eq!(root.origin(), "https://a.example.com");
        assert_eq!(format!("{url:?}"), "AddonUrl(https://a.example.com/…)");
    }

    #[test]
    fn stremio_target_mirrors_mbt_and_rejects_injection() {
        let anime_ep = stremio_target(Some("tt1"), MediaKind::Anime, None, Some(7)).unwrap();
        assert_eq!(
            anime_ep,
            StremioTarget {
                kind: "series",
                id: "tt1:1:7".into()
            }
        );
        assert_eq!(
            stremio_target(Some("tt1"), MediaKind::Series, None, None),
            Err(AddonError::NeedsEpisode)
        );
        for bad in [
            None,
            Some(""),
            Some("123"),
            Some("tt"),
            Some("tt12/../x"),
            Some("tt1?x=1"),
            Some("tt1234567890123"),
        ] {
            assert_eq!(
                stremio_target(bad, MediaKind::Movie, None, None),
                Err(AddonError::MissingId),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn public_scope_rejects_ssrf_targets_without_echoing_input() {
        let secret = "SECRET-DEBRID-KEY-123";
        for (raw, expected) in [
            (
                format!("http://aio.example.com/{secret}"),
                AddonUrlError::InsecureScheme,
            ),
            (
                format!("ftp://aio.example.com/{secret}"),
                AddonUrlError::Scheme,
            ),
            (format!("file:///etc/{secret}"), AddonUrlError::Scheme),
            (
                format!("https://user:{secret}@aio.example.com/"),
                AddonUrlError::Userinfo,
            ),
            (
                format!("https://aio.example.com/{secret}?key={secret}"),
                AddonUrlError::Query,
            ),
            (
                format!("https://localhost/{secret}"),
                AddonUrlError::LocalHostname,
            ),
            (
                format!("https://comet/{secret}"),
                AddonUrlError::LocalHostname,
            ),
            (
                format!("https://comet.lan/{secret}"),
                AddonUrlError::LocalHostname,
            ),
            (
                format!("https://nas.local/{secret}"),
                AddonUrlError::LocalHostname,
            ),
            (
                format!("https://127.0.0.1/{secret}"),
                AddonUrlError::PrivateAddress,
            ),
            (
                format!("https://2130706433/{secret}"),
                AddonUrlError::PrivateAddress,
            ),
            (
                format!("https://0x7f.1/{secret}"),
                AddonUrlError::PrivateAddress,
            ),
            (
                format!("https://192.168.1.20:8000/{secret}"),
                AddonUrlError::PrivateAddress,
            ),
            (
                format!("https://10.0.0.5/{secret}"),
                AddonUrlError::PrivateAddress,
            ),
            (
                format!("https://100.101.102.103/{secret}"),
                AddonUrlError::PrivateAddress,
            ),
            (
                format!("https://[::1]/{secret}"),
                AddonUrlError::PrivateAddress,
            ),
            (
                format!("https://[fd00::1]/{secret}"),
                AddonUrlError::PrivateAddress,
            ),
            (
                format!("https://[::ffff:127.0.0.1]/{secret}"),
                AddonUrlError::PrivateAddress,
            ),
            (
                format!("https://169.254.169.254/{secret}"),
                AddonUrlError::ForbiddenAddress,
            ),
            (
                format!("https://[fe80::1]/{secret}"),
                AddonUrlError::ForbiddenAddress,
            ),
            (
                format!("https://0.0.0.0/{secret}"),
                AddonUrlError::ForbiddenAddress,
            ),
            (
                format!("https://aio.example.com/{secret} x"),
                AddonUrlError::Whitespace,
            ),
            (
                format!("https://aio.example.com/{secret}\tx"),
                AddonUrlError::Whitespace,
            ),
            (format!("https://[::1/{secret}"), AddonUrlError::Unparseable),
            ("".to_string(), AddonUrlError::Empty),
            (
                format!("https://{}", "a".repeat(5000)),
                AddonUrlError::TooLong,
            ),
        ] {
            let err = public(&raw).unwrap_err();
            assert_eq!(err, expected, "{raw}");
            assert!(!err.to_string().contains(secret));
        }
        assert!(
            public("https://8.8.8.8/x").is_ok(),
            "public IP literals are allowed"
        );
    }

    #[test]
    fn private_scope_allows_lan_but_never_metadata_or_reserved() {
        for ok in [
            "http://192.168.1.20:8000/cfg/manifest.json",
            "http://comet:8000/",
            "http://comet.lan/",
            "http://localhost:2020/",
            "http://127.0.0.1:2020/",
            "http://100.101.102.103/",
            "http://[fd00::1]:8080/",
            "http://[::1]/",
            "https://aio.example.com/",
        ] {
            assert!(private(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://169.254.169.254/latest/meta-data",
            "http://[fe80::1]/",
            "http://[::ffff:169.254.169.254]/",
            "http://[64:ff9b::a9fe:a9fe]/",
            "http://[::a9fe:a9fe]/",
            "http://0.0.0.0/",
            "http://224.0.0.1/",
            "http://255.255.255.255/",
            "http://240.0.0.1/",
        ] {
            assert_eq!(private(bad), Err(AddonUrlError::ForbiddenAddress), "{bad}");
        }
        assert_eq!(private("ftp://x.example.com/"), Err(AddonUrlError::Scheme));
    }

    #[test]
    fn ids_names_and_timeouts() {
        assert!(valid_addon_id("aiostreams"));
        assert!(valid_addon_id("home-comet-2"));
        for bad in ["", "-x", "Upper", "a_b", "a/b", &"x".repeat(33)] {
            assert!(!valid_addon_id(bad), "{bad}");
        }
        assert!(is_reserved_addon_id("torrentio"));
        assert!(is_reserved_addon_id("realdebrid"));
        assert!(!is_reserved_addon_id("my-torrentio"));
        assert_eq!(
            addon_id_from_name("  My AIOStreams (ElfHosted)! ").as_deref(),
            Some("my-aiostreams-elfhosted")
        );
        assert_eq!(addon_id_from_name("🍞").as_deref(), None);
        assert_eq!(
            sanitize_label("  Home\u{0}  Comet\n").as_deref(),
            Some("Home Comet")
        );
        assert_eq!(sanitize_label(&"y".repeat(200)).map(|s| s.len()), Some(64));
        assert_eq!(addon_timeout(None), DEFAULT_ADDON_TIMEOUT);
        assert_eq!(
            addon_timeout(Some(1)),
            Duration::from_millis(MIN_ADDON_TIMEOUT_MS)
        );
        assert_eq!(
            addon_timeout(Some(99_999)),
            Duration::from_millis(MAX_ADDON_TIMEOUT_MS)
        );
    }

    #[test]
    fn resolve_lists_problems_without_urls_and_rejects_collisions() {
        let secret = "SECRETBLOB-abcdef";
        let mut addons = BTreeMap::new();
        let add = |url: String, private: bool| AddonSecret {
            url,
            allow_private_network: private,
            ..Default::default()
        };
        addons.insert(
            "aio".to_string(),
            add(
                format!("https://aio.example.com/{secret}/manifest.json"),
                false,
            ),
        );
        addons.insert(
            "lan".to_string(),
            add(format!("http://192.168.1.2:8000/{secret}"), true),
        );
        addons.insert(
            "badlan".to_string(),
            add(format!("http://192.168.1.2:8000/{secret}"), false),
        );
        addons.insert(
            "torrentio".to_string(),
            add("https://torrentio.example.org/x".into(), false),
        );
        addons.insert(
            "Bad Id".to_string(),
            add("https://x.example.org/".into(), false),
        );
        addons.insert(
            "myplugin".to_string(),
            add("https://y.example.org/".into(), false),
        );
        let taken: HashSet<String> = ["myplugin".to_string()].into();
        let resolved = resolve_addons(&addons, &taken);
        let active: Vec<&str> = resolved.active.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(active, ["aio", "lan"]);
        let listing = serde_json::to_string(&resolved.listing).unwrap();
        assert!(!listing.contains(secret), "{listing}");
        assert!(!format!("{:?}", resolved).contains(secret));
        assert!(!format!("{:?}", addons).contains(secret));
        let by_id = |id: &str| {
            resolved
                .listing
                .iter()
                .find(|a| a.id == id)
                .unwrap()
                .clone()
        };
        assert_eq!(by_id("badlan").status, ProviderStatus::Invalid);
        assert_eq!(by_id("badlan").origin, None);
        assert!(by_id("torrentio").problem.unwrap().contains("collides"));
        assert!(by_id("myplugin").problem.unwrap().contains("collides"));
        assert!(by_id("#invalid-1").problem.is_some() && by_id("#invalid-1").managed_on_host);
        let lan = by_id("lan");
        assert!(lan.private_network && lan.managed_on_host);
        assert_eq!(lan.origin.as_deref(), Some("http://192.168.1.2:8000"));
        assert_eq!(
            by_id("aio").origin.as_deref(),
            Some("https://aio.example.com")
        );
    }

    #[test]
    fn too_many_addons_are_listed_but_not_loaded() {
        let addons: BTreeMap<String, AddonSecret> = (0..MAX_ADDONS + 2)
            .map(|i| {
                (
                    format!("a{i:02}"),
                    AddonSecret {
                        url: format!("https://a{i}.example.com/"),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let resolved = resolve_addons(&addons, &HashSet::new());
        assert_eq!(resolved.active.len(), MAX_ADDONS);
        assert_eq!(resolved.listing.len(), MAX_ADDONS + 2);
    }

    #[test]
    fn redaction_values_cover_raw_normalized_and_path_forms() {
        let mut addons = BTreeMap::new();
        addons.insert(
            "aio".to_string(),
            AddonSecret {
                url: " https://aio.example.com/stremio/uuid/blob/manifest.json ".into(),
                ..Default::default()
            },
        );
        addons.insert(
            "root".to_string(),
            AddonSecret {
                url: "https://torrentio.strem.fun/manifest.json".into(),
                ..Default::default()
            },
        );
        let values = redaction_values(&addons);
        assert!(
            values.contains(&"https://aio.example.com/stremio/uuid/blob/manifest.json".to_string())
        );
        assert!(values.contains(&"https://aio.example.com/stremio/uuid/blob".to_string()));
        assert!(values.contains(&"/stremio/uuid/blob".to_string()));
        assert!(
            !values.iter().any(|v| v.contains("torrentio")),
            "root URLs carry no secret: {values:?}"
        );
        // A long config segment is a value on its own; short ones are not.
        addons.insert(
            "cfg".to_string(),
            AddonSecret {
                url: "https://cfg.example.com/eyJkZWJyaWQiOiJrZXkifQ/manifest.json".into(),
                ..Default::default()
            },
        );
        let values = redaction_values(&addons);
        assert!(
            values.contains(&"eyJkZWJyaWQiOiJrZXkifQ".to_string()),
            "{values:?}"
        );
        // Decoded spellings of a config: base64 JSON string values and the
        // long tokens of a percent-encoded option string.
        let mut decoded = BTreeMap::new();
        decoded.insert(
            "aio".to_string(),
            AddonSecret {
                // {"debridKey":"SECRET-RD-key-0123456789","other":"short"}
                url: "https://aio.example.com/eyJkZWJyaWRLZXkiOiJTRUNSRVQtUkQta2V5LTAxMjM0NTY3ODkiLCJvdGhlciI6InNob3J0In0/manifest.json".into(),
                ..Default::default()
            },
        );
        decoded.insert(
            "torrentio".to_string(),
            AddonSecret {
                url: "https://t.example.com/providers=yts%7Crealdebrid=ABCDEF0123456789ABCDEF0123456789/manifest.json".into(),
                ..Default::default()
            },
        );
        let values = redaction_values(&decoded);
        assert!(
            values.contains(&"SECRET-RD-key-0123456789".to_string()),
            "{values:?}"
        );
        assert!(
            values.contains(&"ABCDEF0123456789ABCDEF0123456789".to_string()),
            "{values:?}"
        );
        assert!(
            values
                .contains(&"providers=yts|realdebrid=ABCDEF0123456789ABCDEF0123456789".to_string()),
            "{values:?}"
        );
        assert!(
            !values.iter().any(|v| v == "short" || v == "yts"),
            "{values:?}"
        );
        // Seventeen credential-length values: none is dropped.
        let mut many = BTreeMap::new();
        many.insert(
            "many".to_string(),
            AddonSecret { url: "https://m.example.com/eyJrZXkwMCI6ImNyZWRlbnRpYWwtdmFsdWUtMDAtQUJDREVGR0giLCJrZXkwMSI6ImNyZWRlbnRpYWwtdmFsdWUtMDEtQUJDREVGR0giLCJrZXkwMiI6ImNyZWRlbnRpYWwtdmFsdWUtMDItQUJDREVGR0giLCJrZXkwMyI6ImNyZWRlbnRpYWwtdmFsdWUtMDMtQUJDREVGR0giLCJrZXkwNCI6ImNyZWRlbnRpYWwtdmFsdWUtMDQtQUJDREVGR0giLCJrZXkwNSI6ImNyZWRlbnRpYWwtdmFsdWUtMDUtQUJDREVGR0giLCJrZXkwNiI6ImNyZWRlbnRpYWwtdmFsdWUtMDYtQUJDREVGR0giLCJrZXkwNyI6ImNyZWRlbnRpYWwtdmFsdWUtMDctQUJDREVGR0giLCJrZXkwOCI6ImNyZWRlbnRpYWwtdmFsdWUtMDgtQUJDREVGR0giLCJrZXkwOSI6ImNyZWRlbnRpYWwtdmFsdWUtMDktQUJDREVGR0giLCJrZXkxMCI6ImNyZWRlbnRpYWwtdmFsdWUtMTAtQUJDREVGR0giLCJrZXkxMSI6ImNyZWRlbnRpYWwtdmFsdWUtMTEtQUJDREVGR0giLCJrZXkxMiI6ImNyZWRlbnRpYWwtdmFsdWUtMTItQUJDREVGR0giLCJrZXkxMyI6ImNyZWRlbnRpYWwtdmFsdWUtMTMtQUJDREVGR0giLCJrZXkxNCI6ImNyZWRlbnRpYWwtdmFsdWUtMTQtQUJDREVGR0giLCJrZXkxNSI6ImNyZWRlbnRpYWwtdmFsdWUtMTUtQUJDREVGR0giLCJrZXkxNiI6ImNyZWRlbnRpYWwtdmFsdWUtMTYtQUJDREVGR0gifQ/manifest.json".into(), ..Default::default() },
        );
        let values = redaction_values(&many);
        for i in 0..17 {
            let want = format!("credential-value-{i:02}-ABCDEFGH");
            assert!(values.contains(&want), "{want} missing from {values:?}");
        }
        assert!(
            !values
                .iter()
                .any(|v| v == "stremio" || v == "uuid" || v == "blob"),
            "{values:?}"
        );
    }

    #[test]
    fn parses_torrentio_style_streams_like_stremio_mbt() {
        let body = json!({"streams": [
            {
                "name": "Torrentio\n4k DV | HDR",
                "title": "The Matrix 1999 2160p\n👤 1,365 💾 18.45 GB ⚙️ Rutracker",
                "infoHash": "61065EA115B7CC3E8DB9FB5AB1F6F327F08BD1C9",
                "fileIdx": 3,
                "url": "https://addon.example.com/realdebrid/SECRET/61065ea1/null/3/x.mkv",
                "behaviorHints": {"bingeGroup": "torrentio|4k", "filename": "The.Matrix.1999.2160p.mkv"},
                "sources": ["tracker:udp://t.example:1337", "", 5]
            },
            {"name": "[⛔️] Notice", "description": "Instance notice", "url": "https://addon.example.com/notice"},
            {"name": "", "infoHash": ""},
            {"name": "[RD+] Comet\n1080p", "description": "📄 The.Matrix.1999.1080p.mkv\n📦 700 MiB 👤 12", "infoHash": "c0ffee0000000000000000000000000000c0ffee", "fileIdx": "2", "behaviorHints": {"videoSize": "1234"}},
            {"name": "Download only", "title": "   ", "infoHash": "aaaa"},
            {"name": "X ⚡", "description": "first\nsecond", "infoHash": "bbbb"},
        ]});
        let streams = parse_json("aio", &body);
        assert_eq!(streams.len(), 4);
        let s = &streams[0];
        assert_eq!(s.title, "The Matrix 1999 2160p [4k DV | HDR]");
        assert_eq!(
            s.info_hash.as_deref(),
            Some("61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c9")
        );
        assert_eq!(s.filename.as_deref(), Some("The.Matrix.1999.2160p.mkv"));
        assert_eq!(s.size_bytes, Some((18.45f64 * 1_073_741_824.0) as u64));
        assert_eq!(s.seeders, Some(1365));
        assert_eq!(s.file_idx, Some(3));
        assert_eq!(s.cached_hint, None);
        assert!(
            s.sources.is_empty(),
            "sources are never read (announce URLs can carry passkeys)"
        );
        assert!(
            s.direct_url.is_some(),
            "parse keeps url for parity; scrape() strips it"
        );
        let c = &streams[1];
        assert_eq!(c.title, "The.Matrix.1999.1080p.mkv [1080p]");
        assert_eq!(c.filename.as_deref(), Some("The.Matrix.1999.1080p.mkv"));
        assert_eq!(
            c.size_bytes,
            Some(1234),
            "behaviorHints.videoSize wins (numeric strings too)"
        );
        assert_eq!(c.seeders, Some(12));
        assert_eq!(c.file_idx, Some(2));
        assert_eq!(c.cached_hint, Some(true));
        // A blank title yields no release (mbt: first_line(title) = None) and
        // falls back to the addon name.
        let d = &streams[2];
        assert_eq!(d.title, "Download only");
        assert_eq!(d.cached_hint, Some(false));
        let e = &streams[3];
        assert_eq!(e.title, "first");
        assert_eq!(e.cached_hint, Some(true));
        assert!(parse_json("aio", &json!([])).is_empty());
        assert!(parse_json("aio", &json!({"streams": {}})).is_empty());
        assert!(parse_json("aio", &json!("streams")).is_empty());
    }

    #[test]
    fn episode_rank_size_ignores_pack_bytes_without_dropping_playback_links() {
        let body = json!({"streams": [
            {"infoHash": "aa", "description": "📦 60 GiB"},
            {"infoHash": "bb", "description": "💾 1 GiB 📦 60 GiB"},
            {"infoHash": "cc", "description": "💾 1 GiB 📦 60 GiB", "behaviorHints": {"videoSize": 1234}},
            {"url": "https://tio.example.org/play", "description": "📦 60 GiB"},
            {"url": "https://tio.example.org/notice", "description": "No results"},
        ]});
        let decoded = decode_streams(&serde_json::to_vec(&body).unwrap()).unwrap();
        let movies = parse_streams("tio", &decoded, false);
        let episodes = parse_streams("tio", &decoded, true);
        assert_eq!(movies[0].size_bytes, Some(60 * 1024 * 1024 * 1024));
        assert_eq!(episodes[0].size_bytes, None);
        assert_eq!(episodes[1].size_bytes, Some(1024 * 1024 * 1024));
        assert_eq!(episodes[2].size_bytes, Some(1234));

        let base =
            normalize_addon_url("https://tio.example.org/cfg", NetworkScope::Public).unwrap();
        let links = parse_playback_links("tio", &decoded, &base, NetworkScope::Public, true);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].url.path(), "/play");
        assert_eq!(links[0].raw.size_bytes, None);
    }

    #[test]
    fn decoder_matches_json_tree_semantics_and_is_bounded() {
        // Duplicate keys keep the last value; wrong types read as absent.
        let body = br#"{"streams":[{"name":"A","name":"B","infoHash":"AA","fileIdx":"3","fileIdx":"x",
            "title":["nested",{"deep":[1,2]}],"behaviorHints":{"filename":"f.mkv"},"behaviorHints":7},
            5, null, "str", [1], {"url":"https://x/only"}],"streams2":1}"#;
        let decoded = decode_streams(body).unwrap();
        assert_eq!(decoded.total, 6);
        assert_eq!(decoded.streams.len(), 1);
        let s = &decoded.streams[0];
        assert_eq!(
            (
                s.name.as_deref(),
                s.info_hash.as_deref(),
                s.file_idx,
                s.title.as_deref()
            ),
            (Some("B"), Some("AA"), None, None)
        );
        assert_eq!(
            (s.hint_filename.as_deref(), s.hint_video_size),
            (None, None),
            "last behaviorHints (not an object) wins"
        );
        // The last `streams` key wins, like a JSON object.
        let twice = decode_streams(br#"{"streams":[{"infoHash":"aa"}],"streams":[]}"#).unwrap();
        assert_eq!((twice.total, twice.streams.len()), (0, 0));
        // Collection stops at the cap; the rest is counted, not kept.
        let many = format!(
            "{{\"streams\":[{}]}}",
            vec![r#"{"infoHash":"ab","name":"n"}"#; MAX_ADDON_STREAMS + 50].join(",")
        );
        let decoded = decode_streams(many.as_bytes()).unwrap();
        assert_eq!(
            (decoded.streams.len(), decoded.total),
            (MAX_ADDON_STREAMS, MAX_ADDON_STREAMS + 50)
        );
        assert_eq!(
            decode_streams(b"{not json").unwrap_err(),
            AddonError::InvalidResponse
        );
        assert_eq!(
            decode_streams(br#"{"streams":[1,2"#).unwrap_err(),
            AddonError::InvalidResponse
        );
    }

    #[test]
    fn manifest_decoder_accepts_string_and_object_resources_only() {
        let decode = |b: &str| serde_json::from_str::<WireManifest>(b).unwrap();
        let m =
            decode(r#"{"name":"AIO","resources":["catalog",{"name":"stream","types":["movie"]}]}"#);
        assert!(m.is_object && m.offers_streams && m.name.as_deref() == Some("AIO"));
        assert!(
            !decode(r#"{"resources":["catalog",{"name":["stream"]}],"name":5}"#).offers_streams
        );
        assert!(!decode(r#"{"resources":"stream"}"#).offers_streams);
        assert!(!decode(r#"["stream"]"#).is_object);
        assert!(decode(r#"{"resources":["stream"],"resources":["stream"]}"#).offers_streams);
    }

    #[test]
    fn size_and_number_helpers_match_mbt_semantics() {
        assert_eq!(
            size_after("💾 1.5 TB", "💾"),
            Some((1.5f64 * 1_099_511_627_776.0) as u64)
        );
        assert_eq!(size_after("💾 2 gib x", "💾"), Some(2 * 1_073_741_824));
        assert_eq!(size_after("💾 512 KB", "💾"), Some(512 * 1024));
        assert_eq!(size_after("💾 99 bytes", "💾"), Some(99));
        assert_eq!(size_after("💾 n/a", "💾"), None);
        assert_eq!(size_after("💾 1.2.3 GB", "💾"), None);
        assert_eq!(number_after("👤   42 seeds", "👤"), Some(42.0));
        assert_eq!(number_after("👤 1,234,567", "👤"), Some(1_234_567.0));
        assert_eq!(number_after("no marker", "👤"), None);
        assert_eq!(number_after("👤", "👤"), None);
        assert_eq!(tag_suffix("Only"), "");
        assert_eq!(tag_suffix("Name\n  \n4k\nHDR "), " [4k HDR]");
        assert_eq!(line_with("a\n 📄   file.mkv \n", "📄"), Some("file.mkv"));
        assert_eq!(line_with("📄   \n📄 b", "📄"), Some("b"));
        assert_eq!(
            mbt_trim("\u{a0} x \u{a0}"),
            "\u{a0} x \u{a0}",
            "MoonBit trims only \\t\\n\\r and space"
        );
    }

    #[test]
    fn lone_surrogates_are_replaced_and_valid_pairs_kept() {
        let fix = |s: &str| {
            String::from_utf8(replace_lone_surrogates(s.as_bytes()).into_owned()).unwrap()
        };
        // A JS addon cut "🍞" in half: serde_json alone would reject the body.
        let body = r#"{"streams":[{"title":"Bread \ud83c","infoHash":"aa"}]}"#;
        assert!(serde_json::from_str::<Value>(body).is_err());
        let fixed = fix(body);
        let parsed: Value = serde_json::from_str(&fixed).unwrap();
        assert_eq!(parsed["streams"][0]["title"], "Bread \u{fffd}");
        assert_eq!(
            fix(r#""\ud83c\udf5e""#),
            r#""\ud83c\udf5e""#,
            "valid pair untouched"
        );
        assert_eq!(fix(r#""\udf5e x""#), r#""\uFFFD x""#, "lone low surrogate");
        assert_eq!(
            fix(r#""\\ud83c""#),
            r#""\\ud83c""#,
            "escaped backslash is literal text"
        );
        assert_eq!(fix(r#""\ud83c\ud83c\udf5e""#), r#""\uFFFD\ud83c\udf5e""#);
        assert_eq!(fix("trailing \\"), "trailing \\");
        let plain = br#"{"streams":[]}"#;
        assert!(
            matches!(
                replace_lone_surrogates(plain),
                std::borrow::Cow::Borrowed(_)
            ),
            "zero-copy when clean"
        );
    }

    #[test]
    fn public_scope_refuses_ipv6_transition_forms_and_labels_drop_invisible_chars() {
        for bad in [
            "2002:a9fe:a9fe::1",
            "2002:7f00:1::",
            "2001:0:4136:e378::1",
            "fec0::1",
            "100::1",
        ] {
            assert!(!public_scope_ip_allowed(bad.parse().unwrap()), "{bad}");
        }
        for ok in ["2002:0808:0808::1", "2606:4700::1111", "1.1.1.1"] {
            assert!(public_scope_ip_allowed(ok.parse().unwrap()), "{ok}");
        }
        let tricky: String = [
            'C', 'o', 'm', 'e', 't', '\u{202E}', 'g', 'n', 'p', '\u{200B}', '\u{2066}', ' ', 'x',
        ]
        .iter()
        .collect();
        assert_eq!(sanitize_label(&tricky).as_deref(), Some("Cometgnp x"));
        assert_eq!(AddonError::Blocked.for_remote(), AddonError::Network);
        assert_eq!(
            AddonError::Blocked.provider_status(),
            ProviderStatus::Unreachable
        );
    }

    #[test]
    fn private_scope_blocks_metadata_inside_private_ranges_and_smuggling_forms() {
        for bad in [
            "100.100.100.200",
            "fd00:ec2::254",
            "2002:a9fe:a9fe::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "::ffff:100.100.100.200",
        ] {
            assert!(!private_scope_ip_allowed(bad.parse().unwrap()), "{bad}");
        }
        for ok in [
            "100.100.100.201",
            "fd00:ec2::253",
            "2002:c0a8:0101::1",
            "192.168.1.1",
        ] {
            assert!(private_scope_ip_allowed(ok.parse().unwrap()), "{ok}");
        }
    }

    /// The private-network opt-in covers the addon's own origin and nothing
    /// that merely looks like it: not the same host and port over another
    /// scheme, not an IPv6 spelling of a refused address, not port 0, and
    /// not a host with an empty trailing label.
    #[test]
    fn link_rules_hold_scheme_ipv6_forms_port_zero_and_trailing_dots() {
        // An https addon on a private address cannot emit a plain http link
        // on the same host and port.
        let tls = normalize_addon_url("https://192.168.1.20:8443/cfg", NetworkScope::PrivateOptIn)
            .unwrap();
        let admit = |base: &AddonUrl, raw: &str| {
            admit_link(base, NetworkScope::PrivateOptIn, raw, MAX_LINK_BYTES).is_some()
        };
        assert!(admit(&tls, "https://192.168.1.20:8443/play/a"));
        assert!(!admit(&tls, "http://192.168.1.20:8443/play/a"));
        let downgrade = Url::parse("http://192.168.1.20:8443/play/a").unwrap();
        assert_eq!(
            link_scope(&tls, NetworkScope::PrivateOptIn, &downgrade),
            NetworkScope::Public
        );
        let plain =
            normalize_addon_url("http://aio.lan:8000/cfg", NetworkScope::PrivateOptIn).unwrap();
        assert!(admit(&plain, "http://aio.lan:8000/play/a"));
        assert!(!admit(&plain, "https://aio.lan:8000/play/a"));

        // IPv4-translated (::ffff:0:0/96), site-local (fec0::/10) and the
        // discard prefix (100::/64) are refused even with the opt-in.
        for bad in [
            "::ffff:0:169.254.169.254",
            "::ffff:0:192.168.1.1",
            "::ffff:0:a9fe:a9fe",
            "fec0::1",
            "feff:ffff::1",
            "100::1",
            "100::ffff:ffff:ffff:ffff",
        ] {
            assert!(!private_scope_ip_allowed(bad.parse().unwrap()), "{bad}");
        }
        for ok in ["fd00::1", "::1", "::ffff:192.168.1.1", "100:0:0:1::1"] {
            assert!(private_scope_ip_allowed(ok.parse().unwrap()), "{ok}");
        }
        for bad in [
            "http://[::ffff:0:a9fe:a9fe]/",
            "http://[fec0::1]:8000/",
            "http://[100::1]/",
        ] {
            assert_eq!(private(bad), Err(AddonUrlError::ForbiddenAddress), "{bad}");
        }

        // Port 0 is never a destination.
        assert_eq!(private("http://aio.lan:0/cfg"), Err(AddonUrlError::Port));
        assert_eq!(
            public("https://aio.example.com:0/cfg"),
            Err(AddonUrlError::Port)
        );
        let public_base =
            normalize_addon_url("https://aio.example.com/cfg", NetworkScope::Public).unwrap();
        assert!(admit(&public_base, "https://cdn.example.com/f.mkv"));
        assert!(!admit(&public_base, "https://cdn.example.com:0/f.mkv"));

        // One trailing dot is the DNS root and names the same host; a second
        // one is an empty label, which is neither the addon's host nor a
        // host at all.
        assert!(admit(&plain, "http://aio.lan.:8000/play/a"));
        assert!(!admit(&plain, "http://aio.lan..:8000/play/a"));
        let doubled = Url::parse("http://aio.lan..:8000/play/a").unwrap();
        assert_eq!(doubled.host_str(), Some("aio.lan.."));
        assert_eq!(
            link_scope(&plain, NetworkScope::PrivateOptIn, &doubled),
            NetworkScope::Public
        );
        assert_eq!(
            private("http://aio.lan..:8000/cfg"),
            Err(AddonUrlError::NoHost)
        );
        assert_eq!(
            public("https://aio.example.com../cfg"),
            Err(AddonUrlError::NoHost)
        );
        assert!(!admit(&public_base, "https://cdn.example.com../f.mkv"));
        assert!(crate::transport::same_origin_hop_allowed(
            &Url::parse("http://aio.lan:8000/a").unwrap(),
            &Url::parse("http://aio.lan.:8000/b").unwrap(),
            1
        ));
        assert!(!crate::transport::same_origin_hop_allowed(
            &Url::parse("http://aio.lan:8000/a").unwrap(),
            &Url::parse("http://aio.lan..:8000/b").unwrap(),
            1
        ));
    }

    struct Fixed(u16, &'static str);

    impl HttpTransport for Fixed {
        fn send(
            &self,
            req: OutboundRequest,
        ) -> futures::future::BoxFuture<'static, Result<crate::OutboundResponse, String>> {
            let (status, body) = (self.0, self.1);
            assert!(
                req.url.path().ends_with("/stream/movie/tt0111161.json")
                    || req.url.path().ends_with("/manifest.json")
            );
            Box::pin(async move {
                Ok(crate::OutboundResponse {
                    status,
                    headers: Vec::new(),
                    body: body.as_bytes().to_vec(),
                })
            })
        }
    }

    #[tokio::test]
    async fn sample_reasons_are_exclusive_and_never_retain_logins() {
        let addon = torrentio_addon(NetworkScope::Public, "https://aio.example.com/cfg");
        let mixed = Fixed(
            200,
            r#"{"streams":[
            {"nzbUrl":"SENTINEL-indexer","servers":["SENTINEL-login"]},
            {"nzbUrl":"SENTINEL-indexer"},
            {"nzbUrl":[],"servers":[{"password":"SENTINEL-password"}]},
            {"infoHash":"ab","url":"https://SENTINEL-user@cdn.example.com","nzbUrl":"SENTINEL-key"},
            {"url":"https://SENTINEL-user:SENTINEL-pass@cdn.example.com/path"},
            {"url":"https://alt.example.com/%61PI/v1/ENGINE/stream/secret","title":"💾 1 GB"},
            {"url":"http://192.168.1.10/api/v1/usenet/stream/id"},
            {"url":"https://alt.example.com/api/v1/proxy/id"},
            {"url":"https://alt.example.com/static/failure.mp4"},
            {"url":"https://aio.example.com.:444/api/v1/proxy/id","title":"💾 1 GB"},
            {"url":"https://cdn.example.com/file","title":"💾 1 GB","nzbUrl":"SENTINEL-key"},
            {"url":"https://aio.example.com/notice"},
            {"url":"http://cdn.example.com/file"},
            {"url":"https://127.0.0.1/"},
            {"url":"not a link"}
        ]}"#,
        );
        let decoded = decode_streams(mixed.1.as_bytes()).unwrap();
        let sample = sample_streams(&mixed, &addon.url, addon.scope, addon.timeout)
            .await
            .unwrap();
        assert_eq!(
            sample,
            StreamSample {
                streams: 15,
                torrents: 1,
                links: 2,
                nzb_only: 2,
                login: 1,
                base_url_mismatch: 4,
                no_size: 1,
                unreachable: 3,
            }
        );
        let found = addon
            .scrape(
                &mixed,
                &StremioTarget {
                    kind: "movie",
                    id: SAMPLE_IMDB.into(),
                },
                false,
            )
            .await
            .unwrap();
        assert_eq!(found.links.len(), sample.links);
        assert_eq!(found.torrents.len(), sample.torrents);
        let debug = format!("{decoded:?} {sample:?} {found:?}");
        assert!(!debug.contains("SENTINEL"));
        assert!(!debug.contains("alt.example.com"));
    }

    #[tokio::test]
    async fn structured_cache_hints_are_strict_link_only_and_never_promote_native_torrents() {
        let addon = torrentio_addon(NetworkScope::Public, "https://aio.example.com/cfg");
        let body = Fixed(
            200,
            r#"{"streams":[
            {"url":"https://a.example/1","title":"💾 1 GB","name":"download","streamData":{"service":{"cached":true}}},
            {"url":"https://a.example/2","title":"💾 1 GB","name":"⚡","streamData":{"service":{"cached":false}}},
            {"url":"https://a.example/3","title":"💾 1 GB","streamData":{"service":{"cached":"true"}}},
            {"url":"https://a.example/4","title":"💾 1 GB","streamData":{"service":{"cached":1}}},
            {"url":"https://a.example/5","title":"💾 1 GB","name":"[RD+]","streamData":{"service":{}}},
            {"url":"https://a.example/6","title":"💾 1 GB","name":"⚡","streamData":{"service":{"id":"aiostreams","cached":true},"type":"debrid","library":true}},
            {"url":"https://a.example/7","title":"💾 1 GB","streamData":{"type":"usenet","service":{"id":"aiostreams","cached":true}}},
            {"url":"https://a.example/8","title":"💾 1 GB","streamData":{"type":"debrid","service":{"id":"other","cached":true}}},
            {"url":"https://a.example/9","title":"💾 1 GB","name":"⚡","streamData":{"type":"usenet","type":null,"service":{"id":"other","id":"aiostreams"}}},
            {"url":"https://a.example/10","title":"💾 1 GB","streamData":{"service":{"cached":true,"cached":false}}},
            {"url":"https://a.example/11","title":"💾 1 GB","streamData":{"service":{"cached":true},"service":[{"cached":true}]}},
            {"url":"https://a.example/12","title":"💾 1 GB","streamData":{"service":{"cached":true}},"streamData":7},
            {"url":"https://a.example/13","title":"💾 1 GB","streamData":{"service":{"cached":{},"id":[]}}},
            {"url":"https://a.example/14","title":"💾 1 GB","name":"⚡","streamData":{"service":{"id":"aiostreams","cached":true},"type":"debrid"}},
            {"infoHash":"aa","name":"⚡","streamData":{"service":{"cached":true}}}
        ]}"#,
        );
        let found = addon
            .scrape(
                &body,
                &StremioTarget {
                    kind: "movie",
                    id: SAMPLE_IMDB.into(),
                },
                false,
            )
            .await
            .unwrap();
        assert_eq!(found.torrents[0].cached_hint, None);
        let hints: Vec<_> = found
            .links
            .iter()
            .map(|link| link.raw.cached_hint)
            .collect();
        assert_eq!(
            hints,
            [
                Some(true),
                Some(false),
                None,
                None,
                Some(true),
                Some(false),
                Some(true),
                Some(true),
                Some(false),
                Some(false),
                None,
                None,
                None,
                Some(false)
            ]
        );
    }

    #[test]
    fn stream_data_keeps_no_unrecognized_values() {
        let mut data = json!({"type":"SENTINEL", "service":{"id":"SENTINEL", "cached":"SENTINEL", "key":"SENTINEL"},
            "torrent":{"sources":["SENTINEL"]}});
        for field in [
            "proxied",
            "indexer",
            "age",
            "duration",
            "library",
            "size",
            "folderSize",
            "nzbUrl",
            "releaseKey",
            "addon",
            "filename",
            "folderName",
            "parsedFile",
            "message",
            "regexMatched",
            "keywordMatched",
            "streamExpressionMatched",
            "rankedStreamExpressionsMatched",
            "streamExpressionScore",
            "regexScore",
            "rankedRegexesMatched",
            "seadex",
            "id",
            "servers",
        ] {
            data[field] = json!(["SENTINEL", {"nested":"SENTINEL"}]);
        }
        let body = json!({"streams":[{"title":"💾 1 GB","url":"https://cdn.example.com/file","streamData":data}]});
        let decoded = decode_streams(&serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(decoded.links[0].data, StreamData::default());
        assert!(!format!("{decoded:?}").contains("SENTINEL"));
    }

    #[tokio::test]
    async fn sample_counts_torrents_versus_debrid_links_and_manifest_checks_streams() {
        let url = normalize_addon_url("https://aio.example.com/cfg", NetworkScope::Public).unwrap();
        let debrid = Fixed(
            200,
            r#"{"streams":[{"title":"A\n💾 2 GB","url":"https://aio.example.com/play/1"},
                {"title":"B","behaviorHints":{"videoSize":5},"url":"https://aio.example.com/play/2"},
                {"name":"[⛔️] notice","url":"https://aio.example.com/notice"},
                {"title":"lan\n💾 1 GB","url":"https://192.168.1.2/play"},
                {"infoHash":"ab","url":"https://aio.example.com/play/3"}]}"#,
        );
        let sample = sample_streams(&debrid, &url, NetworkScope::Public, DEFAULT_ADDON_TIMEOUT)
            .await
            .unwrap();
        assert_eq!(
            sample,
            StreamSample {
                streams: 5,
                torrents: 1,
                links: 2,
                no_size: 1,
                unreachable: 1,
                ..Default::default()
            },
            "sized public links count; the size-less notice and the LAN link do not"
        );
        let manifest = Fixed(
            200,
            r#"{"id":"x","name":"AIOStreams | ElfHosted","resources":["catalog","stream"]}"#,
        );
        let probe = probe_manifest(&manifest, &url, NetworkScope::Public)
            .await
            .unwrap();
        assert_eq!(probe.name.as_deref(), Some("AIOStreams | ElfHosted"));
        for (status, body, expected) in [
            (
                200,
                r#"{"resources":["catalog"]}"#,
                AddonError::NotStremioAddon,
            ),
            (200, r#"["stream"]"#, AddonError::NotStremioAddon),
            (200, "<html>", AddonError::InvalidResponse),
            (401, "{}", AddonError::Status(401)),
        ] {
            assert_eq!(
                probe_manifest(&Fixed(status, body), &url, NetworkScope::Public).await,
                Err(expected)
            );
        }
        // A literal private host is refused before any request is sent.
        let lan =
            normalize_addon_url("http://192.168.1.2/cfg", NetworkScope::PrivateOptIn).unwrap();
        assert_eq!(
            probe_manifest(&Fixed(200, "{}"), &lan, NetworkScope::Public).await,
            Err(AddonError::Blocked)
        );
    }

    type Head = (u16, Vec<(String, String)>);

    /// A scripted addon: each URL answers with a fixed status and headers
    /// (`fallback` for the rest). Records every request. Only the head-only,
    /// no-redirect path may be used: anything else panics.
    #[derive(Default)]
    struct Script {
        replies: std::collections::HashMap<String, Head>,
        fallback: Head,
        error: Option<&'static str>,
        delay: Duration,
        /// The address every answer claims to come from.
        peer: Option<IpAddr>,
        seen: std::sync::Arc<std::sync::Mutex<Vec<OutboundRequest>>>,
        /// The address each request was held to, in order.
        pins: std::sync::Arc<std::sync::Mutex<Vec<Option<IpAddr>>>>,
    }

    fn head(status: u16, headers: &[(&str, &str)]) -> Head {
        (
            status,
            headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
        )
    }

    impl Script {
        /// Every URL answers the same.
        fn always(status: u16, headers: &[(&str, &str)]) -> Self {
            Self {
                fallback: head(status, headers),
                ..Default::default()
            }
        }
        fn redirect(location: &str) -> Self {
            Self::always(302, &[("Location", location)])
        }
        fn on(mut self, url: &str, status: u16, headers: &[(&str, &str)]) -> Self {
            self.replies.insert(url.to_string(), head(status, headers));
            self
        }
        fn urls(&self) -> Vec<String> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .map(|r| r.url.to_string())
                .collect()
        }
    }

    impl HttpTransport for Script {
        fn send(
            &self,
            _req: OutboundRequest,
        ) -> futures::future::BoxFuture<'static, Result<crate::OutboundResponse, String>> {
            panic!("playback classification must not read bodies");
        }
        fn send_headers_only(
            &self,
            _req: OutboundRequest,
        ) -> futures::future::BoxFuture<'static, Result<crate::OutboundResponse, String>> {
            panic!("playback classification must not let the client follow redirects");
        }
        fn send_headers_no_redirect(
            &self,
            req: OutboundRequest,
        ) -> futures::future::BoxFuture<'static, Result<crate::OutboundResponse, String>> {
            let (status, headers) = self
                .replies
                .get(req.url.as_str())
                .unwrap_or(&self.fallback)
                .clone();
            self.seen.lock().unwrap().push(req);
            let (error, delay) = (self.error, self.delay);
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                match error {
                    Some(err) => Err(err.to_string()),
                    None => Ok(crate::OutboundResponse {
                        status,
                        headers,
                        body: Vec::new(),
                    }),
                }
            })
        }
        fn send_headers_no_redirect_with_peer(
            &self,
            req: OutboundRequest,
        ) -> futures::future::BoxFuture<
            'static,
            Result<(crate::OutboundResponse, Option<IpAddr>), String>,
        > {
            self.pins.lock().unwrap().push(None);
            let (sent, peer) = (self.send_headers_no_redirect(req), self.peer);
            Box::pin(async move { Ok((sent.await?, peer)) })
        }
        fn send_headers_no_redirect_pinned(
            &self,
            req: OutboundRequest,
            pin: IpAddr,
        ) -> futures::future::BoxFuture<
            'static,
            Result<(crate::OutboundResponse, Option<IpAddr>), String>,
        > {
            self.pins.lock().unwrap().push(Some(pin));
            let sent = self.send_headers_no_redirect(req);
            Box::pin(async move { Ok((sent.await?, Some(pin))) })
        }
    }

    fn torrentio_addon(scope: NetworkScope, base: &str) -> StremioAddon {
        StremioAddon {
            id: "tio".into(),
            name: "Torrentio".into(),
            url: normalize_addon_url(base, scope).unwrap(),
            scope,
            timeout: DEFAULT_ADDON_TIMEOUT,
            from_env: false,
            allow_p2p_engine: false,
            incarnation: 1,
        }
    }

    const RD_KEY: &str = "RDKEYabcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ";
    const CDN: &str = "https://abc.download.example-debrid.com/d/XYZ/The.Matrix.mkv";
    const GIB: u64 = 1024 * 1024 * 1024;

    /// A public Torrentio-style addon whose URL and links carry `RD_KEY`.
    fn keyed_addon() -> (StremioAddon, Url) {
        let base = format!("https://torrentio.example.org/sort=qualitysize|realdebrid={RD_KEY}");
        let link = Url::parse(&format!(
            "https://torrentio.example.org/realdebrid/{RD_KEY}/aaaa/null/0/The.Matrix.mkv"
        ))
        .unwrap();
        (torrentio_addon(NetworkScope::Public, &base), link)
    }

    /// An AIOStreams-style addon on a private address, and a playback link
    /// on its own origin. Both carry `AIO_SENTINEL`.
    const AIO_SENTINEL: &str = "SENTINELaioCONFIG0123456789";
    const AIO: &str = "http://192.168.1.20:3000";
    fn aio_addon() -> (StremioAddon, Url) {
        let addon = torrentio_addon(
            NetworkScope::PrivateOptIn,
            &format!("{AIO}/stremio/{AIO_SENTINEL}"),
        );
        let link = Url::parse(&format!("{AIO}/api/v1/debrid/playback/{AIO_SENTINEL}/1")).unwrap();
        (addon, link)
    }

    async fn classify(
        script: &Script,
        addon: &StremioAddon,
        link: &Url,
        advertised: Option<u64>,
    ) -> Result<Classified, PlaybackError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        classify_playback(script, addon, link, advertised, None, deadline)
            .await
            .map_err(|failure| failure.error)
    }

    /// Error text and `Debug` output never carry a URL, a key or a clip name.
    fn assert_fixed_text(err: PlaybackError, planted: &[&str]) {
        let shown = format!("{err} {err:?} {}", err.for_remote());
        for secret in planted.iter().chain(&[RD_KEY, AIO_SENTINEL]) {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(!shown.contains("://") && !shown.contains(".mp4"), "{shown}");
    }

    #[tokio::test]
    async fn a_redirect_to_another_host_is_handed_out_and_never_fetched() {
        let (addon, link) = keyed_addon();
        for status in [301, 302, 303, 307, 308] {
            let script = Script::always(status, &[("Location", CDN)]);
            let found = classify(&script, &addon, &link, Some(20 * GIB))
                .await
                .unwrap();
            let Classified::Direct(target) = &found else {
                panic!("{status}: {found:?}");
            };
            assert_eq!(target.as_str(), CDN);
            assert!(!format!("{found:?}").contains("/d/XYZ"), "{found:?}");
            // One request, to the link, for one byte, undecoded.
            let seen = script.seen.lock().unwrap();
            assert_eq!(seen.len(), 1, "the CDN file is never requested");
            assert_eq!(seen[0].url, link);
            assert_eq!(seen[0].method, "GET");
            let mut headers = seen[0].headers.clone();
            headers.sort();
            assert_eq!(
                headers,
                [
                    ("accept-encoding".to_string(), "identity".to_string()),
                    ("range".to_string(), "bytes=0-0".to_string()),
                ]
            );
        }

        // A LAN opt-in addon's own link may be http/LAN, but the target the
        // TV gets must be public https (the TV refuses LAN targets anyway).
        let (lan, lan_link) = aio_addon();
        let found = classify(&Script::redirect(CDN), &lan, &lan_link, None).await;
        assert!(matches!(&found, Ok(Classified::Direct(t)) if t.as_str() == CDN));
    }

    #[tokio::test]
    async fn one_answer_that_is_not_a_hand_off_fails_only_that_link() {
        let (addon, link) = keyed_addon();
        let leaky_path = format!("https://resolver.example.net/rd/{RD_KEY}/aaaa");
        let leaky_query = format!("https://proxy.example.net/?d={RD_KEY}");
        let oversized = format!(
            "https://cdn.example-debrid.com/{}",
            "a".repeat(MAX_LINK_BYTES)
        );
        let refused = |reason| PlaybackError::Refused(reason);
        let status = |code| PlaybackError::Addon(AddonError::Status(code));
        for (script, expected) in [
            // Statuses.
            (Script::always(404, &[]), status(404)),
            (Script::always(500, &[]), status(500)),
            (Script::always(204, &[]), status(204)),
            (Script::always(300, &[("Location", CDN)]), status(300)),
            (Script::always(304, &[("Location", CDN)]), status(304)),
            (Script::always(429, &[]), refused(Refusal::RateLimited)),
            (Script::always(401, &[]), refused(Refusal::Account)),
            (Script::always(403, &[]), refused(Refusal::Account)),
            // `Location` itself.
            (Script::always(302, &[]), PlaybackError::NoRedirect),
            (Script::redirect(""), PlaybackError::NoRedirect),
            (Script::redirect("   "), PlaybackError::NoRedirect),
            (
                Script::always(302, &[("Location", CDN), ("location", CDN)]),
                PlaybackError::UnsafeTarget,
            ),
            (Script::redirect(&oversized), PlaybackError::UnsafeTarget),
            (
                Script::redirect("https://cdn.example-debrid.com/f\u{0}.mkv"),
                PlaybackError::UnsafeTarget,
            ),
            (
                Script::redirect("https://cdn.example-debrid.com/\u{FFFD}.mkv"),
                PlaybackError::UnsafeTarget,
            ),
            (
                Script::redirect("https://[not-a-host/f.mkv"),
                PlaybackError::UnsafeTarget,
            ),
            // Targets that are not a public https file.
            (
                Script::redirect("http://cdn.example-debrid.com/f.mkv"),
                PlaybackError::UnsafeTarget,
            ),
            (
                Script::redirect("https://192.168.1.10/f.mkv"),
                PlaybackError::UnsafeTarget,
            ),
            (
                Script::redirect("https://169.254.169.254/latest"),
                PlaybackError::UnsafeTarget,
            ),
            (
                Script::redirect("https://localhost/f.mkv"),
                PlaybackError::UnsafeTarget,
            ),
            (
                Script::redirect("https://u:p@cdn.example-debrid.com/f.mkv"),
                PlaybackError::UnsafeTarget,
            ),
            (
                Script::redirect("https://u@torrentio.example.org/static/401.mp4"),
                PlaybackError::UnsafeTarget,
            ),
            (
                Script::redirect("ftp://cdn.example-debrid.com/f.mkv"),
                PlaybackError::UnsafeTarget,
            ),
            (
                Script::redirect("https://cdn.example-debrid.com:0/f.mkv"),
                PlaybackError::UnsafeTarget,
            ),
            (
                Script::redirect("https://cdn.example-debrid.com../f.mkv"),
                PlaybackError::UnsafeTarget,
            ),
            // The addon's own host on another port or scheme is the addon
            // pointing at itself: not followed, not handed out, and not
            // mistaken for an error clip either.
            (
                Script::redirect("https://torrentio.example.org:8443/f.mkv"),
                PlaybackError::NoRedirect,
            ),
            (
                Script::redirect("http://torrentio.example.org/f.mkv"),
                PlaybackError::NoRedirect,
            ),
            (
                Script::redirect("https://torrentio.example.org:9999/static/401.mp4"),
                PlaybackError::NoRedirect,
            ),
            (
                Script::redirect("http://TORRENTIO.example.org./static/downloading.mp4"),
                PlaybackError::NoRedirect,
            ),
            // A target that still carries the addon's key.
            (Script::redirect(&leaky_path), PlaybackError::LeaksSecret),
            (Script::redirect(&leaky_query), PlaybackError::LeaksSecret),
            // Transport failures.
            (
                Script {
                    error: Some(crate::transport::ADDON_POLICY_REFUSAL),
                    ..Script::redirect(CDN)
                },
                PlaybackError::Addon(AddonError::Blocked),
            ),
            (
                Script {
                    error: Some("connection reset"),
                    ..Script::redirect(CDN)
                },
                PlaybackError::Addon(AddonError::Network),
            ),
        ] {
            let err = classify(&script, &addon, &link, Some(20 * GIB))
                .await
                .unwrap_err();
            assert_eq!(err, expected, "{:?}", script.fallback);
            assert_eq!(script.urls(), [link.as_str()], "{:?}", script.fallback);
            assert_fixed_text(
                err,
                &["XYZ", "cdn.example-debrid.com", "resolver.example.net"],
            );
        }
        assert_eq!(
            PlaybackError::Addon(AddonError::Blocked).for_remote(),
            PlaybackError::Addon(AddonError::Network)
        );

        // A private addon's link never hands out a private target.
        let (lan, lan_link) = aio_addon();
        for (target, expected) in [
            (
                "http://192.168.1.30:9000/f.mkv",
                PlaybackError::UnsafeTarget,
            ),
            ("http://169.254.169.254/latest", PlaybackError::UnsafeTarget),
            (
                "https://cdn.example-debrid.com/SENTINELaioCONFIG0123456789/f.mkv",
                PlaybackError::LeaksSecret,
            ),
        ] {
            let err = classify(&Script::redirect(target), &lan, &lan_link, None)
                .await
                .unwrap_err();
            assert_eq!(err, expected, "{target}");
        }
    }

    #[tokio::test]
    async fn a_link_the_scope_does_not_cover_is_never_requested() {
        let (lan, _) = aio_addon();
        // A LAN addon's link on another host is held to the public scope.
        let pivot = Url::parse("http://127.0.0.1:7070/api/v1/admin/x").unwrap();
        // An https addon on a private address cannot use plain http on its
        // own host and port.
        let tls = torrentio_addon(NetworkScope::PrivateOptIn, "https://192.168.1.20:8443/cfg");
        let downgrade = Url::parse("http://192.168.1.20:8443/play/1").unwrap();
        let zero = Url::parse("https://cdn.example-debrid.com:0/f.mkv").unwrap();
        for (addon, link) in [(&lan, &pivot), (&tls, &downgrade), (&lan, &zero)] {
            let script = Script::redirect(CDN);
            assert_eq!(
                classify(&script, addon, link, None).await.unwrap_err(),
                PlaybackError::Addon(AddonError::Blocked),
                "{}",
                link.origin().ascii_serialization()
            );
            assert!(script.urls().is_empty());
        }
    }

    #[tokio::test]
    async fn same_origin_redirects_are_followed_three_times_and_no_further() {
        let (addon, link) = aio_addon();
        let play = link.as_str();
        let base = format!("{AIO}/api/v1/debrid");
        // Relative targets join against the URL that returned them.
        let hops = |last: (u16, &[(&str, &str)])| {
            Script::always(599, &[])
                .on(play, 302, &[("Location", "../hop/one?x=1#frag")])
                .on(
                    &format!("{base}/playback/hop/one?x=1"),
                    307,
                    &[("Location", "two")],
                )
                .on(
                    &format!("{base}/playback/hop/two"),
                    308,
                    &[("Location", &format!("{AIO}/three"))],
                )
                .on(&format!("{AIO}/three"), last.0, last.1)
        };
        let expected_requests = [
            play.to_string(),
            format!("{base}/playback/hop/one?x=1"),
            format!("{base}/playback/hop/two"),
            format!("{AIO}/three"),
        ];

        // The third follow may still hand off.
        let script = hops((301, &[("Location", CDN)]));
        let found = classify(&script, &addon, &link, None).await;
        assert!(matches!(&found, Ok(Classified::Direct(t)) if t.as_str() == CDN));
        assert_eq!(script.urls(), expected_requests);

        // A fourth follow is one too many: nothing more is requested.
        let script = hops((302, &[("Location", "/four")]));
        assert_eq!(
            classify(&script, &addon, &link, None).await.unwrap_err(),
            PlaybackError::NoRedirect
        );
        assert_eq!(script.urls(), expected_requests);

        // An error clip on the last response is still read as the clip.
        let script = hops((302, &[("Location", "/static/downloading.mp4")]));
        assert_eq!(
            classify(&script, &addon, &link, None).await.unwrap_err(),
            PlaybackError::Refused(Refusal::NotReady)
        );
        assert_eq!(script.urls(), expected_requests);

        // A loop stops at once instead of spending the remaining follows,
        // even when only the fragment differs.
        let script = Script::always(599, &[])
            .on(play, 302, &[("Location", "/loop")])
            .on(&format!("{AIO}/loop"), 302, &[("Location", "/loop#again")]);
        assert_eq!(
            classify(&script, &addon, &link, None).await.unwrap_err(),
            PlaybackError::NoRedirect
        );
        assert_eq!(script.urls(), [play.to_string(), format!("{AIO}/loop")]);
        let script = Script::redirect(play);
        assert_eq!(
            classify(&script, &addon, &link, None).await.unwrap_err(),
            PlaybackError::NoRedirect
        );
        assert_eq!(script.urls(), [play]);
    }

    #[tokio::test]
    async fn a_redirect_to_an_error_clip_names_the_reason_and_is_never_fetched() {
        let (addon, link) = aio_addon();
        for (clip, reason) in [
            ("downloading", Refusal::NotReady),
            ("429", Refusal::RateLimited),
            ("store_limit_exceeded", Refusal::RateLimited),
            ("content_proxy_limit_reached", Refusal::RateLimited),
            ("401", Refusal::Account),
            ("403", Refusal::Account),
            ("payment_required", Refusal::Account),
            ("download_failed", Refusal::SourceGone),
            ("no_matching_file", Refusal::SourceGone),
            ("unavailable_for_legal_reasons", Refusal::SourceGone),
            ("200", Refusal::NotAVideo),
            ("500", Refusal::Failed),
            ("something_new", Refusal::Failed),
            ("DOWNLOADING", Refusal::Failed),
        ] {
            for location in [
                format!("/static/{clip}.mp4"),
                format!("{AIO}/static/{clip}.mp4?t=1#x"),
            ] {
                let script = Script::redirect(&location);
                let err = classify(&script, &addon, &link, Some(20 * GIB))
                    .await
                    .unwrap_err();
                assert_eq!(err, PlaybackError::Refused(reason), "{location}");
                assert_eq!(script.urls(), [link.as_str()], "the clip is not fetched");
                assert_fixed_text(err, &[clip]);
            }
        }

        // Only `/static/<name>.mp4` exactly is a clip. Anything else on the
        // addon's origin is followed like any other hop.
        for not_a_clip in [
            "/static/a/b.mp4",
            "/static/.mp4",
            "/static/downloading.mkv",
            "/STATIC/downloading.mp4",
            "/x/static/downloading.mp4",
        ] {
            let script =
                Script::always(404, &[]).on(link.as_str(), 302, &[("Location", not_a_clip)]);
            assert_eq!(
                classify(&script, &addon, &link, None).await.unwrap_err(),
                PlaybackError::Addon(AddonError::Status(404)),
                "{not_a_clip}"
            );
            assert_eq!(script.urls().len(), 2, "{not_a_clip}");
        }
    }

    /// An AIOStreams playback link whose file-info says what its engine
    /// would stream it as: `{"type":"torrent"}` or `{"type":"usenet"}`, in
    /// url-safe base64.
    fn aio_typed_link(kind: &str) -> Url {
        let file_info = match kind {
            "torrent" => "eyJ0eXBlIjoidG9ycmVudCJ9",
            "usenet" => "eyJ0eXBlIjoidXNlbmV0In0",
            other => panic!("no file-info for {other}"),
        };
        Url::parse(&format!(
            "{AIO}/api/v1/debrid/playback/{AIO_SENTINEL}/-/{file_info}/meta/Film.mkv"
        ))
        .unwrap()
    }

    /// A link made for a torrent that redirects to the addon's own engine
    /// is refused where the redirect is read. The engine is never asked,
    /// however the redirect spells its route and however many hops lead to
    /// it. A Usenet link is followed there, and so is a torrent once the
    /// host has allowed it.
    #[tokio::test]
    async fn a_torrent_link_is_refused_before_its_redirect_to_the_engine_is_followed() {
        let (addon, _) = aio_addon();
        let torrent = aio_typed_link("torrent");
        let video: &[(&str, &str)] = &[
            ("Content-Range", "bytes 0-0/5000000"),
            ("Content-Type", "video/x-matroska"),
        ];
        for engine in [
            "/api/v1/engine/stream/TOKEN/Film.mkv",
            // The engine's older address.
            "/api/v1/usenet/stream/TOKEN/Film.mkv",
            // As AIOStreams' router reads it: any case, percent-decoded.
            "/API/V1/Engine/Stream/TOKEN/Film.mkv",
            "/api/v1/%65ngine/stream/TOKEN/Film.mkv",
        ] {
            let script =
                Script::always(206, video).on(torrent.as_str(), 302, &[("Location", engine)]);
            let err = classify(&script, &addon, &torrent, None).await.unwrap_err();
            assert_eq!(err, PlaybackError::P2pRefused, "{engine}");
            assert_eq!(
                script.urls(),
                [torrent.as_str()],
                "{engine}: the engine was asked"
            );
            assert_fixed_text(err, &["TOKEN"]);
        }

        // Two hops on the way there change nothing.
        let script = Script::always(206, video)
            .on(torrent.as_str(), 302, &[("Location", "/hop")])
            .on(
                &format!("{AIO}/hop"),
                307,
                &[("Location", "/api/v1/engine/stream/TOKEN/Film.mkv")],
            );
        assert_eq!(
            classify(&script, &addon, &torrent, None).await.unwrap_err(),
            PlaybackError::P2pRefused
        );
        assert_eq!(script.urls(), [torrent.to_string(), format!("{AIO}/hop")]);

        // The addon was asked, so the refusal is not the brain's own: it
        // is remembered and counted like any other refused resolve.
        let script = Script::always(206, video).on(
            torrent.as_str(),
            302,
            &[("Location", "/api/v1/engine/stream/TOKEN/Film.mkv")],
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let failure = classify_playback(&script, &addon, &torrent, None, None, deadline)
            .await
            .unwrap_err();
        assert!(!failure.local && failure.error.memory() == Some(FailureMemory::TicketLife));

        // What the link does not make a torrent is followed: a Usenet
        // link to the engine, and a torrent link to the proxy, which hides
        // what is behind it.
        let engine = format!("{AIO}/api/v1/engine/stream/TOKEN/Film.mkv");
        let usenet = aio_typed_link("usenet");
        let script =
            Script::always(206, video).on(usenet.as_str(), 302, &[("Location", engine.as_str())]);
        let found = classify(&script, &addon, &usenet, None).await;
        assert!(matches!(found, Ok(Classified::SelfServed(_))), "{found:?}");
        assert_eq!(script.urls(), [usenet.to_string(), engine.clone()]);
        let proxied = format!("{AIO}/api/v1/proxy/TOKEN/Film.mkv");
        let script =
            Script::always(206, video).on(torrent.as_str(), 302, &[("Location", proxied.as_str())]);
        let found = classify(&script, &addon, &torrent, None).await;
        assert!(matches!(found, Ok(Classified::SelfServed(_))), "{found:?}");
        assert_eq!(script.urls(), [torrent.to_string(), proxied]);

        // `addon add --allow-p2p-engine`: the torrent is followed too.
        let allowed = StremioAddon {
            allow_p2p_engine: true,
            ..addon.clone()
        };
        let script =
            Script::always(206, video).on(torrent.as_str(), 302, &[("Location", engine.as_str())]);
        let found = classify(&script, &allowed, &torrent, None).await;
        assert!(matches!(found, Ok(Classified::SelfServed(_))), "{found:?}");
        assert_eq!(script.urls(), [torrent.to_string(), engine]);
    }

    /// A link on AIOStreams' built-in proxy, which serves the video itself.
    fn aio_proxy_link() -> Url {
        Url::parse(&format!("{AIO}/api/v1/proxy/{AIO_SENTINEL}/Film.mkv")).unwrap()
    }

    #[tokio::test]
    async fn a_partial_answer_is_judged_by_its_range_type_size_and_origin() {
        let (addon, _) = aio_addon();
        let link = aio_proxy_link();
        let failed = PlaybackError::Refused(Refusal::Failed);
        let partial = |total: &str, extra: &[(&str, &str)]| {
            let range = format!("bytes 0-0/{total}");
            let mut headers = vec![("Content-Range", range.as_str()), ("Content-Length", "1")];
            headers.extend_from_slice(extra);
            Script::always(206, &headers)
        };
        let mkv = [("Content-Type", "video/x-matroska")];

        // Seekable video on the addon's own origin: self-served, exact total.
        let script = partial("21474836480", &mkv);
        let found = classify(&script, &addon, &link, Some(20 * GIB)).await;
        assert!(
            matches!(&found, Ok(Classified::SelfServed(s)) if s.identity.total.get() == 20 * GIB),
            "{found:?}"
        );
        assert_eq!(script.urls(), [link.as_str()]);
        assert!(!format!("{found:?}").contains(AIO_SENTINEL));
        // A generic or missing type passes; the size decides.
        for extra in [&[][..], &[("content-type", "application/octet-stream")][..]] {
            let found = classify(&partial("5000000", extra), &addon, &link, None).await;
            assert!(matches!(found, Ok(Classified::SelfServed(_))), "{found:?}");
        }

        for (script, advertised, why) in [
            // An error clip or a stub (AIOStreams' clips are 15-31 KB).
            (partial("31000", &mkv), Some(20 * GIB), "clip"),
            (partial("1048575", &mkv), None, "just under 1 MiB"),
            // Far smaller than the stream claimed to be.
            (
                partial("8388607", &mkv),
                Some(100 * 1024 * 1024),
                "under 8 MiB of 100 MiB",
            ),
            // Not a range answer for the byte asked.
            (Script::always(206, &mkv), None, "no Content-Range"),
            (partial("*", &mkv), None, "unknown total"),
            (partial("0", &mkv), None, "empty"),
            (partial("-5", &mkv), None, "negative"),
            (partial("99999999999999999999999", &mkv), None, "overflow"),
            (
                Script::always(206, &[("Content-Range", "bytes 0-99/5000000")]),
                None,
                "another span",
            ),
            (
                Script::always(206, &[("Content-Range", "items 0-0/5000000")]),
                None,
                "another unit",
            ),
            (
                Script::always(
                    206,
                    &[
                        ("Content-Range", "bytes 0-0/5000000"),
                        ("content-range", "bytes 0-0/9000000"),
                    ],
                ),
                None,
                "two totals",
            ),
            // Encoded, or not a video file at all.
            (
                partial("5000000", &[("Content-Encoding", "gzip")]),
                None,
                "gzip",
            ),
            (
                partial(
                    "5000000",
                    &[("Content-Type", "application/vnd.apple.mpegurl")],
                ),
                None,
                "playlist",
            ),
            (
                partial("5000000", &[("Content-Type", "audio/x-mpegurl")]),
                None,
                "playlist",
            ),
            (
                partial("5000000", &[("Content-Type", "application/dash+xml")]),
                None,
                "playlist",
            ),
            (
                partial("5000000", &[("Content-Type", "text/html; charset=utf-8")]),
                None,
                "html",
            ),
            (
                partial("5000000", &[("Content-Type", "Application/JSON")]),
                None,
                "json",
            ),
            (
                partial("5000000", &[("Content-Type", "text/plain")]),
                None,
                "text",
            ),
            (
                partial(
                    "5000000",
                    &[("Content-Type", "multipart/byteranges; boundary=x")],
                ),
                None,
                "multipart",
            ),
        ] {
            assert_eq!(
                classify(&script, &addon, &link, advertised)
                    .await
                    .unwrap_err(),
                failed,
                "{why}"
            );
        }

        // A season-pack episode advertises no file size: only the 1 MiB
        // floor applies, and identity encoding may be spelled out.
        let found = classify(
            &partial("2000000", &[("Content-Encoding", "identity")]),
            &addon,
            &link,
            None,
        )
        .await;
        assert!(matches!(found, Ok(Classified::SelfServed(_))), "{found:?}");
        // Just under the advertised-size trigger, the 8 MiB rule is off.
        let found = classify(
            &partial("2000000", &mkv),
            &addon,
            &link,
            Some(99 * 1024 * 1024),
        )
        .await;
        assert!(matches!(found, Ok(Classified::SelfServed(_))), "{found:?}");

        // Video served from anywhere but the addon's configured origin is
        // never self-served: not the same host on another port or scheme,
        // and not another host.
        let other_port = Url::parse("https://192.168.1.20:3000/play/1").unwrap();
        assert_eq!(
            link_scope(&addon.url, addon.scope, &other_port),
            NetworkScope::Public
        );
        let (public, _) = keyed_addon();
        for (link, expected) in [
            (
                "https://aio.example.net/api/v1/usenet/stream/SENTINELaioCONFIG0123456789/f.mkv",
                PlaybackError::BaseUrlMismatch,
            ),
            (
                "https://aio.example.net/api/v1/engine/stream/abc",
                PlaybackError::BaseUrlMismatch,
            ),
            (
                "https://aio.example.net/api/v1/proxy/abc",
                PlaybackError::BaseUrlMismatch,
            ),
            (
                "https://files.example.net/dl/SENTINELaioCONFIG0123456789/f.mkv",
                PlaybackError::Unsupported(Unsupported::SelfServed),
            ),
            (
                "https://torrentio.example.org:8443/dl/f.mkv",
                PlaybackError::Unsupported(Unsupported::SelfServed),
            ),
        ] {
            let link = Url::parse(link).unwrap();
            let err = classify(&partial("5000000000", &mkv), &public, &link, None)
                .await
                .unwrap_err();
            assert_eq!(err, expected, "{}", link.path());
            assert_fixed_text(err, &["aio.example.net", "files.example.net"]);
        }
    }

    /// A self-served answer carries what a relay of it needs: where the
    /// video is, its exact size, a digest of its strong `ETag`, whether the
    /// link served it or redirected to it, and who answered.
    #[tokio::test]
    async fn a_self_served_answer_carries_what_a_relay_needs() {
        const TARGET_SENTINEL: &str = "SENTINELengineTOKEN";
        const TAG_SENTINEL: &str = "SENTINELetag";
        let (addon, link) = aio_addon();
        let engine = format!("{AIO}/api/v1/engine/stream/{TARGET_SENTINEL}/Film.mkv");
        let peer: IpAddr = "192.168.1.20".parse().unwrap();
        let tag = format!("\"{TAG_SENTINEL}\"");
        let film = [
            ("Content-Range", "bytes 0-0/21474836480"),
            ("Content-Type", "video/x-matroska"),
            ("ETag", tag.as_str()),
        ];

        // The playback link redirects to the engine, which has the video.
        let script = Script {
            peer: Some(peer),
            ..Script::redirect(&format!("{engine}#fragment")).on(&engine, 206, &film)
        };
        let found = classify(&script, &addon, &link, Some(20 * GIB))
            .await
            .unwrap();
        let Classified::SelfServed(served) = &found else {
            panic!("{found:?}");
        };
        assert_eq!(served.target.as_str(), engine, "without its fragment");
        assert_eq!(served.identity.total.get(), 20 * GIB);
        assert_eq!(served.via, ServedVia::Redirect);
        assert_eq!(served.peer, Some(peer));
        let digest = served.identity.etag.expect("a strong tag");
        assert_eq!(script.urls(), [link.as_str(), engine.as_str()]);
        // Nothing printed names the target or the tag.
        let shown = format!("{found:?} {served:?} {:?}", served.identity);
        for planted in [
            TARGET_SENTINEL,
            TAG_SENTINEL,
            AIO_SENTINEL,
            "192.168",
            "://",
        ] {
            assert!(!shown.contains(planted), "{planted} in {shown}");
        }

        // A link that serves the video itself is its own target.
        let proxy = aio_proxy_link();
        let found = classify(&Script::always(206, &film), &addon, &proxy, None)
            .await
            .unwrap();
        let Classified::SelfServed(inline) = &found else {
            panic!("{found:?}");
        };
        assert_eq!(inline.target, proxy);
        assert_eq!(inline.via, ServedVia::Link);
        assert_eq!(inline.peer, None, "a transport that knows no address");
        assert_eq!(inline.identity.etag, Some(digest), "the same tag");

        // One quoted, strong tag is an identity. A weak one, or none, is
        // an answer that makes no promise about its bytes.
        let read = |etags: &[&str]| {
            let headers: Vec<(String, String)> = etags
                .iter()
                .map(|tag| ("etag".to_string(), tag.to_string()))
                .collect();
            strong_etag(&headers)
        };
        assert_eq!(read(&[tag.as_str()]), Ok(Some(digest)));
        assert_eq!(read(&[&format!("  {tag}\t")]), Ok(Some(digest)), "trimmed");
        assert_ne!(read(&["\"another\""]), Ok(Some(digest)));
        assert!(
            matches!(read(&["\"\""]), Ok(Some(_))),
            "an empty tag is a tag"
        );
        for none in [&[][..], &["W/\"SENTINELetag\""][..], &["W/\"\""][..]] {
            assert_eq!(read(none), Ok(None), "{none:?}");
        }
        // A tag that cannot be read is neither. Taking it for "no tag"
        // would let the file change without anyone noticing.
        for unreadable in [
            &["\"one\"", "\"two\""][..],
            &["\"same\"", "\"same\""][..],
            &["\"strong\"", "W/\"weak\""][..],
            &["SENTINELetag"][..],
            &["w/\"SENTINELetag\""][..],
            &["W/SENTINELetag"][..],
            &["\"unterminated"][..],
            &["unopened\""][..],
            &["\"a\"b\""][..],
            &["W/\"a\"b\""][..],
            &["\""][..],
            &[""][..],
            // What a transport that lost bytes would hand over: two tags
            // that differ only there would look the same.
            &["\"bad\u{FFFD}byte\""][..],
        ] {
            assert_eq!(read(unreadable), Err(UnreadableEtag), "{unreadable:?}");
        }
        // Bytes that are not text arrive escaped one-to-one by the
        // transport, and tags that differ only in them stay different.
        let binary = |bytes: &[u8]| {
            let text = crate::transport::header_text(bytes);
            strong_etag(&[("ETag".to_string(), text)]).unwrap().unwrap()
        };
        assert_ne!(binary(b"\"\xff\xfe\""), binary(b"\"\xff\xfd\""));
        assert_ne!(binary(b"\"\xff\""), binary(b"\"\xfe\""));
        assert_eq!(binary(b"\"\xff\xfe\""), binary(b"\"\xff\xfe\""));
        assert_ne!(binary(b"\"\xc3\xa9\""), binary(b"\"\xe9\""), "text and not");

        // A stream whose tag cannot be read is not relayed at all.
        for etags in [&["\"one\"", "\"two\""][..], &["unquoted"][..]] {
            let mut headers = film.to_vec();
            headers.extend(etags.iter().map(|tag| ("ETag", *tag)));
            let script = Script::always(206, &headers);
            assert_eq!(
                classify(&script, &addon, &proxy, None).await.unwrap_err(),
                PlaybackError::Refused(Refusal::Failed),
                "{etags:?}"
            );
        }
    }

    /// AIOStreams' playback route can charge for a download every time it
    /// is asked. A stream it serves from that route itself would send every
    /// seek back through it, so it is refused.
    #[tokio::test]
    async fn video_served_by_the_paid_playback_route_itself_is_refused() {
        let (addon, link) = aio_addon();
        let film = [
            ("Content-Range", "bytes 0-0/21474836480"),
            ("Content-Type", "video/x-matroska"),
        ];
        let refused = PlaybackError::Unsupported(Unsupported::SelfServed);

        let script = Script::always(206, &film);
        let err = classify(&script, &addon, &link, None).await.unwrap_err();
        assert_eq!(err, refused);
        assert_eq!(script.urls(), [link.as_str()]);

        // Spelled the way AIOStreams' router would still accept, and
        // reached through a redirect: the same route, the same answer.
        for spelling in [
            format!("{AIO}/API/V1/Debrid/Playback/{AIO_SENTINEL}/2"),
            format!("{AIO}/api/v1/debrid/%70layback/{AIO_SENTINEL}/2"),
        ] {
            let script = Script::redirect(&spelling).on(&spelling, 206, &film);
            let err = classify(&script, &addon, &link, None).await.unwrap_err();
            assert_eq!(err, refused, "{spelling}");
        }

        // Redirecting off the route to where the video is stays fine.
        let engine = format!("{AIO}/api/v1/engine/stream/token/Film.mkv");
        let script = Script::redirect(&engine).on(&engine, 206, &film);
        let found = classify(&script, &addon, &link, None).await;
        assert!(matches!(found, Ok(Classified::SelfServed(_))), "{found:?}");
    }

    #[test]
    fn a_content_range_is_plain_digits_in_order_inside_the_total() {
        let range = |value: &str| {
            content_range(&[("Content-Range".to_string(), value.to_string())])
                .map(|(first, last, total)| (first, last, total.get()))
        };
        assert_eq!(range("bytes 0-0/1"), Some((0, 0, 1)));
        assert_eq!(range("bytes 100-199/5000"), Some((100, 199, 5000)));
        assert_eq!(range("BYTES  7-7/8 "), Some((7, 7, 8)));
        // A terabyte is the longest file there is.
        assert_eq!(
            range("bytes 0-1099511627775/1099511627776"),
            Some((0, MAX_MEDIA_BYTES - 1, MAX_MEDIA_BYTES))
        );
        for bad in [
            "bytes 5-4/10",
            "bytes 0-10/10",
            "bytes 0-9/0",
            "bytes 0-9/*",
            "bytes */10",
            "bytes -9/10",
            "bytes 0-/10",
            "bytes 0-9",
            "bytes +0-9/10",
            "bytes 0-9/1e3",
            "bytes 0 - 9/10",
            "bytes 0-9/18446744073709551616",
            "bytes 0-9/1099511627777",
            "bytes 0-18446744073709551614/18446744073709551615",
            "items 0-9/10",
            "bytes=0-9/10",
            "0-9/10",
            "",
        ] {
            assert_eq!(range(bad), None, "{bad}");
        }
        let twice = [
            ("content-range".to_string(), "bytes 0-9/10".to_string()),
            ("Content-Range".to_string(), "bytes 0-9/10".to_string()),
        ];
        assert_eq!(content_range(&twice), None, "one header only");
    }

    #[tokio::test]
    async fn a_whole_body_answer_cannot_seek_and_a_small_one_is_an_error_clip() {
        let (addon, link) = aio_addon();
        for (headers, expected) in [
            // Comet serves its error clip as a plain 200.
            (
                &[("Content-Type", "video/mp4"), ("Content-Length", "24000")][..],
                PlaybackError::Refused(Refusal::Failed),
            ),
            (
                &[("Content-Length", "1048575")][..],
                PlaybackError::Refused(Refusal::Failed),
            ),
            (
                &[
                    ("Content-Type", "text/html"),
                    ("Content-Length", "90000000"),
                ][..],
                PlaybackError::Refused(Refusal::Failed),
            ),
            (
                &[("Content-Type", "application/json")][..],
                PlaybackError::Refused(Refusal::Failed),
            ),
            (
                &[("Content-Type", "application/x-mpegURL")][..],
                PlaybackError::Refused(Refusal::Failed),
            ),
            // A real file that ignored the range request.
            (
                &[
                    ("Content-Type", "video/x-matroska"),
                    ("Content-Length", "21474836480"),
                ][..],
                PlaybackError::Unsupported(Unsupported::NotSeekable),
            ),
            (
                &[("Content-Length", "1048576")][..],
                PlaybackError::Unsupported(Unsupported::NotSeekable),
            ),
            // No declared length (chunked).
            (
                &[("Content-Type", "video/mp4")][..],
                PlaybackError::Unsupported(Unsupported::NotSeekable),
            ),
        ] {
            let script = Script::always(200, headers);
            let err = classify(&script, &addon, &link, Some(20 * GIB))
                .await
                .unwrap_err();
            assert_eq!(err, expected, "{headers:?}");
            assert_eq!(script.urls(), [link.as_str()]);
        }
    }

    #[tokio::test]
    async fn a_stream_served_from_another_address_than_the_addon_is_a_base_url_mismatch() {
        // AIOStreams whose own BASE_URL differs from the address Velvet has.
        let (addon, link) = keyed_addon();
        const ELSEWHERE: &str = "aio-internal.example.net";
        for path in [
            "/api/v1/usenet/stream/SENTINELaioCONFIG0123456789/The.Matrix.mkv",
            "/api/v1/engine/stream/abc",
            "/api/v1/proxy/abc?d=1",
            "/static/downloading.mp4",
        ] {
            for origin in [
                format!("https://{ELSEWHERE}"),
                format!("http://{ELSEWHERE}:3000"),
                "http://192.168.1.50:3000".to_string(),
            ] {
                let script = Script::redirect(&format!("{origin}{path}"));
                let err = classify(&script, &addon, &link, Some(20 * GIB))
                    .await
                    .unwrap_err();
                assert_eq!(err, PlaybackError::BaseUrlMismatch, "{origin}{path}");
                assert_eq!(
                    script.urls(),
                    [link.as_str()],
                    "that host is never contacted"
                );
                assert_fixed_text(err, &[ELSEWHERE, "192.168.1.50", "usenet"]);
            }
        }

        // A link on another host that redirects back to the addon is the
        // addon pointing at itself, whatever the path.
        let outside = Url::parse("https://resolver.example.net/r/1").unwrap();
        for back in [
            "https://torrentio.example.org/api/v1/usenet/stream/abc",
            "https://torrentio.example.org/realdebrid/x",
        ] {
            let script = Script::redirect(back);
            assert_eq!(
                classify(&script, &addon, &outside, None).await.unwrap_err(),
                PlaybackError::NoRedirect,
                "{back}"
            );
            assert_eq!(script.urls(), [outside.as_str()]);
        }
    }

    #[tokio::test]
    async fn an_addon_that_does_not_answer_by_the_deadline_is_not_ready() {
        let (addon, link) = aio_addon();
        let script = Script {
            delay: Duration::from_secs(30),
            ..Script::redirect(CDN)
        };
        let started = std::time::Instant::now();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(80);
        assert_eq!(
            classify_playback(&script, &addon, &link, None, None, deadline)
                .await
                .unwrap_err(),
            PlaybackError::Refused(Refusal::NotReady).into()
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// The deadline is shared by every hop: none is started after it. When
    /// it has passed before the link itself was asked, nothing was asked of
    /// the addon at all: that is the brain being busy, not the addon being
    /// slow, and it is neither remembered nor counted. (This used to be
    /// `NotReady`, which charged the title for a request that was never
    /// sent.) After the link has answered, running out of time is the
    /// addon's doing.
    #[tokio::test(start_paused = true)]
    async fn a_deadline_that_passes_before_anything_is_sent_costs_nothing() {
        let (addon, link) = aio_addon();
        let script = Script::redirect("/next");
        let past = tokio::time::Instant::now();
        let failure = classify_playback(&script, &addon, &link, None, None, past)
            .await
            .unwrap_err();
        assert_eq!((failure.error, failure.local), (PlaybackError::Busy, true));
        assert!(script.urls().is_empty(), "nothing was sent");

        // The link answers just inside the deadline, and its redirect
        // cannot be followed in what is left.
        let script = Script {
            delay: Duration::from_secs(5),
            ..Script::redirect("/next")
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let failure = classify_playback(&script, &addon, &link, None, None, deadline)
            .await
            .unwrap_err();
        assert_eq!(failure.error, PlaybackError::Refused(Refusal::NotReady));
        assert!(!failure.local, "the addon was asked");
        assert_eq!(script.urls().len(), 1);

        // A link that could never be asked says nothing about the addon
        // either.
        let unreachable = Url::parse("http://169.254.169.254/latest").unwrap();
        let failure = classify_playback(
            &Script::redirect("/next"),
            &addon,
            &unreachable,
            None,
            None,
            deadline + Duration::from_secs(60),
        )
        .await
        .unwrap_err();
        assert_eq!(
            (failure.error, failure.local),
            (PlaybackError::Addon(AddonError::Blocked), true)
        );
    }

    /// An addon under the private-network opt-in that is configured by
    /// name: every request after the first is held to the address that
    /// answered the first, and a refresh is held to its relay's address
    /// from the first request on. An addon that is numbered, or public,
    /// needs no such thing.
    #[tokio::test]
    async fn the_hops_of_a_named_private_addon_are_held_to_one_address() {
        const NAMED: &str = "http://aio.home.test:3000";
        let addon = torrentio_addon(
            NetworkScope::PrivateOptIn,
            &format!("{NAMED}/stremio/{AIO_SENTINEL}"),
        );
        let link = Url::parse(&format!("{NAMED}/api/v1/debrid/playback/{AIO_SENTINEL}/1")).unwrap();
        let film = [
            ("Content-Range", "bytes 0-0/21474836480"),
            ("Content-Type", "video/x-matroska"),
        ];
        let hop = format!("{NAMED}/hop");
        let engine = format!("{NAMED}/api/v1/engine/stream/token/Film.mkv");
        let script = |peer: Option<&str>| Script {
            peer: peer.map(|peer| peer.parse().unwrap()),
            ..Script::redirect(&hop)
                .on(&hop, 302, &[("Location", engine.as_str())])
                .on(&engine, 206, &film)
        };
        let deadline = || tokio::time::Instant::now() + Duration::from_secs(5);
        let home: IpAddr = "192.168.7.20".parse().unwrap();

        // A first resolve: the first request goes where the name leads,
        // the two after it to the address that answered.
        let first = script(Some("192.168.7.20"));
        let found = classify_playback(&first, &addon, &link, None, None, deadline()).await;
        let Ok(Classified::SelfServed(served)) = found else {
            panic!("{found:?}");
        };
        assert_eq!(served.peer, Some(home));
        assert_eq!(*first.pins.lock().unwrap(), [None, Some(home), Some(home)]);

        // A refresh: every request to the relay's own address.
        let refresh = script(Some("192.168.7.99"));
        let found = classify_playback(&refresh, &addon, &link, None, Some(home), deadline()).await;
        assert!(matches!(found, Ok(Classified::SelfServed(_))), "{found:?}");
        assert_eq!(*refresh.pins.lock().unwrap(), [Some(home); 3]);

        // A transport that cannot say who answered cannot be held to
        // anyone: the second request is not sent.
        let blind = script(None);
        let failure = classify_playback(&blind, &addon, &link, None, None, deadline())
            .await
            .unwrap_err();
        assert_eq!(failure.error, PlaybackError::Addon(AddonError::Network));
        assert_eq!(blind.urls(), [link.as_str()]);

        // An addon at a numbered address is its own pin, and a pin for
        // one is a mistake that sends nothing.
        let (numbered, numbered_link) = aio_addon();
        let script = Script::redirect(CDN);
        let found = classify_playback(&script, &numbered, &numbered_link, None, None, deadline());
        assert!(matches!(found.await, Ok(Classified::Direct(_))));
        assert_eq!(*script.pins.lock().unwrap(), [None]);
        let script = Script::redirect(CDN);
        let failure = classify_playback(
            &script,
            &numbered,
            &numbered_link,
            None,
            Some(home),
            deadline(),
        )
        .await
        .unwrap_err();
        assert_eq!(
            (failure.error, failure.local),
            (PlaybackError::Addon(AddonError::Blocked), true)
        );
        assert!(script.urls().is_empty());
    }

    #[test]
    fn secret_detection_survives_encoding_case_composites_and_query_params() {
        let base = Url::parse(&format!("https://torrentio.example.org/sort=size|putio=1234@{RD_KEY}|debridoptions=nodownloadlinks")).unwrap();
        let link = Url::parse(&format!(
            "https://torrentio.example.org/putio/1234@{RD_KEY}/aaaa/null/0/f.mkv"
        ))
        .unwrap();
        let leaks = |target: &str| leaks_secret(&base, &link, &Url::parse(target).unwrap());
        for leaky in [
            format!("https://cdn.example.com/f.mkv?oauth_token={RD_KEY}"),
            format!("https://cdn.example.com/{}/f.mkv", RD_KEY.to_lowercase()),
            format!("https://cdn.example.com/f.mkv?d=%52%44{}", &RD_KEY[2..]),
            format!("https://cdn.example.com/x#{RD_KEY}"),
            "https://cdn.example.com/f.mkv?token=abc".to_string(),
            "https://cdn.example.com/f.mkv?ApiKey=abc".to_string(),
        ] {
            assert!(leaks(&leaky), "{leaky}");
        }
        for clean in [
            "https://abc.download.example-debrid.com/d/XYZ/The.Matrix.1999.2160p.UHD.BluRay.mkv",
            "https://cdn.example.com/dl/nodownload/f.mkv?expires=1700000000&sig=abc",
        ] {
            assert!(!leaks(clean), "{clean}");
        }
        let short_key_base = Url::parse("https://addon.example.com/k=Ab3dEf9hIj").unwrap();
        let short_link = Url::parse("https://addon.example.com/play/Ab3dEf9hIj/1").unwrap();
        assert!(leaks_secret(
            &short_key_base,
            &short_link,
            &Url::parse("https://cdn.example.com/ab3def9hij/f").unwrap()
        ));
    }

    #[test]
    fn playback_links_need_a_size_a_reachable_https_host_and_no_userinfo() {
        let body = r#"{"streams":[
            {"name":"[RD+] Torrentio\n4k","title":"The.Matrix.2160p\n💾 20 GB 👤 9","url":"https://tio.example.org/rd/KEY/aa"},
            {"name":"[⛔] notice","description":"debrid key invalid","url":"https://tio.example.org/notice"},
            {"title":"x\n💾 1 GB","url":"http://tio.example.org/rd/KEY/bb"},
            {"title":"x\n💾 1 GB","url":"https://u:p@tio.example.org/rd/KEY/cc"},
            {"title":"x\n💾 1 GB","url":"https://10.0.0.3/rd/KEY/dd"},
            {"title":"x\n💾 1 GB","url":"not a url"},
            {"title":"hash wins","infoHash":"AA","url":"https://tio.example.org/rd/KEY/ee"}
        ]}"#;
        let decoded = decode_streams(body.as_bytes()).unwrap();
        let tio = normalize_addon_url(
            "https://tio.example.org/cfgcfgcfgcfgcfg",
            NetworkScope::Public,
        )
        .unwrap();
        let links = parse_playback_links("tio", &decoded, &tio, NetworkScope::Public, false);
        assert_eq!(links.len(), 1, "{links:?}");
        let link = &links[0];
        assert_eq!(link.url.as_str(), "https://tio.example.org/rd/KEY/aa");
        assert_eq!(
            (
                link.raw.info_hash.as_deref(),
                link.raw.direct_url.as_deref()
            ),
            (None, None)
        );
        assert_eq!(
            link.raw.cached_hint,
            Some(true),
            "a debrid link's cached marker is the account that plays it"
        );
        assert_eq!(link.raw.title, "The.Matrix.2160p [4k]");
        assert!(!format!("{link:?}").contains("KEY"));
        assert_eq!(
            parse_streams("tio", &decoded, false).len(),
            1,
            "torrent parsing is unchanged"
        );

        // A LAN opt-in only extends to links on the addon's own host:port.
        let lan_body = r#"{"streams":[
            {"title":"a\n💾 1 GB","url":"http://192.168.1.20:8000/play/a"},
            {"title":"b\n💾 1 GB","url":"http://127.0.0.1:7070/api/v1/admin/x"},
            {"title":"c\n💾 1 GB","url":"http://192.168.1.1/cgi-bin/reboot"},
            {"title":"d\n💾 1 GB","url":"http://192.168.1.20:8001/play/d"},
            {"title":"e\n💾 1 GB","url":"http://router.lan/x"},
            {"title":"f\n💾 1 GB","url":"https://tio.example.org/rd/KEY/f"}
        ]}"#;
        let lan = normalize_addon_url("http://192.168.1.20:8000/cfg", NetworkScope::PrivateOptIn)
            .unwrap();
        let lan_links = parse_playback_links(
            "lan",
            &decode_streams(lan_body.as_bytes()).unwrap(),
            &lan,
            NetworkScope::PrivateOptIn,
            false,
        );
        let urls: Vec<&str> = lan_links.iter().map(|l| l.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "http://192.168.1.20:8000/play/a",
                "https://tio.example.org/rd/KEY/f"
            ]
        );
        let huge = format!(
            r#"{{"streams":[{{"title":"x\n💾 1 GB","url":"https://tio.example.org/{}"}}]}}"#,
            "{".repeat(2000)
        );
        assert!(
            huge.len() < MAX_LINK_BYTES,
            "the raw link fits; only its percent-encoded form is too long"
        );
        assert!(
            parse_playback_links(
                "tio",
                &decode_streams(huge.as_bytes()).unwrap(),
                &tio,
                NetworkScope::Public,
                false
            )
            .is_empty()
        );
    }

    #[test]
    fn ticket_ids_are_strict_and_the_store_is_bounded() {
        let ticket = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            ticket_from_stream_id(&ticket_stream_id("aio", ticket)),
            Some(ticket)
        );
        for bad in [
            "aio:61065ea115b7cc3e8db9fb5ab1f6f327f08bd1c9:0".to_string(),
            format!("aio:play:{}", &ticket[..31]),
            format!("aio:play:{}", ticket.to_uppercase()),
            format!("Bad Id:play:{ticket}"),
            format!("aio:play:{ticket}x"),
            format!(":play:{ticket}"),
        ] {
            assert_eq!(ticket_from_stream_id(&bad), None, "{bad}");
        }
        let addon = torrentio_addon(
            NetworkScope::Public,
            "https://tio.example.org/cfgcfgcfgcfgcfg",
        );
        let link = PlaybackLink {
            raw: describe(
                "tio",
                &WireStream {
                    title: Some("t\n💾 1 GB".into()),
                    ..Default::default()
                },
                false,
            )
            .0,
            url: Url::parse("https://tio.example.org/rd/KEY/aa").unwrap(),
        };
        let title: Arc<str> = Arc::from("movie/tt0133093");
        let mut store = PlaybackTickets::new().unwrap();
        let first = store.mint(&addon, &link, &title);
        assert_eq!(first.len(), 32);
        let entry = store.get(&first).unwrap();
        assert_eq!(
            (entry.addon_id.as_str(), entry.size_bytes, &*entry.title),
            ("tio", Some(1024 * 1024 * 1024), "movie/tt0133093")
        );
        assert!(!format!("{entry:?} {store:?}").contains("KEY"));
        assert_eq!(
            store.mint(&addon, &link, &title),
            first,
            "the same link keeps its id (stable across resolves)"
        );
        assert_eq!(store.len(), 1);
        // What a play left behind survives a re-scrape of the same link.
        *entry.play.lock().unwrap() = TicketPlay::Failed {
            error: PlaybackError::BaseUrlMismatch,
            until: None,
        };
        store.mint(&addon, &link, &title);
        assert!(matches!(
            *store.get(&first).unwrap().play.lock().unwrap(),
            TicketPlay::Failed { .. }
        ));
        let other_store = PlaybackTickets::new().unwrap();
        let mut other_store = other_store;
        assert_ne!(
            other_store.mint(&addon, &link, &title),
            first,
            "ids depend on the per-boot key"
        );
        let relink = |n: usize| PlaybackLink {
            raw: link.raw.clone(),
            url: Url::parse(&format!("https://tio.example.org/rd/KEY/{n}")).unwrap(),
        };
        for n in 0..MAX_TICKETS + 10 {
            store.mint(&addon, &relink(n), &title);
        }
        assert_eq!(store.len(), MAX_TICKETS);
        assert!(
            store.get(&first).is_none(),
            "oldest tickets are evicted first"
        );
        assert!(store.get("ffffffffffffffffffffffffffffffff").is_none());
        // Refreshing a ticket keeps it alive past older ones; the base URL is shared.
        let kept = store.mint(&addon, &relink(20), &title);
        for n in 0..100 {
            store.mint(&addon, &relink(MAX_TICKETS + 100 + n), &title);
        }
        assert!(store.get(&kept).is_some());
        let bases: HashSet<*const u8> = store
            .entries
            .values()
            .map(|e| e.addon_base.as_ptr())
            .collect();
        assert_eq!(bases.len(), 1, "one shared copy of the addon base URL");

        // The same addon URL under a later incarnation mints another id,
        // and tickets of an incarnation that is gone are dropped.
        let readded = StremioAddon {
            incarnation: addon.incarnation + 1,
            ..addon.clone()
        };
        let reborn = store.mint(&readded, &relink(20), &title);
        assert_ne!(reborn, kept);
        assert_eq!(store.get(&reborn).unwrap().incarnation, readded.incarnation);
        store.retain(|id, incarnation| id == "tio" && incarnation == readded.incarnation);
        assert_eq!(store.len(), 1);
        assert!(store.get(&kept).is_none() && store.get(&reborn).is_some());
        assert!(
            store.order.len() <= store.len(),
            "no record is kept for a dropped ticket"
        );
    }

    #[test]
    fn an_incarnation_lasts_as_long_as_the_id_url_and_scope_do() {
        fn addon(id: &str, base: &str, scope: NetworkScope) -> Arc<StremioAddon> {
            Arc::new(StremioAddon {
                id: id.into(),
                incarnation: 0,
                ..torrentio_addon(scope, base)
            })
        }
        const BASE: &str = "https://aio.example.com/SENTINELconfig0123456789";
        let numbers = |addons: &[Arc<StremioAddon>]| -> Vec<u64> {
            addons.iter().map(|a| a.incarnation).collect()
        };
        let public = NetworkScope::Public;
        let mut incarnations = Incarnations::default();

        let first = incarnations.assign(&[
            addon("aio", BASE, public),
            addon("two", "https://two.example.com/cfg", public),
        ]);
        assert_eq!(numbers(&first), [1, 2]);

        // Published again unchanged (another credential was reloaded), or
        // with a new label and timeout: the same addons.
        let relabelled = Arc::new(StremioAddon {
            name: "Renamed".into(),
            timeout: Duration::from_secs(9),
            ..(*addon("aio", BASE, public)).clone()
        });
        let again = incarnations.assign(&[
            relabelled,
            addon("two", "https://two.example.com/cfg", public),
        ]);
        assert_eq!(numbers(&again), [1, 2]);
        assert_eq!(again[0].name, "Renamed");

        // A new URL, and a new private-network setting on the same URL.
        let repointed = incarnations.assign(&[
            addon("aio", "https://aio.example.com/OTHERconfig", public),
            addon(
                "two",
                "https://two.example.com/cfg",
                NetworkScope::PrivateOptIn,
            ),
        ]);
        assert_eq!(numbers(&repointed), [3, 4]);
        // Pointing back at the first URL does not bring number 1 back.
        let back = incarnations.assign(&[addon("aio", BASE, public)]);
        assert_eq!(numbers(&back), [5]);
        // Removed, then added again with the very same URL.
        assert!(incarnations.assign(&[]).is_empty());
        let readded = incarnations.assign(&[addon("aio", BASE, public)]);
        assert_eq!(numbers(&readded), [6]);
        // The same URL under another id is another addon.
        let renamed = incarnations.assign(&[addon("aio2", BASE, public)]);
        assert_eq!(numbers(&renamed), [7]);
        // A new torrent-engine setting on the same URL and scope.
        let allowed = incarnations.assign(&[Arc::new(StremioAddon {
            allow_p2p_engine: true,
            ..(*addon("aio2", BASE, public)).clone()
        })]);
        assert_eq!(numbers(&allowed), [8]);
        assert!(!format!("{incarnations:?}").contains("SENTINEL"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_link_under_two_titles_is_two_tickets_and_an_expired_ticket_starts_over() {
        let addon = torrentio_addon(
            NetworkScope::Public,
            "https://tio.example.org/cfgcfgcfgcfgcfg",
        );
        let link = PlaybackLink {
            raw: describe(
                "tio",
                &WireStream {
                    title: Some("t\n💾 1 GB".into()),
                    ..Default::default()
                },
                false,
            )
            .0,
            url: Url::parse("https://tio.example.org/rd/KEY/aa").unwrap(),
        };
        let film: Arc<str> = Arc::from("movie/tt0133093");
        let other: Arc<str> = Arc::from("movie/tt0234215");
        let mut store = PlaybackTickets::new().unwrap();
        let first = store.mint(&addon, &link, &film);
        let second = store.mint(&addon, &link, &other);
        // Otherwise listing the link for one title would move its ticket,
        // and a failed play of the other would be charged to the wrong one.
        assert_ne!(first, second);
        assert_eq!(&*store.get(&first).unwrap().title, "movie/tt0133093");
        assert_eq!(&*store.get(&second).unwrap().title, "movie/tt0234215");

        // A ticket that expired and is then listed again forgets what its
        // last play left behind: the addon may answer differently now.
        *store.get(&first).unwrap().play.lock().unwrap() = TicketPlay::Failed {
            error: PlaybackError::BaseUrlMismatch,
            until: None,
        };
        // Tickets are timed on Tokio's clock, so six hours can pass here.
        tokio::time::advance(TICKET_TTL - Duration::from_secs(1)).await;
        assert!(store.get(&first).is_some(), "a second short of six hours");
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(store.get(&first).is_none(), "the ticket has expired");
        assert_eq!(store.mint(&addon, &link, &film), first);
        assert!(matches!(
            *store.get(&first).unwrap().play.lock().unwrap(),
            TicketPlay::Idle
        ));
    }

    #[test]
    fn a_cool_down_is_never_shortened_and_an_update_at_capacity_evicts_no_one() {
        let base: Arc<str> = Arc::from("https://aio.example.com/SECRETCONFIG");
        let title = |n: usize| -> Arc<str> { Arc::from(format!("movie/tt{n:07}")) };
        let limited = PlaybackError::Refused(Refusal::RateLimited);
        let gone = PlaybackError::Refused(Refusal::SourceGone);
        let now = tokio::time::Instant::now();
        let secs = Duration::from_secs;

        // Two plays are rate limited a second apart; the later answer names
        // the shorter wait.
        let mut limits = PlaybackLimits::default();
        limits.record(&base, &title(0), limited, Some(secs(300)), now);
        limits.record(&base, &title(1), limited, Some(secs(10)), now + secs(1));
        assert_eq!(limits.admit(&base, &title(2), now + secs(12)), Err(limited));
        assert_eq!(limits.admit(&base, &title(2), now + secs(301)), Ok(()));

        // With the map full, a pair that is already in it fails again: its
        // first failure still counts, and nobody else loses theirs.
        let mut limits = PlaybackLimits::default();
        for n in 0..MAX_BUDGET_ENTRIES {
            let at = now + Duration::from_millis(n as u64);
            limits.record(&base, &title(n), gone, None, at);
        }
        let later = now + secs(10);
        limits.record(&base, &title(0), gone, None, later);
        assert_eq!(limits.budget.len(), MAX_BUDGET_ENTRIES);
        assert_eq!(
            limits.admit(&base, &title(0), later),
            Err(PlaybackError::RetryPaused)
        );
        assert!(limits.budget.contains_key(&(base.clone(), title(1))));
        // A new pair does need room: the stalest one goes.
        limits.record(&base, &title(MAX_BUDGET_ENTRIES), gone, None, later);
        assert_eq!(limits.budget.len(), MAX_BUDGET_ENTRIES);
        assert!(!limits.budget.contains_key(&(base.clone(), title(1))));
    }

    /// A cool-down that has run out is dropped the next time anything is
    /// recorded, whoever it is for: `admit` only drops the one it is asked
    /// about, and an addon nobody plays again is never asked about. And a
    /// charge counts against a title's budget whatever it is for.
    #[test]
    fn a_spent_cool_down_is_swept_and_a_charge_counts_like_a_failure() {
        let aio: Arc<str> = Arc::from("https://aio.example.com/SECRETCONFIG");
        let other: Arc<str> = Arc::from("https://other.example.com/SECRETCONFIG");
        let title: Arc<str> = Arc::from("movie/tt0133093");
        let limited = PlaybackError::Refused(Refusal::RateLimited);
        let now = tokio::time::Instant::now();
        let secs = Duration::from_secs;

        let mut limits = PlaybackLimits::default();
        limits.record(&aio, &title, limited, Some(secs(30)), now);
        limits.record(&other, &title, limited, Some(secs(300)), now);
        assert_eq!(limits.cooldowns.len(), 2);
        // A failure that sets no cool-down of its own sweeps the spent one.
        let network = PlaybackError::Addon(AddonError::Network);
        limits.record(&other, &title, network, None, now + secs(31));
        assert_eq!(limits.cooldowns.len(), 1);
        assert!(limits.cooldowns.contains_key(&other));
        limits.record(&aio, &title, network, None, now + secs(301));
        assert_eq!(limits.held().0, 0);

        // `SourceChanged` is not a failure `record` charges for: a relay
        // that ends that way is charged by name.
        let mut limits = PlaybackLimits::default();
        limits.record(&aio, &title, PlaybackError::SourceChanged, None, now);
        assert_eq!(limits.held(), (0, 0));
        limits.charge(&aio, &title, now);
        assert_eq!(limits.admit(&aio, &title, now + secs(1)), Ok(()));
        limits.charge(&aio, &title, now + secs(1));
        assert_eq!(
            limits.admit(&aio, &title, now + secs(2)),
            Err(PlaybackError::RetryPaused)
        );
        assert_eq!(limits.admit(&other, &title, now + secs(2)), Ok(()));
        assert_eq!(limits.admit(&aio, &title, now + secs(301)), Ok(()));
    }

    #[test]
    fn a_location_is_measured_and_checked_before_anything_is_trimmed_off_it() {
        let current = Url::parse("https://aio.example.com/cfg/play/1").unwrap();
        let location = |value: String| vec![("location".to_string(), value)];
        let target = |value: &str| redirect_target(&current, &location(value.to_string()));
        // The space and tab HTTP allows around a value come off.
        assert_eq!(
            target(" \t/next \t").unwrap().as_str(),
            "https://aio.example.com/next"
        );
        assert_eq!(target(" \t ").unwrap_err(), PlaybackError::NoRedirect);
        // A control character or an exotic space at either end is not
        // quietly dropped.
        for odd in [
            "\u{0085}/next",
            "/next\u{0085}",
            "\n/next",
            "/next\r",
            "\u{000b}/next",
        ] {
            assert_eq!(
                target(odd).unwrap_err(),
                PlaybackError::UnsafeTarget,
                "{odd:?}"
            );
        }
        // Padding does not get an oversized value past the limit.
        let padded = format!("{}/next", " ".repeat(MAX_LINK_BYTES));
        assert_eq!(target(&padded).unwrap_err(), PlaybackError::UnsafeTarget);
        let wide = format!("{}/next", "\u{3000}".repeat(MAX_LINK_BYTES / 2));
        assert_eq!(target(&wide).unwrap_err(), PlaybackError::UnsafeTarget);
    }

    #[test]
    fn a_key_in_the_targets_host_and_an_aiostreams_path_in_disguise_are_caught() {
        let base = Url::parse("https://tio.example.org/realdebrid=RDKEY0123456789abcdefA").unwrap();
        let link =
            Url::parse("https://tio.example.org/realdebrid=RDKEY0123456789abcdefA/play/1").unwrap();
        let leaks = |target: &str| leaks_secret(&base, &link, &Url::parse(target).unwrap());
        // The parser lower-cases a host, so the key no longer matches byte
        // for byte.
        assert!(leaks(
            "https://RDKEY0123456789abcdefA.cdn.example.net/f.mkv"
        ));
        assert!(leaks("https://a.rdkey0123456789abcdefa.example.net/f.mkv"));
        assert!(!leaks(
            "https://abc.download.example-debrid.com/d/XYZ/f.mkv"
        ));

        // AIOStreams' router ignores case and percent-encoding.
        let own = |path: &str| {
            aiostreams_self_served_path(
                &Url::parse(&format!("https://b.example.net{path}")).unwrap(),
            )
        };
        for path in [
            "/api/v1/engine/stream/tok/f.mkv",
            "/API/v1/Usenet/stream/tok",
            "/%61pi/v1/proxy/tok",
            "/Static/downloading.mp4",
            "/static/%64ownloading.MP4",
        ] {
            assert!(own(path), "{path}");
        }
        for path in [
            "/d/XYZ/f.mkv",
            "/static/a/b.mp4",
            "/api/v1/stream/x",
            "/static/x.mkv",
        ] {
            assert!(!own(path), "{path}");
        }
        // Only the exact spelling names an error clip on the addon's own
        // origin; anything else there is followed and judged by its size.
        let clip = |path: &str| {
            let url = Url::parse(&format!("https://b.example.net{path}")).unwrap();
            static_clip(&url).map(str::to_string)
        };
        assert_eq!(
            clip("/static/downloading.mp4").as_deref(),
            Some("downloading")
        );
        assert_eq!(clip("/Static/downloading.mp4"), None);
    }

    #[test]
    fn an_ipv4_host_under_its_ipv6_name_is_never_handed_out() {
        let addon = torrentio_addon(NetworkScope::Public, "https://203.0.114.10/cfgcfgcfgcfgcfg");
        let link = Url::parse("https://203.0.114.10/cfgcfgcfgcfgcfg/play/1").unwrap();
        let judge = |target: &str| {
            judge_redirect(
                &addon,
                &link,
                &link,
                Url::parse(target).unwrap(),
                NetworkScope::Public,
            )
            .map(|_| ())
        };
        // The addon's own address, spelled as IPv4-mapped IPv6.
        assert_eq!(
            judge("https://[::ffff:203.0.114.10]/dl/f.mkv"),
            Err(PlaybackError::UnsafeTarget)
        );
        // Any other host spelled that way, too: no CDN is.
        assert_eq!(
            judge("https://[::ffff:198.51.101.7]/dl/f.mkv"),
            Err(PlaybackError::UnsafeTarget)
        );
        assert_eq!(
            judge("https://203.0.114.10:8443/dl/f.mkv"),
            Err(PlaybackError::NoRedirect)
        );
        assert!(matches!(
            judge_redirect(
                &addon,
                &link,
                &link,
                Url::parse("https://abc.download.example-debrid.com/d/XYZ/f.mkv").unwrap(),
                NetworkScope::Public,
            ),
            Ok(Hop::Direct(_))
        ));
        assert_eq!(
            format!(
                "{:?}",
                Classified::Direct(Url::parse("https://key.example.net/f").unwrap())
            ),
            "Direct(..)"
        );
    }

    #[test]
    fn a_200_that_is_not_a_video_is_a_failure_not_a_stream_that_cannot_seek() {
        let headers = |content_type: Option<&str>| {
            let mut headers = vec![("content-length".to_string(), "5000000000".to_string())];
            if let Some(value) = content_type {
                headers.push(("content-type".to_string(), value.to_string()));
            }
            headers
        };
        for video in [
            None,
            Some("video/x-matroska"),
            Some("Video/MP4; charset=binary"),
            Some("application/octet-stream"),
        ] {
            assert_eq!(
                classify_full(&headers(video)),
                PlaybackError::Unsupported(Unsupported::NotSeekable),
                "{video:?}"
            );
        }
        for other in ["image/jpeg", "audio/mpeg", "application/pdf", "text/html"] {
            assert_eq!(
                classify_full(&headers(Some(other))),
                PlaybackError::Refused(Refusal::Failed),
                "{other}"
            );
        }
    }

    #[tokio::test]
    async fn playback_limits_are_bounded_and_forget_addons_that_are_gone() {
        let now = tokio::time::Instant::now();
        let gone = PlaybackError::Refused(Refusal::SourceGone);
        let base: Arc<str> = Arc::from("https://aio.example.com/SECRETCONFIG");
        let other: Arc<str> = Arc::from("https://other.example.com/SECRETCONFIG");
        let title = |n: usize| -> Arc<str> { Arc::from(format!("movie/tt{n:07}")) };
        let mut limits = PlaybackLimits::default();

        // Far more failing titles than the store keeps: the stalest go.
        for n in 0..MAX_BUDGET_ENTRIES + 50 {
            limits.record(
                &base,
                &title(n),
                gone,
                None,
                now + Duration::from_millis(n as u64),
            );
        }
        assert_eq!(limits.budget.len(), MAX_BUDGET_ENTRIES);
        assert!(!format!("{limits:?}").contains("SECRETCONFIG"));

        // Two failures pause a title; a network error never does.
        let late = now + Duration::from_secs(10);
        let paused = title(MAX_BUDGET_ENTRIES + 49);
        assert_eq!(limits.admit(&base, &paused, late), Ok(()));
        limits.record(&base, &paused, gone, None, late);
        assert_eq!(
            limits.admit(&base, &paused, late),
            Err(PlaybackError::RetryPaused)
        );
        let flaky = title(usize::MAX / 2);
        for _ in 0..5 {
            limits.record(
                &other,
                &flaky,
                PlaybackError::Addon(AddonError::Network),
                None,
                late,
            );
        }
        assert_eq!(limits.admit(&other, &flaky, late), Ok(()));

        // A rate limit cools the whole addon down, within 10-300 s.
        let limited = PlaybackError::Refused(Refusal::RateLimited);
        limits.record(
            &other,
            &flaky,
            limited,
            Some(Duration::from_secs(3600)),
            late,
        );
        assert_eq!(
            limits.admit(&other, &title(1), late + Duration::from_secs(299)),
            Err(limited)
        );
        assert_eq!(
            limits.admit(&other, &title(1), late + Duration::from_secs(300)),
            Ok(())
        );

        // An addon that was removed or re-pointed starts clean.
        limits.retain(|live| live == &*other);
        assert_eq!(limits.admit(&base, &paused, late), Ok(()));
        assert!(limits.budget.keys().all(|(b, _)| *b == other));
    }

    #[test]
    fn errors_classify_and_never_carry_urls() {
        assert_eq!(
            AddonError::Status(401).provider_status(),
            ProviderStatus::Invalid
        );
        assert_eq!(
            AddonError::Status(503).provider_status(),
            ProviderStatus::Unreachable
        );
        assert_eq!(
            AddonError::Timeout(10).provider_status(),
            ProviderStatus::Unreachable
        );
        assert_eq!(
            AddonError::NotStremioAddon.provider_status(),
            ProviderStatus::Invalid
        );
        assert_eq!(
            AddonError::Timeout(5000).to_string(),
            "timed out after 5000 ms"
        );
    }

    #[tokio::test]
    async fn private_addon_torbox_cdn_redirect_probes_cdn_on_public_transport_without_lan_pin() {
        let lan_ip: IpAddr = "192.168.1.20".parse().unwrap();
        let addon = torrentio_addon(
            NetworkScope::PrivateOptIn,
            "http://aio.local:3000/SENTINELaioCONFIG0123456789",
        );
        let link = Url::parse(
            "http://aio.local:3000/SENTINELaioCONFIG0123456789/api/v1/debrid/playback/1",
        )
        .unwrap();
        let tb_cdn = "https://nexus-042.cnam.tb-cdn.io/dld/abc123/Movie.2024.mkv?token=torbox-secret-key-123";

        let private_transport = Script {
            peer: Some(lan_ip),
            ..Script::redirect(tb_cdn)
        };
        let total = 20 * GIB;
        let range = format!("bytes 0-0/{total}");
        let public_transport = Script {
            peer: Some("203.0.113.10".parse().unwrap()),
            ..Script::always(
                206,
                &[
                    ("content-type", "video/x-matroska"),
                    ("content-range", range.as_str()),
                ],
            )
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let found = classify_playback_with_cdn(
            &private_transport,
            &public_transport,
            &addon,
            &link,
            Some(20 * GIB),
            None,
            deadline,
            |_| true,
        )
        .await
        .expect("TorBox CDN redirect should classify as relayed");

        let Classified::SelfServed(served) = found else {
            panic!("expected SelfServed relay, got {found:?}");
        };
        assert_eq!(served.via, ServedVia::CdnRedirect);
        assert_eq!(served.target_scope, NetworkScope::Public);
        assert_eq!(
            served.peer, None,
            "public CDN target must never inherit LAN pin"
        );
        assert_eq!(
            served.link_pin,
            Some(lan_ip),
            "addon link keeps its LAN pin for refresh"
        );
        assert_eq!(private_transport.urls(), [link.as_str()]);
        assert_eq!(public_transport.urls(), [tb_cdn]);
        assert!(
            public_transport
                .pins
                .lock()
                .unwrap()
                .iter()
                .all(Option::is_none),
            "public CDN probe must never receive the LAN addon pin"
        );
    }
}
