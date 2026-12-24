//! What may be shown of a URL that can hold a secret.

/// The text without the user part of a URL.
pub fn strip_url_userinfo(value: &str) -> String {
    let Some(scheme_at) = value.find("://") else {
        return value.to_string();
    };
    let rest_start = scheme_at + 3;
    let rest = &value[rest_start..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at) = authority.rfind('@') else {
        return value.to_string();
    };
    format!(
        "{}{}{}",
        &value[..rest_start],
        &authority[at + 1..],
        &rest[authority_end..]
    )
}

/// Replace every URL query value with `redacted` (keys kept). A bare query
/// item and any fragment are redacted whole (either may be a secret).
pub fn redact_url_query(value: &str) -> String {
    let Some(start) = value.find(['?', '#']) else {
        return value.to_string();
    };
    let (head, tail) = value.split_at(start);
    let (query, fragment) = match tail.find('#') {
        Some(at) => (&tail[..at], &tail[at..]),
        None => (tail, ""),
    };
    let mut out = head.to_string();
    if let Some(query) = query.strip_prefix('?') {
        let items: Vec<String> = query
            .split('&')
            .filter(|item| !item.is_empty())
            .map(|item| match item.split_once('=') {
                Some((key, _)) => format!("{key}=redacted"),
                None => "redacted".to_string(),
            })
            .collect();
        out.push('?');
        out.push_str(&items.join("&"));
    }
    if !fragment.is_empty() {
        out.push_str("#redacted");
    }
    out
}
