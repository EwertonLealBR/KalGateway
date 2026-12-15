//! A compiled guardrail on bodies the size a chat request really has.

use criterion::{criterion_group, criterion_main, Criterion};
use kalgateway_core::{
    GuardrailAction, GuardrailMatcher, GuardrailMode, GuardrailRule, GuardrailSpec,
};
use kalgateway_guard::{CompiledGuardrail, Direction};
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

/// Four input rules and one output rule: two keyword-shaped blocks and two
/// personal-data redactions, which is what a modest policy looks like.
fn policy() -> CompiledGuardrail {
    CompiledGuardrail::compile(
        "bench",
        &GuardrailSpec {
            mode: GuardrailMode::Block,
            input: vec![
                rule(
                    "secret",
                    GuardrailMatcher::Keyword,
                    Some("Hunter2"),
                    GuardrailAction::Block,
                ),
                rule(
                    "token",
                    GuardrailMatcher::Regex,
                    Some("sk-[a-z0-9]+"),
                    GuardrailAction::Block,
                ),
                rule(
                    "email",
                    GuardrailMatcher::Email,
                    None,
                    GuardrailAction::Redact,
                ),
                rule(
                    "card",
                    GuardrailMatcher::Card,
                    None,
                    GuardrailAction::Redact,
                ),
            ],
            output: vec![rule(
                "email",
                GuardrailMatcher::Email,
                None,
                GuardrailAction::Redact,
            )],
            plugins: Vec::new(),
        },
    )
    .expect("compile")
}

fn request(text: &str) -> Value {
    json!({
        "model": "bench-model",
        "messages": [
            { "role": "system", "content": "You are a careful assistant for a support desk." },
            { "role": "user", "content": text },
            { "role": "assistant", "content": "I can help with that. Which order number is it?" },
            { "role": "user", "content": [{ "type": "text", "text": "It is the one from last week." }] },
        ],
    })
}

fn answer() -> Value {
    json!({
        "id": "chatcmpl-bench",
        "object": "chat.completion",
        "model": "up-model",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "Your order shipped on Tuesday and arrives on Thursday.",
            },
            "finish_reason": "stop",
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 },
    })
}

fn apply(c: &mut Criterion) {
    let policy = policy();
    let clean = request("Where is my order, and can I change the delivery address?");
    let dirty = request("Mail me at me@example.com when the order ships, please.");
    let answer = answer();

    c.bench_function("guard_input_clean", |b| {
        b.iter(|| std::hint::black_box(policy.apply(Direction::Input, &clean)))
    });
    c.bench_function("guard_input_redacted", |b| {
        b.iter(|| std::hint::black_box(policy.apply(Direction::Input, &dirty)))
    });
    c.bench_function("guard_output_answer", |b| {
        b.iter(|| std::hint::black_box(policy.apply(Direction::Output, &answer)))
    });
}

criterion_group!(benches, apply);
criterion_main!(benches);
