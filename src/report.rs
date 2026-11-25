use rusqlite::Connection;
use serde::Serialize;

use crate::Result;

#[derive(Debug, Serialize)]
pub struct Workspace {
    pub team: bool,
    pub available: i64,
    pub reserved: i64,
    pub spent: i64,
    pub version: i64,
    pub runs: Vec<Run>,
}

#[derive(Debug, Serialize)]
pub struct Run {
    pub id: String,
    pub admitted: bool,
    pub version: i64,
    pub input_rate: i64,
    pub output_rate: i64,
    pub inputs: Option<i64>,
    pub outputs: Option<i64>,
    pub charge: Option<i64>,
    pub hold: i64,
}

/// Read totals and receipts at one database snapshot.
pub fn snapshot(db: &mut Connection) -> Result<Workspace> {
    let tx = db.transaction()?;
    let mut workspace = tx.query_row(
        "SELECT team, budget - reserved - spent, reserved, spent, (SELECT MAX(version) FROM price)
         FROM workspace JOIN budget_usage USING (id)",
        [],
        |row| {
            Ok(Workspace {
                team: row.get(0)?,
                available: row.get(1)?,
                reserved: row.get(2)?,
                spent: row.get(3)?,
                version: row.get(4)?,
                runs: Vec::new(),
            })
        },
    )?;
    let mut query = tx.prepare(
        "SELECT id, admitted, version, input_rate, output_rate, inputs, outputs, charge, hold
         FROM run JOIN price USING (version) ORDER BY run.rowid DESC",
    )?;
    workspace.runs = query
        .query_map([], |row| {
            Ok(Run {
                id: row.get(0)?,
                admitted: row.get(1)?,
                version: row.get(2)?,
                input_rate: row.get(3)?,
                output_rate: row.get(4)?,
                inputs: row.get(5)?,
                outputs: row.get(6)?,
                charge: row.get(7)?,
                hold: row.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(workspace)
}

/// Rebuild totals from run history and compare with the admission counters in one read.
pub fn reconcile(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT balance.reserved = u.reserved AND balance.spent = u.spent
         FROM balance CROSS JOIN budget_usage AS u",
        [],
        |row| row.get(0),
    )?)
}
