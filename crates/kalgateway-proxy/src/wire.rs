//! Avoid a full JSON tree when an OpenAI body only needs an alias substitution.
use super::*;
use serde_json::value::RawValue;

#[derive(serde::Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    model: &'a RawValue,
    #[serde(default)]
    stream: bool,
}

fn parse(body: &Bytes) -> Option<(String, Envelope<'_>)> {
    // Serde structs also accept positional arrays. Only objects can name a model.
    if !body.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    // Validate UTF-8 even inside ignored strings. Duplicate model/stream fields
    // fall back to the canonical parser and are never passed through verbatim.
    let envelope: Envelope = serde_json::from_str(std::str::from_utf8(body).ok()?).ok()?;
    let name = serde_json::from_str(envelope.model.get()).ok()?;
    Some((name, envelope))
}
fn rewrite(body: &Bytes, raw: &RawValue, alias: &str, upstream: &str) -> Option<Bytes> {
    if alias == upstream {
        return Some(body.clone());
    }
    let encoded = serde_json::to_vec(upstream).ok()?;
    // RawValue is borrowed from this exact input, including its opening quote.
    let start = (raw.get().as_ptr() as usize).checked_sub(body.as_ptr() as usize)?;
    let end = start.checked_add(raw.get().len())?;
    let mut bytes = Vec::with_capacity(body.len() - raw.get().len() + encoded.len());
    bytes.extend_from_slice(body.get(..start)?);
    bytes.extend_from_slice(&encoded);
    bytes.extend_from_slice(body.get(end..)?);
    Some(bytes.into())
}
pub(super) fn prepare(body: &Bytes, rt: &Runtime) -> Option<(String, Bytes, bool)> {
    let (name, envelope) = parse(body)?;
    if rt.route(&name).is_some() {
        return None;
    }
    let (model, key) = rt.resolve(&name)?;
    if !matches!(
        key.provider,
        Provider::OpenAi | Provider::OpenAiCompatible | Provider::AzureOpenAi
    ) || !model.guardrails.is_empty()
        || model.cache.is_some()
    {
        return None;
    }
    let bytes = rewrite(body, envelope.model, &name, &model.upstream_model)?;
    Some((name, bytes, envelope.stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_top_level_alias_changes() {
        let body =
            Bytes::from_static(br#"{"data":{"model":"a"},"mo\u0064el":"\u0061","stream":true}"#);
        let (name, env) = parse(&body).unwrap();
        assert!(env.stream);
        let bytes = rewrite(&body, env.model, &name, "new\"model").unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["model"], "new\"model");
        assert_eq!(value["data"]["model"], "a");
    }
    #[test]
    fn ambiguous_or_invalid_envelopes_never_pass_through() {
        for body in [
            r#"{"model":"a","mo\u0064el":"b"}"#,
            r#"{"model":"a","stream":false,"stream":true}"#,
            r#"{"model":"a"} junk"#,
            r#"{"model":4}"#,
            r#"["a",true]"#,
        ] {
            assert!(parse(&Bytes::from_static(body.as_bytes())).is_none());
        }
    }
}
