//! Validation and segment encoding for `ifg api` paths.
//!
//! The input path is relative to the selected instance's `/api/v1/`. Literal
//! segments keep valid percent-escapes, unsafe bytes are encoded, and the
//! `{owner}`, `{repo}` and `{branch}` placeholders are replaced with
//! percent-encoded values (a branch with `/` stays one segment). Paths that
//! could leave `/api/v1/` or that carry fragments are rejected.

/// Context values for expanding path placeholders.
#[derive(Debug, Default, Clone, Copy)]
pub struct PathPlaceholders<'a> {
    pub owner: Option<&'a str>,
    pub repo: Option<&'a str>,
    pub branch: Option<&'a str>,
}

/// Which context lookups a path template needs before resolving it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PathNeeds {
    pub owner_repo: bool,
    pub branch: bool,
}

pub fn placeholder_needs(path: &str) -> PathNeeds {
    let (raw_path, query) = match path.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (path, None),
    };
    let has_owner = |text: &str| text.contains("{owner}") || text.contains("{repo}");
    PathNeeds {
        owner_repo: has_owner(raw_path) || query.is_some_and(has_owner),
        branch: raw_path.contains("{branch}") || query.is_some_and(|q| q.contains("{branch}")),
    }
}

#[derive(Clone, Copy)]
enum PlaceholderKind {
    Owner,
    Repo,
    Branch,
}

/// Resolve placeholders, validate traversal and encode path segments. The
/// returned path has no leading slash and is joined to `/api/v1/` by the
/// client.
pub fn resolve_api_path(template: &str, values: &PathPlaceholders<'_>) -> Result<String, String> {
    if template.is_empty() {
        return Err("invalid API path: path must not be empty".into());
    }
    if template.chars().any(char::is_control) {
        return Err("invalid API path: control characters are not allowed".into());
    }
    if template.contains('#') {
        return Err(
            "invalid API path: '#' fragments are not allowed; percent-encode it as %23".into(),
        );
    }
    let (raw_path, raw_query) = match template.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (template, None),
    };
    if raw_path.contains('\\') {
        return Err("invalid API path: backslashes are not allowed".into());
    }
    if raw_path.contains("://") || raw_path.starts_with("//") {
        return Err("invalid API path: must stay under /api/v1/".into());
    }
    let mut trimmed = raw_path.trim_start_matches('/');
    if let Some(rest) = trimmed.strip_prefix("api/v1/") {
        trimmed = rest;
    }
    if trimmed.is_empty() || trimmed == "api/v1" {
        return Err("invalid API path: path must not be empty".into());
    }
    // Backslashes are rejected above, but encoded backslashes and parent
    // segments (including multiply-encoded dots) are rejected per segment.
    let mut segments = Vec::new();
    for segment in trimmed.split('/') {
        if !segment.is_empty() && segment_has_traversal(segment) {
            return Err(
                "invalid API path: parent segments are not allowed and the path must stay under /api/v1/"
                    .into(),
            );
        }
        segments.push(resolve_segment(segment, values)?);
    }
    let mut out = segments.join("/");
    if let Some(query) = raw_query {
        out.push('?');
        out.push_str(&resolve_query(query, values)?);
    }
    Ok(out)
}

fn segment_has_traversal(segment: &str) -> bool {
    let mut current = segment.to_string();
    for _ in 0..4 {
        if current.contains('\\') {
            return true;
        }
        let decoded = percent_decode_lossy(&current);
        if decoded.chars().any(char::is_control) {
            return true;
        }
        if decoded
            .replace('\\', "/")
            .split('/')
            .any(|part| part == "." || part == "..")
        {
            return true;
        }
        if decoded == current {
            break;
        }
        current = decoded;
    }
    false
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn placeholder_value(
    kind: PlaceholderKind,
    values: &PathPlaceholders<'_>,
) -> Result<String, String> {
    let (value, token, hint) = match kind {
        PlaceholderKind::Owner => (
            values.owner,
            "{owner}",
            "a repository context (-R OWNER/NAME or a git checkout)",
        ),
        PlaceholderKind::Repo => (
            values.repo,
            "{repo}",
            "a repository context (-R OWNER/NAME or a git checkout)",
        ),
        PlaceholderKind::Branch => (values.branch, "{branch}", "a checked-out git branch"),
    };
    let value =
        value.ok_or_else(|| format!("invalid API path: placeholder {token} needs {hint}"))?;
    if value.is_empty() || value == "." || value == ".." || value.chars().any(char::is_control) {
        return Err(format!(
            "invalid API path: placeholder {token} has an invalid value"
        ));
    }
    Ok(value.to_string())
}

fn resolve_segment(segment: &str, values: &PathPlaceholders<'_>) -> Result<String, String> {
    let mut out = String::with_capacity(segment.len());
    let mut rest = segment;
    while !rest.is_empty() {
        let next = find_placeholder(rest);
        let Some((index, kind, length)) = next else {
            out.push_str(&encode_literal_piece(rest));
            break;
        };
        out.push_str(&encode_literal_piece(&rest[..index]));
        let value = placeholder_value(kind, values)?;
        encode_placeholder_value(&value, &mut out);
        rest = &rest[index + length..];
    }
    Ok(out)
}

fn find_placeholder(text: &str) -> Option<(usize, PlaceholderKind, usize)> {
    const TOKENS: [(&str, PlaceholderKind); 3] = [
        ("{owner}", PlaceholderKind::Owner),
        ("{repo}", PlaceholderKind::Repo),
        ("{branch}", PlaceholderKind::Branch),
    ];
    let mut best: Option<(usize, PlaceholderKind, usize)> = None;
    for (token, kind) in TOKENS {
        if let Some(index) = text.find(token) {
            if best.is_none_or(|(current, _, _)| index < current) {
                best = Some((index, kind, token.len()));
            }
        }
    }
    best
}

fn resolve_query(query: &str, values: &PathPlaceholders<'_>) -> Result<String, String> {
    let mut out = String::with_capacity(query.len());
    let mut rest = query;
    while !rest.is_empty() {
        let Some((index, kind, length)) = find_placeholder(rest) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..index]);
        let value = placeholder_value(kind, values)?;
        let encoded: String = url::form_urlencoded::byte_serialize(value.as_bytes()).collect();
        out.push_str(&encoded);
        rest = &rest[index + length..];
    }
    Ok(out)
}

/// Encode bytes that are unsafe in a literal path segment while preserving
/// existing valid percent escapes and path-safe punctuation.
fn encode_literal_piece(piece: &str) -> String {
    let bytes = piece.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%' {
            if index + 2 < bytes.len()
                && hex_value(bytes[index + 1]).is_some()
                && hex_value(bytes[index + 2]).is_some()
            {
                out.push('%');
                out.push(bytes[index + 1] as char);
                out.push(bytes[index + 2] as char);
                index += 3;
                continue;
            }
            out.push_str("%25");
            index += 1;
            continue;
        }
        if is_path_literal_byte(byte) {
            out.push(byte as char);
        } else {
            push_percent(byte, &mut out);
        }
        index += 1;
    }
    out
}

fn is_path_literal_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.'
                | b'_'
                | b'~'
                | b'!'
                | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b'@'
                | b':'
        )
}

fn encode_placeholder_value(value: &str, out: &mut String) {
    for &byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            push_percent(byte, out);
        }
    }
}

fn push_percent(byte: u8, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(HEX[(byte >> 4) as usize] as char);
    out.push(HEX[(byte & 0x0f) as usize] as char);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_literal_segments_and_preserves_existing_escapes() {
        assert_eq!(
            resolve_api_path("repos/alice/demo/contents/中文 文件", &Default::default()).unwrap(),
            "repos/alice/demo/contents/%E4%B8%AD%E6%96%87%20%E6%96%87%E4%BB%B6"
        );
        assert_eq!(
            resolve_api_path("/api/v1/a%20b/c%2Fd?q=中文", &Default::default()).unwrap(),
            "a%20b/c%2Fd?q=中文"
        );
        assert_eq!(
            resolve_api_path("repos/alice/demo", &Default::default()).unwrap(),
            "repos/alice/demo"
        );
    }

    #[test]
    fn placeholders_are_encoded_per_segment() {
        let values = PathPlaceholders {
            owner: Some("alice"),
            repo: Some("demo"),
            branch: Some("feature/中文 x"),
        };
        assert_eq!(
            resolve_api_path(
                "repos/{owner}/{repo}/branches/{branch}/x?ref={branch}",
                &values
            )
            .unwrap(),
            "repos/alice/demo/branches/feature%2F%E4%B8%AD%E6%96%87%20x/x?ref=feature%2F%E4%B8%AD%E6%96%87+x"
        );
        assert_eq!(
            placeholder_needs("repos/{owner}/{repo}/x?ref={branch}"),
            PathNeeds {
                owner_repo: true,
                branch: true
            }
        );
        assert_eq!(placeholder_needs("users/me"), PathNeeds::default());
        let missing = resolve_api_path("repos/{owner}/{repo}", &Default::default()).unwrap_err();
        assert!(missing.contains("{owner}"), "{missing}");
    }

    #[test]
    fn rejects_traversal_schemes_fragments_and_controls() {
        for path in [
            "../health",
            "repos/../../users",
            "%2e%2e/health",
            "repos/.%2e/users",
            "repos/%252e%252e/users",
            "repos/%2e%2e%2fusers",
            "repos\\..\\users",
            "repos/%5c..%5cusers",
            "users/me#frag",
            "http://evil.invalid/api/v1/x",
            "//evil.invalid/api/v1/x",
            "users/me\nx",
            "users/\0me",
            "",
            "api/v1/",
        ] {
            assert!(
                resolve_api_path(path, &Default::default()).is_err(),
                "{path}"
            );
        }
    }

    #[test]
    fn literal_placeholder_like_braces_are_encoded() {
        assert_eq!(
            resolve_api_path("users/{unknown}/x", &Default::default()).unwrap(),
            "users/%7Bunknown%7D/x"
        );
    }
}
