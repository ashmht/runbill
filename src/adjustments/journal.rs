use std::{path::Path, time::Duration};

use chrono::NaiveDate;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;

use super::{invalid, preview, valid_id, Invoice, Result};

pub fn open_journal(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "PRAGMA foreign_keys=ON;
        CREATE TABLE IF NOT EXISTS adjusted_invoice (
            id TEXT PRIMARY KEY, facts TEXT NOT NULL, payment TEXT UNIQUE
        );
        CREATE TABLE IF NOT EXISTS invoice_credit (
            id TEXT PRIMARY KEY, invoice TEXT NOT NULL REFERENCES adjusted_invoice(id),
            as_of TEXT NOT NULL, actor TEXT NOT NULL, amount INTEGER NOT NULL CHECK(amount>0),
            snapshot TEXT NOT NULL, state TEXT NOT NULL, first_attempt INTEGER, caller TEXT,
            provider_ref TEXT UNIQUE, UNIQUE(invoice, as_of)
        );",
    )?;
    Ok(db)
}

#[derive(Debug, Serialize)]
pub struct Approval {
    pub credit_id: String,
    pub amount_cents: i64,
    pub actor: String,
}

/// Store the approval, its evidence and the refund intent in one write transaction.
/// A second amendment changes the cumulative target. Only the outstanding delta is approved.
pub fn approve(
    db: &mut Connection,
    invoice: &Invoice,
    as_of: NaiveDate,
    actor: &str,
    payment: Option<&str>,
) -> Result<Approval> {
    let review = preview(invoice, as_of)?;
    if !valid_id(actor) || payment.is_some_and(|p| !valid_id(p)) {
        return Err(invalid("invalid reviewer or payment ID"));
    }
    let mut frozen = invoice.clone();
    frozen.usage = review.evidence.iter().map(|e| e.usage.clone()).collect();
    frozen.rates.clear();
    let facts = serde_json::to_string(&frozen)?;
    frozen.rates.extend(
        invoice
            .rates
            .iter()
            .filter(|r| r.recorded_on <= as_of)
            .cloned(),
    );
    frozen
        .rates
        .sort_by_key(|r| (r.effective_on, r.recorded_on));
    let snapshot = serde_json::to_string(&frozen)?;
    let date = as_of.to_string();
    let id = format!("credit:{}:{as_of}", invoice.id);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "INSERT INTO adjusted_invoice(id,facts,payment) VALUES(?,?,?) ON CONFLICT(id) DO NOTHING",
        params![invoice.id, facts, payment],
    )?;
    let same: bool = tx.query_row(
        "SELECT facts=? AND payment IS ? FROM adjusted_invoice WHERE id=?",
        params![facts, payment, invoice.id],
        |r| r.get(0),
    )?;
    if !same {
        return Err(invalid("issued invoice or payment binding changed"));
    }
    if let Some((prior, amount_cents, actor)) = tx
        .query_row(
            "SELECT snapshot,amount,actor FROM invoice_credit WHERE id=?",
            [&id],
            |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
    {
        if prior != snapshot {
            return Err(invalid("conflicting replay of approved terms"));
        }
        return Ok(Approval {
            credit_id: id,
            amount_cents,
            actor,
        });
    }

    let previous: Option<(String, String)> = tx
        .query_row(
            "SELECT as_of,snapshot FROM invoice_credit WHERE invoice=? ORDER BY as_of DESC LIMIT 1",
            [&invoice.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((prior_date, prior_snapshot)) = previous {
        let prior: Invoice = serde_json::from_str(&prior_snapshot)?;
        let prior_date: NaiveDate = prior_date
            .parse()
            .map_err(|_| invalid("invalid stored approval date"))?;
        let history = frozen.rates.iter().filter(|r| r.recorded_on <= prior_date);
        if as_of <= prior_date || !history.eq(prior.rates.iter()) {
            return Err(invalid("approved contract history must be preserved"));
        }
    }
    let credited: i64 = tx.query_row(
        "SELECT COALESCE(SUM(amount),0) FROM invoice_credit WHERE invoice=?",
        [&invoice.id],
        |r| r.get(0),
    )?;
    let amount = review
        .total_credit_cents
        .checked_sub(credited)
        .ok_or(super::Error::Overflow)?;
    if amount <= 0 {
        return Err(invalid("no additional customer credit is due"));
    }
    let state = if payment.is_some() {
        "ready"
    } else {
        "open_credit"
    };
    tx.execute("INSERT INTO invoice_credit(id,invoice,as_of,actor,amount,snapshot,state) VALUES(?,?,?,?,?,?,?)",params![id,invoice.id,date,actor,amount,snapshot,state])?;
    tx.commit()?;
    Ok(Approval {
        credit_id: id,
        amount_cents: amount,
        actor: actor.into(),
    })
}

/// Read the stored approval and its original comparison without calling a provider.
pub fn audit(db: &Connection, id: &str) -> Result<serde_json::Value> {
    let (snapshot, date, actor, amount, state, reference): (
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
    ) = db.query_row(
        "SELECT snapshot,as_of,actor,amount,state,provider_ref FROM invoice_credit WHERE id=?",
        [id],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )?;
    let invoice: Invoice = serde_json::from_str(&snapshot)?;
    let as_of = date
        .parse()
        .map_err(|_| invalid("invalid stored approval date"))?;
    Ok(
        serde_json::json!({"credit_id":id,"approved_by":actor,"credit_cents":amount,"state":state,
        "refund_reference":reference,"comparison":preview(&invoice,as_of)?}),
    )
}
