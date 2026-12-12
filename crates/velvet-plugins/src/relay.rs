//! Relays of streams an addon serves itself (`docs/AIOSTREAMS.md`,
//! section 3).
//!
//! The link to such a stream is a key to whatever account the addon streams
//! from (a Usenet provider, the addon's own proxy), and it does not expire.
//! So it never leaves this crate: the brain gets handles and bytes, and no
//! type here can print a URL, a header value or a body.

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use url::Url;

use crate::addons::{
    AioRoute, aiostreams_route, base64_decode, drain_map, drain_seq, lenient_visitor,
    percent_decode,
};

/// What kind of stream an addon serves itself, as far as its links say.
///
/// Best effort, and only for AIOStreams: the kind is read from the playback
/// link, which AIOStreams replaces with an opaque key when its file-info
/// store is on and the link would otherwise be long.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SelfServedKind {
    /// AIOStreams' own engine streaming a Usenet release.
    Usenet,
    /// AIOStreams' own engine streaming a torrent, from the connection
    /// AIOStreams itself runs on.
    Torrent,
    /// AIOStreams' built-in proxy passing another server's file through.
    /// What is behind the proxy cannot be read.
    Proxy,
    /// Anything else: another addon, or a link that does not say.
    Unknown,
}

/// The kind of a stream that `link` resolved to `target` for.
pub(crate) fn self_served_kind(link: &Url, target: &Url) -> SelfServedKind {
    match aiostreams_route(target) {
        Some(AioRoute::Proxy) => SelfServedKind::Proxy,
        // One engine route serves Usenet and torrents alike, and its token
        // is encrypted: only the playback link that led here says which.
        Some(AioRoute::Engine) => match playback_link_type(link) {
            Some(LinkType::Usenet) => SelfServedKind::Usenet,
            Some(LinkType::Torrent) => SelfServedKind::Torrent,
            None => SelfServedKind::Unknown,
        },
        _ => SelfServedKind::Unknown,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkType {
    Usenet,
    Torrent,
}

/// The stream type an AIOStreams playback link was made for, when the link
/// carries it readably.
///
/// AIOStreams 2.39.0 builds the link as
/// `/api/v1/debrid/playback/<auth>/<fallback>/<file info>/<metadata>/<name>`
/// (older links have no `<fallback>` segment). `<file info>` is url-safe
/// base64 of a JSON object with a `type` of `usenet` or `torrent`, unless
/// AIOStreams swapped it for a SHA-256 key into its file-info store, which
/// it does by default once the base64 passes 500 characters. A key decodes
/// to nothing readable, and the answer is `None`.
///
/// Only `type` is read. The rest of the object can hold an NZB URL with an
/// indexer key: it is skipped as it is parsed and kept nowhere.
fn playback_link_type(link: &Url) -> Option<LinkType> {
    let mut segments = link.path().split('/').skip(1);
    for literal in ["api", "v1", "debrid", "playback"] {
        if !percent_decode(segments.next()?).eq_ignore_ascii_case(literal) {
            return None;
        }
    }
    // What is left are the route's parameters.
    let mut params: Vec<&str> = segments.collect();
    if params.last() == Some(&"") {
        params.pop();
    }
    let file_info = match params.len() {
        5 => params[2],
        4 => params[1],
        _ => return None,
    };
    let decoded = base64_decode(percent_decode(file_info).trim_end_matches('='))?;
    serde_json::from_slice::<FileInfoType>(&decoded).ok()?.0
}

/// The `type` of an AIOStreams file-info object. A duplicate key keeps the
/// last value, as `JSON.parse` does.
struct FileInfoType(Option<LinkType>);

impl<'de> Deserialize<'de> for FileInfoType {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<LinkType>;
            lenient_visitor!(Option<LinkType>);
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
                let mut found = None;
                while let Some(IsTypeKey(is_type)) = map.next_key()? {
                    if is_type {
                        found = map.next_value::<TypeValue>()?.0;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(found)
            }
        }
        d.deserialize_any(V).map(FileInfoType)
    }
}

/// Whether an object key is `type`. Keys are compared as they are read and
/// not copied.
struct IsTypeKey(bool);

impl<'de> Deserialize<'de> for IsTypeKey {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = bool;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object key")
            }
            fn visit_str<E: de::Error>(self, key: &str) -> Result<bool, E> {
                Ok(key == "type")
            }
        }
        d.deserialize_str(V).map(IsTypeKey)
    }
}

/// The value of `type`: one of the two words, or nothing.
struct TypeValue(Option<LinkType>);

impl<'de> Deserialize<'de> for TypeValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Option<LinkType>;
            lenient_visitor!(Option<LinkType>);
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(match value {
                    "usenet" => Some(LinkType::Usenet),
                    "torrent" => Some(LinkType::Torrent),
                    _ => None,
                })
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq).map(|_| None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map).map(|_| None)
            }
        }
        d.deserialize_any(V).map(TypeValue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AIO: &str = "https://aio.example.com";
    /// Planted where an NZB URL carries an indexer's API key.
    const NZB_SENTINEL: &str = "SENTINELindexerAPIKEY";

    /// What AIOStreams' `toUrlSafeBase64` does.
    fn url_safe_base64(text: &str) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in text.as_bytes().chunks(3) {
            let n = chunk.iter().fold(0u32, |acc, b| (acc << 8) | u32::from(*b))
                << (8 * (3 - chunk.len()));
            for i in 0..=chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            }
        }
        out
    }

    fn playback_link(file_info: &str) -> Url {
        Url::parse(&format!(
            "{AIO}/api/v1/debrid/playback/ENCRYPTEDauth/-/{file_info}/metadata-id/Film.2160p.mkv"
        ))
        .unwrap()
    }

    fn engine() -> Url {
        Url::parse(&format!(
            "{AIO}/api/v1/engine/stream/ENCRYPTEDtoken/Film.mkv"
        ))
        .unwrap()
    }

    fn usenet_info() -> String {
        format!(
            r#"{{"type":"usenet","nzb":"https://indexer.example.net/api?t=get&id=1&apikey={NZB_SENTINEL}","title":"Film.2160p","hash":"0123456789abcdef0123456789abcdef"}}"#
        )
    }

    #[test]
    fn the_stream_type_is_read_from_an_aiostreams_playback_link() {
        let torrent =
            r#"{"type":"torrent","hash":"aa","sources":["udp://tracker.example.org:1337"]}"#;
        for (info, expected) in [
            (usenet_info(), SelfServedKind::Usenet),
            (torrent.to_string(), SelfServedKind::Torrent),
            // Key order is whatever the addon wrote.
            (
                r#"{"title":"t","nested":{"type":"torrent"},"type":"usenet"}"#.to_string(),
                SelfServedKind::Usenet,
            ),
            // The last duplicate wins, as in `JSON.parse`.
            (
                r#"{"type":"usenet","type":"torrent"}"#.to_string(),
                SelfServedKind::Torrent,
            ),
        ] {
            let link = playback_link(&url_safe_base64(&info));
            assert_eq!(self_served_kind(&link, &engine()), expected, "{info}");
        }
        // The route before a fallback key was added to it, the engine's
        // older address, and a spelling the router still accepts.
        let legacy = Url::parse(&format!(
            "{AIO}/api/v1/debrid/playback/ENCRYPTEDauth/{}/metadata-id/Film.mkv",
            url_safe_base64(&usenet_info())
        ))
        .unwrap();
        let old_engine = Url::parse(&format!("{AIO}/api/v1/usenet/stream/token")).unwrap();
        assert_eq!(
            self_served_kind(&legacy, &old_engine),
            SelfServedKind::Usenet
        );
        let shouted = Url::parse(&format!(
            "{AIO}/API/v1/Debrid/PLAYBACK/auth/-/{}/m/f.mkv/",
            url_safe_base64(&usenet_info())
        ))
        .unwrap();
        assert_eq!(
            self_served_kind(&shouted, &engine()),
            SelfServedKind::Usenet
        );
    }

    #[test]
    fn a_link_that_does_not_say_is_unknown() {
        let nested_only = url_safe_base64(r#"{"info":{"type":"torrent"}}"#);
        let wrong_type = url_safe_base64(r#"{"type":["torrent"]}"#);
        let other_word = url_safe_base64(r#"{"type":"Torrent"}"#);
        let an_array = url_safe_base64(r#"["type","torrent"]"#);
        let cut_short = &url_safe_base64(&usenet_info())[..40];
        for file_info in [
            // The key AIOStreams leaves when its file-info store took the
            // object: a SHA-256 in hex.
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            nested_only.as_str(),
            wrong_type.as_str(),
            other_word.as_str(),
            an_array.as_str(),
            cut_short,
            "not*base64",
            "",
        ] {
            assert_eq!(
                self_served_kind(&playback_link(file_info), &engine()),
                SelfServedKind::Unknown,
                "{file_info}"
            );
        }
        let usenet = url_safe_base64(&usenet_info());
        // Too few or too many parameters is not the route.
        for link in [
            format!("{AIO}/api/v1/debrid/playback/auth/{usenet}/Film.mkv"),
            format!("{AIO}/api/v1/debrid/playback/auth/-/{usenet}/m/f.mkv/extra"),
            format!("{AIO}/other/api/v1/debrid/playback/auth/-/{usenet}/m/f.mkv"),
            format!("{AIO}/stremio/config/play/1"),
        ] {
            let link = Url::parse(&link).unwrap();
            assert_eq!(
                self_served_kind(&link, &engine()),
                SelfServedKind::Unknown,
                "{link}"
            );
        }
    }

    #[test]
    fn the_proxy_and_other_servers_are_told_by_where_the_video_is() {
        let usenet = playback_link(&url_safe_base64(&usenet_info()));
        let proxy = Url::parse(&format!("{AIO}/api/v1/proxy/ENCRYPTED/Film.mkv")).unwrap();
        // Behind the proxy the link's type says nothing about the bytes.
        assert_eq!(self_served_kind(&usenet, &proxy), SelfServedKind::Proxy);
        assert_eq!(self_served_kind(&proxy, &proxy), SelfServedKind::Proxy);
        // Not an AIOStreams route at all.
        let elsewhere = Url::parse(&format!("{AIO}/files/Film.mkv")).unwrap();
        assert_eq!(
            self_served_kind(&usenet, &elsewhere),
            SelfServedKind::Unknown
        );
        // An engine link with no playback link in front of it.
        assert_eq!(
            self_served_kind(&engine(), &engine()),
            SelfServedKind::Unknown
        );
    }
}
