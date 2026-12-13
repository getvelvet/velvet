//! Device selection is temporary. Profile identifiers survive renames and are
//! never reused. A profile is a viewing preference, not an access boundary.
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
        }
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
}

#[cfg(test)]
mod tests {
    use super::*;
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
