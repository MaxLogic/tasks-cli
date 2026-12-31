//! Bounds shared by PostgreSQL queries and mutations.
use crate::{
    model::{BODY_MAX_BYTES, RULES_MAX_BYTES, TITLE_MAX_CHARS},
    AppError,
};

/// Most task IDs one `show` call accepts; matches the list page limit.
pub const MAX_SHOW_IDS: usize = 100;

pub(crate) fn validate_limit(limit: usize) -> Result<usize, AppError> {
    if (1..=100).contains(&limit) {
        Ok(limit)
    } else {
        Err(AppError::Validation(format!(
            "invalid limit {limit}: the list limit must be between 1 and 100; pass --limit with a value in that range"
        )))
    }
}

pub(crate) fn validate_title_body(who: &str, title: &str, body: &str) -> Result<(), AppError> {
    let title_len = title.chars().count();
    if title_len == 0 {
        return Err(AppError::Validation(format!(
            "{who}: the title is empty; provide a non-empty title"
        )));
    }
    if title_len > TITLE_MAX_CHARS {
        return Err(AppError::Validation(format!(
            "{who}: the title has {title_len} characters; the limit is {TITLE_MAX_CHARS}. Shorten the title"
        )));
    }
    if body.len() > BODY_MAX_BYTES {
        return Err(AppError::Validation(format!(
            "{who}: the body has {} bytes; the limit is {BODY_MAX_BYTES}. Trim the body",
            body.len()
        )));
    }
    Ok(())
}

pub(crate) fn validate_rules(who: &str, body: &str) -> Result<(), AppError> {
    if body.len() > RULES_MAX_BYTES {
        return Err(AppError::Validation(format!(
            "{who}: the shared rules have {} bytes; the limit is {RULES_MAX_BYTES}. Trim the rules.",
            body.len()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_limits_use_characters_for_titles_and_bytes_for_bodies() {
        assert!(validate_title_body("test", &"ł".repeat(TITLE_MAX_CHARS), "body").is_ok());
        assert!(validate_title_body("test", "", "body").is_err());
        assert!(validate_title_body("test", &"x".repeat(TITLE_MAX_CHARS + 1), "body").is_err());
        assert!(validate_title_body("test", "title", &"ł".repeat(BODY_MAX_BYTES / 2 + 1)).is_err());
        assert!(validate_rules("test", &"x".repeat(RULES_MAX_BYTES)).is_ok());
        assert!(validate_rules("test", &"x".repeat(RULES_MAX_BYTES + 1)).is_err());
    }
}
