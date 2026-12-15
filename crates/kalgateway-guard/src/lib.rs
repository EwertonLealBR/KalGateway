//! Guardrails for KalGateway.
//!
//! A guardrail is a small policy: rules that look for keywords, regular
//! expressions or personal data in what a client sends and in what an upstream
//! answers. In block mode a matching block rule refuses the call and a
//! redaction rule rewrites the text; in monitor mode nothing is changed and
//! every match is reported.

use kalgateway_core::{
    Error, GuardrailAction, GuardrailMatcher, GuardrailMode, GuardrailRule, GuardrailSpec, Result,
};
use regex::{Regex, RegexBuilder};
use serde_json::Value;

/// Which side of a call a rule applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Input,
    Output,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::Input => "input",
            Direction::Output => "output",
        }
    }
}

/// A rule that matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub rule: String,
    pub action: GuardrailAction,
}

/// What a guardrail decided about one body.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Decision {
    /// The rewritten body, when a redaction rule changed something.
    pub body: Option<Value>,
    /// Every rule that matched, in policy order.
    pub hits: Vec<Hit>,
    /// The block rule that refuses the call, in block mode.
    pub blocked_by: Option<Hit>,
}

/// What matched text is replaced with.
pub const REDACTED: &str = "[redacted]";

/// A compiled expression is capped so a careless pattern cannot eat memory.
const MAX_REGEX_BYTES: usize = 1 << 20;

// Built-in matchers are heuristics: they catch the common shapes of personal
// data and are not a substitute for a dedicated detector.
const EMAIL: &str = r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}";
const PHONE: &str = r"\+?\d[\d ().-]{7,}\d";
const SSN: &str = r"\b\d{3}-\d{2}-\d{4}\b";
const CARD: &str = r"\b(?:\d[ -]?){13,19}\b";

#[derive(Debug)]
struct CompiledRule {
    name: String,
    action: GuardrailAction,
    regex: Regex,
}

impl CompiledRule {
    fn compile(rule: &GuardrailRule) -> Result<Self> {
        let pattern = match (rule.matcher, rule.pattern.as_deref().map(str::trim)) {
            (GuardrailMatcher::Keyword, Some(pattern)) => {
                format!("(?i){}", regex::escape(pattern))
            }
            (GuardrailMatcher::Regex, Some(pattern)) => pattern.to_string(),
            (GuardrailMatcher::Email, None) => EMAIL.to_string(),
            (GuardrailMatcher::Phone, None) => PHONE.to_string(),
            (GuardrailMatcher::Ssn, None) => SSN.to_string(),
            (GuardrailMatcher::Card, None) => CARD.to_string(),
            (matcher, pattern) => {
                return Err(Error::Invalid(format!(
                    "rule {}: {matcher:?} does not accept pattern {pattern:?}",
                    rule.name
                )));
            }
        };
        let regex = RegexBuilder::new(&pattern)
            .size_limit(MAX_REGEX_BYTES)
            .build()
            .map_err(|err| Error::Invalid(format!("rule {}: {err}", rule.name)))?;
        Ok(Self {
            name: rule.name.clone(),
            action: rule.action,
            regex,
        })
    }

    fn matches(&self, text: &str) -> bool {
        self.regex.is_match(text)
    }

    fn redact(&self, text: &str) -> String {
        self.regex.replace_all(text, REDACTED).into_owned()
    }
}

/// A guardrail ready to run on the request path.
#[derive(Debug)]
pub struct CompiledGuardrail {
    name: String,
    mode: GuardrailMode,
    input: Vec<CompiledRule>,
    output: Vec<CompiledRule>,
}

impl CompiledGuardrail {
    /// Compile a stored spec. A pattern that does not compile is an error here,
    /// so the control API can refuse it before it reaches the request path.
    pub fn compile(name: &str, spec: &GuardrailSpec) -> Result<Self> {
        spec.validate()?;
        Ok(Self {
            name: name.to_string(),
            mode: spec.mode,
            input: spec
                .input
                .iter()
                .map(CompiledRule::compile)
                .collect::<Result<_>>()?,
            output: spec
                .output
                .iter()
                .map(CompiledRule::compile)
                .collect::<Result<_>>()?,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn checks_output(&self) -> bool {
        !self.output.is_empty()
    }

    pub fn mode(&self) -> GuardrailMode {
        self.mode
    }

    /// Apply the guardrail to one request or response body.
    pub fn apply(&self, direction: Direction, body: &Value) -> Decision {
        let rules = match direction {
            Direction::Input => &self.input,
            Direction::Output => &self.output,
        };
        let pointers = prose_pointers(direction, body);
        let texts: Vec<&str> = pointers
            .iter()
            .filter_map(|pointer| body.pointer(pointer).and_then(Value::as_str))
            .collect();

        let hits: Vec<Hit> = rules
            .iter()
            .filter(|rule| texts.iter().any(|text| rule.matches(text)))
            .map(|rule| Hit {
                rule: rule.name.clone(),
                action: rule.action,
            })
            .collect();
        if hits.is_empty() {
            return Decision::default();
        }

        let blocked_by = match self.mode {
            GuardrailMode::Block => hits
                .iter()
                .find(|hit| hit.action == GuardrailAction::Block)
                .cloned(),
            GuardrailMode::Monitor => None,
        };

        let mut decision = Decision {
            body: None,
            hits,
            blocked_by,
        };
        if self.mode != GuardrailMode::Block || decision.blocked_by.is_some() {
            return decision;
        }

        let redactors: Vec<&CompiledRule> = rules
            .iter()
            .filter(|rule| rule.action == GuardrailAction::Redact)
            .collect();
        if redactors.is_empty() {
            return decision;
        }
        let mut rewritten = body.clone();
        for pointer in &pointers {
            if let Some(Value::String(text)) = rewritten.pointer_mut(pointer) {
                for rule in &redactors {
                    *text = rule.redact(text);
                }
            }
        }
        decision.body = Some(rewritten);
        decision
    }
}

/// JSON pointers to every prose string of a body, in a fixed order.
///
/// Reading and rewriting both walk this list, so a rewrite always lands on
/// the string that was inspected.
pub fn prose_pointers(direction: Direction, body: &Value) -> Vec<String> {
    let mut out = Vec::new();
    match direction {
        Direction::Input => {
            if let Some(messages) = body.get("messages").and_then(Value::as_array) {
                for (index, message) in messages.iter().enumerate() {
                    if let Some(content) = message.get("content") {
                        content_pointers(content, &format!("/messages/{index}/content"), &mut out);
                    }
                }
            }
            if let Some(system) = body.get("system") {
                content_pointers(system, "/system", &mut out);
            }
            for key in ["instructions", "template", "suffix"] {
                if body[key].is_string() {
                    out.push(format!("/{key}"));
                }
            }
            for key in ["systemInstruction", "system_instruction"] {
                content_pointers(&body[key]["parts"], &format!("/{key}/parts"), &mut out);
            }
            if let Some(contents) = body["contents"].as_array() {
                for (i, item) in contents.iter().enumerate() {
                    content_pointers(&item["parts"], &format!("/contents/{i}/parts"), &mut out);
                }
            }
            for key in ["prompt", "input"] {
                if let Some(value) = body.get(key) {
                    string_pointers(value, &format!("/{key}"), &mut out);
                }
            }
        }
        Direction::Output => {
            if let Some(choices) = body.get("choices").and_then(Value::as_array) {
                for (index, choice) in choices.iter().enumerate() {
                    if let Some(content) = choice
                        .get("message")
                        .and_then(|message| message.get("content"))
                    {
                        content_pointers(
                            content,
                            &format!("/choices/{index}/message/content"),
                            &mut out,
                        );
                    }
                    if choice.get("text").is_some_and(Value::is_string) {
                        out.push(format!("/choices/{index}/text"));
                    }
                }
            }
            for pointer in [
                "/output",
                "/output/message/content",
                "/message/content",
                "/response",
                "/text",
            ] {
                if let Some(value) = body.pointer(pointer) {
                    content_pointers(value, pointer, &mut out);
                }
            }
            if let Some(candidates) = body["candidates"].as_array() {
                for (i, item) in candidates.iter().enumerate() {
                    content_pointers(
                        &item["content"]["parts"],
                        &format!("/candidates/{i}/content/parts"),
                        &mut out,
                    );
                }
            }
            if let Some(content) = body.get("content") {
                content_pointers(content, "/content", &mut out);
            }
            if body.get("completion").is_some_and(Value::is_string) {
                out.push("/completion".to_string());
            }
        }
    }
    out
}

/// Message content: a string, or the text and nested content of its parts.
fn content_pointers(value: &Value, prefix: &str, out: &mut Vec<String>) {
    match value {
        Value::String(_) => out.push(prefix.to_string()),
        Value::Array(parts) => {
            for (index, part) in parts.iter().enumerate() {
                let path = format!("{prefix}/{index}");
                match part {
                    Value::String(_) => out.push(path),
                    Value::Object(map) => {
                        if map.get("text").is_some_and(Value::is_string) {
                            out.push(format!("{path}/text"));
                        }
                        if let Some(inner) = map.get("content") {
                            content_pointers(inner, &format!("{path}/content"), out);
                        }
                    }
                    _ => {}
                }
            }
        }
        Value::Object(map) if map.get("text").is_some_and(Value::is_string) => {
            out.push(format!("{prefix}/text"));
        }
        _ => {}
    }
}

/// The prompt or input of the older endpoints: a string or nested arrays of them.
fn string_pointers(value: &Value, prefix: &str, out: &mut Vec<String>) {
    match value {
        Value::String(_) => out.push(prefix.to_string()),
        Value::Object(map) => {
            if let Some(content) = map.get("content") {
                content_pointers(content, &format!("{prefix}/content"), out);
            }
            if map.get("text").is_some_and(Value::is_string) {
                out.push(format!("{prefix}/text"));
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                string_pointers(item, &format!("{prefix}/{index}"), out);
            }
        }
        _ => {}
    }
}

/// The prose strings of a body, in the order `prose_pointers` reports them.
pub fn prose(direction: Direction, body: &Value) -> Vec<String> {
    prose_pointers(direction, body)
        .into_iter()
        .filter_map(|pointer| {
            body.pointer(&pointer)
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

/// Replace one prose string. False when the pointer no longer names a string.
pub fn set_prose(body: &mut Value, pointer: &str, text: &str) -> bool {
    match body.pointer_mut(pointer) {
        Some(Value::String(current)) => {
            *current = text.to_string();
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{prose, prose_pointers, set_prose, CompiledGuardrail, Direction, REDACTED};
    use kalgateway_core::{
        GuardrailAction, GuardrailMatcher, GuardrailMode, GuardrailRule, GuardrailSpec,
    };
    use serde_json::{json, Value};

    fn rule(
        name: &str,
        matcher: GuardrailMatcher,
        pattern: Option<&str>,
        action: GuardrailAction,
    ) -> GuardrailRule {
        GuardrailRule {
            name: name.into(),
            matcher,
            pattern: pattern.map(str::to_string),
            action,
        }
    }

    fn guardrail(
        mode: GuardrailMode,
        input: Vec<GuardrailRule>,
        output: Vec<GuardrailRule>,
    ) -> CompiledGuardrail {
        CompiledGuardrail::compile(
            "test",
            &GuardrailSpec {
                mode,
                input,
                output,
                plugins: Vec::new(),
            },
        )
        .expect("compile")
    }

    fn request(text: &str) -> Value {
        json!({
            "model": "alpha",
            "messages": [{ "role": "user", "content": text }],
        })
    }

    #[test]
    fn a_keyword_rule_blocks_whatever_the_case() {
        let policy = guardrail(
            GuardrailMode::Block,
            vec![rule(
                "secret",
                GuardrailMatcher::Keyword,
                Some("Hunter2"),
                GuardrailAction::Block,
            )],
            Vec::new(),
        );
        let decision = policy.apply(Direction::Input, &request("my password is hUnTeR2"));
        assert_eq!(decision.blocked_by.expect("blocked").rule, "secret");
        assert!(decision.body.is_none(), "a blocked call is not rewritten");

        let clean = policy.apply(Direction::Input, &request("hello there"));
        assert!(clean.hits.is_empty());
        assert!(clean.blocked_by.is_none());
    }

    #[test]
    fn monitor_mode_reports_without_changing_anything() {
        let policy = guardrail(
            GuardrailMode::Monitor,
            vec![rule(
                "pii",
                GuardrailMatcher::Email,
                None,
                GuardrailAction::Redact,
            )],
            Vec::new(),
        );
        let decision = policy.apply(Direction::Input, &request("write to me@example.com"));
        assert_eq!(decision.hits.len(), 1);
        assert!(decision.blocked_by.is_none());
        assert!(decision.body.is_none(), "monitor mode never rewrites");
    }

    #[test]
    fn redaction_rewrites_prose_and_leaves_the_rest_alone() {
        let policy = guardrail(
            GuardrailMode::Block,
            vec![rule(
                "pii",
                GuardrailMatcher::Email,
                None,
                GuardrailAction::Redact,
            )],
            Vec::new(),
        );
        let decision = policy.apply(Direction::Input, &request("write to me@example.com"));
        let body = decision.body.expect("rewritten");
        assert_eq!(
            body["messages"][0]["content"],
            format!("write to {REDACTED}")
        );
        assert_eq!(body["model"], "alpha", "the model field is not prose");
    }

    #[test]
    fn built_in_matchers_find_common_personal_data() {
        let policy = guardrail(
            GuardrailMode::Block,
            vec![
                rule(
                    "card",
                    GuardrailMatcher::Card,
                    None,
                    GuardrailAction::Redact,
                ),
                rule("ssn", GuardrailMatcher::Ssn, None, GuardrailAction::Redact),
                rule(
                    "phone",
                    GuardrailMatcher::Phone,
                    None,
                    GuardrailAction::Redact,
                ),
            ],
            Vec::new(),
        );
        let decision = policy.apply(
            Direction::Input,
            &request("card 4111 1111 1111 1111, ssn 123-45-6789, phone +1 555 234 5678"),
        );
        let body = decision.body.expect("rewritten");
        let text = body["messages"][0]["content"].as_str().expect("text");
        assert!(!text.contains("4111"), "{text}");
        assert!(!text.contains("123-45-6789"), "{text}");
        assert!(text.contains(REDACTED), "{text}");
    }

    #[test]
    fn output_rules_read_what_the_upstream_wrote() {
        let policy = guardrail(
            GuardrailMode::Block,
            Vec::new(),
            vec![rule(
                "pii",
                GuardrailMatcher::Email,
                None,
                GuardrailAction::Redact,
            )],
        );
        let openai = json!({
            "choices": [{ "message": { "role": "assistant", "content": "mail me@example.com" } }],
        });
        let decision = policy.apply(Direction::Output, &openai);
        assert_eq!(
            decision.body.expect("rewritten")["choices"][0]["message"]["content"],
            format!("mail {REDACTED}")
        );

        let anthropic = json!({ "content": [{ "type": "text", "text": "mail me@example.com" }] });
        let decision = policy.apply(Direction::Output, &anthropic);
        assert_eq!(
            decision.body.expect("rewritten")["content"][0]["text"],
            format!("mail {REDACTED}")
        );
    }

    #[test]
    fn a_block_rule_on_the_output_refuses_the_answer() {
        let policy = guardrail(
            GuardrailMode::Block,
            Vec::new(),
            vec![rule(
                "leak",
                GuardrailMatcher::Regex,
                Some("sk-[a-z0-9]+"),
                GuardrailAction::Block,
            )],
        );
        let body = json!({ "choices": [{ "message": { "content": "here: sk-abc123" } }] });
        let decision = policy.apply(Direction::Output, &body);
        assert_eq!(decision.blocked_by.expect("blocked").rule, "leak");
    }

    #[test]
    fn a_pattern_that_does_not_compile_is_refused() {
        let spec = GuardrailSpec {
            mode: GuardrailMode::Block,
            input: vec![rule(
                "broken",
                GuardrailMatcher::Regex,
                Some("("),
                GuardrailAction::Block,
            )],
            output: Vec::new(),
            plugins: Vec::new(),
        };
        assert!(CompiledGuardrail::compile("test", &spec).is_err());
    }

    #[test]
    fn pointers_and_rewrites_line_up() {
        let mut body = json!({
            "model": "alpha",
            "messages": [
                { "role": "system", "content": "be brief" },
                { "role": "user", "content": [{ "type": "text", "text": "hello" }, "plain"] },
                { "role": "assistant", "content": null },
            ],
            "system": "sys",
            "prompt": ["one", ["two"]],
        });
        let pointers = prose_pointers(Direction::Input, &body);
        assert_eq!(
            pointers,
            vec![
                "/messages/0/content",
                "/messages/1/content/0/text",
                "/messages/1/content/1",
                "/system",
                "/prompt/0",
                "/prompt/1/0",
            ]
        );
        let texts = prose(Direction::Input, &body);
        assert_eq!(
            texts,
            vec!["be brief", "hello", "plain", "sys", "one", "two"]
        );

        let shouted: Vec<String> = texts.iter().map(|text| text.to_uppercase()).collect();
        for (pointer, text) in pointers.iter().zip(&shouted) {
            assert!(set_prose(&mut body, pointer, text), "{pointer}");
        }
        assert_eq!(prose(Direction::Input, &body), shouted);
        assert_eq!(
            body["model"], "alpha",
            "fields that are not prose are untouched"
        );
        assert!(!set_prose(&mut body, "/messages/2/content", "x"));
    }

    #[test]
    fn output_pointers_cover_both_wire_shapes() {
        let openai = json!({
            "choices": [
                { "message": { "content": "hi" } },
                { "text": "legacy" },
            ],
        });
        assert_eq!(prose(Direction::Output, &openai), vec!["hi", "legacy"]);

        let anthropic = json!({
            "content": [{ "type": "text", "text": "block" }],
            "completion": "done",
        });
        assert_eq!(prose(Direction::Output, &anthropic), vec!["block", "done"]);
    }

    #[test]
    fn a_rule_redacts_exactly_the_strings_it_read() {
        let policy = guardrail(
            GuardrailMode::Block,
            vec![rule(
                "pii",
                GuardrailMatcher::Email,
                None,
                GuardrailAction::Redact,
            )],
            Vec::new(),
        );
        let body = json!({
            "messages": [
                { "role": "user", "content": [{ "type": "text", "text": "mail me@example.com" }] },
                { "role": "user", "content": "and you@example.com" },
            ],
        });
        let rewritten = policy
            .apply(Direction::Input, &body)
            .body
            .expect("rewritten");
        assert_eq!(
            rewritten["messages"][0]["content"][0]["text"],
            "mail [redacted]"
        );
        assert_eq!(rewritten["messages"][1]["content"], "and [redacted]");
    }
    #[test]
    fn input_rules_ignore_the_answer_and_the_other_way_round() {
        let policy = guardrail(
            GuardrailMode::Block,
            vec![rule(
                "in",
                GuardrailMatcher::Keyword,
                Some("forbidden"),
                GuardrailAction::Block,
            )],
            vec![rule(
                "out",
                GuardrailMatcher::Keyword,
                Some("forbidden"),
                GuardrailAction::Block,
            )],
        );
        let answer = json!({ "choices": [{ "message": { "content": "forbidden" } }] });
        assert!(policy.apply(Direction::Input, &answer).hits.is_empty());
        assert_eq!(
            policy
                .apply(Direction::Output, &answer)
                .blocked_by
                .expect("blocked")
                .rule,
            "out"
        );
    }
}
