//! Transactional reservations and usage settlement for one AI workspace.
//! Amounts are integer USD microdollars. A run ID identifies one immutable admission decision.

pub mod adjustments;
mod report;
pub use report::{reconcile, snapshot, Run, Workspace};

use std::{path::Path, time::Duration};

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use thiserror::Error;

const TOKEN_LIMIT: i64 = 20_000;
pub type Result<T> = std::result::Result<T, BillingError>;

#[derive(Debug, Error)]
pub enum BillingError {
    #[error("run ID must be 1 to 64 ASCII letters, digits or hyphens")]
    InvalidId,
    #[error("token counts must be between zero and 20000")]
    InvalidUsage,
    #[error("token price is negative or exceeds the supported amount")]
    InvalidPrice,
    #[error("unknown run")]
    UnknownRun,
    #[error("run was declined")]
    Declined,
    #[error("final usage differs from the recorded settlement")]
    ConflictingUsage,
    #[error("unsupported database schema version {0}")]
    SchemaVersion(i64),
    #[error("billing database failed")]
    Database(#[from] rusqlite::Error),
}

pub fn connect(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    db.execute_batch("PRAGMA foreign_keys = ON")?;
    Ok(db)
}

/// Upgrade legacy databases atomically before accepting requests.
pub fn init(db: &mut Connection) -> Result<()> {
    db.execute_batch("PRAGMA journal_mode = WAL")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    match tx.query_row("PRAGMA user_version", [], |row| row.get(0))? {
        0 => {
            tx.execute_batch(include_str!("schema.sql"))?;
            tx.execute_batch(include_str!("budget.sql"))?;
        }
        1 => {}
        version => return Err(BillingError::SchemaVersion(version)),
    }
    tx.commit()?;
    Ok(())
}

pub fn checkout(db: &Connection) -> Result<()> {
    db.execute("UPDATE workspace SET team = 1 WHERE team = 0", [])?;
    Ok(())
}

pub fn reprice(db: &Connection) -> Result<()> {
    db.execute("INSERT OR IGNORE INTO price VALUES (2, 20, 60)", [])?;
    Ok(())
}

fn validate_id(id: &str) -> Result<()> {
    if (1..=64).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
        Ok(())
    } else {
        Err(BillingError::InvalidId)
    }
}

/// Per-token prices and their resulting charge are in integer USD microdollars.
struct TokenPrice {
    input_rate: i64,
    output_rate: i64,
}

impl TokenPrice {
    fn quote(&self, inputs: i64, outputs: i64) -> Result<i64> {
        if self.input_rate < 0 || self.output_rate < 0 {
            return Err(BillingError::InvalidPrice);
        }
        let total = i128::from(inputs) * i128::from(self.input_rate)
            + i128::from(outputs) * i128::from(self.output_rate);
        i64::try_from(total).map_err(|_| BillingError::InvalidPrice)
    }
}

/// Store the first admission decision, including a decline. Replays return that decision.
pub fn reserve(db: &mut Connection, id: &str) -> Result<bool> {
    validate_id(id)?;
    // Take the writer lock *before* reading capacity so another admission cannot use it.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let prior = tx
        .query_row("SELECT admitted FROM run WHERE id = ?", [id], |row| {
            row.get(0)
        })
        .optional()?;
    if let Some(decision) = prior {
        return Ok(decision);
    }

    let (team, available): (bool, i64) = tx.query_row(
        "SELECT team, budget - spent - reserved FROM workspace JOIN budget_usage USING (id)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let (version, price): (i64, TokenPrice) = tx.query_row(
        "SELECT version, input_rate, output_rate FROM price ORDER BY version DESC LIMIT 1",
        [],
        |row| {
            Ok((
                row.get(0)?,
                TokenPrice {
                    input_rate: row.get(1)?,
                    output_rate: row.get(2)?,
                },
            ))
        },
    )?;
    let hold = price.quote(TOKEN_LIMIT, TOKEN_LIMIT)?;
    let admitted = team && available >= hold;
    tx.execute(
        "INSERT INTO run (id, version, hold, admitted) VALUES (?, ?, ?, ?)",
        params![id, version, hold, admitted],
    )?;
    tx.commit()?;
    Ok(admitted)
}

struct Settlement {
    admitted: bool,
    inputs: Option<i64>,
    outputs: Option<i64>,
    charge: Option<i64>,
    price: TokenPrice,
}

/// Apply final usage at the price pinned at admission. Identical replays return the stored charge.
pub fn settle(db: &mut Connection, id: &str, inputs: i64, outputs: i64) -> Result<i64> {
    validate_id(id)?;
    if !(0..=TOKEN_LIMIT).contains(&inputs) || !(0..=TOKEN_LIMIT).contains(&outputs) {
        return Err(BillingError::InvalidUsage);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let run = tx
        .query_row(
            "SELECT admitted, inputs, outputs, charge, input_rate, output_rate
             FROM run JOIN price USING (version) WHERE id = ?1",
            [id],
            |row| {
                Ok(Settlement {
                    admitted: row.get(0)?,
                    inputs: row.get(1)?,
                    outputs: row.get(2)?,
                    charge: row.get(3)?,
                    price: TokenPrice {
                        input_rate: row.get(4)?,
                        output_rate: row.get(5)?,
                    },
                })
            },
        )
        .optional()?
        .ok_or(BillingError::UnknownRun)?;
    if !run.admitted {
        return Err(BillingError::Declined);
    }
    if let Some(amount) = run.charge {
        return if run.inputs == Some(inputs) && run.outputs == Some(outputs) {
            Ok(amount)
        } else {
            Err(BillingError::ConflictingUsage)
        };
    }
    let charge = run.price.quote(inputs, outputs)?;
    tx.execute(
        "UPDATE run SET inputs = ?, outputs = ?, charge = ? WHERE id = ?",
        params![inputs, outputs, charge, id],
    )?;
    tx.commit()?;
    Ok(charge)
}
