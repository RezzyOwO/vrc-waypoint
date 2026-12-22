//! Daily backup of the database to R2 (production only: the dev Worker has no `BACKUPS` bucket).
//!
//! D1's own Time Travel undoes mistakes inside the database. This copy lives outside of it, for
//! the day the database itself is gone. One SQL file per day; the bucket deletes files after 14
//! days. Restoring is described in `server/README.md`.

use serde::Deserialize;
use worker::*;

use crate::db;

/// Data that is only useful for minutes, or that nobody misses after a restore (apps log in again
/// on their own). Every other table is copied, so a new one can't be forgotten.
const SKIP: [&str; 6] = [
    "sessions",
    "discord_codes",
    "presence",
    "health",
    "health_days",
    "samples",
];

#[derive(Deserialize)]
struct Column {
    tbl: String,
    col: String,
}

#[derive(Deserialize)]
struct Line {
    line: String,
}

/// A query that returns each row of `table` as one `INSERT` statement; SQLite does the quoting.
fn dump_query(table: &str, columns: &[&str]) -> String {
    let id = |x: &str| format!("\"{}\"", x.replace('"', "\"\""));
    let names = columns.iter().map(|c| id(c)).collect::<Vec<_>>().join(",");
    let values = columns
        .iter()
        .map(|c| format!("quote({})", id(c)))
        .collect::<Vec<_>>()
        .join("||','||");
    // this text sits inside a string literal of the query
    let start = format!("INSERT INTO {} ({names}) VALUES (", id(table)).replace('\'', "''");
    format!(
        "SELECT '{start}'||{values}||');' AS line FROM {}",
        id(table)
    )
}

async fn dump(d1: &D1Database) -> Result<String> {
    let columns = db::all::<Column>(
        d1,
        "SELECT m.name AS tbl, c.name AS col FROM sqlite_master m, pragma_table_info(m.name) c \
         WHERE m.type = 'table' AND substr(m.name, 1, 7) != 'sqlite_' \
         AND substr(m.name, 1, 4) != '_cf_' AND substr(m.name, 1, 3) != 'd1_' \
         ORDER BY m.name, c.cid",
        &[],
    )
    .await?;
    let queries = columns
        .chunk_by(|a, b| a.tbl == b.tbl)
        .filter(|c| !SKIP.contains(&c[0].tbl.as_str()))
        .map(|c| {
            let names: Vec<&str> = c.iter().map(|x| x.col.as_str()).collect();
            d1.prepare(dump_query(&c[0].tbl, &names))
        })
        .collect::<Vec<_>>();
    if queries.is_empty() {
        return Err(Error::RustError("no tables found".into()));
    }
    // one batch is one transaction, so the tables fit together
    let mut out = String::from("PRAGMA defer_foreign_keys = on;\n");
    for table in d1.batch(queries).await? {
        for row in table.results::<Line>()? {
            out.push_str(&row.line);
            out.push('\n');
        }
    }
    Ok(out)
}

/// Write today's backup, if this Worker has a bucket for it.
pub async fn run(env: &Env, d1: &D1Database) {
    let Ok(bucket) = env.bucket("BACKUPS") else {
        return;
    };
    let now = String::from(js_sys::Date::new_0().to_iso_string());
    let key = format!("waypoint-{}.sql", &now[..10]);
    let result = async {
        let sql = dump(d1).await?;
        bucket.put(&key, sql).execute().await
    }
    .await;
    if let Err(e) = result {
        console_error!("backup failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_query_quotes_names() {
        assert_eq!(
            dump_query("hubs", &["id", "name"]),
            r#"SELECT 'INSERT INTO "hubs" ("id","name") VALUES ('||quote("id")||','||quote("name")||');' AS line FROM "hubs""#
        );
        assert!(dump_query("it's", &["a"]).starts_with(r#"SELECT 'INSERT INTO "it''s" "#));
    }
}
