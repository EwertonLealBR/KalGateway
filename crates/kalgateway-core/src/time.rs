use jiff::Timestamp;

/// Current time as an RFC 3339 UTC timestamp with millisecond precision.
pub fn now_rfc3339() -> String {
    format!("{:.3}", Timestamp::now())
}

#[cfg(test)]
mod tests {
    use super::now_rfc3339;

    #[test]
    fn timestamps_are_utc_with_millisecond_precision() {
        let stamp = now_rfc3339();
        assert_eq!(stamp.len(), 24, "{stamp}");
        assert_eq!(&stamp[19..20], ".", "{stamp}");
        assert!(stamp.ends_with('Z'), "{stamp}");
        assert!(stamp.parse::<jiff::Timestamp>().is_ok(), "{stamp}");
    }
}
