//! Offline customer notes for this exact build.
use serde::Serialize;

// unit: release notes chosen per build version, which a test cannot change on the built binary.
#[cfg(test)]
#[path = "release_notes_parse.rs"]
mod parse;

#[derive(Serialize)]
pub struct ReleaseNotes {
    pub version: String,
    pub notes: Vec<String>,
}

/// This build's customer bullets, one per line, extracted from CHANGELOG.md by build.rs.
/// Only these lines are compiled into the binary, never the rest of the changelog.
const BUNDLED: &str = include_str!(concat!(env!("OUT_DIR"), "/release-notes.txt"));

pub fn current() -> ReleaseNotes {
    ReleaseNotes {
        version: env!("CARGO_PKG_VERSION").into(),
        notes: BUNDLED.lines().map(Into::into).collect(),
    }
}

// unit: release notes chosen per build version, which a test cannot change on the built binary.
#[cfg(test)]
mod tests {
    use super::parse::notes;
    use super::*;
    const CHANGELOG: &str = "## [Unreleased]\n### What's new\n- Remember chat keys.\n- Français · Português\n### Fixed\n- Internal details.\n\n## [2.3.20] - 2026-11-30\n- Wrong release.\n\n## [2.3.2] - 2026-11-28\n### Fixed\n- Send video\n  to both outputs.\n\n## [2.3.1]\n- Older notes.\n";

    #[test]
    fn published_notes_match_the_exact_version_and_join_wrapped_bullets() {
        assert_eq!(notes(CHANGELOG, "2.3.2"), ["Send video to both outputs."]);
        assert!(notes(CHANGELOG, "2.3.200").is_empty());
    }

    #[test]
    fn prereleases_use_curated_pending_notes_without_leaking_internal_sections() {
        assert_eq!(
            notes(CHANGELOG, "2.4.0-rc.1"),
            ["Remember chat keys.", "Français · Português"]
        );
    }

    #[test]
    fn stable_build_metadata_does_not_select_pending_notes() {
        assert_eq!(
            notes(CHANGELOG, "2.3.2+local-build.1"),
            ["Send video to both outputs."]
        );
    }

    #[test]
    fn released_curated_notes_stay_with_their_release() {
        let released = CHANGELOG.replace("## [Unreleased]", "## [2.4.0] - 2026-12-01");
        assert_eq!(
            notes(&released, "2.4.0"),
            ["Remember chat keys.", "Français · Português"]
        );
        assert!(notes(&released, "2.4.1").is_empty());
    }

    #[test]
    fn bundled_notes_are_available_without_io_and_identify_the_installed_build() {
        let notes = current();
        assert_eq!(notes.version, env!("CARGO_PKG_VERSION"));
        assert!(
            !notes.notes.is_empty(),
            "The candidate must bundle real customer notes"
        );
    }

    #[test]
    fn the_binary_embeds_only_this_builds_customer_notes() {
        // Older changelog entries carry internal history that must not ship inside mora.exe.
        assert!(
            !BUNDLED.contains("## "),
            "the bundled notes must not carry changelog headings or other releases"
        );
        assert_eq!(BUNDLED.lines().count(), current().notes.len());
        assert_eq!(
            current().notes,
            notes(
                include_str!("../../CHANGELOG.md"),
                env!("CARGO_PKG_VERSION")
            )
        );
    }
}
