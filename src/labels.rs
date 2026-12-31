use crate::error::AppError;
pub fn normalize(values: Vec<String>) -> Result<Vec<String>, AppError> {
    let mut out = Vec::new();
    for value in values {
        let label = value.trim().to_ascii_lowercase();
        if label.is_empty()
            || label.len() > 64
            || !label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
        {
            return Err(AppError::Validation("labels must contain 1-64 ASCII letters, digits, hyphens, underscores, dots or colons".into()));
        }
        out.push(label);
    }
    out.sort();
    out.dedup();
    if out.len() > 32 {
        return Err(AppError::Validation(
            "a task may have at most 32 labels".into(),
        ));
    }
    Ok(out)
}
pub fn parse(text: &str) -> Result<Vec<String>, AppError> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    normalize(text.split(',').map(str::to_owned).collect())
}
pub fn filter(label: Option<&str>) -> Result<Option<String>, AppError> {
    label
        .map(|v| normalize(vec![v.into()]).map(|mut v| v.remove(0)))
        .transpose()
}
