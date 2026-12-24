use std::borrow::Cow;

/// The UI language chosen when the process starts. A later selection applies on relaunch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    English,
    Spanish,
    French,
    German,
    BrazilianPortuguese,
}

impl Language {
    pub fn from_code(code: Option<&str>) -> Self {
        match code {
            Some("es") => Self::Spanish,
            Some("fr") => Self::French,
            Some("de") => Self::German,
            Some("pt-BR") => Self::BrazilianPortuguese,
            _ => Self::English,
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Spanish => "es",
            Self::French => "fr",
            Self::German => "de",
            Self::BrazilianPortuguese => "pt-BR",
        }
    }
    pub fn guide_filename(self) -> &'static str {
        match self {
            Self::English => "setup-guide.html",
            Self::Spanish => "setup-guide.es.html",
            Self::French => "setup-guide.fr.html",
            Self::German => "setup-guide.de.html",
            Self::BrazilianPortuguese => "setup-guide.pt-BR.html",
        }
    }
    fn catalogue(self) -> Option<&'static str> {
        Some(match self {
            Self::English => return None,
            Self::Spanish => include_str!("../../ui/locales/es.js"),
            Self::French => include_str!("../../ui/locales/fr.js"),
            Self::German => include_str!("../../ui/locales/de.js"),
            Self::BrazilianPortuguese => include_str!("../../ui/locales/pt-BR.js"),
        })
    }
    /// Native text outside the webview (the tray menu) in the panel's own translation, so the
    /// two never disagree. A missing entry reads in English.
    pub fn text(self, english: &'static str) -> Cow<'static, str> {
        let Some(catalogue) = self.catalogue() else {
            return Cow::Borrowed(english);
        };
        let Ok(key) = serde_json::to_string(english) else {
            return Cow::Borrowed(english);
        };
        catalogue
            .find(&format!("\n  {key}: "))
            .and_then(|at| {
                let rest = &catalogue[at + key.len() + 5..];
                serde_json::Deserializer::from_str(rest)
                    .into_iter::<String>()
                    .next()?
                    .ok()
            })
            .map_or(Cow::Borrowed(english), Cow::Owned)
    }
    pub fn page(self, html: &'static str) -> Cow<'static, str> {
        let Some(catalogue) = self.catalogue() else {
            return Cow::Borrowed(html);
        };
        Cow::Owned(
            html.replacen(
                r#"<html lang="en">"#,
                &format!(r#"<html lang="{}">"#, self.code()),
                1,
            )
            .replacen("/*__MORA_CATALOGUE__*/", catalogue, 1),
        )
    }
}

// unit: launch language selection without changing Windows' language.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selected_guide_and_catalogue_follow_the_launch_language() {
        let source = r#"<html lang="en"><script>/*__MORA_CATALOGUE__*/</script></html>"#;
        for code in ["en", "es", "fr", "de", "pt-BR"] {
            let lang = Language::from_code(Some(code));
            assert_eq!(lang.code(), code);
            let guide = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../guide")
                .join(lang.guide_filename());
            assert!(std::fs::read_to_string(guide)
                .unwrap()
                .contains(&format!(r#"<html lang="{code}">"#)));
            let page = lang.page(source);
            assert_eq!(
                page.matches("window.MoraTranslations").count(),
                usize::from(code != "en")
            );
            assert!(page.contains(&format!(r#"<html lang="{code}">"#)));
        }
        assert_eq!(Language::from_code(Some("../unknown")), Language::English);
    }
    #[test]
    fn native_text_reads_the_panel_catalogue() {
        assert_eq!(Language::German.text("Back to live"), "Zurück zum Livebild");
        assert_eq!(Language::English.text("Back to live"), "Back to live");
        assert_eq!(
            Language::French.text("not a catalogue entry"),
            "not a catalogue entry"
        );
    }
}
