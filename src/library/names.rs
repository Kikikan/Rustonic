//! Names for sorting and indexing: without leading articles and accents, so Ákos sits under A.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// The articles Subsonic servers ignore by default. Apps get the same list from `getIndexes`.
pub const IGNORED_ARTICLES: &[&str] = &["The", "El", "La", "Los", "Las", "Le", "Les"];

/// Lower case, without accents and without a leading article.
pub fn sort_name(name: &str) -> String {
    fold(strip_article(name.trim()))
}

/// The name as people read it when sorting: without a leading article, such as "Beatles".
pub fn display_sort_name(name: &str) -> &str {
    strip_article(name.trim())
}

/// Removes one leading article, unless nothing would be left.
fn strip_article(name: &str) -> &str {
    for article in IGNORED_ARTICLES {
        let Some(rest) = name.get(..article.len()).zip(name.get(article.len()..)) else {
            continue;
        };
        let (start, rest) = rest;
        if start.eq_ignore_ascii_case(article) && rest.starts_with(' ') {
            let rest = rest.trim_start();
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    name
}

/// Lower case without accents: decomposes each letter and drops the combining marks.
pub fn fold(text: &str) -> String {
    text.nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn articles_and_accents_are_ignored() {
        assert_eq!(sort_name("The Beatles"), "beatles");
        assert_eq!(sort_name("the  beatles"), "beatles");
        assert_eq!(sort_name("Les Négresses Vertes"), "negresses vertes");
        assert_eq!(sort_name("Ákos"), "akos");
        assert_eq!(sort_name("Ődön és Ürge"), "odon es urge");
        assert_eq!(sort_name("Theatre of Tragedy"), "theatre of tragedy");
        assert_eq!(sort_name("The"), "the");
        assert_eq!(sort_name("The "), "the");
        assert_eq!(sort_name("Lana Del Rey"), "lana del rey");
        assert_eq!(sort_name("Кино"), "кино");
        assert_eq!(sort_name("坂本龍一"), "坂本龍一");
        assert_eq!(sort_name("Ｆｕｌｌ"), "full");
        assert_eq!(sort_name(" Él"), "el");
    }

    #[test]
    fn multibyte_names_shorter_than_an_article_do_not_panic() {
        assert_eq!(sort_name("Á"), "a");
        assert_eq!(sort_name("Éé"), "ee");
        assert_eq!(sort_name("Lé x"), "le x");
    }
}
