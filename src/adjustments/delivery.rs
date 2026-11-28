//! Reconcile an approved credit against its payment provider.
use std::time::Duration;

use rusqlite::{params, Connection, TransactionBehavior};
use serde::Serialize;

use super::{invalid, Result};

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttemptState {
    Ready,
    Sending,
    Submitted,
    Review,
}

impl AttemptState {
    fn from_stored(value: &str) -> Result<Self> {
        match value {
            "ready" => Ok(Self::Ready),
            "sending" => Ok(Self::Sending),
            "submitted" => Ok(Self::Submitted),
            "review" => Ok(Self::Review),
            _ => Err(invalid("unrecognized refund attempt state")),
        }
    }
}

struct Attempt {
    state: AttemptState,
    first_attempt: Option<i64>,
    caller: Option<String>,
}

enum NextStep {
    Submit,
    Wait,
    Confirm(String),
    Review,
}

impl Attempt {
    fn next_step(
        &self,
        observed: Option<Observation>,
        caller: &str,
        now: i64,
        retry_window: Duration,
    ) -> NextStep {
        if let Some(Observation::Confirmed(reference)) = observed {
            return NextStep::Confirm(reference);
        }
        // Once a refund needs review, only a verified confirmation can resolve it.
        if self.state == AttemptState::Review || observed == Some(Observation::Review) {
            return NextStep::Review;
        }
        if observed == Some(Observation::Pending) {
            return NextStep::Wait;
        }
        if self.caller.as_deref().is_some_and(|prior| prior != caller) {
            return NextStep::Review;
        }
        if let Some(start) = self.first_attempt {
            let elapsed = now
                .checked_sub(start)
                .and_then(|age| u64::try_from(age).ok());
            if elapsed.is_none_or(|age| age >= retry_window.as_secs()) {
                return NextStep::Review;
            }
        }
        match self.state {
            AttemptState::Ready => NextStep::Submit,
            AttemptState::Sending if self.first_attempt.is_some() && self.caller.is_some() => {
                NextStep::Submit
            }
            AttemptState::Submitted => NextStep::Wait,
            AttemptState::Sending | AttemptState::Review => NextStep::Review,
        }
    }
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
    let observed = provider.observe(&intent)?;
    // Another worker may have reconciled while we contacted the provider.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (state, first_attempt, reference, caller): (
        String,
        Option<i64>,
        Option<String>,
        Option<String>,
    ) = tx.query_row(
        "SELECT state,first_attempt,provider_ref,caller FROM invoice_credit WHERE id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if let Some(reference) = reference {
        return Ok(Delivery::Confirmed(reference));
    }
    let attempt = Attempt {
        state: AttemptState::from_stored(&state)?,
        first_attempt,
        caller,
    };
    let timestamp = now();
    match attempt.next_step(
        observed,
        provider.caller(),
        timestamp,
        provider.retry_window(),
    ) {
        NextStep::Confirm(reference) => {
            tx.execute(
                "UPDATE invoice_credit SET state='confirmed', provider_ref=? WHERE id=?",
                params![reference, id],
            )?;
            tx.commit()?;
            Ok(Delivery::Confirmed(reference))
        }
        NextStep::Review => {
            tx.execute("UPDATE invoice_credit SET state='review' WHERE id=?", [id])?;
            tx.commit()?;
            Ok(Delivery::Review)
        }
        NextStep::Wait => {
            tx.execute(
                "UPDATE invoice_credit SET state='submitted' WHERE id=?",
                [id],
            )?;
            tx.commit()?;
            Ok(Delivery::Pending)
        }
        NextStep::Submit => {
            tx.execute(
                "UPDATE invoice_credit SET first_attempt=COALESCE(first_attempt,?),
                 caller=COALESCE(caller,?), state='sending' WHERE id=?",
                params![timestamp, provider.caller(), id],
            )?;
            tx.commit()?;
            provider.submit(&intent)?;
            db.execute(
                "UPDATE invoice_credit SET state='submitted' WHERE id=? AND state='sending'",
                [id],
            )?;
            Ok(Delivery::Submitted)
        }
    }
}
