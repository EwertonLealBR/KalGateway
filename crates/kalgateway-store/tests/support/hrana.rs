//! A stand-in for a remote Turso (libSQL) server.
//!
//! It speaks the parts of the Hrana v3 HTTP protocol the libSQL remote client
//! uses — `/v3/pipeline` and `/v3/cursor`, batons, batches with step conditions,
//! tagged values — in front of a local libSQL database file. Each Hrana stream
//! is one database connection, which is what makes transactions,
//! `is_autocommit` and stream closing behave the way the client expects.
//!
//! It is a test double, not a Turso server: there is no TLS, no namespace and no
//! replication index, and named statement arguments are refused.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json as AxumJson, Router};
use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine as _;
use libsql::{params_from_iter, Connection, Database, Value};
use serde_json::{json, Value as Json};
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;
use tokio::task::JoinHandle;

/// A stand-in server listening on loopback.
pub struct HranaStub {
    url: String,
    token: String,
    requests: Arc<AtomicU64>,
    task: JoinHandle<()>,
}

impl HranaStub {
    /// Serve the database file at `path`, accepting only `token`.
    pub async fn start(path: &Path, token: &str) -> Self {
        let db = libsql::Builder::new_local(path)
            .build()
            .await
            .expect("open the stand-in database");
        let db = Arc::new(db);
        {
            let conn = db.connect().expect("connect to the stand-in database");
            // A poller must not block the writer, which is what a server does.
            let mut rows = conn
                .query("PRAGMA journal_mode=WAL", ())
                .await
                .expect("journal mode");
            let _ = rows.next().await.expect("journal mode row");
        }

        let requests = Arc::new(AtomicU64::new(0));
        let state = Arc::new(StubState {
            db,
            token: token.to_string(),
            streams: Mutex::new(HashMap::new()),
            next_baton: AtomicU64::new(1),
            requests: requests.clone(),
        });
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the stand-in server");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new()
                    .route("/v3/pipeline", post(pipeline))
                    .route("/v3/cursor", post(cursor))
                    .with_state(state),
            )
            .await
            .expect("serve the stand-in server");
        });
        Self {
            url,
            token: token.to_string(),
            requests,
            task,
        }
    }

    /// The base URL to put in `store.url`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The value to put in `store.auth_token`.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// HTTP requests answered so far: one per round trip the client made.
    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }
}

impl Drop for HranaStub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct StubState {
    db: Arc<Database>,
    token: String,
    streams: Mutex<HashMap<String, Arc<AsyncMutex<Stream>>>>,
    next_baton: AtomicU64,
    requests: Arc<AtomicU64>,
}

/// One Hrana stream: a database connection and the SQL stored on it.
struct Stream {
    conn: Connection,
    sql: HashMap<i32, String>,
}

impl StubState {
    fn authorized(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            == Some(self.token.as_str())
    }

    /// The stream a baton names, or a new one when there is no baton.
    fn stream_for(&self, baton: Option<&str>) -> Result<(String, Arc<AsyncMutex<Stream>>), String> {
        if let Some(id) = baton {
            let found = self.streams.lock().expect("streams").get(id).cloned();
            return found
                .map(|stream| (id.to_string(), stream))
                .ok_or_else(|| format!("unknown baton {id}"));
        }
        let conn = self
            .db
            .connect()
            .map_err(|err| format!("cannot connect: {err}"))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|err| format!("cannot set the busy timeout: {err}"))?;
        let id = format!("baton-{}", self.next_baton.fetch_add(1, Ordering::Relaxed));
        let stream = Arc::new(AsyncMutex::new(Stream {
            conn,
            sql: HashMap::new(),
        }));
        self.streams
            .lock()
            .expect("streams")
            .insert(id.clone(), stream.clone());
        Ok((id, stream))
    }

    /// Drop a stream: its connection closes, and an open transaction rolls back.
    fn close_stream(&self, id: &str) {
        self.streams.lock().expect("streams").remove(id);
    }
}

fn bad_request(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        AxumJson(json!({ "error": message })),
    )
        .into_response()
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        AxumJson(json!({ "error": "unauthorized" })),
    )
        .into_response()
}

fn ok(response: Json) -> Json {
    json!({ "type": "ok", "response": response })
}

fn stream_error(message: String) -> Json {
    json!({
        "type": "error",
        "error": { "message": message, "code": "SQLITE_ERROR" },
    })
}

async fn pipeline(
    State(state): State<Arc<StubState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    state.requests.fetch_add(1, Ordering::Relaxed);
    if !state.authorized(&headers) {
        return unauthorized();
    }
    let request: Json = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(err) => return bad_request(&format!("invalid JSON: {err}")),
    };
    let baton = request
        .get("baton")
        .and_then(Json::as_str)
        .map(str::to_string);
    let requests = request
        .get("requests")
        .and_then(Json::as_array)
        .cloned()
        .unwrap_or_default();
    let (id, stream) = match state.stream_for(baton.as_deref()) {
        Ok(found) => found,
        Err(message) => return bad_request(&message),
    };

    let mut guard = stream.lock().await;
    let mut results = Vec::with_capacity(requests.len());
    let mut closing = false;
    let mut failed = false;
    for request in &requests {
        let kind = request
            .get("type")
            .and_then(Json::as_str)
            .unwrap_or_default();
        match kind {
            "close" => {
                closing = true;
                results.push(ok(json!({ "type": "close" })));
            }
            "get_autocommit" => results.push(ok(json!({
                "type": "get_autocommit",
                "is_autocommit": guard.conn.is_autocommit(),
            }))),
            // Nothing runs after a failed request; the client stops reading here.
            _ if failed => results.push(json!({ "type": "none" })),
            _ => match statement_request(&mut guard, kind, request).await {
                Ok(response) => results.push(ok(response)),
                Err(message) => {
                    failed = true;
                    results.push(stream_error(message));
                }
            },
        }
    }
    drop(guard);

    let baton = if closing {
        state.close_stream(&id);
        Json::Null
    } else {
        json!(id)
    };
    AxumJson(json!({ "baton": baton, "base_url": Json::Null, "results": results })).into_response()
}

async fn cursor(State(state): State<Arc<StubState>>, headers: HeaderMap, body: Bytes) -> Response {
    state.requests.fetch_add(1, Ordering::Relaxed);
    if !state.authorized(&headers) {
        return unauthorized();
    }
    let request: Json = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(err) => return bad_request(&format!("invalid JSON: {err}")),
    };
    let baton = request
        .get("baton")
        .and_then(Json::as_str)
        .map(str::to_string);
    let batch = request.get("batch").cloned().unwrap_or(Json::Null);
    let (id, stream) = match state.stream_for(baton.as_deref()) {
        Ok(found) => found,
        Err(message) => return bad_request(&message),
    };

    let mut lines = vec![json!({ "baton": id, "base_url": Json::Null }).to_string()];
    let mut guard = stream.lock().await;
    match run_steps(&mut guard, &batch, true).await {
        Ok(outcomes) => {
            for (index, outcome) in outcomes.iter().enumerate() {
                match outcome {
                    None => {}
                    Some(Ok(outcome)) => {
                        lines.push(
                            json!({ "type": "step_begin", "step": index, "cols": &outcome.cols })
                                .to_string(),
                        );
                        for row in &outcome.rows {
                            lines.push(json!({ "type": "row", "row": row }).to_string());
                        }
                        lines.push(
                            json!({
                                "type": "step_end",
                                "affected_row_count": outcome.affected.min(u64::from(u32::MAX)),
                                "last_inserted_rowid": outcome.rowid.to_string(),
                            })
                            .to_string(),
                        );
                    }
                    Some(Err(message)) => {
                        lines.push(
                            json!({
                                "type": "step_error",
                                "step": index,
                                "error": { "message": message, "code": "SQLITE_ERROR" },
                            })
                            .to_string(),
                        );
                        break;
                    }
                }
            }
        }
        Err(message) => {
            // A batch that cannot be read at all: nothing ran.
            lines.push(json!({ "type": "error", "error": message }).to_string());
        }
    }
    drop(guard);

    let mut body = String::new();
    for line in lines {
        body.push_str(&line);
        body.push('\n');
    }
    ([(header::CONTENT_TYPE, "application/x-ndjson")], body).into_response()
}

async fn statement_request(
    stream: &mut Stream,
    kind: &str,
    request: &Json,
) -> Result<Json, String> {
    match kind {
        "execute" => {
            let stmt = request.get("stmt").ok_or("execute without a statement")?;
            let outcome = run_step(stream, stmt, false).await?;
            Ok(json!({ "type": "execute", "result": stmt_result(&outcome) }))
        }
        "batch" => {
            let batch = request.get("batch").ok_or("batch without steps")?;
            let outcomes = run_steps(stream, batch, false).await?;
            let mut step_results = Vec::with_capacity(outcomes.len());
            let mut step_errors = Vec::with_capacity(outcomes.len());
            for outcome in outcomes {
                match outcome {
                    Some(Ok(outcome)) => {
                        step_results.push(stmt_result(&outcome));
                        step_errors.push(Json::Null);
                    }
                    Some(Err(message)) => {
                        step_results.push(Json::Null);
                        step_errors.push(json!({ "message": message, "code": "SQLITE_ERROR" }));
                    }
                    None => {
                        step_results.push(Json::Null);
                        step_errors.push(Json::Null);
                    }
                }
            }
            Ok(json!({
                "type": "batch",
                "result": {
                    "step_results": step_results,
                    "step_errors": step_errors,
                    "replication_index": Json::Null,
                },
            }))
        }
        "describe" => {
            let sql = statement_sql(stream, request)?;
            let statement = stream
                .conn
                .prepare(&sql)
                .await
                .map_err(|err| err.to_string())?;
            Ok(json!({
                "type": "describe",
                "result": {
                    "params": [],
                    "cols": columns(&statement),
                    "is_explain": false,
                    "is_readonly": false,
                },
            }))
        }
        "store_sql" => {
            let id = request
                .get("sql_id")
                .and_then(Json::as_i64)
                .ok_or("store_sql without an id")? as i32;
            let sql = request
                .get("sql")
                .and_then(Json::as_str)
                .ok_or("store_sql without sql")?;
            stream.sql.insert(id, sql.to_string());
            Ok(json!({ "type": "store_sql" }))
        }
        "close_sql" => {
            let id = request
                .get("sql_id")
                .and_then(Json::as_i64)
                .ok_or("close_sql without an id")? as i32;
            stream.sql.remove(&id);
            Ok(json!({ "type": "close_sql" }))
        }
        "sequence" => {
            let sql = statement_sql(stream, request)?;
            let statement = stream
                .conn
                .prepare(&sql)
                .await
                .map_err(|err| err.to_string())?;
            statement.run(()).await.map_err(|err| err.to_string())?;
            Ok(json!({ "type": "sequence" }))
        }
        other => Err(format!("unsupported request type: {other}")),
    }
}

/// What one statement left behind.
struct StepOutcome {
    cols: Vec<Json>,
    rows: Vec<Json>,
    affected: u64,
    rowid: i64,
}

type StepResult = Result<StepOutcome, String>;
type StepOutcomes = Vec<Option<StepResult>>;

/// Run the steps of a batch, honouring each step's condition. A step whose
/// condition does not hold is skipped and has neither a result nor an error.
async fn run_steps(
    stream: &mut Stream,
    batch: &Json,
    force_rows: bool,
) -> Result<StepOutcomes, String> {
    let steps = batch
        .get("steps")
        .and_then(Json::as_array)
        .cloned()
        .unwrap_or_default();
    let mut outcomes: StepOutcomes = Vec::with_capacity(steps.len());
    for step in &steps {
        let runs = match step.get("condition") {
            None | Some(Json::Null) => true,
            Some(condition) => evaluate(condition, &outcomes, stream.conn.is_autocommit())?,
        };
        if !runs {
            outcomes.push(None);
            continue;
        }
        let stmt = step.get("stmt").ok_or("a batch step without a statement")?;
        outcomes.push(Some(run_step(stream, stmt, force_rows).await));
    }
    Ok(outcomes)
}

fn evaluate(condition: &Json, outcomes: &StepOutcomes, autocommit: bool) -> Result<bool, String> {
    let kind = condition.get("type").and_then(Json::as_str);
    match kind {
        Some("ok") => Ok(matches!(step_outcome(outcomes, condition), Some(Ok(_)))),
        Some("error") => Ok(matches!(step_outcome(outcomes, condition), Some(Err(_)))),
        Some("not") => {
            let inner = condition.get("cond").ok_or("not without a condition")?;
            Ok(!evaluate(inner, outcomes, autocommit)?)
        }
        Some("and") | Some("or") => {
            let conds = condition
                .get("conds")
                .and_then(Json::as_array)
                .ok_or("a condition list without conditions")?;
            let any = kind == Some("or");
            let mut holds = !any;
            for cond in conds {
                let value = evaluate(cond, outcomes, autocommit)?;
                if any && value {
                    holds = true;
                    break;
                }
                if !any && !value {
                    holds = false;
                    break;
                }
            }
            Ok(holds)
        }
        Some("is_autocommit") => Ok(autocommit),
        other => Err(format!("unsupported batch condition: {other:?}")),
    }
}

/// The result of an earlier step, if it ran.
fn step_outcome<'a>(outcomes: &'a StepOutcomes, condition: &Json) -> Option<&'a StepResult> {
    let step = condition.get("step").and_then(Json::as_u64)? as usize;
    outcomes.get(step).and_then(Option::as_ref)
}

async fn run_step(stream: &mut Stream, stmt: &Json, force_rows: bool) -> StepResult {
    let sql = statement_sql(stream, stmt)?;
    let args = bind_args(stmt)?;
    let want_rows = force_rows
        || stmt
            .get("want_rows")
            .and_then(Json::as_bool)
            .unwrap_or(false);
    let statement = stream
        .conn
        .prepare(&sql)
        .await
        .map_err(|err| err.to_string())?;
    let cols = if want_rows {
        columns(&statement)
    } else {
        Vec::new()
    };
    let mut rows = Vec::new();
    if want_rows {
        let mut result = statement
            .query(params_from_iter(args))
            .await
            .map_err(|err| err.to_string())?;
        while let Some(row) = result.next().await.map_err(|err| err.to_string())? {
            rows.push(encode_row(&row)?);
        }
    } else {
        // `run`, not `execute`: a statement that answers rows is still a statement.
        statement
            .run(params_from_iter(args))
            .await
            .map_err(|err| err.to_string())?;
    }
    Ok(StepOutcome {
        cols,
        rows,
        affected: stream.conn.changes(),
        rowid: stream.conn.last_insert_rowid(),
    })
}

fn statement_sql(stream: &Stream, request: &Json) -> Result<String, String> {
    if let Some(sql) = request.get("sql").and_then(Json::as_str) {
        return Ok(sql.to_string());
    }
    let id = request
        .get("sql_id")
        .and_then(Json::as_i64)
        .ok_or("a statement without sql or sql_id")?;
    stream
        .sql
        .get(&(id as i32))
        .cloned()
        .ok_or_else(|| format!("unknown sql_id {id}"))
}

fn bind_args(stmt: &Json) -> Result<Vec<Value>, String> {
    if let Some(named) = stmt.get("named_args").and_then(Json::as_array) {
        if !named.is_empty() {
            return Err("the stand-in server does not bind named arguments".into());
        }
    }
    let args = stmt
        .get("args")
        .and_then(Json::as_array)
        .cloned()
        .unwrap_or_default();
    args.iter().map(decode_value).collect()
}

fn decode_value(value: &Json) -> Result<Value, String> {
    match value.get("type").and_then(Json::as_str) {
        Some("null") => Ok(Value::Null),
        Some("integer") => {
            let raw = value.get("value").ok_or("an integer without a value")?;
            let number = match raw {
                Json::String(text) => text.parse::<i64>().map_err(|err| err.to_string())?,
                Json::Number(number) => number.as_i64().ok_or("an integer that does not fit")?,
                _ => return Err("an integer as a string or a number".into()),
            };
            Ok(Value::Integer(number))
        }
        Some("float") => value
            .get("value")
            .and_then(Json::as_f64)
            .map(Value::Real)
            .ok_or_else(|| "a float without a value".into()),
        Some("text") => value
            .get("value")
            .and_then(Json::as_str)
            .map(|text| Value::Text(text.to_string()))
            .ok_or_else(|| "text without a value".into()),
        Some("blob") => {
            let text = value
                .get("base64")
                .and_then(Json::as_str)
                .ok_or("a blob without base64")?;
            STANDARD_NO_PAD
                .decode(text.trim_end_matches('='))
                .map(Value::Blob)
                .map_err(|err| err.to_string())
        }
        other => Err(format!("unsupported value type: {other:?}")),
    }
}

fn columns(statement: &libsql::Statement) -> Vec<Json> {
    statement
        .columns()
        .into_iter()
        .map(|column| json!({ "name": column.name(), "decltype": column.decl_type() }))
        .collect()
}

fn encode_row(row: &libsql::Row) -> Result<Json, String> {
    let mut values = Vec::with_capacity(row.column_count() as usize);
    for index in 0..row.column_count() {
        let value = row.get_value(index).map_err(|err| err.to_string())?;
        values.push(encode_value(&value));
    }
    Ok(Json::Array(values))
}

fn encode_value(value: &Value) -> Json {
    match value {
        Value::Null => json!({ "type": "null" }),
        Value::Integer(value) => json!({ "type": "integer", "value": value.to_string() }),
        Value::Real(value) => json!({ "type": "float", "value": value }),
        Value::Text(value) => json!({ "type": "text", "value": value }),
        Value::Blob(value) => json!({ "type": "blob", "base64": STANDARD_NO_PAD.encode(value) }),
    }
}

fn stmt_result(outcome: &StepOutcome) -> Json {
    json!({
        "cols": &outcome.cols,
        "rows": &outcome.rows,
        "affected_row_count": outcome.affected,
        "last_insert_rowid": outcome.rowid.to_string(),
        "replication_index": Json::Null,
        "rows_read": 0,
        "rows_written": 0,
        "query_duration_ms": 0.0,
    })
}
