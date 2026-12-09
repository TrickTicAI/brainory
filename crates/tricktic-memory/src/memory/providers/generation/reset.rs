//! Only typed HTTP reset metadata crosses into durable account state.
pub(super) fn headers(headers: &reqwest::header::HeaderMap) -> Option<i64> {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    if let Some(value) = headers.get("retry-after").and_then(|v| v.to_str().ok()) {
        if let Ok(seconds) = value.parse::<u32>() {
            return Some(now + i64::from(seconds));
        }
        if let Ok(date) =
            time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc2822)
        {
            return Some(date.unix_timestamp().max(now));
        }
    }
    [
        "x-ratelimit-reset",
        "anthropic-ratelimit-requests-reset",
        "anthropic-ratelimit-tokens-reset",
    ]
    .into_iter()
    .filter_map(|key| {
        let value = headers.get(key)?.to_str().ok()?;
        value.parse::<i64>().ok().or_else(|| {
            time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
                .ok()
                .map(|v| v.unix_timestamp())
        })
    })
    .filter(|v| *v > now)
    .max()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reset_metadata_honors_seconds_dates_and_rejects_text() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("retry-after", "7200".parse().unwrap());
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        assert!((now + 7200..=now + 7201).contains(&headers(&h).unwrap()));
        h.insert(
            "retry-after",
            "Wed, 21 Oct 2037 07:28:00 +0000".parse().unwrap(),
        );
        assert!(headers(&h).unwrap() > now + 7200);
        h.insert("retry-after", "unknown provider text".parse().unwrap());
        assert_eq!(headers(&h), None);
        h.insert(
            "anthropic-ratelimit-requests-reset",
            "2037-10-21T07:28:00Z".parse().unwrap(),
        );
        assert!(headers(&h).unwrap() > now + 7200);
    }
}
