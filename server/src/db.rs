//! Thin D1 helpers so handlers read as SQL plus arguments.

use serde::de::DeserializeOwned;
use worker::wasm_bindgen::JsValue;
use worker::*;

pub fn s(v: &str) -> JsValue {
    JsValue::from_str(v)
}
pub fn n(v: i64) -> JsValue {
    JsValue::from_f64(v as f64)
}

pub async fn all<T: DeserializeOwned>(
    db: &D1Database,
    sql: &str,
    args: &[JsValue],
) -> Result<Vec<T>> {
    db.prepare(sql).bind(args)?.all().await?.results::<T>()
}

pub async fn first<T: DeserializeOwned>(
    db: &D1Database,
    sql: &str,
    args: &[JsValue],
) -> Result<Option<T>> {
    db.prepare(sql).bind(args)?.first::<T>(None).await
}

/// Run a write and return how many rows it changed.
pub async fn run(db: &D1Database, sql: &str, args: &[JsValue]) -> Result<usize> {
    let r = db.prepare(sql).bind(args)?.run().await?;
    Ok(r.meta()?.and_then(|m| m.changes).unwrap_or(0))
}

/// Several writes in one transaction. Returns the changes of each statement.
pub async fn batch(db: &D1Database, stmts: Vec<(&str, Vec<JsValue>)>) -> Result<Vec<usize>> {
    let mut prepared = Vec::with_capacity(stmts.len());
    for (sql, args) in stmts {
        prepared.push(db.prepare(sql).bind(&args)?);
    }
    let rs = db.batch(prepared).await?;
    let mut out = Vec::new();
    for r in rs {
        out.push(r.meta()?.and_then(|m| m.changes).unwrap_or(0));
    }
    Ok(out)
}

#[derive(serde::Deserialize)]
pub struct Count {
    pub c: i64,
}

pub async fn count(db: &D1Database, sql: &str, args: &[JsValue]) -> Result<i64> {
    Ok(first::<Count>(db, sql, args)
        .await?
        .map(|c| c.c)
        .unwrap_or(0))
}
