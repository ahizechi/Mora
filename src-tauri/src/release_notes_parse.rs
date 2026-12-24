//! Customer notes for one version, read from CHANGELOG.md text.
//!
//! Shared with build.rs, which runs it at build time so the binary embeds only this
//! build's bullets and none of the older changelog. Keep it dependency-free.

/// The bullets for `version`: its `### What's new` list when present, otherwise every
/// bullet in its section. Prereleases read `[Unreleased]`; build metadata is ignored.
pub fn notes(changelog: &str, version: &str) -> Vec<String> {
    let release = version.split('+').next().unwrap_or(version);
    let heading = format!(
        "## [{}]",
        if release.contains('-') {
            "Unreleased"
        } else {
            release
        }
    );
    let mut section = changelog.lines().skip_while(|line| {
        !line
            .strip_prefix(&heading)
            .is_some_and(|tail| tail.is_empty() || tail.starts_with(" - "))
    });
    section.next();
    let lines: Vec<_> = section
        .take_while(|line| !line.starts_with("## "))
        .collect();
    let curated = lines
        .iter()
        .position(|line| line.trim() == "### What's new");
    let lines: Vec<_> = if let Some(start) = curated {
        lines[start + 1..]
            .iter()
            .copied()
            .take_while(|line| !line.starts_with('#'))
            .collect()
    } else {
        lines
    };
    let mut notes: Vec<String> = Vec::new();
    for line in lines {
        if let Some(bullet) = line
            .strip_prefix("- ")
            .filter(|text| !text.trim().is_empty())
        {
            notes.push(bullet.trim().into());
        } else if line.starts_with("  ") && !line.trim().is_empty() {
            if let Some(note) = notes.last_mut() {
                note.push(' ');
                note.push_str(line.trim());
            }
        }
    }
    notes
}
