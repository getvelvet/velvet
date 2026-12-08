//! Authenticated keyset cursors (`lc1.<b64url(payload)>.<b64url(mac)>`).
//!
//! The payload is JSON `{fp, sort, phase, key, id[, season, season_year]}`:
//! the lens fingerprint, the *effective* sort, the global-order position of
//! the last visited row, and any season default the preset took from the
//! clock (frozen for the rest of the traversal). The MAC is HMAC-SHA256
//! under the database's `lens.cursor_key`, truncated to 16 bytes, over
//! `"lc1" ‖ payload`, and is compared in constant time.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use velvet_proto::lenses::{AnimeSeason, LensError, LensQuery, LensSort, SeasonDefault};

use super::{Key, Position};

const PREFIX: &str = "lc1";
const MAC_LEN: usize = 16;

/// What a cursor carries (authenticated, never trusted before the MAC).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CursorPayload {
    pub fp: String,
    pub sort: LensSort,
    pub phase: u8,
    pub key: serde_json::Value,
    pub id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season: Option<AnimeSeason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_year: Option<u16>,
}

impl CursorPayload {
    pub(crate) fn new(
        fp: String,
        sort: LensSort,
        at: &Position,
        frozen: Option<SeasonDefault>,
    ) -> Self {
        let (phase, key) = match &at.key {
            Key::Null => (1, serde_json::Value::Null),
            Key::Int(i) => (0, serde_json::Value::from(*i)),
            Key::Text(s) => (0, serde_json::Value::String(s.clone())),
        };
        Self {
            fp,
            sort,
            phase,
            key,
            id: at.id,
            season: frozen.map(|d| d.season),
            season_year: frozen.map(|d| d.season_year),
        }
    }

    /// The frozen season default, if the cursor carries one (both or none).
    pub(crate) fn frozen_season(&self) -> Result<Option<SeasonDefault>, LensError> {
        match (self.season, self.season_year) {
            (None, None) => Ok(None),
            (Some(season), Some(season_year)) => Ok(Some(SeasonDefault {
                season,
                season_year,
            })),
            _ => Err(LensError::InvalidCursor),
        }
    }

    /// The position, after checking the key's JSON type matches
    /// `(sort, phase)`.
    pub(crate) fn position(&self) -> Result<Position, LensError> {
        let key = match (self.phase, &self.key) {
            (1, serde_json::Value::Null) if self.sort.nullable() => Key::Null,
            (0, serde_json::Value::String(s)) if self.sort.text_key() => Key::Text(s.clone()),
            (0, serde_json::Value::Number(n)) if !self.sort.text_key() => {
                Key::Int(n.as_i64().ok_or(LensError::InvalidCursor)?)
            }
            _ => return Err(LensError::InvalidCursor),
        };
        Ok(Position { key, id: self.id })
    }
}

/// HMAC-SHA256 (RFC 2104) over the concatenation of `parts`, truncated.
pub(crate) fn hmac16(key: &[u8; 32], parts: &[&[u8]]) -> [u8; MAC_LEN] {
    let mut block = [0u8; 64];
    block[..32].copy_from_slice(key);
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    for part in parts {
        inner.update(part);
    }
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    let full: [u8; 32] = outer.finalize().into();
    let mut out = [0u8; MAC_LEN];
    out.copy_from_slice(&full[..MAC_LEN]);
    out
}

/// Constant-time equality for equal-length MACs.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

pub(crate) fn encode(key: &[u8; 32], payload: &CursorPayload) -> String {
    let body = serde_json::to_vec(payload).expect("cursor payload always serializes");
    let mac = hmac16(key, &[PREFIX.as_bytes(), &body]);
    format!(
        "{PREFIX}.{}.{}",
        URL_SAFE_NO_PAD.encode(&body),
        URL_SAFE_NO_PAD.encode(mac)
    )
}

/// Authenticate and parse. Every failure is the fixed `invalid cursor`.
pub(crate) fn decode(key: &[u8; 32], raw: &str) -> Result<CursorPayload, LensError> {
    let mut parts = raw.split('.');
    let (Some(PREFIX), Some(body), Some(mac), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(LensError::InvalidCursor);
    };
    let body = URL_SAFE_NO_PAD
        .decode(body)
        .map_err(|_| LensError::InvalidCursor)?;
    let mac = URL_SAFE_NO_PAD
        .decode(mac)
        .map_err(|_| LensError::InvalidCursor)?;
    let want = hmac16(key, &[PREFIX.as_bytes(), &body]);
    if !ct_eq(&mac, &want) {
        return Err(LensError::InvalidCursor);
    }
    serde_json::from_slice(&body).map_err(|_| LensError::InvalidCursor)
}

#[derive(Serialize)]
struct Canonical<'a> {
    v: u8,
    query: &'a LensQuery,
    requested_sort: LensSort,
    effective_sort: LensSort,
}

/// SHA-256 of the canonical effective lens (requested and effective sort,
/// explicit or frozen season defaults; `limit` and `cursor` excluded),
/// truncated to 64 bits, hex.
pub(crate) fn fingerprint(query: &LensQuery, effective: LensSort) -> String {
    let mut canonical = query.clone();
    canonical.limit = 0;
    canonical.cursor = None;
    let bytes = serde_json::to_vec(&Canonical {
        v: 1,
        query: &canonical,
        requested_sort: query.sort,
        effective_sort: effective,
    })
    .expect("lens query always serializes");
    let digest = Sha256::digest(&bytes);
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];

    fn payload() -> CursorPayload {
        CursorPayload::new(
            "0123456789abcdef".into(),
            LensSort::YearDesc,
            &Position {
                key: Key::Int(2020),
                id: 42,
            },
            None,
        )
    }

    #[test]
    fn hmac_matches_rfc_4231_case_2_prefix() {
        // RFC 4231 test case 2 uses a short key; zero-padding to 32 bytes is
        // the same HMAC key (keys shorter than the block are zero-padded).
        let mut key = [0u8; 32];
        key[..4].copy_from_slice(b"Jefe");
        let mac = hmac16(&key, &[b"what do ya want ", b"for nothing?"]);
        let want = "5bdcc146bf60754e6a042426089575c7";
        let got: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn round_trips_and_rejects_every_tamper() {
        let p = payload();
        let c = encode(&KEY, &p);
        assert!(c.starts_with("lc1."));
        assert_eq!(decode(&KEY, &c).unwrap(), p);
        assert_eq!(
            decode(&[8; 32], &c),
            Err(LensError::InvalidCursor),
            "other key"
        );
        let parts: Vec<&str> = c.split('.').collect();
        // Flip one payload character.
        let mut body: Vec<u8> = parts[1].as_bytes().to_vec();
        body[3] = if body[3] == b'A' { b'B' } else { b'A' };
        let forged = format!("lc1.{}.{}", String::from_utf8(body).unwrap(), parts[2]);
        assert_eq!(decode(&KEY, &forged), Err(LensError::InvalidCursor));
        for bad in [
            "",
            "lc1",
            "lc1..",
            "lc2.e30.AAAA",
            &format!("{c}.x"),
            &format!("lc1.{}.{}", parts[1], "A".repeat(22)),
            &format!("lc1.{}!.{}", parts[1], parts[2]),
        ] {
            assert_eq!(decode(&KEY, bad), Err(LensError::InvalidCursor), "{bad}");
        }
        // A validly signed payload with unknown fields is still rejected.
        let body = br#"{"fp":"x","sort":"year_desc","phase":0,"key":1,"id":1,"extra":1}"#;
        let mac = hmac16(&KEY, &[b"lc1", body]);
        let signed = format!(
            "lc1.{}.{}",
            URL_SAFE_NO_PAD.encode(body),
            URL_SAFE_NO_PAD.encode(mac)
        );
        assert_eq!(decode(&KEY, &signed), Err(LensError::InvalidCursor));
    }

    #[test]
    fn key_type_must_match_sort_and_phase() {
        let mut p = payload();
        assert_eq!(
            p.position().unwrap(),
            Position {
                key: Key::Int(2020),
                id: 42
            }
        );
        p.key = serde_json::Value::String("2020".into());
        assert_eq!(p.position(), Err(LensError::InvalidCursor));
        p.sort = LensSort::TitleAsc;
        assert!(p.position().is_ok());
        p.phase = 1;
        assert_eq!(
            p.position(),
            Err(LensError::InvalidCursor),
            "title has no NULL phase"
        );
        p.sort = LensSort::YearAsc;
        p.key = serde_json::Value::Null;
        assert_eq!(p.position().unwrap().key, Key::Null);
        p.phase = 2;
        assert_eq!(p.position(), Err(LensError::InvalidCursor));
        p.phase = 0;
        p.key = serde_json::json!(1.5);
        assert_eq!(p.position(), Err(LensError::InvalidCursor));
        p.season = Some(AnimeSeason::Fall);
        assert_eq!(
            p.frozen_season(),
            Err(LensError::InvalidCursor),
            "half a default"
        );
    }

    #[test]
    fn fingerprint_covers_the_lens_and_both_sorts_but_not_paging() {
        let q = LensQuery::default();
        let base = fingerprint(&q, LensSort::YearDesc);
        assert_eq!(base.len(), 16);
        let mut paged = q.clone();
        paged.limit = 99;
        paged.cursor = Some("lc1.x.y".into());
        assert_eq!(fingerprint(&paged, LensSort::YearDesc), base);
        let mut other = q.clone();
        other.tags_any = vec!["mecha".into()];
        assert_ne!(fingerprint(&other, LensSort::YearDesc), base);
        let mut rel = q.clone();
        rel.sort = LensSort::Relevance;
        assert_ne!(
            fingerprint(&rel, LensSort::YearDesc),
            base,
            "requested sort is hashed"
        );
        assert_ne!(
            fingerprint(&rel, LensSort::Relevance),
            fingerprint(&rel, LensSort::YearDesc)
        );
        let mut seasoned = q.clone();
        seasoned.season = Some(AnimeSeason::Fall);
        seasoned.season_year = Some(2026);
        assert_ne!(fingerprint(&seasoned, LensSort::YearDesc), base);
    }
}
