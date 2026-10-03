//! The form of an error code.

/// Whether `code` is kebab-case: words of lowercase ASCII letters and digits
/// joined by single hyphens.
#[must_use]
pub fn is_kebab(code: &str) -> bool {
    code.split('-').all(|word| {
        !word.is_empty()
            && word
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::is_kebab;

    #[test]
    fn kebab_case_is_lowercase_words_joined_by_single_hyphens() {
        for code in [
            "busy",
            "invalid-input",
            "tool-verification-failed",
            "http2-refused",
            "a-1",
        ] {
            assert!(is_kebab(code), "{code}");
        }
        for code in [
            "",
            "-",
            "two_words",
            "InvalidInput",
            "invalid--input",
            "-invalid",
            "invalid-",
            "invalid input",
            "ungültig",
        ] {
            assert!(!is_kebab(code), "{code:?}");
        }
    }
}
