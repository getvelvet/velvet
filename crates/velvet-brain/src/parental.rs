//! Shared parental policy for discovery and playback. A title decision says
//! whether any source can be considered. Check each candidate separately.
use velvet_db::TitleParentalEvidence;
use velvet_proto::profiles::{MaturityCeiling, Profile, UnratedPolicy};

/// Qualify only title identities for policy lookups. Keep the original
/// media ID for playback, provider requests and history.
pub(crate) fn playback_id(
    id: &str,
    season: Option<u16>,
    episode: Option<u16>,
) -> std::borrow::Cow<'_, str> {
    let id = id.trim();
    if let (Some(s), Some(e), Some((kind, raw))) = (season, episode, id.split_once(':'))
        && matches!(
            kind,
            "series" | "anime" | "show" | "tv" | "work" | "al" | "anilist" | "imdb"
        )
        && !raw.contains(':')
    {
        return format!("{id}:{s}:{e}").into();
    }
    id.into()
}

pub(crate) fn episode_number(episode: Option<u16>, unit: Option<u32>) -> Option<u16> {
    episode.or_else(|| u16::try_from(unit?).ok().filter(|&n| n != 0))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RatingLevel {
    G = 0,
    TvY7 = 1,
    Pg = 2,
    Pg13 = 3,
    R = 4,
    Adult = 5,
}

impl From<MaturityCeiling> for RatingLevel {
    fn from(value: MaturityCeiling) -> Self {
        match value {
            MaturityCeiling::G => Self::G,
            MaturityCeiling::TvY7 => Self::TvY7,
            MaturityCeiling::Pg => Self::Pg,
            MaturityCeiling::Pg13 => Self::Pg13,
            MaturityCeiling::R => Self::R,
        }
    }
}

/// Match complete labels only. Unknown labels go through the profile's
/// unrated policy, never through the lowest rating bucket.
pub fn normalize_certification(raw: &str) -> Option<RatingLevel> {
    use RatingLevel::*;
    let upper = raw.trim().to_ascii_uppercase();
    let mut label = upper.as_str();
    loop {
        if let Some(rest) = label.strip_prefix("RATED ") {
            label = rest.trim_start();
        } else if let Some((prefix, rest)) = label.split_once(':')
            && matches!(
                prefix.trim(),
                "US" | "USA"
                    | "UK"
                    | "GB"
                    | "DE"
                    | "CA"
                    | "AU"
                    | "FR"
                    | "JP"
                    | "BR"
                    | "MPAA"
                    | "BBFC"
                    | "FSK"
            )
        {
            label = rest.trim_start();
        } else {
            break;
        }
    }
    Some(match label {
        "G" | "TV-Y" | "TV-G" | "U" | "FSK 0" | "0" | "C" | "TP" | "L" | "ALL" | "0+" => G,
        "TV-Y7" | "TV-Y7-FV" | "FSK 6" | "6" | "C8" | "C8+" | "7+" => TvY7,
        "PG" | "TV-PG" | "10" | "10+" => Pg,
        "PG-13" | "PG13" | "TV-14" | "12" | "12A" | "FSK 12" | "14A" | "14+" | "M" | "PG12"
        | "14" | "12+" | "13+" => Pg13,
        "R" | "TV-MA" | "15" | "FSK 16" | "MA15+" | "16" | "R15+" | "16+" => R,
        "NC-17" | "X" | "18" | "FSK 18" | "18A" | "18+" | "R18+" | "RX" | "AO" => Adult,
        "NR" | "NOT RATED" | "UNRATED" | "N/A" | "APPROVED" | "PASSED" | "" => return None,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockReason {
    ExceedsMaturityCeiling,
    UnratedBlocked,
    SourceNotAllowed,
    LibraryNotAllowed,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TitleEvidence<'a> {
    pub certification: Option<&'a str>,
    /// Additional certifications observed across catalog, works, local folders,
    /// and media-server adapters. Evaluation picks the strictest recognized level.
    pub certifications: &'a [String],
    pub local_libraries: &'a [String],
    /// Whole adapter ids and fully qualified adapter_id/library_key strings.
    pub adapter_libraries: &'a [String],
}

impl<'a> From<&'a TitleParentalEvidence> for TitleEvidence<'a> {
    fn from(value: &'a TitleParentalEvidence) -> Self {
        Self {
            certification: value.certification.as_deref(),
            certifications: &value.certifications,
            local_libraries: &value.local_libraries,
            adapter_libraries: &value.adapter_libraries,
        }
    }
}

pub fn local_library_allowed(profile: &Profile, library_id: &str) -> bool {
    profile
        .source_policy
        .allowed_local_libraries
        .as_ref()
        .is_none_or(|allowed| allowed.iter().any(|id| id == library_id))
}

/// Candidate keys are the adapter's raw library keys, without its id prefix.
pub fn adapter_library_allowed(
    profile: &Profile,
    adapter_id: &str,
    library_keys: &[String],
) -> bool {
    profile
        .source_policy
        .allowed_adapter_libraries
        .as_ref()
        .is_none_or(|allowed| {
            allowed.iter().any(|entry| {
                entry == adapter_id
                    || entry
                        .strip_prefix(adapter_id)
                        .and_then(|rest| rest.strip_prefix('/'))
                        .is_some_and(|key| !key.is_empty() && library_keys.iter().any(|k| k == key))
            })
        })
}

pub fn external_sources_allowed(profile: &Profile) -> bool {
    profile.source_policy.allow_external_sources
}

pub fn catalog_search_allowed(profile: &Profile) -> bool {
    profile.source_policy.allow_catalog_search
}

pub fn evaluate_title(profile: &Profile, evidence: &TitleEvidence<'_>) -> Result<(), BlockReason> {
    use BlockReason::*;
    if !profile.is_restricted() {
        return Ok(());
    }
    let rating = evidence
        .certification
        .into_iter()
        .chain(evidence.certifications.iter().map(String::as_str))
        .filter_map(normalize_certification)
        .max();
    if let (Some(level), Some(max)) = (rating, profile.max_maturity)
        && level > RatingLevel::from(max)
    {
        return Err(ExceedsMaturityCeiling);
    }
    let sources = &profile.source_policy;
    let backing = [
        (
            evidence.local_libraries,
            sources.allowed_local_libraries.as_deref(),
        ),
        (
            evidence.adapter_libraries,
            sources.allowed_adapter_libraries.as_deref(),
        ),
    ];
    let explicit = || {
        backing.iter().any(|(ids, list)| {
            list.is_some_and(|allowed| ids.iter().any(|id| allowed.contains(id)))
        })
    };
    if rating.is_none() {
        match profile.unrated_policy {
            UnratedPolicy::Block => return Err(UnratedBlocked),
            UnratedPolicy::AllowInAllowedLibraries if !explicit() => return Err(UnratedBlocked),
            _ => {}
        }
    }
    if !external_sources_allowed(profile)
        && !explicit()
        && !backing
            .iter()
            .any(|(ids, list)| list.is_none() && !ids.is_empty())
    {
        return Err(if backing.iter().all(|(ids, _)| ids.is_empty()) {
            SourceNotAllowed
        } else {
            LibraryNotAllowed
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::profiles::SourcePolicy;

    #[test]
    fn international_certification_bands() {
        use RatingLevel::*;
        for (level, labels) in [
            (G, "G TV-Y TV-G U C TP L ALL 0+"),
            (TvY7, "TV-Y7 TV-Y7-FV C8 7+"),
            (Pg, "PG TV-PG 10"),
            (Pg13, "PG-13 TV-14 12 12A 14A 14+ M PG12 14 12+ 13+"),
            (R, "R TV-MA 15 MA15+ 16 R15+ 16+"),
            (Adult, "NC-17 X 18 18A 18+ R18+ Rx AO"),
        ] {
            for label in labels.split_whitespace() {
                assert_eq!(normalize_certification(label), Some(level), "{label}");
            }
        }
        for (raw, level) in [
            ("FSK 0", G),
            ("FSK 6", TvY7),
            ("de: FSK 12", Pg13),
            ("FSK 16", R),
            ("FSK 18", Adult),
            (" US: Rated pg-13 ", Pg13),
            ("Rated R", R),
            ("UK:12A", Pg13),
        ] {
            assert_eq!(normalize_certification(raw), Some(level), "{raw}");
        }
        for unknown in [
            "NR",
            "Not Rated",
            "Unrated",
            "N/A",
            "Approved",
            "Passed",
            "",
            "   ",
            "Gory",
            "PG-130",
            "junk:G",
            "US:",
        ] {
            assert_eq!(normalize_certification(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn only_an_explicit_library_exempts_unrated_titles() {
        let mut profile = Profile {
            is_kids: true,
            max_maturity: Some(MaturityCeiling::Pg),
            unrated_policy: UnratedPolicy::AllowInAllowedLibraries,
            ..Profile::everyone()
        };
        let local = ["family".into()];
        let adapter = ["a".into(), "a/7".into()];
        let mut evidence = TitleEvidence {
            local_libraries: &local,
            adapter_libraries: &adapter,
            certification: Some("NR"),
            ..Default::default()
        };
        assert_eq!(
            evaluate_title(&profile, &evidence),
            Err(BlockReason::UnratedBlocked)
        );
        profile.source_policy.allowed_local_libraries = Some(vec!["family".into()]);
        assert_eq!(evaluate_title(&profile, &evidence), Ok(()));
        evidence.certification = Some("TV-MA");
        assert_eq!(
            evaluate_title(&profile, &evidence),
            Err(BlockReason::ExceedsMaturityCeiling)
        );
        evidence.certification = None;
        profile.source_policy.allowed_local_libraries = Some(vec![]);
        assert_eq!(
            evaluate_title(&profile, &evidence),
            Err(BlockReason::UnratedBlocked)
        );
        profile.source_policy.allowed_adapter_libraries = Some(vec!["a/7".into()]);
        assert_eq!(evaluate_title(&profile, &evidence), Ok(()));
        profile.unrated_policy = UnratedPolicy::Block;
        assert_eq!(
            evaluate_title(&profile, &evidence),
            Err(BlockReason::UnratedBlocked)
        );
        evidence.certification = Some("PG");
        assert_eq!(evaluate_title(&profile, &evidence), Ok(()));
    }

    #[test]
    fn source_gate_checks_each_candidate_and_distinguishes_empty_lists() {
        let mut profile = Profile {
            source_policy: SourcePolicy {
                allow_external_sources: false,
                allow_catalog_search: false,
                allowed_local_libraries: Some(vec!["kids".into()]),
                allowed_adapter_libraries: Some(vec!["jf/1".into(), "all".into()]),
            },
            ..Profile::everyone()
        };
        assert!(!external_sources_allowed(&profile) && !catalog_search_allowed(&profile));
        assert!(local_library_allowed(&profile, "kids"));
        assert!(!local_library_allowed(&profile, "kids2"));
        assert!(adapter_library_allowed(&profile, "jf", &["1".into()]));
        assert!(!adapter_library_allowed(&profile, "jf", &["10".into()]));
        assert!(!adapter_library_allowed(&profile, "j", &["1".into()]));
        assert!(adapter_library_allowed(&profile, "all", &[]));
        assert!(!adapter_library_allowed(&profile, "jf", &[]));
        assert_eq!(
            evaluate_title(&profile, &TitleEvidence::default()),
            Err(BlockReason::SourceNotAllowed)
        );
        let ids = ["other".into()];
        let evidence = TitleEvidence {
            local_libraries: &ids,
            ..Default::default()
        };
        assert_eq!(
            evaluate_title(&profile, &evidence),
            Err(BlockReason::LibraryNotAllowed)
        );
        profile.source_policy.allowed_local_libraries = None;
        assert_eq!(evaluate_title(&profile, &evidence), Ok(()));
    }

    #[test]
    fn unrestricted_or_pin_only_needs_no_evidence() {
        let mut p = Profile::everyone();
        p.pin_required = true;
        assert!(!p.is_restricted());
        assert_eq!(evaluate_title(&p, &TitleEvidence::default()), Ok(()));
        let adult = TitleEvidence {
            certification: Some("NC-17"),
            ..Default::default()
        };
        assert_eq!(evaluate_title(&p, &adult), Ok(()));
        p.max_maturity = Some(MaturityCeiling::R);
        assert_eq!(
            evaluate_title(&p, &adult),
            Err(BlockReason::ExceedsMaturityCeiling)
        );
    }

    #[test]
    fn conflicting_certifications_always_pick_strictest_regardless_of_order() {
        let kids = Profile {
            is_kids: true,
            max_maturity: Some(MaturityCeiling::Pg),
            unrated_policy: UnratedPolicy::AllowInAllowedLibraries,
            ..Profile::everyone()
        };
        let g_then_r = ["G".to_string(), "R".to_string()];
        let r_then_g = ["R".to_string(), "G".to_string()];
        for certs in [&g_then_r, &r_then_g] {
            assert_eq!(
                evaluate_title(
                    &kids,
                    &TitleEvidence {
                        certification: Some("G"),
                        certifications: certs,
                        ..Default::default()
                    }
                ),
                Err(BlockReason::ExceedsMaturityCeiling)
            );
        }
        let only_g = ["G".to_string()];
        assert_eq!(
            evaluate_title(
                &kids,
                &TitleEvidence {
                    certification: Some("R"),
                    certifications: &only_g,
                    ..Default::default()
                }
            ),
            Err(BlockReason::ExceedsMaturityCeiling)
        );
    }
}
