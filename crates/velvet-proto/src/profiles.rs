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
    #[serde(default)]
    pub is_kids: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_maturity: Option<MaturityCeiling>,
    #[serde(default)]
    pub unrated_policy: UnratedPolicy,
    #[serde(default)]
    pub source_policy: SourcePolicy,
    #[serde(default)]
    pub pin_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin_length: Option<u8>,
    #[serde(default)]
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
}
