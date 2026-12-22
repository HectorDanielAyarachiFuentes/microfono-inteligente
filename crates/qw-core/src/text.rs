//! Punctuation and whitespace cleanup for voice transcripts.

use regex::Regex;
use std::sync::OnceLock;

/// Normalize punctuation spacing without breaking filenames, decimals, or URLs.
pub fn clean_transcript(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    static SPACE_BEFORE_PUNCT: OnceLock<Regex> = OnceLock::new();
    static MISSING_SPACE_SENTENCE: OnceLock<Regex> = OnceLock::new();
    static MISSING_SPACE_CLAUSE: OnceLock<Regex> = OnceLock::new();
    static MULTI_SPACE: OnceLock<Regex> = OnceLock::new();

    let re_before = SPACE_BEFORE_PUNCT
        .get_or_init(|| Regex::new(r"\s+([,.;:!?])").expect("valid SPACE_BEFORE_PUNCT regex"));
    let re_sentence = MISSING_SPACE_SENTENCE.get_or_init(|| {
        Regex::new(r"([.!?])([A-ZÁÉÍÓÚÜÑ¿¡])").expect("valid MISSING_SPACE_SENTENCE regex")
    });
    let re_clause = MISSING_SPACE_CLAUSE.get_or_init(|| {
        Regex::new(r"([,;])([A-Za-zÁÉÍÓÚÜÑáéíóúüñ¿¡])")
            .expect("valid MISSING_SPACE_CLAUSE regex")
    });
    let re_multi =
        MULTI_SPACE.get_or_init(|| Regex::new(r"[ \t]{2,}").expect("valid MULTI_SPACE regex"));

    let s = re_before.replace_all(trimmed, "$1");
    let s = re_sentence.replace_all(&s, "$1 $2");
    let s = re_clause.replace_all(&s, "$1 $2");
    let s = re_multi.replace_all(&s, " ");
    s.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::clean_transcript;

    #[test]
    fn fixes_spacing_preserving_paths_and_numbers() {
        assert_eq!(
            clean_transcript("hola.Bueno ,esto funciona.Aquí 3.14 y config.toml y 1,5"),
            "hola. Bueno, esto funciona. Aquí 3.14 y config.toml y 1,5"
        );
        assert_eq!(
            clean_transcript("¿Cómo anda?Bien!Genial"),
            "¿Cómo anda? Bien! Genial"
        );
        assert_eq!(
            clean_transcript("ver https://antigravity.google y C:\\Users\\test"),
            "ver https://antigravity.google y C:\\Users\\test"
        );
        assert_eq!(clean_transcript("   "), "");
    }
}
