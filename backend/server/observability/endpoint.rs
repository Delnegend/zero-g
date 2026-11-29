//! Friendly names that group request paths in the path filter.
//!
//! A filter value starting with `/` is an exact path; any other value is one of
//! these names and matches every path the name groups.

use toasty::stmt::Expr;

use crate::storage::RequestLog;

/// Name for AGY observation logs, whose paths each end in a unique hash.
const AGY_OBSERVATIONS: &str = "AGY Observations";
/// Path prefix shared by AGY observation logs.
const AGY_PREFIX: &str = "/v1/agy/observations/";

/// API names and the path ending they cover, with or without a provider prefix
/// such as `/codex/{id}` and with or without a trailing slash.
const APIS: [(&str, &str); 5] = [
    ("Chat Completions API", "/v1/chat/completions"),
    ("Responses API", "/v1/responses"),
    ("Messages API", "/v1/messages"),
    ("Count Tokens API", "/v1/messages/count_tokens"),
    ("Decisions API", "/v1/decisions"),
];

/// The friendly name grouping a path, if any.
///
/// Matching ignores ASCII case to agree with SQLite `LIKE` in [`condition`].
pub(super) fn name(path: &str) -> Option<&'static str> {
    let path = path.to_ascii_lowercase();
    if path.starts_with(AGY_PREFIX) {
        return Some(AGY_OBSERVATIONS);
    }
    let path = path.strip_suffix('/').unwrap_or(&path);
    APIS.iter()
        .find(|(_, ending)| path.ends_with(ending))
        .map(|(name, _)| *name)
}

/// The value a path is listed under in the path filter.
pub(super) fn filter_value(path: &str) -> &str {
    name(path).unwrap_or(path)
}

/// Rows whose path is one of the selected filter values.
pub(super) fn condition(values: &[String]) -> Option<Expr<bool>> {
    let path = || RequestLog::fields().path();
    let exact: Vec<String> = values
        .iter()
        .filter(|value| value.starts_with('/'))
        .cloned()
        .collect();
    let mut patterns = Vec::new();
    for value in values {
        if value == AGY_OBSERVATIONS {
            patterns.push(format!("{}%", escape(AGY_PREFIX)));
        } else if let Some((_, ending)) = APIS.iter().find(|(name, _)| name == value) {
            patterns.push(format!("%{}", escape(ending)));
            patterns.push(format!("%{}/", escape(ending)));
        }
    }
    (!exact.is_empty())
        .then(|| path().in_list(exact))
        .into_iter()
        .chain(
            patterns
                .into_iter()
                .map(|pattern| path().like_with_escape(pattern, '\\')),
        )
        .reduce(Expr::or)
}

/// Escape `LIKE` wildcards so the text matches literally.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::name;

    #[test]
    fn groups_api_paths_and_agy_observations() {
        for (path, expected) in [
            ("/v1/messages", Some("Messages API")),
            ("/v1/responses", Some("Responses API")),
            ("/codex/abc/v1/responses/", Some("Responses API")),
            ("/agy/abc/v1/chat/completions", Some("Chat Completions API")),
            ("/v1/messages/count_tokens", Some("Count Tokens API")),
            ("/openrouter/abc/v1/decisions", Some("Decisions API")),
            ("/v1/agy/observations/00c7a9", Some("AGY Observations")),
            ("/v1/messages/other", None),
            ("/v1/responses//", None),
            ("/auth/logout", None),
        ] {
            assert_eq!(name(path), expected, "{path}");
        }
    }
}
