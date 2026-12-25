//! Choice of the language of the user interface.

/// Languages with a translation in `lang/`, besides English.
const TRANSLATIONS: &[&str] = &["es"];

/// The translation to use, or an empty string for English.
///
/// Follows the gettext variables, read through `var`.
pub fn select(var: impl Fn(&str) -> Option<String>) -> &'static str {
    let set = |name| var(name).filter(|value| !value.is_empty());
    let Some(locale) = set("LC_ALL")
        .or_else(|| set("LC_MESSAGES"))
        .or_else(|| set("LANG"))
    else {
        return "";
    };
    // `LANGUAGE` lists preferences, but is ignored with the C locale.
    let preferences = match set("LANGUAGE") {
        Some(list) if !matches!(code(&locale), "C" | "POSIX") => list,
        _ => locale,
    };

    for language in preferences.split(':').map(code) {
        if language == "en" {
            break;
        }
        if let Some(translation) = TRANSLATIONS.iter().find(|t| **t == language) {
            return translation;
        }
    }
    ""
}

/// The language of a locale such as `es_AR.UTF-8`.
fn code(locale: &str) -> &str {
    locale.split(['_', '.', '@']).next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(variables: &[(&str, &str)]) -> &'static str {
        select(|name| {
            let found = variables.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| value.to_string())
        })
    }

    #[test]
    fn follows_the_system_locale() {
        assert_eq!(with(&[("LANG", "es_AR.UTF-8")]), "es");
        assert_eq!(with(&[("LANG", "es_ES"), ("LC_ALL", "en_US.UTF-8")]), "");
        assert_eq!(with(&[("LC_MESSAGES", "es"), ("LANG", "en_US")]), "es");
    }

    #[test]
    fn falls_back_to_english() {
        assert_eq!(with(&[]), "");
        assert_eq!(with(&[("LANG", "fr_FR.UTF-8")]), "");
        assert_eq!(with(&[("LANG", "C.UTF-8"), ("LANGUAGE", "es")]), "");
    }

    #[test]
    fn uses_the_preference_list() {
        let list = |list| with(&[("LANG", "en_US.UTF-8"), ("LANGUAGE", list)]);
        assert_eq!(list("fr:es_ES:en"), "es");
        assert_eq!(list("en_GB:es"), "");
    }

    #[test]
    fn translates_every_text_of_the_interface() {
        let interface = include_str!("../ui/main.slint");
        let spanish = include_str!("../lang/es/LC_MESSAGES/kua.po");
        let texts = interface.split("@tr(\"").skip(1);

        for text in texts.map(|rest| rest.split('"').next().unwrap()) {
            let entry = format!("msgid \"{text}\"");
            let mut lines = spanish.lines().skip_while(|line| *line != entry);
            let translation = lines.nth(1).unwrap_or_default();
            assert!(
                translation.starts_with("msgstr \"") && translation != "msgstr \"\"",
                "no Spanish translation for {text:?}"
            );
        }
    }
}
