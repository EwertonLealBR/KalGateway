//! Translation between the OpenAI chat shape and the Anthropic Messages API.
//!
//! Requests go out as Anthropic Messages requests; responses and server-sent
//! event streams come back in the OpenAI chat shape.

use std::collections::{HashMap, VecDeque};
use std::pin::Pin;

use bytes::Bytes;
use futures_util::stream::{self, Stream, StreamExt};
use serde_json::{json, Map, Value};

use crate::{BoxError, BoxStream};

/// Sent when the client does not ask for a limit; the API requires one.
pub const DEFAULT_MAX_TOKENS: u64 = 4096;
/// API version sent unless the provider key overrides it.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

#[derive(Debug, thiserror::Error)]
pub enum TranslateError {
    #[error("{0}")]
    Invalid(String),
}

fn invalid(message: impl Into<String>) -> TranslateError {
    TranslateError::Invalid(message.into())
}

// ---------------------------------------------------------------- requests

/// Convert an OpenAI chat request into an Anthropic Messages request.
pub fn to_anthropic_request(
    openai: &Value,
    upstream_model: &str,
    stream: bool,
) -> Result<Value, TranslateError> {
    let object = openai
        .as_object()
        .ok_or_else(|| invalid("request body must be a JSON object"))?;
    let raw_messages = object
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("messages must be an array"))?;

    let mut system: Vec<String> = Vec::new();
    let mut messages: Vec<(String, Vec<Value>)> = Vec::new();

    for message in raw_messages {
        let message = message
            .as_object()
            .ok_or_else(|| invalid("each message must be an object"))?;
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("each message needs a role"))?;

        match role {
            "system" | "developer" => {
                let text = text_of(message.get("content"));
                if !text.is_empty() {
                    system.push(text);
                }
            }
            "user" => push_blocks(&mut messages, "user", user_blocks(message.get("content"))?),
            "assistant" => push_blocks(&mut messages, "assistant", assistant_blocks(message)?),
            "tool" | "function" => {
                let id = message
                    .get("tool_call_id")
                    .or_else(|| message.get("id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("tool messages need a tool_call_id"))?;
                let content = text_of(message.get("content"));
                push_blocks(
                    &mut messages,
                    "user",
                    vec![json!({
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": content,
                    })],
                );
            }
            other => return Err(invalid(format!("unsupported message role: {other}"))),
        }
    }

    if messages.is_empty() {
        return Err(invalid(
            "at least one user or assistant message is required",
        ));
    }
    if messages[0].0 != "user" {
        return Err(invalid("the first message must have the user role"));
    }

    let mut body = Map::new();
    body.insert("model".into(), Value::String(upstream_model.to_string()));
    body.insert("max_tokens".into(), json!(max_tokens(object)));
    body.insert(
        "messages".into(),
        Value::Array(
            messages
                .into_iter()
                .map(|(role, blocks)| json!({ "role": role, "content": blocks }))
                .collect(),
        ),
    );
    if !system.is_empty() {
        body.insert("system".into(), Value::String(system.join("\n\n")));
    }
    if let Some(value) = object.get("temperature").and_then(Value::as_f64) {
        body.insert("temperature".into(), json!(value));
    }
    if let Some(value) = object.get("top_p").and_then(Value::as_f64) {
        body.insert("top_p".into(), json!(value));
    }
    if let Some(stop) = stop_sequences(object.get("stop")) {
        body.insert("stop_sequences".into(), stop);
    }

    let tools_disabled =
        matches!(object.get("tool_choice"), Some(Value::String(choice)) if choice == "none");
    if !tools_disabled {
        if let Some(tools) = tools(object.get("tools")) {
            body.insert("tools".into(), tools);
        }
        if let Some(choice) = tool_choice(object.get("tool_choice")) {
            body.insert("tool_choice".into(), choice);
        }
    }
    if stream {
        body.insert("stream".into(), Value::Bool(true));
    }

    Ok(Value::Object(body))
}

fn push_blocks(messages: &mut Vec<(String, Vec<Value>)>, role: &str, blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    match messages.last_mut() {
        Some((last_role, last_blocks)) if last_role == role => last_blocks.extend(blocks),
        _ => messages.push((role.to_string(), blocks)),
    }
}

fn text_of(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

fn user_blocks(content: Option<&Value>) -> Result<Vec<Value>, TranslateError> {
    match content {
        Some(Value::String(text)) => Ok(vec![json!({ "type": "text", "text": text })]),
        Some(Value::Array(parts)) => {
            let mut blocks = Vec::new();
            for part in parts {
                let kind = part.get("type").and_then(Value::as_str).unwrap_or("text");
                match kind {
                    "text" => {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            blocks.push(json!({ "type": "text", "text": text }));
                        }
                    }
                    "image_url" => blocks.push(image_block(part)?),
                    other => return Err(invalid(format!("unsupported content part: {other}"))),
                }
            }
            Ok(blocks)
        }
        None | Some(Value::Null) => Ok(Vec::new()),
        _ => Err(invalid("content must be a string or an array of parts")),
    }
}

fn image_block(part: &Value) -> Result<Value, TranslateError> {
    let url = part
        .get("image_url")
        .and_then(|image| image.get("url").or(Some(image)))
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("image_url needs a url"))?;

    if let Some(rest) = url.strip_prefix("data:") {
        let (meta, data) = rest
            .split_once(',')
            .ok_or_else(|| invalid("malformed data URL"))?;
        if !meta.contains("base64") {
            return Err(invalid("only base64 data URLs are supported"));
        }
        let media_type = meta.split(';').next().unwrap_or("application/octet-stream");
        Ok(json!({
            "type": "image",
            "source": { "type": "base64", "media_type": media_type, "data": data },
        }))
    } else if url.starts_with("http://") || url.starts_with("https://") {
        Ok(json!({ "type": "image", "source": { "type": "url", "url": url } }))
    } else {
        Err(invalid("image url must be a data URL or an http(s) URL"))
    }
}

fn assistant_blocks(message: &Map<String, Value>) -> Result<Vec<Value>, TranslateError> {
    let mut blocks = Vec::new();
    let text = text_of(message.get("content"));
    if !text.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("tool_calls need an id"))?;
            let function = call
                .get("function")
                .ok_or_else(|| invalid("tool_calls need a function"))?;
            let name = function
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("tool_calls need a function name"))?;
            let arguments = function
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let input: Value = serde_json::from_str(arguments).map_err(|_| {
                invalid(format!("tool call arguments for {name} are not valid JSON"))
            })?;
            blocks.push(json!({ "type": "tool_use", "id": id, "name": name, "input": input }));
        }
    }
    Ok(blocks)
}

fn max_tokens(object: &Map<String, Value>) -> u64 {
    object
        .get("max_completion_tokens")
        .or_else(|| object.get("max_tokens"))
        .and_then(Value::as_u64)
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MAX_TOKENS)
}

fn stop_sequences(stop: Option<&Value>) -> Option<Value> {
    match stop {
        Some(Value::String(text)) => Some(json!([text])),
        Some(Value::Array(values)) if !values.is_empty() => Some(Value::Array(values.clone())),
        _ => None,
    }
}

fn tools(tools: Option<&Value>) -> Option<Value> {
    let tools = tools?.as_array()?;
    let mapped: Vec<Value> = tools
        .iter()
        .filter_map(|tool| {
            let function = tool.get("function")?;
            let name = function.get("name")?.as_str()?;
            let mut mapped = Map::new();
            mapped.insert("name".into(), json!(name));
            if let Some(description) = function.get("description").and_then(Value::as_str) {
                mapped.insert("description".into(), json!(description));
            }
            mapped.insert(
                "input_schema".into(),
                function
                    .get("parameters")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
            );
            Some(Value::Object(mapped))
        })
        .collect();
    (!mapped.is_empty()).then_some(Value::Array(mapped))
}

fn tool_choice(choice: Option<&Value>) -> Option<Value> {
    match choice {
        Some(Value::String(choice)) => match choice.as_str() {
            "auto" => Some(json!({ "type": "auto" })),
            "required" => Some(json!({ "type": "any" })),
            _ => None,
        },
        Some(Value::Object(choice)) => {
            let name = choice
                .get("function")
                .and_then(|function| function.get("name"))
                .and_then(Value::as_str)?;
            Some(json!({ "type": "tool", "name": name }))
        }
        _ => None,
    }
}

// --------------------------------------------------------------- responses

fn finish_reason(stop: Option<&str>) -> &'static str {
    match stop {
        Some("max_tokens") => "length",
        Some("tool_use") => "tool_calls",
        _ => "stop",
    }
}

/// Convert an Anthropic message into an OpenAI chat completion.
pub fn to_openai_response(
    anthropic: &Value,
    client_model: &str,
    created: u64,
) -> Result<Value, TranslateError> {
    let object = anthropic
        .as_object()
        .ok_or_else(|| invalid("upstream response is not an object"))?;

    let mut text = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    if let Some(blocks) = object.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(value) = block.get("text").and_then(Value::as_str) {
                        text.push_str(value);
                    }
                }
                Some("tool_use") => {
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("tool_call");
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                    let arguments = block
                        .get("input")
                        .map(|input| input.to_string())
                        .unwrap_or_else(|| "{}".to_string());
                    tool_calls.push(json!({
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": arguments },
                    }));
                }
                _ => {}
            }
        }
    }

    let mut message = Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert(
        "content".into(),
        if text.is_empty() && !tool_calls.is_empty() {
            Value::Null
        } else {
            Value::String(text)
        },
    );
    if !tool_calls.is_empty() {
        message.insert("tool_calls".into(), Value::Array(tool_calls));
    }

    let usage = object.get("usage");
    let input_tokens = usage
        .and_then(|usage| usage.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|usage| usage.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let id = object
        .get("id")
        .and_then(Value::as_str)
        .map(|id| format!("chatcmpl-{id}"))
        .unwrap_or_else(|| "chatcmpl".to_string());

    Ok(json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": client_model,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": finish_reason(object.get("stop_reason").and_then(Value::as_str)),
        }],
        "usage": {
            "prompt_tokens": input_tokens,
            "completion_tokens": output_tokens,
            "total_tokens": input_tokens + output_tokens,
        },
    }))
}

/// Convert an Anthropic error body into the OpenAI error shape.
pub fn to_openai_error(body: &[u8]) -> Value {
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    let (kind, message) = match parsed.as_ref().and_then(|value| value.get("error")) {
        Some(error) => (
            error
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("api_error")
                .to_string(),
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("upstream error")
                .to_string(),
        ),
        None => (
            "api_error".to_string(),
            String::from_utf8_lossy(body).chars().take(500).collect(),
        ),
    };
    json!({ "error": { "message": message, "type": kind, "param": Value::Null, "code": Value::Null } })
}

// ------------------------------------------ inbound: Anthropic to OpenAI

/// Convert an Anthropic Messages request into an OpenAI chat request.
pub fn to_openai_request(anthropic: &Value, upstream_model: &str) -> Result<Value, TranslateError> {
    let object = anthropic
        .as_object()
        .ok_or_else(|| invalid("request body must be a JSON object"))?;
    let raw_messages = object
        .get("messages")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("messages must be an array"))?;

    let mut messages: Vec<Value> = Vec::new();
    let system = text_of(object.get("system"));
    if !system.is_empty() {
        messages.push(json!({ "role": "system", "content": system }));
    }

    for message in raw_messages {
        let message = message
            .as_object()
            .ok_or_else(|| invalid("each message must be an object"))?;
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("each message needs a role"))?;
        match role {
            "user" => push_openai_user(&mut messages, message.get("content"))?,
            "assistant" => push_openai_assistant(&mut messages, message)?,
            other => return Err(invalid(format!("unsupported message role: {other}"))),
        }
    }

    if messages.is_empty() {
        return Err(invalid("at least one message is required"));
    }

    let mut body = Map::new();
    body.insert("model".into(), Value::String(upstream_model.to_string()));
    body.insert("messages".into(), Value::Array(messages));
    if let Some(value) = object.get("max_tokens").and_then(Value::as_u64) {
        body.insert("max_tokens".into(), json!(value));
    }
    if let Some(value) = object.get("temperature").and_then(Value::as_f64) {
        body.insert("temperature".into(), json!(value));
    }
    if let Some(value) = object.get("top_p").and_then(Value::as_f64) {
        body.insert("top_p".into(), json!(value));
    }
    if let Some(stop) = object
        .get("stop_sequences")
        .filter(|value| value.is_array())
    {
        body.insert("stop".into(), stop.clone());
    }
    if let Some(tools) = openai_tools(object.get("tools")) {
        body.insert("tools".into(), tools);
    }
    if let Some(choice) = openai_tool_choice(object.get("tool_choice")) {
        body.insert("tool_choice".into(), choice);
    }
    if object
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        body.insert("stream".into(), Value::Bool(true));
        body.insert("stream_options".into(), json!({ "include_usage": true }));
    }

    Ok(Value::Object(body))
}

fn push_openai_user(
    messages: &mut Vec<Value>,
    content: Option<&Value>,
) -> Result<(), TranslateError> {
    match content {
        Some(Value::String(text)) => messages.push(json!({ "role": "user", "content": text })),
        Some(Value::Array(blocks)) => {
            let mut parts: Vec<Value> = Vec::new();
            for block in blocks {
                let kind = block.get("type").and_then(Value::as_str).unwrap_or("text");
                match kind {
                    "text" => parts.push(json!({
                        "type": "text",
                        "text": block.get("text").and_then(Value::as_str).unwrap_or(""),
                    })),
                    "image" => parts.push(openai_image_part(block)?),
                    "tool_result" => {
                        let id = block
                            .get("tool_use_id")
                            .and_then(Value::as_str)
                            .ok_or_else(|| invalid("tool_result needs a tool_use_id"))?;
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": id,
                            "content": text_of(block.get("content")),
                        }));
                    }
                    other => return Err(invalid(format!("unsupported content block: {other}"))),
                }
            }
            if !parts.is_empty() {
                if parts.iter().all(|part| part["type"] == "text") {
                    let text: String = parts
                        .iter()
                        .filter_map(|part| part["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("");
                    messages.push(json!({ "role": "user", "content": text }));
                } else {
                    messages.push(json!({ "role": "user", "content": Value::Array(parts) }));
                }
            }
        }
        None | Some(Value::Null) => {}
        _ => return Err(invalid("content must be a string or an array of blocks")),
    }
    Ok(())
}

fn openai_image_part(block: &Value) -> Result<Value, TranslateError> {
    let source = block
        .get("source")
        .ok_or_else(|| invalid("image blocks need a source"))?;
    let url = match source.get("type").and_then(Value::as_str) {
        Some("base64") => {
            let media = source
                .get("media_type")
                .and_then(Value::as_str)
                .unwrap_or("application/octet-stream");
            let data = source
                .get("data")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("base64 images need data"))?;
            format!("data:{media};base64,{data}")
        }
        Some("url") => source
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("url images need a url"))?
            .to_string(),
        _ => return Err(invalid("image source must be base64 or url")),
    };
    Ok(json!({ "type": "image_url", "image_url": { "url": url } }))
}

fn push_openai_assistant(
    messages: &mut Vec<Value>,
    message: &Map<String, Value>,
) -> Result<(), TranslateError> {
    let mut text = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();

    match message.get("content") {
        Some(Value::String(value)) => text.push_str(value),
        Some(Value::Array(blocks)) => {
            for block in blocks {
                let kind = block.get("type").and_then(Value::as_str).unwrap_or("text");
                match kind {
                    "text" => {
                        if let Some(value) = block.get("text").and_then(Value::as_str) {
                            text.push_str(value);
                        }
                    }
                    "tool_use" => {
                        let id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .ok_or_else(|| invalid("tool_use needs an id"))?;
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .ok_or_else(|| invalid("tool_use needs a name"))?;
                        let arguments = block
                            .get("input")
                            .map(|input| input.to_string())
                            .unwrap_or_else(|| "{}".to_string());
                        tool_calls.push(json!({
                            "id": id,
                            "type": "function",
                            "function": { "name": name, "arguments": arguments },
                        }));
                    }
                    other => return Err(invalid(format!("unsupported content block: {other}"))),
                }
            }
        }
        None | Some(Value::Null) => {}
        _ => return Err(invalid("content must be a string or an array of blocks")),
    }

    let mut out = Map::new();
    out.insert("role".into(), json!("assistant"));
    out.insert(
        "content".into(),
        if text.is_empty() && !tool_calls.is_empty() {
            Value::Null
        } else {
            Value::String(text)
        },
    );
    if !tool_calls.is_empty() {
        out.insert("tool_calls".into(), Value::Array(tool_calls));
    }
    messages.push(Value::Object(out));
    Ok(())
}

fn openai_tools(tools: Option<&Value>) -> Option<Value> {
    let tools = tools?.as_array()?;
    let mapped: Vec<Value> = tools
        .iter()
        .filter_map(|tool| {
            let name = tool.get("name")?.as_str()?;
            let mut function = Map::new();
            function.insert("name".into(), json!(name));
            if let Some(description) = tool.get("description").and_then(Value::as_str) {
                function.insert("description".into(), json!(description));
            }
            function.insert(
                "parameters".into(),
                tool.get("input_schema")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
            );
            Some(json!({ "type": "function", "function": Value::Object(function) }))
        })
        .collect();
    (!mapped.is_empty()).then_some(Value::Array(mapped))
}

fn openai_tool_choice(choice: Option<&Value>) -> Option<Value> {
    let choice = choice?.as_object()?;
    match choice.get("type").and_then(Value::as_str)? {
        "auto" => Some(json!("auto")),
        "any" => Some(json!("required")),
        "none" => Some(json!("none")),
        "tool" => {
            let name = choice.get("name").and_then(Value::as_str)?;
            Some(json!({ "type": "function", "function": { "name": name } }))
        }
        _ => None,
    }
}

/// Convert an OpenAI chat completion into an Anthropic message.
pub fn to_anthropic_response(openai: &Value, client_model: &str) -> Result<Value, TranslateError> {
    let object = openai
        .as_object()
        .ok_or_else(|| invalid("upstream response is not an object"))?;
    let choice = object
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .ok_or_else(|| invalid("upstream response has no choices"))?;
    let message = choice
        .get("message")
        .ok_or_else(|| invalid("the first choice has no message"))?;

    let mut content: Vec<Value> = Vec::new();
    if let Some(text) = message.get("content").and_then(Value::as_str) {
        if !text.is_empty() {
            content.push(json!({ "type": "text", "text": text }));
        }
    }
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("tool_call");
            let name = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let arguments = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let input: Value = serde_json::from_str(arguments).unwrap_or_else(|_| json!({}));
            content.push(json!({ "type": "tool_use", "id": id, "name": name, "input": input }));
        }
    }

    let usage = object.get("usage");
    let input_tokens = usage
        .and_then(|usage| usage.get("prompt_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = usage
        .and_then(|usage| usage.get("completion_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let id = object
        .get("id")
        .and_then(Value::as_str)
        .map(|id| id.strip_prefix("chatcmpl-").unwrap_or(id).to_string())
        .unwrap_or_else(|| "msg".to_string());

    Ok(json!({
        "id": id,
        "type": "message",
        "role": "assistant",
        "model": client_model,
        "content": content,
        "stop_reason": anthropic_stop_reason(choice.get("finish_reason").and_then(Value::as_str)),
        "stop_sequence": Value::Null,
        "usage": { "input_tokens": input_tokens, "output_tokens": output_tokens },
    }))
}

fn anthropic_stop_reason(finish: Option<&str>) -> &'static str {
    match finish {
        Some("length") => "max_tokens",
        Some("tool_calls") => "tool_use",
        _ => "end_turn",
    }
}

/// Convert an OpenAI error body into the Anthropic error shape.
pub fn to_anthropic_error(body: &[u8]) -> Value {
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    let (kind, message) = match parsed.as_ref().and_then(|value| value.get("error")) {
        Some(error) => (
            anthropic_error_type(error.get("type").and_then(Value::as_str)),
            error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("upstream error")
                .to_string(),
        ),
        None => (
            "api_error".to_string(),
            String::from_utf8_lossy(body).chars().take(500).collect(),
        ),
    };
    json!({ "type": "error", "error": { "type": kind, "message": message } })
}

fn anthropic_error_type(openai_type: Option<&str>) -> String {
    match openai_type {
        Some("invalid_request_error") => "invalid_request_error",
        Some("authentication_error") => "authentication_error",
        Some("permission_error") => "permission_error",
        Some("not_found_error") => "not_found_error",
        Some("rate_limit_error") => "rate_limit_error",
        _ => "api_error",
    }
    .to_string()
}

// ----------------------------------------------------------------- streams

struct StreamState {
    id: String,
    created: u64,
    model: String,
    include_usage: bool,
    tool_index: HashMap<u64, usize>,
    next_tool: usize,
    finish: Option<&'static str>,
    input_tokens: u64,
    output_tokens: u64,
    done: bool,
}

impl StreamState {
    fn new(model: String, include_usage: bool) -> Self {
        Self {
            id: "chatcmpl".to_string(),
            created: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_secs())
                .unwrap_or_default(),
            model,
            include_usage,
            tool_index: HashMap::new(),
            next_tool: 0,
            finish: None,
            input_tokens: 0,
            output_tokens: 0,
            done: false,
        }
    }

    fn chunk(&self, delta: Value, finish: Value) -> Value {
        json!({
            "id": self.id,
            "object": "chat.completion.chunk",
            "created": self.created,
            "model": self.model,
            "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }],
        })
    }

    fn push(out: &mut VecDeque<Bytes>, chunk: &Value) {
        out.push_back(Bytes::from(format!("data: {chunk}\n\n")));
    }

    fn handle(&mut self, event: &Value, out: &mut VecDeque<Bytes>) {
        match event.get("type").and_then(Value::as_str).unwrap_or("") {
            "message_start" => {
                if let Some(id) = event.pointer("/message/id").and_then(Value::as_str) {
                    self.id = format!("chatcmpl-{id}");
                }
                if let Some(tokens) = event
                    .pointer("/message/usage/input_tokens")
                    .and_then(Value::as_u64)
                {
                    self.input_tokens = tokens;
                }
                let chunk = self.chunk(json!({ "role": "assistant", "content": "" }), Value::Null);
                Self::push(out, &chunk);
            }
            "content_block_start" => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
                let block = event.get("content_block");
                if block
                    .and_then(|block| block.get("type"))
                    .and_then(Value::as_str)
                    == Some("tool_use")
                {
                    let tool = self.next_tool;
                    self.next_tool += 1;
                    self.tool_index.insert(index, tool);
                    let id = block
                        .and_then(|block| block.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool_call");
                    let name = block
                        .and_then(|block| block.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let chunk = self.chunk(
                        json!({ "tool_calls": [{
                            "index": tool,
                            "id": id,
                            "type": "function",
                            "function": { "name": name, "arguments": "" },
                        }] }),
                        Value::Null,
                    );
                    Self::push(out, &chunk);
                }
            }
            "content_block_delta" => {
                let index = event.get("index").and_then(Value::as_u64).unwrap_or(0);
                let delta = event.get("delta");
                match delta
                    .and_then(|delta| delta.get("type"))
                    .and_then(Value::as_str)
                {
                    Some("text_delta") => {
                        if let Some(text) = delta
                            .and_then(|delta| delta.get("text"))
                            .and_then(Value::as_str)
                        {
                            if !text.is_empty() {
                                let chunk = self.chunk(json!({ "content": text }), Value::Null);
                                Self::push(out, &chunk);
                            }
                        }
                    }
                    Some("input_json_delta") => {
                        let partial = delta
                            .and_then(|delta| delta.get("partial_json"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let tool = *self.tool_index.get(&index).unwrap_or(&0);
                        let chunk = self.chunk(
                            json!({ "tool_calls": [{
                                "index": tool,
                                "function": { "arguments": partial },
                            }] }),
                            Value::Null,
                        );
                        Self::push(out, &chunk);
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(stop) = event.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.finish = Some(finish_reason(Some(stop)));
                }
                if let Some(tokens) = event
                    .pointer("/usage/output_tokens")
                    .and_then(Value::as_u64)
                {
                    self.output_tokens = tokens;
                }
            }
            "message_stop" => self.finish_stream(out),
            "error" => {
                let message = event
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("upstream stream error");
                self.emit_error(message, out);
            }
            _ => {}
        }
    }

    fn emit_error(&mut self, message: &str, out: &mut VecDeque<Bytes>) {
        let chunk = json!({
            "error": { "message": message, "type": "api_error", "param": Value::Null, "code": Value::Null },
        });
        Self::push(out, &chunk);
        self.finish_stream(out);
    }

    fn finish_stream(&mut self, out: &mut VecDeque<Bytes>) {
        if self.done {
            return;
        }
        self.done = true;
        let mut chunk = self.chunk(json!({}), json!(self.finish.unwrap_or("stop")));
        if self.include_usage {
            chunk["usage"] = json!({
                "prompt_tokens": self.input_tokens,
                "completion_tokens": self.output_tokens,
                "total_tokens": self.input_tokens + self.output_tokens,
            });
        }
        Self::push(out, &chunk);
        out.push_back(Bytes::from_static(b"data: [DONE]\n\n"));
    }
}

/// Splits a byte stream into server-sent event payloads.
#[derive(Default)]
struct SseBuffer {
    buffer: Vec<u8>,
}

impl SseBuffer {
    /// Append bytes, normalising line endings so event separators are "\n\n".
    fn push(&mut self, chunk: &[u8]) {
        let mut index = 0;
        while index < chunk.len() {
            match chunk[index] {
                b'\r' => {
                    if index + 1 < chunk.len() && chunk[index + 1] == b'\n' {
                        self.buffer.push(b'\n');
                        index += 2;
                    } else {
                        index += 1;
                    }
                }
                byte => {
                    self.buffer.push(byte);
                    index += 1;
                }
            }
        }
    }

    /// Every complete data payload now in the buffer, in arrival order.
    fn take_events(&mut self) -> Vec<String> {
        let mut events = Vec::new();
        while let Some(position) = self.buffer.windows(2).position(|window| window == b"\n\n") {
            let block: Vec<u8> = self.buffer.drain(..position).collect();
            self.buffer.drain(..2);
            let text = String::from_utf8_lossy(&block);
            for line in text.lines() {
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if !data.is_empty() {
                    events.push(data.to_string());
                }
            }
        }
        events
    }
}

struct Machine<S> {
    upstream: Pin<Box<S>>,
    sse: SseBuffer,
    out: VecDeque<Bytes>,
    state: StreamState,
    finished: bool,
}

impl<S> Machine<S>
where
    S: Stream<Item = reqwest::Result<Bytes>>,
{
    fn drain(&mut self) {
        for data in self.sse.take_events() {
            if data == "[DONE]" {
                continue;
            }
            if let Ok(event) = serde_json::from_str::<Value>(&data) {
                self.state.handle(&event, &mut self.out);
            }
        }
    }
}

/// Translate an Anthropic event stream into OpenAI chat completion chunks.
pub fn translate_sse<S>(upstream: S, model: String, include_usage: bool) -> BoxStream
where
    S: Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
{
    let machine = Machine {
        upstream: Box::pin(upstream),
        sse: SseBuffer::default(),
        out: VecDeque::new(),
        state: StreamState::new(model, include_usage),
        finished: false,
    };

    Box::pin(stream::unfold(machine, |mut machine| async move {
        loop {
            if let Some(bytes) = machine.out.pop_front() {
                return Some((Ok::<Bytes, BoxError>(bytes), machine));
            }
            if machine.finished {
                return None;
            }
            match machine.upstream.next().await {
                Some(Ok(chunk)) => {
                    machine.sse.push(&chunk);
                    machine.drain();
                }
                Some(Err(err)) => {
                    let message = err.to_string();
                    machine.state.emit_error(&message, &mut machine.out);
                    machine.finished = true;
                }
                None => {
                    machine.state.finish_stream(&mut machine.out);
                    machine.finished = true;
                }
            }
        }
    }))
}

/// Turns OpenAI chat completion chunks into Anthropic message events.
struct OutState {
    id: String,
    model: String,
    started: bool,
    open_block: Option<u64>,
    text_block: Option<u64>,
    tool_blocks: HashMap<u64, u64>,
    next_index: u64,
    finish: Option<&'static str>,
    input_tokens: u64,
    output_tokens: u64,
    done: bool,
}

impl OutState {
    fn new(model: String) -> Self {
        Self {
            id: "msg".to_string(),
            model,
            started: false,
            open_block: None,
            text_block: None,
            tool_blocks: HashMap::new(),
            next_index: 0,
            finish: None,
            input_tokens: 0,
            output_tokens: 0,
            done: false,
        }
    }

    fn event(out: &mut VecDeque<Bytes>, name: &str, data: &Value) {
        out.push_back(Bytes::from(format!("event: {name}\ndata: {data}\n\n")));
    }

    fn start(&mut self, out: &mut VecDeque<Bytes>) {
        if self.started {
            return;
        }
        self.started = true;
        let message = json!({
            "type": "message_start",
            "message": {
                "id": self.id,
                "type": "message",
                "role": "assistant",
                "model": self.model,
                "content": [],
                "stop_reason": Value::Null,
                "stop_sequence": Value::Null,
                "usage": { "input_tokens": self.input_tokens, "output_tokens": 0 },
            },
        });
        Self::event(out, "message_start", &message);
    }

    fn close_block(&mut self, out: &mut VecDeque<Bytes>) {
        if let Some(index) = self.open_block.take() {
            if self.text_block == Some(index) {
                self.text_block = None;
            }
            self.tool_blocks.retain(|_, block| *block != index);
            Self::event(
                out,
                "content_block_stop",
                &json!({ "type": "content_block_stop", "index": index }),
            );
        }
    }

    fn open_new_block(&mut self, out: &mut VecDeque<Bytes>, block: Value) -> u64 {
        self.close_block(out);
        let index = self.next_index;
        self.next_index += 1;
        self.open_block = Some(index);
        Self::event(
            out,
            "content_block_start",
            &json!({ "type": "content_block_start", "index": index, "content_block": block }),
        );
        index
    }

    fn handle(&mut self, chunk: &Value, out: &mut VecDeque<Bytes>) {
        if let Some(id) = chunk.get("id").and_then(Value::as_str) {
            self.id = id.strip_prefix("chatcmpl-").unwrap_or(id).to_string();
        }
        if let Some(usage) = chunk.get("usage") {
            if let Some(tokens) = usage.get("prompt_tokens").and_then(Value::as_u64) {
                self.input_tokens = tokens;
            }
            if let Some(tokens) = usage.get("completion_tokens").and_then(Value::as_u64) {
                self.output_tokens = tokens;
            }
        }
        self.start(out);

        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return;
        };
        let delta = choice.get("delta");

        if let Some(text) = delta
            .and_then(|delta| delta.get("content"))
            .and_then(Value::as_str)
        {
            if !text.is_empty() {
                let index = match self.text_block {
                    Some(index) => index,
                    None => {
                        let index = self.open_new_block(out, json!({ "type": "text", "text": "" }));
                        self.text_block = Some(index);
                        index
                    }
                };
                Self::event(
                    out,
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta",
                        "index": index,
                        "delta": { "type": "text_delta", "text": text },
                    }),
                );
            }
        }

        if let Some(calls) = delta
            .and_then(|delta| delta.get("tool_calls"))
            .and_then(Value::as_array)
        {
            for call in calls {
                let openai_index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                let block = match self.tool_blocks.get(&openai_index) {
                    Some(index) => *index,
                    None => {
                        let id = call
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("tool_call");
                        let name = call
                            .pointer("/function/name")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let index = self.open_new_block(
                            out,
                            json!({ "type": "tool_use", "id": id, "name": name, "input": {} }),
                        );
                        self.tool_blocks.insert(openai_index, index);
                        index
                    }
                };
                if let Some(partial) = call.pointer("/function/arguments").and_then(Value::as_str) {
                    if !partial.is_empty() {
                        Self::event(
                            out,
                            "content_block_delta",
                            &json!({
                                "type": "content_block_delta",
                                "index": block,
                                "delta": { "type": "input_json_delta", "partial_json": partial },
                            }),
                        );
                    }
                }
            }
        }

        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish = Some(anthropic_stop_reason(Some(reason)));
        }
    }

    fn emit_error(&mut self, message: &str, out: &mut VecDeque<Bytes>) {
        self.done = true;
        Self::event(
            out,
            "error",
            &json!({
                "type": "error",
                "error": { "type": "api_error", "message": message },
            }),
        );
    }

    fn finish_stream(&mut self, out: &mut VecDeque<Bytes>) {
        if self.done {
            return;
        }
        self.done = true;
        self.start(out);
        self.close_block(out);
        Self::event(
            out,
            "message_delta",
            &json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": self.finish.unwrap_or("end_turn"),
                    "stop_sequence": Value::Null,
                },
                "usage": {
                    "input_tokens": self.input_tokens,
                    "output_tokens": self.output_tokens,
                },
            }),
        );
        Self::event(out, "message_stop", &json!({ "type": "message_stop" }));
    }
}

struct OpenAiMachine<S> {
    upstream: Pin<Box<S>>,
    sse: SseBuffer,
    out: VecDeque<Bytes>,
    state: OutState,
    finished: bool,
}

impl<S, E> OpenAiMachine<S>
where
    S: Stream<Item = Result<Bytes, E>>,
{
    fn drain(&mut self) {
        for data in self.sse.take_events() {
            if data == "[DONE]" {
                self.state.finish_stream(&mut self.out);
                continue;
            }
            if let Ok(chunk) = serde_json::from_str::<Value>(&data) {
                self.state.handle(&chunk, &mut self.out);
            }
        }
    }
}

/// Translate an OpenAI chunk stream into Anthropic message events.
pub fn translate_openai_sse<S, E>(upstream: S, model: String) -> BoxStream
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    let machine = OpenAiMachine {
        upstream: Box::pin(upstream),
        sse: SseBuffer::default(),
        out: VecDeque::new(),
        state: OutState::new(model),
        finished: false,
    };

    Box::pin(stream::unfold(machine, |mut machine| async move {
        loop {
            if let Some(bytes) = machine.out.pop_front() {
                return Some((Ok::<Bytes, BoxError>(bytes), machine));
            }
            if machine.finished {
                return None;
            }
            match machine.upstream.next().await {
                Some(Ok(chunk)) => {
                    machine.sse.push(&chunk);
                    machine.drain();
                }
                Some(Err(err)) => {
                    let message = err.to_string();
                    machine.state.emit_error(&message, &mut machine.out);
                    machine.finished = true;
                }
                None => {
                    machine.state.finish_stream(&mut machine.out);
                    machine.finished = true;
                }
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        to_anthropic_error, to_anthropic_request, to_anthropic_response, to_openai_error,
        to_openai_request, to_openai_response, OutState,
    };
    use bytes::Bytes;
    use serde_json::json;
    use std::collections::VecDeque;

    #[test]
    fn system_messages_become_the_system_field() {
        let request = json!({
            "model": "alias",
            "messages": [
                { "role": "system", "content": "Be brief." },
                { "role": "developer", "content": "Use plain words." },
                { "role": "user", "content": "Hello" },
            ],
        });
        let translated = to_anthropic_request(&request, "claude-x", false).expect("translate");
        assert_eq!(translated["system"], "Be brief.\n\nUse plain words.");
        assert_eq!(translated["model"], "claude-x");
        assert_eq!(translated["max_tokens"], 4096);
        assert_eq!(
            translated["messages"],
            json!([{ "role": "user", "content": [{ "type": "text", "text": "Hello" }] }])
        );
        assert!(translated.get("stream").is_none());
    }

    #[test]
    fn consecutive_messages_with_one_role_are_merged() {
        let request = json!({
            "messages": [
                { "role": "user", "content": "one" },
                { "role": "user", "content": "two" },
                { "role": "assistant", "content": "ok" },
            ],
        });
        let translated = to_anthropic_request(&request, "claude-x", false).expect("translate");
        let messages = translated["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["content"].as_array().expect("blocks").len(), 2);
    }

    #[test]
    fn conversations_must_start_with_a_user_message() {
        let request = json!({ "messages": [{ "role": "assistant", "content": "hi" }] });
        let err = to_anthropic_request(&request, "claude-x", false).expect_err("must fail");
        assert!(err.to_string().contains("first message"), "{err}");
    }

    #[test]
    fn tool_calls_and_results_round_trip_into_blocks() {
        let request = json!({
            "messages": [
                { "role": "user", "content": "weather?" },
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "get_weather", "arguments": "{\"location\":\"Paris\"}" },
                    }],
                },
                { "role": "tool", "tool_call_id": "call_1", "content": "sunny" },
            ],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "get_weather",
                    "description": "Look up weather",
                    "parameters": { "type": "object", "properties": { "location": { "type": "string" } } },
                },
            }],
            "tool_choice": "required",
        });
        let translated = to_anthropic_request(&request, "claude-x", true).expect("translate");
        let messages = translated["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["content"][0]["type"], "tool_use");
        assert_eq!(messages[1]["content"][0]["input"]["location"], "Paris");
        assert_eq!(messages[2]["content"][0]["type"], "tool_result");
        assert_eq!(messages[2]["content"][0]["tool_use_id"], "call_1");
        assert_eq!(translated["tools"][0]["input_schema"]["type"], "object");
        assert_eq!(translated["tool_choice"], json!({ "type": "any" }));
        assert_eq!(translated["stream"], true);
    }

    #[test]
    fn tool_choice_none_drops_the_tools() {
        let request = json!({
            "messages": [{ "role": "user", "content": "hi" }],
            "tools": [{ "type": "function", "function": { "name": "x" } }],
            "tool_choice": "none",
        });
        let translated = to_anthropic_request(&request, "claude-x", false).expect("translate");
        assert!(translated.get("tools").is_none());
        assert!(translated.get("tool_choice").is_none());
    }

    #[test]
    fn data_url_images_become_base64_sources() {
        let request = json!({
            "messages": [{
                "role": "user",
                "content": [{ "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } }],
            }],
        });
        let translated = to_anthropic_request(&request, "claude-x", false).expect("translate");
        let block = &translated["messages"][0]["content"][0];
        assert_eq!(block["type"], "image");
        assert_eq!(block["source"]["media_type"], "image/png");
        assert_eq!(block["source"]["data"], "AAAA");
    }

    #[test]
    fn responses_carry_text_tools_and_usage() {
        let anthropic = json!({
            "id": "msg_1",
            "content": [
                { "type": "text", "text": "Hello" },
                { "type": "tool_use", "id": "toolu_1", "name": "get_weather", "input": { "location": "Paris" } },
            ],
            "stop_reason": "tool_use",
            "usage": { "input_tokens": 5, "output_tokens": 4 },
        });
        let translated = to_openai_response(&anthropic, "alias", 42).expect("translate");
        assert_eq!(translated["object"], "chat.completion");
        assert_eq!(translated["model"], "alias");
        assert_eq!(translated["created"], 42);
        let message = &translated["choices"][0]["message"];
        assert_eq!(message["content"], "Hello");
        assert_eq!(message["tool_calls"][0]["function"]["name"], "get_weather");
        assert_eq!(
            message["tool_calls"][0]["function"]["arguments"],
            "{\"location\":\"Paris\"}"
        );
        assert_eq!(translated["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(translated["usage"]["total_tokens"], 9);
    }

    #[test]
    fn max_tokens_maps_to_length() {
        let anthropic = json!({ "id": "m", "content": [], "stop_reason": "max_tokens" });
        let translated = to_openai_response(&anthropic, "alias", 1).expect("translate");
        assert_eq!(translated["choices"][0]["finish_reason"], "length");
    }

    #[test]
    fn upstream_errors_keep_their_message() {
        let body =
            br#"{"type":"error","error":{"type":"invalid_request_error","message":"bad model"}}"#;
        let translated = to_openai_error(body);
        assert_eq!(translated["error"]["message"], "bad model");
        assert_eq!(translated["error"]["type"], "invalid_request_error");
    }

    #[test]
    fn unparsable_error_bodies_still_produce_an_error() {
        let translated = to_openai_error(b"<html>gateway</html>");
        assert_eq!(translated["error"]["type"], "api_error");
        assert!(translated["error"]["message"]
            .as_str()
            .expect("message")
            .contains("gateway"));
    }

    #[test]
    fn inbound_requests_become_openai_chat_requests() {
        let request = json!({
            "model": "alias",
            "max_tokens": 100,
            "system": "Be brief.",
            "messages": [
                { "role": "user", "content": [{ "type": "text", "text": "weather?" }] },
                { "role": "assistant", "content": [{
                    "type": "tool_use",
                    "id": "toolu_1",
                    "name": "get_weather",
                    "input": { "location": "Paris" },
                }] },
                { "role": "user", "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "content": "sunny",
                }] },
            ],
            "tools": [{
                "name": "get_weather",
                "description": "Look up weather",
                "input_schema": { "type": "object" },
            }],
            "tool_choice": { "type": "any" },
            "stop_sequences": ["STOP"],
            "stream": true,
        });
        let translated = to_openai_request(&request, "gpt-4o-mini").expect("translate");

        assert_eq!(translated["model"], "gpt-4o-mini");
        assert_eq!(translated["max_tokens"], 100);
        assert_eq!(translated["stop"], json!(["STOP"]));
        assert_eq!(translated["stream"], true);
        assert_eq!(translated["stream_options"]["include_usage"], true);
        assert_eq!(translated["tool_choice"], json!("required"));
        assert_eq!(
            translated["tools"][0]["function"]["parameters"]["type"],
            "object"
        );

        let messages = translated["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "Be brief.");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], "weather?");
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(
            messages[2]["tool_calls"][0]["function"]["name"],
            "get_weather"
        );
        assert_eq!(
            messages[2]["tool_calls"][0]["function"]["arguments"],
            r#"{"location":"Paris"}"#
        );
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["tool_call_id"], "toolu_1");
        assert_eq!(messages[3]["content"], "sunny");
    }

    #[test]
    fn base64_images_become_data_urls() {
        let request = json!({
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "image",
                    "source": { "type": "base64", "media_type": "image/png", "data": "AAAA" },
                }],
            }],
        });
        let translated = to_openai_request(&request, "gpt-4o-mini").expect("translate");
        let parts = translated["messages"][0]["content"]
            .as_array()
            .expect("parts");
        assert_eq!(parts[0]["type"], "image_url");
        assert_eq!(parts[0]["image_url"]["url"], "data:image/png;base64,AAAA");
    }

    #[test]
    fn openai_answers_become_anthropic_messages() {
        let openai = json!({
            "id": "chatcmpl-9",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "Hello",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "get_weather", "arguments": "{\"location\":\"Paris\"}" },
                    }],
                },
                "finish_reason": "tool_calls",
            }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 4, "total_tokens": 9 },
        });
        let translated = to_anthropic_response(&openai, "alias").expect("translate");

        assert_eq!(translated["type"], "message");
        assert_eq!(translated["id"], "9");
        assert_eq!(translated["model"], "alias");
        assert_eq!(translated["content"][0]["type"], "text");
        assert_eq!(translated["content"][0]["text"], "Hello");
        assert_eq!(translated["content"][1]["type"], "tool_use");
        assert_eq!(translated["content"][1]["id"], "call_1");
        assert_eq!(translated["content"][1]["input"]["location"], "Paris");
        assert_eq!(translated["stop_reason"], "tool_use");
        assert_eq!(translated["usage"]["input_tokens"], 5);
        assert_eq!(translated["usage"]["output_tokens"], 4);
    }

    #[test]
    fn openai_errors_become_anthropic_errors() {
        let body = br#"{"error":{"message":"bad key","type":"authentication_error"}}"#;
        let translated = to_anthropic_error(body);
        assert_eq!(translated["type"], "error");
        assert_eq!(translated["error"]["type"], "authentication_error");
        assert_eq!(translated["error"]["message"], "bad key");
    }

    #[test]
    fn openai_chunks_become_anthropic_events() {
        let mut state = OutState::new("alias".to_string());
        let mut out: VecDeque<Bytes> = VecDeque::new();
        state.handle(
            &json!({
                "id": "chatcmpl-1",
                "choices": [{ "delta": { "role": "assistant", "content": "Hi" } }],
            }),
            &mut out,
        );
        state.handle(
            &json!({
                "choices": [{ "delta": {}, "finish_reason": "stop" }],
                "usage": { "prompt_tokens": 7, "completion_tokens": 3 },
            }),
            &mut out,
        );
        state.finish_stream(&mut out);

        let text: String = out
            .iter()
            .map(|bytes| String::from_utf8_lossy(bytes).to_string())
            .collect();
        assert!(text.starts_with("event: message_start"), "{text}");
        assert!(text.contains("event: content_block_start"), "{text}");
        assert!(text.contains(r#""type":"text_delta""#), "{text}");
        assert!(text.contains(r#""text":"Hi""#), "{text}");
        assert!(text.contains("event: content_block_stop"), "{text}");
        assert!(text.contains(r#""stop_reason":"end_turn""#), "{text}");
        assert!(text.contains(r#""output_tokens":3"#), "{text}");
        assert!(
            text.ends_with("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"),
            "{text}"
        );
    }

    #[test]
    fn tool_call_chunks_become_tool_use_blocks() {
        let mut state = OutState::new("alias".to_string());
        let mut out: VecDeque<Bytes> = VecDeque::new();
        state.handle(
            &json!({
                "choices": [{ "delta": { "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": "get_weather", "arguments": "" },
                }] } }],
            }),
            &mut out,
        );
        state.handle(
            &json!({
                "choices": [{
                    "delta": { "tool_calls": [{ "index": 0, "function": { "arguments": "{\"location\":" } }] },
                    "finish_reason": "tool_calls",
                }],
            }),
            &mut out,
        );
        state.finish_stream(&mut out);

        let text: String = out
            .iter()
            .map(|bytes| String::from_utf8_lossy(bytes).to_string())
            .collect();
        assert!(text.contains(r#""type":"tool_use""#), "{text}");
        assert!(text.contains(r#""name":"get_weather""#), "{text}");
        assert!(text.contains(r#""type":"input_json_delta""#), "{text}");
        assert!(text.contains(r#""partial_json":"{\"location\":"#), "{text}");
        assert!(text.contains(r#""stop_reason":"tool_use""#), "{text}");
    }
}
