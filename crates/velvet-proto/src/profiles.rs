//! Device selection is temporary. Profile identifiers survive renames and are
//! never reused. Profiles carry viewing preferences, parental restrictions,
//! and display-safe PIN status. The brain enforces policy and owns PIN storage.
use serde::{Deserialize, Serialize};

pub const EVERYONE: &str = "household";
pub const GUEST: &str = "guest";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceMatching {
    Exact,
    #[default]
    Balanced,
    Flexible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaturityCeiling {
    G,
    #[serde(rename = "tv_y7")]
    TvY7,
    Pg,
    #[serde(rename = "pg_13")]
    Pg13,
    R,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnratedPolicy {
    #[default]
    Allow,
    AllowInAllowedLibraries,
    Block,
}

impl UnratedPolicy {
    pub fn is_allow(&self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// An omitted list permits all libraries. An empty list permits none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SourcePolicy {
    pub allow_external_sources: bool,
    pub allow_catalog_search: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_local_libraries: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_adapter_libraries: Option<Vec<String>>,
}

impl Default for SourcePolicy {
    fn default() -> Self {
        Self {
            allow_external_sources: true,
            allow_catalog_search: true,
            allowed_local_libraries: None,
            allowed_adapter_libraries: None,
        }
    }
}

impl SourcePolicy {
    pub fn is_unrestricted(&self) -> bool {
        self.allow_external_sources
            && self.allow_catalog_search
            && self.allowed_local_libraries.is_none()
            && self.allowed_adapter_libraries.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub avatar: String,
    pub color: String,
    pub source_matching: SourceMatching,
    pub audio_mode: String,
    #[serde(default)]
    pub audio_language: Option<String>,
    #[serde(default)]
    pub subtitle_language: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_kids: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_maturity: Option<MaturityCeiling>,
    #[serde(default, skip_serializing_if = "UnratedPolicy::is_allow")]
    pub unrated_policy: UnratedPolicy,
    #[serde(default, skip_serializing_if = "SourcePolicy::is_unrestricted")]
    pub source_policy: SourcePolicy,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pin_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_length: Option<u8>,
    #[serde(default, skip_serializing_if = "crate::is_zero_u64")]
    pub policy_rev: u64,
}

impl Profile {
    pub fn everyone() -> Self {
        Self {
            id: EVERYONE.into(),
            name: "Everyone".into(),
            avatar: "initials".into(),
            color: "oxblood".into(),
            source_matching: SourceMatching::Balanced,
            // Anime historically defaults to original audio with subtitles.
            audio_mode: "sub".into(),
            audio_language: None,
            subtitle_language: None,
            is_kids: false,
            max_maturity: None,
            unrated_policy: UnratedPolicy::Allow,
            source_policy: SourcePolicy::default(),
            pin_required: false,
            pin_length: None,
            policy_rev: 0,
        }
    }

    pub fn is_restricted(&self) -> bool {
        self.is_kids
            || self.max_maturity.is_some()
            || !matches!(self.unrated_policy, UnratedPolicy::Allow)
            || !self.source_policy.is_unrestricted()
    }

    pub fn guest() -> Self {
        Self {
            id: GUEST.into(),
            name: "Guest night".into(),
            avatar: "moon".into(),
            color: "teal".into(),
            ..Self::everyone()
        }
    }

    pub fn audience(&self) -> crate::Audience {
        match self.id.as_str() {
            EVERYONE => crate::Audience::default(),
            GUEST => crate::Audience {
                kind: crate::AudienceKind::Guest,
                ..Default::default()
            },
            _ => crate::Audience {
                kind: crate::AudienceKind::Viewer,
                name: Some(self.name.clone()),
                profile_id: Some(self.id.clone()),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Profiles {
    pub profiles: Vec<Profile>,
    pub active_id: String,
    pub default_id: String,
    /// Same room snapshot as active_id. Absent when no room is selected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_rev: Option<u64>,
    #[serde(default)]
    pub parental_pin_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parental_pin_length: Option<u8>,
    #[serde(default)]
    pub active_restricted: bool,
    /// Proof that this browser entered the PIN of the viewer it just chose without a TV.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSourcesInventory {
    pub local_libraries: Vec<LocalLibrarySummary>,
    pub adapters: Vec<AdapterSourceSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalLibrarySummary {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterSourceSummary {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub libraries: Vec<AdapterLibraryEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterLibraryEntry {
    pub key: String,
    pub name: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct PinUnlockResponse {
    pub token: String,
    pub expires_in_secs: u64,
    pub scope_profile_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_one_profiles_remain_unrestricted() {
        let old = serde_json::json!({
            "id": "household", "name": "Everyone", "avatar": "initials",
            "color": "oxblood", "source_matching": "balanced", "audio_mode": "sub"
        });
        let profile: Profile = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(profile, Profile::everyone());
        assert!(!profile.is_restricted());
        let profiles: Profiles = serde_json::from_value(serde_json::json!({
            "profiles": [old], "active_id": EVERYONE, "default_id": EVERYONE
        }))
        .unwrap();
        assert_eq!(profiles.profiles, [profile]);
        assert!(!profiles.parental_pin_configured && !profiles.active_restricted);
        assert_eq!(profiles.parental_pin_length, None);
        let partial: SourcePolicy =
            serde_json::from_str(r#"{"allowed_local_libraries":[]}"#).unwrap();
        assert!(partial.allow_external_sources && partial.allow_catalog_search);
        assert!(!partial.is_unrestricted());
    }

    #[test]
    fn ceiling_wire_names_and_order() {
        use MaturityCeiling::*;
        let levels = [G, TvY7, Pg, Pg13, R];
        assert!(levels.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(
            serde_json::to_string(&levels).unwrap(),
            r#"["g","tv_y7","pg","pg_13","r"]"#
        );
    }

    #[test]
    fn stable_id_survives_rename_and_old_senders_keep_their_viewer_key() {
        let mut sam = Profile {
            id: "profile:7".into(),
            name: "Sam".into(),
            ..Profile::everyone()
        };
        let before = sam.audience().viewer_id();
        sam.name = "Ash".into();
        assert_eq!(before, sam.audience().viewer_id());
        let old: crate::Audience =
            serde_json::from_str(r#"{"kind":"viewer","name":"Sam"}"#).unwrap();
        assert_eq!(old.viewer_id().as_deref(), Some("viewer:sam"));
        assert_eq!(Profile::guest().audience().viewer_id(), None);
    }

    #[test]
    fn default_parental_fields_omit_on_wire_while_restrictions_and_nonzero_rev_roundtrip() {
        // 1. Default unrestricted profile omits all new parental fields and round-trips identically.
        let everyone = Profile::everyone();
        let everyone_json = serde_json::to_value(&everyone).unwrap();
        let obj = everyone_json.as_object().unwrap();
        for omitted in [
            "is_kids",
            "max_maturity",
            "unrated_policy",
            "source_policy",
            "pin_required",
            "pin_length",
            "policy_rev",
        ] {
            assert!(
                !obj.contains_key(omitted),
                "expected {omitted} omitted on default profile"
            );
        }
        assert_eq!(
            serde_json::from_value::<Profile>(everyone_json).unwrap(),
            everyone
        );

        // 2. Explicit restrictions (including empty library allow-list) serialize and round-trip.
        let restricted = Profile {
            id: "profile:kid".into(),
            name: "Robin".into(),
            is_kids: true,
            max_maturity: Some(MaturityCeiling::Pg),
            unrated_policy: UnratedPolicy::Block,
            source_policy: SourcePolicy {
                allow_external_sources: true,
                allow_catalog_search: true,
                allowed_local_libraries: Some(vec![]),
                allowed_adapter_libraries: None,
            },
            pin_required: true,
            pin_length: Some(4),
            policy_rev: 2,
            ..Profile::everyone()
        };
        let restricted_json = serde_json::to_value(&restricted).unwrap();
        assert_eq!(restricted_json["is_kids"], true);
        assert_eq!(restricted_json["max_maturity"], "pg");
        assert_eq!(restricted_json["unrated_policy"], "block");
        assert_eq!(
            restricted_json["source_policy"]["allowed_local_libraries"],
            serde_json::json!([])
        );
        assert_eq!(restricted_json["pin_required"], true);
        assert_eq!(restricted_json["pin_length"], 4);
        assert_eq!(restricted_json["policy_rev"], 2);
        assert_eq!(
            serde_json::from_value::<Profile>(restricted_json).unwrap(),
            restricted
        );

        // 3. Relaxed profile with nonzero policy_rev keeps policy_rev on the wire while omitting defaults.
        let relaxed = Profile {
            id: "profile:kid".into(),
            name: "Robin".into(),
            policy_rev: 3,
            ..Profile::everyone()
        };
        let relaxed_json = serde_json::to_value(&relaxed).unwrap();
        let relaxed_obj = relaxed_json.as_object().unwrap();
        for omitted in [
            "is_kids",
            "max_maturity",
            "unrated_policy",
            "source_policy",
            "pin_required",
            "pin_length",
        ] {
            assert!(
                !relaxed_obj.contains_key(omitted),
                "expected {omitted} omitted on relaxed profile"
            );
        }
        assert_eq!(relaxed_json["policy_rev"], 3);
        assert_eq!(
            serde_json::from_value::<Profile>(relaxed_json).unwrap(),
            relaxed
        );

        // 4. Roster capability flags remain explicitly serialized on Profiles.
        let roster = Profiles {
            profiles: vec![Profile::everyone(), Profile::guest()],
            active_id: EVERYONE.into(),
            default_id: EVERYONE.into(),
            room_rev: None,
            parental_pin_configured: false,
            parental_pin_length: None,
            active_restricted: false,
            viewer_token: None,
        };
        let roster_json = serde_json::to_value(&roster).unwrap();
        assert_eq!(roster_json["parental_pin_configured"], false);
        assert_eq!(roster_json["active_restricted"], false);
        assert!(roster_json.get("viewer_token").is_none());
    }
}
