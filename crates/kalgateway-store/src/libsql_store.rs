use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use kalgateway_core::{new_id, now_rfc3339, validate_name, Error, Resource, ResourceKind, Result};
use libsql::{Builder, Value};

use crate::hrana::Remote;
use crate::migrations::MIGRATIONS;
use crate::session::{store_err, RemoteSession, Row, Session, Tx};
use crate::{
    ApiKeyRecord, Change, ChangeOp, KalStore, NewApiKey, NewUser, ProviderSecret, StoreTarget,
    UsageEvent, UserRecord,
};

/// Columns in one usage event row, and so the bound values per row.
const USAGE_COLUMNS: usize = 14;
/// Usage rows per INSERT. Fourteen values a row keeps this well inside the 999
/// bound variables SQLite has always allowed, and a batch of 500 events costs a
/// dozen statements instead of 500 — which is what a remote store needs, where
/// every statement is a round trip over the network.
const USAGE_ROWS_PER_INSERT: usize = 50;

fn usage_insert(rows: usize) -> &'static str {
    use std::sync::OnceLock;
    static SQL: [OnceLock<String>; USAGE_ROWS_PER_INSERT] =
        [const { OnceLock::new() }; USAGE_ROWS_PER_INSERT];
    SQL[rows - 1].get_or_init(|| {
        let fields = std::iter::repeat_n("?", USAGE_COLUMNS)
            .collect::<Vec<_>>()
            .join(",");
        let slots = std::iter::repeat_n(format!("({fields})"), rows)
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "INSERT INTO usage_events (id, at, request_id, api_key_id, model_id, provider, \
             upstream_model, input_tokens, output_tokens, cached_tokens, cost_micros, status, \
             latency_ms, error) VALUES {slots} ON CONFLICT (id) DO NOTHING"
        )
    })
}

/// The bound values of a statement.
macro_rules! args {
    ($($value:expr),* $(,)?) => {
        vec![$(Value::from($value)),*]
    };
}

fn user_from_row(row: &Row) -> Result<UserRecord> {
    Ok(UserRecord {
        id: row.text(0)?,
        username: row.text(1)?,
        password_hash: row.text(2)?,
        must_change_password: row.integer(3)? != 0,
        is_demo: row.integer(4)? != 0,
        created_at: row.text(5)?,
        updated_at: row.text(6)?,
    })
}

fn parse_op(value: &str) -> Result<ChangeOp> {
    ChangeOp::parse(value).ok_or_else(|| Error::Store(format!("unknown changelog op: {value}")))
}

fn optional_text(value: Option<&str>) -> Value {
    match value {
        Some(text) => Value::Text(text.to_string()),
        None => Value::Null,
    }
}

fn optional_u64(value: Option<u64>) -> Value {
    match value {
        Some(number) => Value::Integer(number as i64),
        None => Value::Null,
    }
}

fn optional_i64_as_u64(value: Option<i64>) -> Option<u64> {
    value.map(|number| number.max(0) as u64)
}

/// libSQL-backed implementation of KalStore: a local database file, or a remote
/// database reached over the Hrana protocol.
pub struct LibsqlStore {
    /// Held for the lifetime of the store: a connection does not keep the
    /// database it was opened from alive.
    _db: Option<libsql::Database>,
    session: Session,
}

impl LibsqlStore {
    /// Open the store at target. A local target is a database file; a remote
    /// target is a libSQL server reached over the Hrana HTTP protocol, where
    /// every statement is a round trip. Opening a remote store talks to nothing:
    /// the first statement does.
    pub async fn open(target: &StoreTarget) -> Result<Self> {
        match target {
            StoreTarget::Local { path } => {
                let db = Builder::new_local(path).build().await.map_err(store_err)?;
                let conn = db.connect().map_err(store_err)?;
                conn.busy_timeout(Duration::from_secs(5))
                    .map_err(store_err)?;
                // A private in-memory database cannot be opened by another connection.
                let reader = if path == ":memory:" || path.is_empty() {
                    None
                } else {
                    let reader = db.connect().map_err(store_err)?;
                    reader
                        .busy_timeout(Duration::from_secs(5))
                        .map_err(store_err)?;
                    Some(reader)
                };
                Ok(Self {
                    _db: Some(db),
                    session: Session::local(conn, reader),
                })
            }
            StoreTarget::Remote { url, auth_token } => {
                let remote = Remote::new(url, auth_token)?;
                Ok(Self {
                    _db: None,
                    session: Session::Remote(RemoteSession::new(remote)),
                })
            }
            StoreTarget::Replica { .. } => Err(Error::Config(
                "replica store targets are not implemented yet".into(),
            )),
        }
    }

    async fn meta_u64(&self, key: &str) -> Result<u64> {
        let rows = self
            .session
            .query("SELECT value FROM meta WHERE key = ?1", args![key])
            .await?;
        match rows.first() {
            Some(row) => Ok(row.text(0)?.parse().unwrap_or(0)),
            None => Ok(0),
        }
    }

    /// Read the revision counter and advance it by one, inside a transaction.
    async fn bump_revision(tx: &mut Tx) -> Result<u64> {
        let rows = tx
            .query("SELECT value FROM meta WHERE key = 'revision'", Vec::new())
            .await?;
        let current = match rows.first() {
            Some(row) => row.text(0)?.parse::<u64>().unwrap_or(0),
            None => 0,
        };
        let next = current + 1;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('revision', ?1) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            args![next.to_string()],
        )
        .await?;
        Ok(next)
    }

    /// Append a changelog entry for a write that is not a generic resource.
    async fn record_change(
        tx: &mut Tx,
        revision: u64,
        subject_id: &str,
        kind: ResourceKind,
        op: ChangeOp,
        actor: &str,
        at: &str,
    ) -> Result<()> {
        tx.execute(
            "INSERT INTO changelog (revision, resource_id, kind, op, actor, at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            args![
                revision as i64,
                subject_id,
                kind.as_str(),
                op.as_str(),
                actor,
                at
            ],
        )
        .await?;
        Ok(())
    }
}

#[async_trait]
impl KalStore for LibsqlStore {
    async fn check_window(
        &self,
        caller: &str,
        subject: &str,
        minute: i64,
        requests: Option<u64>,
        tokens: Option<u64>,
    ) -> Result<crate::WindowDecision> {
        use crate::WindowDecision;
        let cap = |n: Option<u64>| n.unwrap_or(u64::MAX).min(i64::MAX as u64) as i64;
        // Each admission races only inside this single conditional write. A
        // slower clock must never roll the shared window backwards.
        let rows=self.session.query(
            "INSERT INTO limit_windows (caller,subject,minute,requests,tokens) VALUES (?1,?2,?3,1,0)
             ON CONFLICT(caller,subject) DO UPDATE SET
              requests=CASE WHEN minute<?3 THEN 1 ELSE requests+1 END,
              tokens=CASE WHEN minute<?3 THEN 0 ELSE tokens END, minute=max(minute,?3)
             WHERE minute<?3 OR (requests<?4 AND tokens<?5)
             RETURNING requests",
            args![caller,subject,minute,cap(requests),cap(tokens)]
        ).await?;
        if !rows.is_empty() {
            return Ok(WindowDecision::Allow);
        }
        if let Some(max) = requests {
            let counts = self
                .session
                .query(
                    "SELECT requests FROM limit_windows WHERE caller=?1 AND subject=?2",
                    args![caller, subject],
                )
                .await?;
            if let Some(row) = counts.first() {
                if row.integer(0)? as u64 >= max {
                    return Ok(WindowDecision::Requests);
                }
            }
        }
        Ok(WindowDecision::Tokens)
    }

    async fn add_tokens(
        &self,
        caller: &str,
        subject: &str,
        minute: i64,
        tokens: u64,
    ) -> Result<()> {
        self.session.execute(
            "INSERT INTO limit_windows(caller,subject,minute,requests,tokens) VALUES (?1,?2,?3,0,?4)
             ON CONFLICT(caller,subject) DO UPDATE SET
              requests=CASE WHEN minute<?3 THEN 0 ELSE requests END,
              tokens=CASE WHEN minute<?3 THEN ?4 ELSE min(9223372036854775807,tokens+?4) END,
              minute=max(minute,?3)",
            args![caller,subject,minute,tokens.min(i64::MAX as u64) as i64]
        ).await?;
        Ok(())
    }

    async fn expire_windows(&self, before: i64) -> Result<()> {
        self.session
            .execute("DELETE FROM limit_windows WHERE minute<?1", args![before])
            .await?;
        Ok(())
    }

    async fn compact_usage(&self, raw_before: &str, daily_before: &str) -> Result<u64> {
        if daily_before > raw_before {
            return Err(Error::Invalid(
                "summary retention must cover raw retention".into(),
            ));
        }
        // Move a bounded page per transaction. Late journal replays add to
        // previous daily totals. The delete and rollup commit together.
        let mut tx = self.session.begin().await?;
        let result=async {
            tx.execute("INSERT INTO usage_daily(day,caller,model,status,requests,input_tokens,output_tokens,cost_micros,priced,reported)
                SELECT substr(at,1,10),coalesce(api_key_id,''),coalesce(model_id,''),status,
                       count(*),coalesce(sum(input_tokens),0),coalesce(sum(output_tokens),0),
                       coalesce(sum(cost_micros),0),count(cost_micros),count(coalesce(input_tokens,output_tokens))
                FROM (SELECT * FROM usage_events WHERE at<?1 ORDER BY at,id LIMIT 1000)
                WHERE at>=?2 GROUP BY 1,2,3,4
                ON CONFLICT(day,caller,model,status) DO UPDATE SET
                requests=requests+excluded.requests,input_tokens=input_tokens+excluded.input_tokens,
                output_tokens=output_tokens+excluded.output_tokens,cost_micros=cost_micros+excluded.cost_micros,
                priced=priced+excluded.priced,reported=reported+excluded.reported",
                args![raw_before,daily_before]).await?;
            let n=tx.execute("DELETE FROM usage_events WHERE id IN (SELECT id FROM usage_events WHERE at<?1 ORDER BY at,id LIMIT 1000)",args![raw_before]).await?;
            tx.execute("DELETE FROM usage_daily WHERE day<?1",args![daily_before]).await?;
            Ok(n)
        }.await;
        tx.finish(result).await
    }

    async fn daily_usage(&self, limit: u32) -> Result<Vec<serde_json::Value>> {
        let rows=self.session.query("SELECT day,caller,model,status,requests,input_tokens,output_tokens,cost_micros,priced,reported
            FROM usage_daily ORDER BY day DESC,caller,model,status LIMIT ?1",args![i64::from(limit)]).await?;
        rows.iter().map(|r|Ok(serde_json::json!({
          "day":r.text(0)?,"api_key_id":r.text(1)?,"model":r.text(2)?,"status":r.text(3)?,
          "requests":r.integer(4)?,"input_tokens":r.integer(5)?,"output_tokens":r.integer(6)?,
          "cost_micros":r.integer(7)?,"priced":r.integer(8)?,"reported":r.integer(9)?
        }))).collect()
    }

    async fn save_batch_object(&self, obj: &crate::BatchObject) -> Result<()> {
        self.session.execute("INSERT INTO batch_objects(caller,kind,id,model,binding,endpoint) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(caller,kind,id) DO NOTHING",
            args![obj.caller.as_str(),obj.kind.as_str(),obj.id.as_str(),obj.model.as_str(),obj.binding.as_str(),obj.endpoint.as_str()]).await?;
        Ok(())
    }
    async fn batch_object(
        &self,
        caller: &str,
        kind: &str,
        id: &str,
    ) -> Result<Option<crate::BatchObject>> {
        let rows=self.session.query("SELECT model,binding,endpoint FROM batch_objects WHERE caller=?1 AND kind=?2 AND id=?3",args![caller,kind,id]).await?;
        rows.first()
            .map(|row| {
                Ok(crate::BatchObject {
                    caller: caller.to_owned(),
                    kind: kind.to_owned(),
                    id: id.to_owned(),
                    model: row.text(0)?,
                    binding: row.text(1)?,
                    endpoint: row.text(2)?,
                })
            })
            .transpose()
    }
    async fn reserve_budget(
        &self,
        budgets: &[kalgateway_core::budget::Budget],
        w: kalgateway_core::budget::Windows,
        nanos: i64,
    ) -> Result<bool> {
        if nanos < 0 || budgets.is_empty() {
            return Err(Error::Invalid("invalid reservation".into()));
        }
        let caps: Vec<_> = budgets
            .iter()
            .map(|b| {
                serde_json::json!([
                    b.name,
                    b.spec.daily_micros,
                    b.spec.weekly_micros,
                    b.spec.monthly_micros
                ])
            })
            .collect();
        // One SQLite write statement gives all scopes the same snapshot even
        // when separate processes contend for the last cents of a team cap.
        let rows = self
            .session
            .query(
                "WITH caps AS MATERIALIZED (
                SELECT value ->> 0 AS name, (value ->> 1)*1000 AS d,
                       (value ->> 2)*1000 AS w, (value ->> 3)*1000 AS m FROM json_each(?1)
             ), blocked AS MATERIALIZED (
                SELECT c.name FROM caps c LEFT JOIN budget_usage u
                  ON c.name=u.name AND u.day BETWEEN min(?3,?4) AND ?2
                GROUP BY c.name
                HAVING coalesce(sum(u.nanos) FILTER (WHERE u.day=?2),0) > c.d-?5
                    OR coalesce(sum(u.nanos) FILTER (WHERE u.day>=?3),0) > c.w-?5
                    OR coalesce(sum(u.nanos) FILTER (WHERE u.day>=?4),0) > c.m-?5
             )
             INSERT INTO budget_usage(name,day,nanos)
             SELECT name,?2,?5 FROM caps WHERE NOT EXISTS (SELECT 1 FROM blocked)
             ON CONFLICT(name,day) DO UPDATE SET nanos=nanos+excluded.nanos
             RETURNING name",
                args![
                    serde_json::Value::Array(caps).to_string(),
                    w.daily,
                    w.weekly,
                    w.monthly,
                    nanos
                ],
            )
            .await?;
        Ok(rows.len() == budgets.len())
    }

    async fn adjust_budget(&self, names: &[String], day: i64, delta: i64) -> Result<()> {
        self.session.execute(
            "UPDATE budget_usage SET nanos=nanos+?3 WHERE day=?2 AND name IN (SELECT value FROM json_each(?1))",
            args![serde_json::json!(names).to_string(),day,delta]
        ).await?;
        Ok(())
    }

    async fn budget_usage(
        &self,
        w: kalgateway_core::budget::Windows,
    ) -> Result<HashMap<String, [i64; 3]>> {
        let rows = self
            .session
            .query(
                "SELECT name, sum(CASE WHEN day=?1 THEN nanos ELSE 0 END),
                sum(CASE WHEN day>=?2 THEN nanos ELSE 0 END),
                sum(CASE WHEN day>=?3 THEN nanos ELSE 0 END)
             FROM budget_usage WHERE day BETWEEN min(?2,?3) AND ?1 GROUP BY name",
                args![w.daily, w.weekly, w.monthly],
            )
            .await?;
        rows.iter()
            .map(|r| Ok((r.text(0)?, [r.integer(1)?, r.integer(2)?, r.integer(3)?])))
            .collect()
    }

    async fn migrate(&self) -> Result<u64> {
        let current = self.schema_version().await?;
        let mut applied = current;
        for (index, (name, sql)) in MIGRATIONS.iter().enumerate() {
            let version = index as u64 + 1;
            if version <= current {
                continue;
            }
            tracing::info!(migration = name, version, "applying store migration");
            self.session.batch(sql).await?;
            self.session
                .execute(
                    "INSERT INTO meta (key, value) VALUES ('schema_version', ?1) \
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    args![version.to_string()],
                )
                .await?;
            applied = version;
        }
        Ok(applied)
    }

    async fn schema_version(&self) -> Result<u64> {
        let rows = self
            .session
            .query(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'meta'",
                Vec::new(),
            )
            .await?;
        if rows.is_empty() {
            return Ok(0);
        }
        self.meta_u64("schema_version").await
    }

    async fn health(&self) -> Result<()> {
        self.session.query("SELECT 1", Vec::new()).await?;
        Ok(())
    }

    async fn revision(&self) -> Result<u64> {
        self.meta_u64("revision").await
    }

    async fn list_resources(&self) -> Result<Vec<Resource>> {
        let rows = self
            .session
            .query(
                "SELECT id, kind, name, spec, revision, created_at, updated_at \
                 FROM resources WHERE deleted_at IS NULL ORDER BY kind, name",
                Vec::new(),
            )
            .await?;

        let mut resources = Vec::with_capacity(rows.len());
        for row in rows {
            let kind: ResourceKind = row.text(1)?.parse().map_err(|err: Error| {
                Error::Store(format!("stored resource has a bad kind: {err}"))
            })?;
            let spec_text = row.text(3)?;
            let spec = serde_json::from_str(&spec_text).map_err(|err| {
                Error::Store(format!("stored resource has invalid spec JSON: {err}"))
            })?;
            resources.push(Resource {
                id: row.text(0)?,
                kind,
                name: row.text(2)?,
                spec,
                revision: row.integer(4)? as u64,
                created_at: row.text(5)?,
                updated_at: row.text(6)?,
            });
        }
        Ok(resources)
    }

    async fn changes_since(&self, revision: u64, limit: u32) -> Result<Vec<Change>> {
        let rows = self
            .session
            .query(
                "SELECT revision, resource_id, kind, op, actor, at FROM changelog \
                 WHERE revision > ?1 ORDER BY revision ASC LIMIT ?2",
                args![revision as i64, i64::from(limit)],
            )
            .await?;

        let mut changes = Vec::with_capacity(rows.len());
        for row in rows {
            let kind: ResourceKind = row.text(2)?.parse().map_err(|err: Error| {
                Error::Store(format!("changelog entry has a bad kind: {err}"))
            })?;
            changes.push(Change {
                revision: row.integer(0)? as u64,
                resource_id: row.text(1)?,
                kind,
                op: parse_op(&row.text(3)?)?,
                actor: row.text(4)?,
                at: row.text(5)?,
            });
        }
        Ok(changes)
    }

    async fn upsert_resource(
        &self,
        kind: ResourceKind,
        name: &str,
        spec: serde_json::Value,
        actor: &str,
    ) -> Result<Resource> {
        validate_name(name)?;
        let spec_text = serde_json::to_string(&spec)
            .map_err(|err| Error::Invalid(format!("spec is not serialisable: {err}")))?;
        let now = now_rfc3339();

        let mut tx = self.session.begin().await?;
        let outcome: Result<Resource> = async {
            let existing: Option<(String, String)> = {
                let rows = tx
                    .query(
                        "SELECT id, created_at FROM resources \
                         WHERE kind = ?1 AND name = ?2 AND deleted_at IS NULL",
                        args![kind.as_str(), name],
                    )
                    .await?;
                match rows.into_iter().next() {
                    Some(row) => Some((row.text(0)?, row.text(1)?)),
                    None => None,
                }
            };

            let revision = Self::bump_revision(&mut tx).await?;

            let (id, created_at) = match existing {
                Some((id, created_at)) => {
                    tx.execute(
                        "UPDATE resources SET spec = ?2, revision = ?3, updated_at = ?4, deleted_at = NULL \
                         WHERE id = ?1",
                        args![
                            id.clone(),
                            spec_text.as_str(),
                            revision as i64,
                            now.as_str()
                        ],
                    )
                    .await?;
                    (id, created_at)
                }
                None => {
                    let id = new_id();
                    tx.execute(
                        "INSERT INTO resources (id, kind, name, spec, revision, created_at, updated_at) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        args![
                            id.clone(),
                            kind.as_str(),
                            name,
                            spec_text.as_str(),
                            revision as i64,
                            now.as_str(),
                            now.as_str()
                        ],
                    )
                    .await?;
                    (id, now.clone())
                }
            };

            Self::record_change(&mut tx, revision, &id, kind, ChangeOp::Upsert, actor, &now)
                .await?;

            Ok(Resource {
                id,
                kind,
                name: name.to_string(),
                spec,
                revision,
                created_at,
                updated_at: now.clone(),
            })
        }
        .await;
        tx.finish(outcome).await
    }

    async fn delete_resource(&self, kind: ResourceKind, name: &str, actor: &str) -> Result<()> {
        let now = now_rfc3339();

        let mut tx = self.session.begin().await?;
        let outcome: Result<()> = async {
            let rows = tx
                .query(
                    "SELECT id FROM resources WHERE kind = ?1 AND name = ?2 AND deleted_at IS NULL",
                    args![kind.as_str(), name],
                )
                .await?;
            let Some(row) = rows.into_iter().next() else {
                return Err(Error::NotFound(format!("{kind}/{name}")));
            };
            let id = row.text(0)?;

            let revision = Self::bump_revision(&mut tx).await?;
            tx.execute(
                "UPDATE resources SET deleted_at = ?2, updated_at = ?2, revision = ?3 WHERE id = ?1",
                args![id.clone(), now.as_str(), revision as i64],
            )
            .await?;
            Self::record_change(&mut tx, revision, &id, kind, ChangeOp::Delete, actor, &now)
                .await?;
            Ok(())
        }
        .await;
        tx.finish(outcome).await
    }

    async fn list_api_keys(&self) -> Result<Vec<ApiKeyRecord>> {
        let rows = self
            .session
            .query(
                "SELECT k.id, k.name, k.key_hash, k.key_prefix, k.allowed_models, k.expires_at, \
                        k.revoked_at, k.created_at, l.policy \
                 FROM api_keys k LEFT JOIN api_key_limits l ON l.api_key_id = k.id \
                 ORDER BY k.created_at, k.id",
                Vec::new(),
            )
            .await?;

        let mut mcp_servers: HashMap<String, Vec<String>> = HashMap::new();
        for row in self
            .session
            .query(
                "SELECT api_key_id, server FROM api_key_mcp_servers ORDER BY api_key_id, server",
                Vec::new(),
            )
            .await?
        {
            mcp_servers
                .entry(row.text(0)?)
                .or_default()
                .push(row.text(1)?);
        }

        let mut a2a_agents: HashMap<String, Vec<String>> = HashMap::new();
        for row in self
            .session
            .query(
                "SELECT api_key_id, agent FROM api_key_a2a_agents ORDER BY api_key_id, agent",
                Vec::new(),
            )
            .await?
        {
            a2a_agents
                .entry(row.text(0)?)
                .or_default()
                .push(row.text(1)?);
        }

        let mut keys = Vec::with_capacity(rows.len());
        for row in rows {
            let allowed_text = row.text(4)?;
            let allowed_models: Vec<String> =
                serde_json::from_str(&allowed_text).map_err(|err| {
                    Error::Store(format!("stored api key has invalid allowed_models: {err}"))
                })?;
            let id = row.text(0)?;
            let allowed_mcp_servers = mcp_servers.remove(&id).unwrap_or_default();
            let allowed_a2a_agents = a2a_agents.remove(&id).unwrap_or_default();
            keys.push(ApiKeyRecord {
                id,
                name: row.text(1)?,
                key_hash: row.text(2)?,
                key_prefix: row.text(3)?,
                allowed_models,
                allowed_mcp_servers,
                allowed_a2a_agents,
                expires_at: row.opt_text(5)?,
                revoked_at: row.opt_text(6)?,
                created_at: row.text(7)?,
                limit_policy: row.opt_text(8)?,
            });
        }
        Ok(keys)
    }

    async fn create_api_key(&self, key: NewApiKey<'_>, actor: &str) -> Result<ApiKeyRecord> {
        let NewApiKey {
            name,
            key_hash,
            key_prefix,
            allowed_models,
            allowed_mcp_servers,
            allowed_a2a_agents,
            limit_policy,
            expires_at,
        } = key;
        validate_name(name)?;
        if key_hash.trim().is_empty() {
            return Err(Error::Invalid("key_hash must not be empty".into()));
        }
        for server in allowed_mcp_servers {
            validate_name(server)?;
        }
        for agent in allowed_a2a_agents {
            validate_name(agent)?;
        }
        if let Some(policy) = limit_policy {
            validate_name(policy)?;
        }
        let allowed_text = serde_json::to_string(allowed_models)
            .map_err(|err| Error::Invalid(format!("allowed_models: {err}")))?;
        let now = now_rfc3339();
        let id = new_id();

        let mut tx = self.session.begin().await?;
        let outcome: Result<()> = async {
            let revision = Self::bump_revision(&mut tx).await?;
            tx.execute(
                "INSERT INTO api_keys (id, name, key_hash, key_prefix, allowed_models, expires_at, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                args![
                    id.clone(),
                    name,
                    key_hash,
                    key_prefix,
                    allowed_text.as_str(),
                    optional_text(expires_at),
                    now.as_str()
                ],
            )
            .await?;
            for server in allowed_mcp_servers {
                tx.execute(
                    "INSERT INTO api_key_mcp_servers (api_key_id, server) VALUES (?1, ?2) \
                     ON CONFLICT (api_key_id, server) DO NOTHING",
                    args![id.clone(), server.as_str()],
                )
                .await?;
            }
            for agent in allowed_a2a_agents {
                tx.execute(
                    "INSERT INTO api_key_a2a_agents (api_key_id, agent) VALUES (?1, ?2) \
                     ON CONFLICT (api_key_id, agent) DO NOTHING",
                    args![id.clone(), agent.as_str()],
                )
                .await?;
            }
            if let Some(policy) = limit_policy {
                tx.execute(
                    "INSERT INTO api_key_limits (api_key_id, policy) VALUES (?1, ?2) \
                     ON CONFLICT (api_key_id) DO UPDATE SET policy = excluded.policy",
                    args![id.clone(), policy],
                )
                .await?;
            }
            Self::record_change(
                &mut tx,
                revision,
                &id,
                ResourceKind::ApiKey,
                ChangeOp::Upsert,
                actor,
                &now,
            )
            .await?;
            Ok(())
        }
        .await;
        tx.finish(outcome).await?;

        Ok(ApiKeyRecord {
            id,
            name: name.to_string(),
            key_hash: key_hash.to_string(),
            key_prefix: key_prefix.to_string(),
            allowed_models: allowed_models.to_vec(),
            allowed_mcp_servers: allowed_mcp_servers.to_vec(),
            allowed_a2a_agents: allowed_a2a_agents.to_vec(),
            limit_policy: limit_policy.map(str::to_string),
            expires_at: expires_at.map(str::to_string),
            revoked_at: None,
            created_at: now,
        })
    }

    async fn revoke_api_key(&self, id: &str, actor: &str) -> Result<()> {
        let now = now_rfc3339();

        let mut tx = self.session.begin().await?;
        let outcome: Result<()> = async {
            let changed = tx
                .execute(
                    "UPDATE api_keys SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
                    args![id, now.as_str()],
                )
                .await?;
            if changed == 0 {
                return Err(Error::NotFound(format!("api_key/{id}")));
            }

            let revision = Self::bump_revision(&mut tx).await?;
            Self::record_change(
                &mut tx,
                revision,
                id,
                ResourceKind::ApiKey,
                ChangeOp::Delete,
                actor,
                &now,
            )
            .await?;
            Ok(())
        }
        .await;
        tx.finish(outcome).await
    }

    async fn list_provider_secrets(&self) -> Result<Vec<ProviderSecret>> {
        let rows = self
            .session
            .query(
                "SELECT name, ciphertext, kek_id FROM provider_keys ORDER BY name",
                Vec::new(),
            )
            .await?;

        let mut secrets = Vec::with_capacity(rows.len());
        for row in rows {
            secrets.push(ProviderSecret {
                name: row.text(0)?,
                ciphertext: row.text(1)?,
                kek_id: row.text(2)?,
            });
        }
        Ok(secrets)
    }

    async fn put_provider_secret(
        &self,
        name: &str,
        ciphertext: &str,
        kek_id: &str,
        actor: &str,
    ) -> Result<()> {
        validate_name(name)?;
        if ciphertext.trim().is_empty() {
            return Err(Error::Invalid("ciphertext must not be empty".into()));
        }
        let now = now_rfc3339();

        let mut tx = self.session.begin().await?;
        let outcome: Result<()> = async {
            let revision = Self::bump_revision(&mut tx).await?;
            tx.execute(
                "INSERT INTO provider_keys (name, ciphertext, kek_id, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?4) \
                 ON CONFLICT (name) DO UPDATE SET ciphertext = excluded.ciphertext, \
                   kek_id = excluded.kek_id, updated_at = excluded.updated_at",
                args![name, ciphertext, kek_id, now.as_str()],
            )
            .await?;
            Self::record_change(
                &mut tx,
                revision,
                name,
                ResourceKind::ProviderKey,
                ChangeOp::Upsert,
                actor,
                &now,
            )
            .await?;
            Ok(())
        }
        .await;
        tx.finish(outcome).await
    }

    async fn delete_provider_secret(&self, name: &str, actor: &str) -> Result<()> {
        let now = now_rfc3339();

        let mut tx = self.session.begin().await?;
        let outcome: Result<()> = async {
            let changed = tx
                .execute("DELETE FROM provider_keys WHERE name = ?1", args![name])
                .await?;
            if changed == 0 {
                return Err(Error::NotFound(format!("provider_key/{name}")));
            }

            let revision = Self::bump_revision(&mut tx).await?;
            Self::record_change(
                &mut tx,
                revision,
                name,
                ResourceKind::ProviderKey,
                ChangeOp::Delete,
                actor,
                &now,
            )
            .await?;
            Ok(())
        }
        .await;
        tx.finish(outcome).await
    }

    async fn insert_usage_events(&self, events: &[UsageEvent]) -> Result<u64> {
        if events.is_empty() {
            return Ok(0);
        }

        // A single insert is already atomic, including on a remote primary.
        let mut tx = if events.len() > USAGE_ROWS_PER_INSERT {
            Some(self.session.begin().await?)
        } else {
            None
        };
        let outcome: Result<u64> = async {
            let mut inserted = 0u64;
            for chunk in events.chunks(USAGE_ROWS_PER_INSERT) {
                let sql = usage_insert(chunk.len());
                let mut values = Vec::with_capacity(chunk.len() * USAGE_COLUMNS);
                for event in chunk {
                    values.push(Value::Text(event.id.clone()));
                    values.push(Value::Text(event.at.clone()));
                    values.push(Value::Text(event.request_id.clone()));
                    values.push(optional_text(event.api_key_id.as_deref()));
                    values.push(optional_text(event.model_id.as_deref()));
                    values.push(optional_text(event.provider.as_deref()));
                    values.push(optional_text(event.upstream_model.as_deref()));
                    values.push(optional_u64(event.input_tokens));
                    values.push(optional_u64(event.output_tokens));
                    values.push(optional_u64(event.cached_tokens));
                    values.push(optional_u64(event.cost_micros));
                    values.push(Value::Text(event.status.clone()));
                    values.push(optional_u64(event.latency_ms));
                    values.push(optional_text(event.error.as_deref()));
                }
                inserted += match &mut tx {
                    Some(tx) => tx.execute(sql, values).await?,
                    None => self.session.execute(sql, values).await?,
                };
            }
            Ok(inserted)
        }
        .await;
        match tx {
            Some(tx) => tx.finish(outcome).await,
            None => outcome,
        }
    }

    async fn usage_events(&self, limit: u32) -> Result<Vec<UsageEvent>> {
        self.usage_by_request("", limit).await
    }

    async fn usage_by_request(&self, request_id: &str, limit: u32) -> Result<Vec<UsageEvent>> {
        let mut sql = String::from("SELECT id, at, request_id, api_key_id, model_id, provider, upstream_model, input_tokens, output_tokens, cached_tokens, cost_micros, status, latency_ms, error FROM usage_events");
        let mut args = args![i64::from(limit.clamp(1, 10_000))];
        if !request_id.is_empty() {
            sql.push_str(" WHERE request_id = ?2");
            args.push(Value::Text(request_id.to_owned()));
        }
        sql.push_str(" ORDER BY at DESC, id DESC LIMIT ?1");
        let rows = self.session.query(&sql, args).await?;
        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            events.push(UsageEvent {
                id: row.text(0)?,
                at: row.text(1)?,
                request_id: row.text(2)?,
                api_key_id: row.opt_text(3)?,
                model_id: row.opt_text(4)?,
                provider: row.opt_text(5)?,
                upstream_model: row.opt_text(6)?,
                input_tokens: optional_i64_as_u64(row.opt_integer(7)?),
                output_tokens: optional_i64_as_u64(row.opt_integer(8)?),
                cached_tokens: optional_i64_as_u64(row.opt_integer(9)?),
                cost_micros: optional_i64_as_u64(row.opt_integer(10)?),
                status: row.text(11)?,
                latency_ms: optional_i64_as_u64(row.opt_integer(12)?),
                error: row.opt_text(13)?,
            });
        }
        Ok(events)
    }

    async fn list_users(&self) -> Result<Vec<UserRecord>> {
        let rows = self
            .session
            .query(
                "SELECT id, username, password_hash, must_change_password, is_demo, created_at, updated_at \
                 FROM users ORDER BY created_at, id",
                Vec::new(),
            )
            .await?;
        rows.iter().map(user_from_row).collect()
    }

    async fn user_by_name(&self, username: &str) -> Result<Option<UserRecord>> {
        let rows = self
            .session
            .query(
                "SELECT id, username, password_hash, must_change_password, is_demo, created_at, updated_at \
                 FROM users WHERE username = ?1",
                args![username],
            )
            .await?;
        rows.first().map(user_from_row).transpose()
    }

    async fn create_user(&self, user: NewUser<'_>) -> Result<UserRecord> {
        let NewUser {
            username,
            password_hash,
            must_change_password,
            is_demo,
        } = user;
        if username.trim().is_empty() {
            return Err(Error::Invalid("username must not be empty".into()));
        }
        if password_hash.trim().is_empty() {
            return Err(Error::Invalid("password_hash must not be empty".into()));
        }
        let now = now_rfc3339();
        let id = new_id();

        let mut tx = self.session.begin().await?;
        let outcome: Result<()> = async {
            let taken = tx
                .query("SELECT id FROM users WHERE username = ?1", args![username])
                .await?;
            if !taken.is_empty() {
                return Err(Error::Conflict(format!("user/{username}")));
            }
            tx.execute(
                "INSERT INTO users (id, username, password_hash, must_change_password, is_demo, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                args![
                    id.clone(),
                    username,
                    password_hash,
                    i64::from(must_change_password),
                    i64::from(is_demo),
                    now.as_str()
                ],
            )
            .await?;
            Ok(())
        }
        .await;
        tx.finish(outcome).await?;

        Ok(UserRecord {
            id,
            username: username.to_string(),
            password_hash: password_hash.to_string(),
            must_change_password,
            is_demo,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    async fn set_credentials(&self, id: &str, username: &str, password_hash: &str) -> Result<()> {
        if username.trim().is_empty() {
            return Err(Error::Invalid("username must not be empty".into()));
        }
        if password_hash.trim().is_empty() {
            return Err(Error::Invalid("password_hash must not be empty".into()));
        }
        let now = now_rfc3339();

        let mut tx = self.session.begin().await?;
        let outcome: Result<()> = async {
            let taken = tx
                .query(
                    "SELECT id FROM users WHERE username = ?1 AND id <> ?2",
                    args![username, id],
                )
                .await?;
            if !taken.is_empty() {
                return Err(Error::Conflict(format!("user/{username}")));
            }
            let changed = tx
                .execute(
                    "UPDATE users SET username = ?2, password_hash = ?3, must_change_password = 0, \
                       is_demo = 0, updated_at = ?4 WHERE id = ?1",
                    args![id, username, password_hash, now.as_str()],
                )
                .await?;
            if changed == 0 {
                return Err(Error::NotFound(format!("user/{id}")));
            }
            Ok(())
        }
        .await;
        tx.finish(outcome).await
    }

    async fn create_session(
        &self,
        token_hash: &str,
        user_id: &str,
        now: i64,
        expires_at: i64,
    ) -> Result<()> {
        let created = now_rfc3339();

        let mut tx = self.session.begin().await?;
        let outcome: Result<()> = async {
            tx.execute("DELETE FROM sessions WHERE expires_at <= ?1", args![now])
                .await?;
            tx.execute(
                "INSERT INTO sessions (token_hash, user_id, created_at, expires_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                args![token_hash, user_id, created.as_str(), expires_at],
            )
            .await?;
            Ok(())
        }
        .await;
        tx.finish(outcome).await
    }

    async fn session_user(&self, token_hash: &str, now: i64) -> Result<Option<UserRecord>> {
        let rows = self
            .session
            .query(
                "SELECT u.id, u.username, u.password_hash, u.must_change_password, u.is_demo, \
                        u.created_at, u.updated_at \
                 FROM sessions s JOIN users u ON u.id = s.user_id \
                 WHERE s.token_hash = ?1 AND s.expires_at > ?2",
                args![token_hash, now],
            )
            .await?;
        rows.first().map(user_from_row).transpose()
    }

    async fn delete_session(&self, token_hash: &str) -> Result<()> {
        self.session
            .execute(
                "DELETE FROM sessions WHERE token_hash = ?1",
                args![token_hash],
            )
            .await?;
        Ok(())
    }

    async fn delete_other_sessions(&self, user_id: &str, keep: &str) -> Result<u64> {
        self.session
            .execute(
                "DELETE FROM sessions WHERE user_id = ?1 AND token_hash <> ?2",
                args![user_id, keep],
            )
            .await
    }
}
