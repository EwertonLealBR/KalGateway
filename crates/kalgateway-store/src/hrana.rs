//! A Hrana v3 client for remote Turso databases, over reqwest.
//!
//! libsql ships a remote client of its own, but it pins hyper 0.14, rustls 0.22
//! and h2 0.3: a stack with open advisories and no patched release that satisfies
//! its requirements. The gateway already speaks HTTPS through reqwest on a
//! current rustls, so the store talks the Hrana protocol itself. That is one
//! stream held open by a baton, statements sent to the pipeline endpoint, and
//! nothing else.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use base64::Engine as _;
use kalgateway_core::{Error, Result};
use libsql::Value;
use serde_json::{json, Value as Json};

/// How long one round trip to the database may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How much of a server's error body is kept in an error.
const BODY_PREVIEW: usize = 200;

/// What one statement left behind.
pub(crate) struct StmtResult {
    /// The rows it returned, by position.
    pub rows: Vec<Vec<Value>>,
    /// How many rows it changed.
    pub affected: u64,
}

/// A remote database: the pipeline endpoint, and the token that opens it.
pub(crate) struct Remote {
    http: reqwest::Client,
    endpoint: RwLock<String>,
    token: String,
}

impl Remote {
    /// Build a client for a database URL. Nothing is sent until a statement
    /// runs, so a gateway can start against a database that is not up yet.
    pub fn new(url: &str, token: &str) -> Result<Arc<Self>> {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|err| Error::Config(format!("cannot build the store client: {err}")))?;
        Ok(Arc::new(Self {
            http,
            endpoint: RwLock::new(pipeline_url(url)?),
            token: token.to_string(),
        }))
    }

    /// A stream on this database. The server creates it with the first request.
    pub fn stream(self: &Arc<Self>) -> Stream {
        Stream {
            remote: self.clone(),
            baton: None,
        }
    }

    fn endpoint(&self) -> String {
        self.endpoint.read().expect("endpoint").clone()
    }

    /// Follow a server that moved the database.
    fn redirect(&self, base_url: &str) {
        if let Ok(url) = pipeline_url(base_url) {
            *self.endpoint.write().expect("endpoint") = url;
        }
    }
}

/// The pipeline endpoint of a database URL. A libsql URL is HTTPS, and a query
/// string on the URL stays on the endpoint.
fn pipeline_url(url: &str) -> Result<String> {
    let trimmed = url.trim();
    let base = match trimmed.strip_prefix("libsql://") {
        Some(rest) => format!("https://{rest}"),
        None if trimmed.starts_with("https://") || trimmed.starts_with("http://") => {
            trimmed.to_string()
        }
        None => {
            return Err(Error::Config(format!(
                "store.url {trimmed} is not a remote database URL"
            )))
        }
    };
    let (path, query) = match base.find('?') {
        Some(index) => (&base[..index], &base[index..]),
        None => (base.as_str(), ""),
    };
    Ok(format!("{}/v3/pipeline{query}", path.trim_end_matches('/')))
}

/// One Hrana stream: a connection the server keeps open between requests.
pub(crate) struct Stream {
    remote: Arc<Remote>,
    /// The handle the server handed back; none once the stream has ended.
    baton: Option<String>,
}

impl Stream {
    /// Run one statement. With close, the stream ends with it.
    pub async fn execute(
        &mut self,
        sql: &str,
        args: Vec<Value>,
        want_rows: bool,
        close: bool,
    ) -> Result<StmtResult> {
        let request = json!({
            "type": "execute",
            "stmt": {
                "sql": sql,
                "args": args.iter().map(encode_value).collect::<Vec<Json>>(),
                "want_rows": want_rows,
            },
        });
        let mut responses = self.pipeline(vec![request], close).await?;
        let response = responses
            .pop()
            .ok_or_else(|| Error::Store("the remote store answered nothing".into()))?;
        stmt_result(&response)
    }

    /// End the stream. A transaction left open on it is rolled back by the server.
    pub async fn close(&mut self) -> Result<()> {
        if self.baton.is_none() {
            return Ok(());
        }
        let outcome = self.pipeline(Vec::new(), true).await;
        self.baton = None;
        let _ = outcome;
        Ok(())
    }

    /// Send requests on this stream and answer with one response per request.
    async fn pipeline(&mut self, requests: Vec<Json>, close: bool) -> Result<Vec<Json>> {
        let sent = requests.len();
        let mut all = requests;
        if close {
            all.push(json!({ "type": "close" }));
        }
        let body = json!({ "baton": self.baton, "requests": all });

        let response = self
            .remote
            .http
            .post(self.remote.endpoint())
            .bearer_auth(&self.remote.token)
            .json(&body)
            .send()
            .await
            .map_err(|err| Error::Store(format!("the remote store is unreachable: {err}")))?;
        let status = response.status();
        let text = response.text().await.map_err(|err| {
            Error::Store(format!(
                "the remote store's answer could not be read: {err}"
            ))
        })?;
        if !status.is_success() {
            return Err(Error::Store(format!(
                "the remote store answered HTTP {}: {}",
                status.as_u16(),
                preview(&text)
            )));
        }
        let parsed: Json = serde_json::from_str(&text)
            .map_err(|err| Error::Store(format!("the remote store's answer is not JSON: {err}")))?;

        self.baton = parsed
            .get("baton")
            .and_then(Json::as_str)
            .map(str::to_string);
        if let Some(base) = parsed.get("base_url").and_then(Json::as_str) {
            self.remote.redirect(base);
        }

        let results = parsed
            .get("results")
            .and_then(Json::as_array)
            .ok_or_else(|| Error::Store("the remote store's answer has no results".into()))?;
        let mut responses = Vec::with_capacity(sent);
        for (index, result) in results.iter().enumerate() {
            if index >= sent {
                // The answer to the close this call appended: the stream is over
                // either way, and a close that failed says nothing about the work.
                break;
            }
            match result.get("type").and_then(Json::as_str) {
                Some("ok") => responses.push(result.get("response").cloned().unwrap_or(Json::Null)),
                Some("error") => return Err(stream_error(result)),
                // A request after a failed one: the server stopped reading here.
                _ => responses.push(Json::Null),
            }
        }
        Ok(responses)
    }
}

fn stream_error(result: &Json) -> Error {
    let message = result
        .pointer("/error/message")
        .and_then(Json::as_str)
        .unwrap_or("no message");
    let code = result
        .pointer("/error/code")
        .and_then(Json::as_str)
        .unwrap_or("no code");
    Error::Store(format!(
        "the remote store refused a statement: {message} ({code})"
    ))
}

fn stmt_result(response: &Json) -> Result<StmtResult> {
    let result = response
        .get("result")
        .ok_or_else(|| Error::Store("a remote answer has no statement result".into()))?;
    let affected = result
        .get("affected_row_count")
        .and_then(count)
        .unwrap_or(0);
    let mut rows = Vec::new();
    if let Some(list) = result.get("rows").and_then(Json::as_array) {
        for row in list {
            let values = row
                .as_array()
                .ok_or_else(|| Error::Store("a remote row is not a list of values".into()))?;
            rows.push(
                values
                    .iter()
                    .map(decode_value)
                    .collect::<Result<Vec<Value>>>()?,
            );
        }
    }
    Ok(StmtResult { rows, affected })
}

/// A count the server may send as a number or as text.
fn count(value: &Json) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
}

fn encode_value(value: &Value) -> Json {
    match value {
        Value::Null => json!({ "type": "null" }),
        Value::Integer(number) => json!({ "type": "integer", "value": number.to_string() }),
        Value::Real(number) => json!({ "type": "float", "value": number }),
        Value::Text(text) => json!({ "type": "text", "value": text }),
        Value::Blob(bytes) => json!({ "type": "blob", "base64": STANDARD.encode(bytes) }),
    }
}

fn decode_value(value: &Json) -> Result<Value> {
    let kind = value
        .get("type")
        .and_then(Json::as_str)
        .ok_or_else(|| Error::Store("a remote value has no type".into()))?;
    match kind {
        "null" => Ok(Value::Null),
        "integer" => {
            let raw = value
                .get("value")
                .ok_or_else(|| Error::Store("a remote integer has no value".into()))?;
            let number = match raw {
                Json::String(text) => text.parse::<i64>().map_err(|err| {
                    Error::Store(format!("a remote integer is not a number: {err}"))
                })?,
                Json::Number(number) => number
                    .as_i64()
                    .ok_or_else(|| Error::Store("a remote integer does not fit".into()))?,
                _ => {
                    return Err(Error::Store(
                        "a remote integer is neither text nor a number".into(),
                    ))
                }
            };
            Ok(Value::Integer(number))
        }
        "float" => value
            .get("value")
            .and_then(Json::as_f64)
            .map(Value::Real)
            .ok_or_else(|| Error::Store("a remote float has no value".into())),
        "text" => value
            .get("value")
            .and_then(Json::as_str)
            .map(|text| Value::Text(text.to_string()))
            .ok_or_else(|| Error::Store("a remote text has no value".into())),
        "blob" => {
            let text = value
                .get("base64")
                .and_then(Json::as_str)
                .ok_or_else(|| Error::Store("a remote blob has no base64".into()))?;
            STANDARD_NO_PAD
                .decode(text.trim_end_matches('='))
                .map(Value::Blob)
                .map_err(|err| Error::Store(format!("a remote blob is not base64: {err}")))
        }
        other => Err(Error::Store(format!(
            "a remote value has an unknown type {other}"
        ))),
    }
}

/// The start of a server's error body, so an error stays one line.
fn preview(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= BODY_PREVIEW {
        return trimmed.to_string();
    }
    let mut short: String = trimmed.chars().take(BODY_PREVIEW).collect();
    short.push_str("...");
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_libsql_url_is_https_and_keeps_its_query() {
        assert_eq!(
            pipeline_url("libsql://db.turso.io").expect("url"),
            "https://db.turso.io/v3/pipeline"
        );
        assert_eq!(
            pipeline_url("http://127.0.0.1:8080/").expect("url"),
            "http://127.0.0.1:8080/v3/pipeline"
        );
        assert_eq!(
            pipeline_url("https://db.example.com/?x=1").expect("url"),
            "https://db.example.com/v3/pipeline?x=1"
        );
        assert!(pipeline_url("file:./kalgateway.db").is_err());
    }

    #[test]
    fn values_round_trip() {
        let values = [
            Value::Null,
            Value::Integer(-7),
            Value::Real(1.5),
            Value::Text("hello".into()),
            Value::Blob(vec![0, 1, 255]),
        ];
        for value in values {
            let encoded = encode_value(&value);
            assert_eq!(decode_value(&encoded).expect("decode"), value);
        }
    }

    #[test]
    fn an_integer_may_arrive_as_text_or_a_number() {
        assert_eq!(
            decode_value(&json!({ "type": "integer", "value": "42" })).expect("text"),
            Value::Integer(42)
        );
        assert_eq!(
            decode_value(&json!({ "type": "integer", "value": 42 })).expect("number"),
            Value::Integer(42)
        );
        assert!(decode_value(&json!({ "type": "blob" })).is_err());
        assert!(decode_value(&json!({ "value": 1 })).is_err());
    }

    #[test]
    fn a_long_error_body_is_cut_short() {
        let body = "x".repeat(BODY_PREVIEW + 50);
        assert_eq!(preview(&body).chars().count(), BODY_PREVIEW + 3);
        assert_eq!(preview("  short  "), "short");
    }
}
