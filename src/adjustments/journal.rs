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

#[derive(Debug)]
pub struct RefundIntent {
    pub id: String,
    pub payment: String,
    pub invoice: String,
    pub issued_cents: i64,
    pub amount_cents: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Delivery {
    Submitted,
    Pending,
    Confirmed(String),
    Review,
    OpenCredit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observation {
    Pending,
    Confirmed(String),
    Review,
}

pub trait RefundProvider {
    /// Opaque identity of the authenticated caller that scopes the idempotency key.
    fn caller(&self) -> &str;
    /// Conservative maximum age for retransmission under this provider's contract.
    fn retry_window(&self) -> Duration;
    /// Find the refund by the durable reference and verify its payment, amount and currency.
    fn observe(&self, intent: &RefundIntent) -> Result<Option<Observation>>;
    fn submit(&self, intent: &RefundIntent) -> Result<()>;
}

/// Reconcile before submitting. A process crash anywhere after the first marker leaves a
/// recoverable intent. The adapter owns the permitted retransmission window.
pub fn deliver(
    db: &mut Connection,
    id: &str,
    provider: &impl RefundProvider,
    now: impl Fn() -> i64,
) -> Result<Delivery> {
    let (invoice, payment, issued, amount, reference): (
        String,
        Option<String>,
        i64,
        i64,
        Option<String>,
    ) = db.query_row(
        "SELECT i.id,i.payment,json_extract(i.facts,'$.issued_cents'),c.amount,c.provider_ref
             FROM invoice_credit c JOIN adjusted_invoice i ON i.id=c.invoice WHERE c.id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    let Some(payment) = payment else {
        return Ok(Delivery::OpenCredit);
    };
    if let Some(reference) = reference {
        return Ok(Delivery::Confirmed(reference));
    }
    let intent = RefundIntent {
        id: id.into(),
        invoice,
        payment,
        issued_cents: issued,
        amount_cents: amount,
    };
    if let Some(observed) = provider.observe(&intent)? {
        let delivery = match observed {
            Observation::Confirmed(reference) => {
                db.execute("UPDATE invoice_credit SET state='confirmed',provider_ref=? WHERE id=? AND provider_ref IS NULL",params![reference,id])?;
                Delivery::Confirmed(reference)
            }
            Observation::Pending | Observation::Review => {
                let next = if observed == Observation::Pending {
                    "submitted"
                } else {
                    "review"
                };
                db.execute(
                    "UPDATE invoice_credit SET state=? WHERE id=? AND provider_ref IS NULL",
                    params![next, id],
                )?;
                if observed == Observation::Pending {
                    Delivery::Pending
                } else {
                    Delivery::Review
                }
            }
        };
        return Ok(delivery);
    }
    // Claim before the network write and re-read state under the writer lock. Concurrent
    // workers inside the retry window send the same immutable operation and key.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (state, start, reference, caller): (String, Option<i64>, Option<String>, Option<String>) =
        tx.query_row(
            "SELECT state,first_attempt,provider_ref,caller FROM invoice_credit WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    let timestamp = now();
    if let Some(reference) = reference {
        return Ok(Delivery::Confirmed(reference));
    }
    let expired = |start| {
        timestamp
            .checked_sub(start)
            .and_then(|age| u64::try_from(age).ok())
            .is_none_or(|age| age >= provider.retry_window().as_secs())
    };
    if state == "review"
        || caller.as_deref().is_some_and(|c| c != provider.caller())
        || start.is_some_and(expired)
    {
        tx.execute("UPDATE invoice_credit SET state='review' WHERE id=?", [id])?;
        tx.commit()?;
        return Ok(Delivery::Review);
    }
    if state == "submitted" {
        return Ok(Delivery::Pending);
    }
    tx.execute("UPDATE invoice_credit SET first_attempt=COALESCE(first_attempt,?),caller=COALESCE(caller,?),state='sending' WHERE id=?", params![timestamp,provider.caller(),id])?;
    tx.commit()?;
    provider.submit(&intent)?;
    db.execute(
        "UPDATE invoice_credit SET state='submitted' WHERE id=? AND state='sending'",
        [id],
    )?;
    Ok(Delivery::Submitted)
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
