//! Re-rate an issued metered invoice under the contract known on a given date.
mod delivery;
mod journal;
pub mod whop;

use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use delivery::{deliver, Delivery, Observation, RefundIntent, RefundProvider};
pub use journal::{approve, audit, open_journal, Approval};

#[derive(Debug, Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("amount exceeds supported range")]
    Overflow,
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("payment provider: {0}")]
    Provider(String),
}

type Result<T> = std::result::Result<T, Error>;
fn invalid(message: &str) -> Error {
    Error::Invalid(message.to_owned())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub id: String,
    pub service_date: NaiveDate,
    pub units: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Rate {
    pub id: String,
    pub effective_on: NaiveDate,
    pub recorded_on: NaiveDate,
    pub cents_per_million: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invoice {
    pub id: String,
    pub customer: String,
    pub meter: String,
    pub currency: String,
    pub period_start: NaiveDate,
    pub period_end_exclusive: NaiveDate,
    pub issued_on: NaiveDate,
    pub issued_cents: i64,
    pub usage: Vec<Usage>,
    pub rates: Vec<Rate>,
}

#[derive(Debug, Serialize)]
pub struct Evidence<'a> {
    pub usage: &'a Usage,
    pub original_rate: &'a Rate,
    pub revised_rate: &'a Rate,
}

#[derive(Debug, Serialize)]
pub struct Preview<'a> {
    pub invoice: &'a str,
    pub as_of: NaiveDate,
    pub issued_cents: i64,
    pub revised_cents: i64,
    /// Positive means owed to the customer, before any earlier credits.
    pub total_credit_cents: i64,
    pub evidence: Vec<Evidence<'a>>,
}

pub(crate) fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn bill_cents(total: u128) -> Result<i64> {
    // Accumulate millionths of a cent, then round the single metered invoice line half up.
    i64::try_from(total.checked_add(500_000).ok_or(Error::Overflow)? / 1_000_000)
        .map_err(|_| Error::Overflow)
}

fn known_rates(rates: &[Rate], as_of: NaiveDate) -> BTreeMap<NaiveDate, &Rate> {
    let mut terms = BTreeMap::new();
    for rate in rates.iter().filter(|r| r.recorded_on <= as_of) {
        let entry = terms.entry(rate.effective_on).or_insert(rate);
        if entry.recorded_on < rate.recorded_on {
            *entry = rate;
        }
    }
    terms
}

fn rate_at<'a>(terms: &BTreeMap<NaiveDate, &'a Rate>, date: NaiveDate) -> Option<&'a Rate> {
    terms.range(..=date).next_back().map(|(_, rate)| *rate)
}

pub fn preview(invoice: &Invoice, as_of: NaiveDate) -> Result<Preview<'_>> {
    if !valid_id(&invoice.id)
        || !valid_id(&invoice.customer)
        || !valid_id(&invoice.meter)
        || invoice.currency != "USD"
        || invoice.issued_cents < 0
        || invoice.period_start >= invoice.period_end_exclusive
        || invoice.issued_on < invoice.period_end_exclusive
        || as_of < invoice.issued_on
    {
        return Err(invalid(
            "invalid invoice identifier, currency, amount or dates",
        ));
    }
    let mut versions = BTreeMap::new();
    let mut rate_ids = BTreeMap::new();
    for rate in &invoice.rates {
        if !valid_id(&rate.id)
            || rate_ids.insert(&rate.id, ()).is_some()
            || versions
                .insert((rate.effective_on, rate.recorded_on), ())
                .is_some()
        {
            return Err(invalid("duplicate or invalid contract version"));
        }
    }
    let original = known_rates(&invoice.rates, invoice.issued_on);
    let revised = known_rates(&invoice.rates, as_of);
    let mut events = BTreeMap::new();
    for usage in &invoice.usage {
        if !valid_id(&usage.id)
            || !(invoice.period_start..invoice.period_end_exclusive).contains(&usage.service_date)
        {
            return Err(invalid(
                "invalid usage identifier or service date outside the invoice",
            ));
        }
        if events
            .insert(&usage.id, usage)
            .is_some_and(|prior| prior != usage)
        {
            return Err(invalid("conflicting delivery of the same usage event"));
        }
    }
    let mut evidence = Vec::with_capacity(events.len());
    let (mut issued, mut corrected) = (0u128, 0u128);
    for usage in events.into_values() {
        let old = rate_at(&original, usage.service_date)
            .ok_or_else(|| invalid("missing original rate"))?;
        let new =
            rate_at(&revised, usage.service_date).ok_or_else(|| invalid("missing revised rate"))?;
        let extend = |sum: u128, rate: &Rate| {
            sum.checked_add(u128::from(usage.units) * u128::from(rate.cents_per_million))
                .ok_or(Error::Overflow)
        };
        issued = extend(issued, old)?;
        corrected = extend(corrected, new)?;
        evidence.push(Evidence {
            usage,
            original_rate: old,
            revised_rate: new,
        });
    }
    if bill_cents(issued)? != invoice.issued_cents {
        return Err(invalid(
            "original usage and contract do not reproduce the issued invoice",
        ));
    }
    let revised_cents = bill_cents(corrected)?;
    Ok(Preview {
        invoice: &invoice.id,
        as_of,
        issued_cents: invoice.issued_cents,
        revised_cents,
        total_credit_cents: invoice.issued_cents - revised_cents,
        evidence,
    })
}
