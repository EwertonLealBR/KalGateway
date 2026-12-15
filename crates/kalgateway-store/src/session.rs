//! One database session — a local file or a remote database — behind one small
//! surface, so the store's queries do not know which one they are talking to.

use std::sync::Arc;

use fallible_iterator::FallibleIterator;
use kalgateway_core::{Error, Result};
use libsql::{params_from_iter, Value};
use sqlite3_parser::lexer::sql::Parser;
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::hrana::{Remote, Stream};

/// Map a libSQL failure onto the store's error type.
pub(crate) fn store_err(err: libsql::Error) -> Error {
    Error::Store(err.to_string())
}

/// One row of a result, read by position.
pub(crate) struct Row(Vec<Value>);

impl Row {
    fn value(&self, index: usize) -> Result<&Value> {
        self.0
            .get(index)
            .ok_or_else(|| Error::Store(format!("a result has no column {index}")))
    }

    fn wrong(&self, index: usize, wanted: &str, found: &Value) -> Error {
        Error::Store(format!("column {index} is {found:?}, not {wanted}"))
    }

    /// Text in a column that always has one.
    pub fn text(&self, index: usize) -> Result<String> {
        match self.value(index)? {
            Value::Text(text) => Ok(text.clone()),
            other => Err(self.wrong(index, "text", other)),
        }
    }

    /// Text in a column that may be empty.
    pub fn opt_text(&self, index: usize) -> Result<Option<String>> {
        match self.value(index)? {
            Value::Null => Ok(None),
            Value::Text(text) => Ok(Some(text.clone())),
            other => Err(self.wrong(index, "text", other)),
        }
    }

    /// An integer in a column that always has one.
    pub fn integer(&self, index: usize) -> Result<i64> {
        match self.value(index)? {
            Value::Integer(number) => Ok(*number),
            other => Err(self.wrong(index, "an integer", other)),
        }
    }

    /// An integer in a column that may be empty.
    pub fn opt_integer(&self, index: usize) -> Result<Option<i64>> {
        match self.value(index)? {
            Value::Null => Ok(None),
            Value::Integer(number) => Ok(Some(*number)),
            other => Err(self.wrong(index, "an integer", other)),
        }
    }
}

/// Each statement is used under its owning connection's mutex. Only static
/// control and admission queries are cached, never user-supplied SQL.
pub(crate) struct Local {
    conn: libsql::Connection,
    statements: std::collections::HashMap<String, libsql::Statement>,
}
impl Local {
    fn new(conn: libsql::Connection) -> Self {
        Self {
            conn,
            statements: Default::default(),
        }
    }
    async fn prepare(&mut self, sql: &str) -> Result<&libsql::Statement> {
        if !self.statements.contains_key(sql) {
            let stmt = self.conn.prepare(sql).await.map_err(store_err)?;
            if self.statements.len() >= 32 {
                self.statements.clear();
            }
            self.statements.insert(sql.to_owned(), stmt);
        }
        let stmt = &self.statements[sql];
        stmt.reset();
        Ok(stmt)
    }
}
pub(crate) enum Session {
    Local {
        writer: Arc<Mutex<Local>>,
        reader: Arc<Mutex<Local>>,
    },
    Remote(RemoteSession),
}

/// Each pipeline has its own baton. Transactional writers stay ordered while
/// independent reads and atomic admission statements use separate streams.
pub(crate) struct RemoteSession {
    remote: Arc<Remote>,
    slots: tokio::sync::Semaphore,
    transaction: Arc<Mutex<()>>,
}
impl RemoteSession {
    pub fn new(remote: Arc<Remote>) -> Self {
        Self {
            remote,
            slots: tokio::sync::Semaphore::new(8),
            transaction: Arc::new(Mutex::new(())),
        }
    }
}

impl Session {
    pub fn local(conn: libsql::Connection, read: Option<libsql::Connection>) -> Self {
        let writer = Arc::new(Mutex::new(Local::new(conn)));
        let reader = read
            .map(|c| Arc::new(Mutex::new(Local::new(c))))
            .unwrap_or_else(|| writer.clone());
        Self::Local { writer, reader }
    }
    /// Run a statement that returns no rows. Rows changed is the answer.
    pub async fn execute(&self, sql: &str, args: Vec<Value>) -> Result<u64> {
        match self {
            Session::Local { writer, .. } => writer
                .lock()
                .await
                .prepare(sql)
                .await?
                .execute(params_from_iter(args))
                .await
                .map(|n| n as u64)
                .map_err(store_err),
            Session::Remote(session) => {
                let _guard = session
                    .slots
                    .acquire()
                    .await
                    .expect("private semaphore stays open");
                let mut stream = session.remote.stream();
                let result = stream.execute(sql, args, false, true).await?;
                Ok(result.affected)
            }
        }
    }

    /// Run a statement and collect its rows.
    pub async fn query(&self, sql: &str, args: Vec<Value>) -> Result<Vec<Row>> {
        match self {
            Session::Local { writer, reader } => {
                // INSERT ... RETURNING and budget CTEs always use the writer.
                let mut conn = if sql.starts_with("SELECT ") {
                    reader
                } else {
                    writer
                }
                .lock()
                .await;
                let mut rows = conn
                    .prepare(sql)
                    .await?
                    .query(params_from_iter(args))
                    .await
                    .map_err(store_err)?;
                let mut collected = Vec::new();
                while let Some(row) = rows.next().await.map_err(store_err)? {
                    collected.push(local_row(&row)?);
                }
                Ok(collected)
            }
            Session::Remote(session) => {
                let _guard = session
                    .slots
                    .acquire()
                    .await
                    .expect("private semaphore stays open");
                let mut stream = session.remote.stream();
                let result = stream.execute(sql, args, true, true).await?;
                Ok(result.rows.into_iter().map(Row).collect())
            }
        }
    }

    /// Run every statement of a migration, in one transaction.
    pub async fn batch(&self, sql: &str) -> Result<()> {
        let statements = split_statements(sql)?;
        let mut tx = self.begin().await?;
        let mut outcome = Ok(());
        for statement in &statements {
            if let Err(err) = tx.execute(statement, Vec::new()).await {
                outcome = Err(err);
                break;
            }
        }
        tx.finish(outcome).await
    }

    /// Start a transaction. Every way out of it goes through Tx::finish.
    pub async fn begin(&self) -> Result<Tx> {
        match self {
            Session::Local { writer: conn, .. } => {
                let guard = conn.clone().lock_owned().await;
                Ok(Tx::Local {
                    tx: guard.conn.transaction().await.map_err(store_err)?,
                    _guard: guard,
                })
            }
            Session::Remote(session) => {
                let guard = session.transaction.clone().lock_owned().await;
                let mut stream = session.remote.stream();
                if let Err(err) = stream.execute("BEGIN", Vec::new(), false, false).await {
                    let _ = stream.close().await;
                    return Err(err);
                }
                Ok(Tx::Remote {
                    stream,
                    _guard: guard,
                })
            }
        }
    }
}

/// A transaction in progress.
pub(crate) enum Tx {
    Local {
        tx: libsql::Transaction,
        _guard: OwnedMutexGuard<Local>,
    },
    Remote {
        stream: Stream,
        /// Held until the transaction ends, so nothing else uses the stream.
        _guard: OwnedMutexGuard<()>,
    },
}

impl Tx {
    pub async fn execute(&mut self, sql: &str, args: Vec<Value>) -> Result<u64> {
        match self {
            Tx::Local { tx, _guard } => tx
                .execute(sql, params_from_iter(args))
                .await
                .map_err(store_err),
            Tx::Remote { stream, .. } => {
                let result = stream.execute(sql, args, false, false).await?;
                Ok(result.affected)
            }
        }
    }

    pub async fn query(&mut self, sql: &str, args: Vec<Value>) -> Result<Vec<Row>> {
        match self {
            Tx::Local { tx, _guard } => {
                let mut rows = tx
                    .query(sql, params_from_iter(args))
                    .await
                    .map_err(store_err)?;
                let mut collected = Vec::new();
                while let Some(row) = rows.next().await.map_err(store_err)? {
                    collected.push(local_row(&row)?);
                }
                Ok(collected)
            }
            Tx::Remote { stream, .. } => {
                let result = stream.execute(sql, args, true, false).await?;
                Ok(result.rows.into_iter().map(Row).collect())
            }
        }
    }

    /// Commit when the work succeeded, roll back when it did not. A transaction
    /// that is dropped without either leaves the connection open, so every path
    /// in the store ends here.
    pub async fn finish<T>(self, outcome: Result<T>) -> Result<T> {
        match outcome {
            Ok(value) => {
                self.commit().await?;
                Ok(value)
            }
            Err(err) => {
                let _ = self.rollback().await;
                Err(err)
            }
        }
    }

    pub async fn commit(self) -> Result<()> {
        match self {
            Tx::Local { tx, _guard } => tx.commit().await.map_err(store_err),
            Tx::Remote { mut stream, .. } => {
                let outcome = stream
                    .execute("COMMIT", Vec::new(), false, true)
                    .await
                    .map(|_| ());
                if outcome.is_err() {
                    let _ = stream.close().await;
                }
                outcome
            }
        }
    }

    pub async fn rollback(self) -> Result<()> {
        match self {
            Tx::Local { tx, _guard } => tx.rollback().await.map_err(store_err),
            Tx::Remote { mut stream, .. } => {
                let outcome = stream
                    .execute("ROLLBACK", Vec::new(), false, true)
                    .await
                    .map(|_| ());
                if outcome.is_err() {
                    let _ = stream.close().await;
                }
                outcome
            }
        }
    }
}

fn local_row(row: &libsql::Row) -> Result<Row> {
    let count = row.column_count();
    let mut values = Vec::with_capacity(count.max(0) as usize);
    for index in 0..count {
        values.push(row.get_value(index).map_err(store_err)?);
    }
    Ok(Row(values))
}

/// Split a migration into the statements it holds, the way libSQL does: with the
/// SQLite parser, so a semicolon inside a string or a comment is not a boundary.
pub(crate) fn split_statements(sql: &str) -> Result<Vec<String>> {
    let mut parser = Parser::new(sql.as_bytes());
    let mut statements = Vec::new();
    loop {
        match parser.next() {
            Ok(Some(cmd)) => {
                let text = cmd.to_string();
                if !text.trim().is_empty() {
                    statements.push(text);
                }
            }
            Ok(None) => break,
            Err(err) => {
                return Err(Error::Store(format!(
                    "a migration could not be read: {err}"
                )))
            }
        }
    }
    Ok(statements)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_migration_is_split_into_its_statements() {
        let sql = "CREATE TABLE a (x TEXT);\n-- a comment; with a semicolon\nINSERT INTO a VALUES (';');\n";
        let statements = split_statements(sql).expect("split");
        assert_eq!(statements.len(), 2, "{statements:?}");
    }

    #[test]
    fn a_row_reads_its_columns_by_position() {
        let row = Row(vec![
            Value::Text("alpha".into()),
            Value::Integer(3),
            Value::Null,
        ]);
        assert_eq!(row.text(0).expect("text"), "alpha");
        assert_eq!(row.integer(1).expect("integer"), 3);
        assert_eq!(row.opt_text(2).expect("null"), None);
        assert_eq!(row.opt_integer(2).expect("null"), None);
        assert!(row.text(1).is_err());
        assert!(row.text(9).is_err());
    }
}
