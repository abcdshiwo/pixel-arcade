pub const DEFAULT_PAGE_LIMIT: i64 = 60;
pub const MAX_PAGE_LIMIT: i64 = 100;

/// Normalizes `(page, limit)` query parameters to `(page >= 1, 1 <= limit <= MAX_PAGE_LIMIT, offset)`.
pub fn parse_pagination_lenient(page: Option<i64>, limit: Option<i64>) -> (i64, i64, i64) {
    let page = page.unwrap_or(1).max(1);
    let limit = limit.unwrap_or(DEFAULT_PAGE_LIMIT).clamp(1, MAX_PAGE_LIMIT);
    let offset = (page - 1).saturating_mul(limit);
    (page, limit, offset)
}

/// Escapes SQL `ILIKE ... ESCAPE '\'` wildcard characters so user input matches literally.
pub fn escape_ilike_pattern(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}
