use chrono::NaiveDate;
use runbill::adjustments::{
    approve, deliver, open_journal, preview, Delivery, Error, Invoice, Observation, Rate,
    RefundIntent, RefundProvider,
};
use rusqlite::Connection;
use std::{
    cell::{Cell, RefCell},
    path::Path,
};
fn invoice() -> Invoice {
    serde_json::from_str(include_str!("../examples/metered-invoice.json")).unwrap()
}
fn day(s: &str) -> NaiveDate {
    s.parse().unwrap()
}
const AS_OF: &str = "2026-12-02";
fn db() -> Connection {
    open_journal(Path::new(":memory:")).unwrap()
}

#[test]
fn reproduce_then_explain_the_affected_units() {
    let i = invoice();
    assert_eq!(preview(&i, i.issued_on).unwrap().total_credit_cents, 0);
    let p = preview(&i, day(AS_OF)).unwrap();
    assert_eq!(
        (p.issued_cents, p.revised_cents, p.total_credit_cents),
        (1_500_000, 1_300_000, 200_000)
    );
    let changed: Vec<_> = p
        .evidence
        .iter()
        .filter(|e| e.original_rate != e.revised_rate)
        .map(|e| (e.usage.id.as_str(), e.usage.units))
        .collect();
    assert_eq!(changed, [("batch_002", 800_000_000)]);
}

#[test]
fn round_the_line_once_and_reject_conflicting_redeliveries() {
    let mut i = invoice();
    i.issued_cents = 1;
    i.rates.truncate(1);
    i.rates[0].cents_per_million = 1;
    for u in &mut i.usage {
        u.units = 250_000;
    }
    i.usage.push(i.usage[0].clone());
    assert_eq!(preview(&i, day(AS_OF)).unwrap().revised_cents, 1);
    i.usage[2].units += 1;
    assert!(preview(&i, day(AS_OF)).is_err());
}

#[test]
fn fail_closed_on_bad_source_totals_missing_prices_ambiguity_and_overflow() {
    let mut i = invoice();
    i.issued_cents -= 1;
    assert!(preview(&i, day(AS_OF)).is_err());
    let mut i = invoice();
    i.rates.remove(0);
    assert!(preview(&i, day(AS_OF)).is_err());
    let mut i = invoice();
    i.rates.push(Rate {
        id: "other".into(),
        ..i.rates[1].clone()
    });
    assert!(preview(&i, day(AS_OF)).is_err());
    let mut i = invoice();
    i.rates[0].cents_per_million = u64::MAX;
    for u in &mut i.usage {
        u.units = u64::MAX;
    }
    assert!(matches!(preview(&i, day(AS_OF)), Err(Error::Overflow)));
}

#[test]
fn later_amendments_only_credit_the_delta_and_cannot_rewrite_approval_evidence() {
    let mut db = db();
    let mut i = invoice();
    let first = approve(&mut db, &i, day(AS_OF), "reviewer", None).unwrap();
    i.usage.reverse();
    i.rates.reverse();
    assert_eq!(
        approve(&mut db, &i, day(AS_OF), "another", None)
            .unwrap()
            .actor,
        "reviewer"
    );
    assert_eq!(first.amount_cents, 200_000);
    i.rates.push(Rate {
        id: "amendment_8".into(),
        effective_on: day("2026-11-15"),
        recorded_on: day("2026-12-04"),
        cents_per_million: 900,
    });
    assert_eq!(
        approve(&mut db, &i, day("2026-12-04"), "reviewer", None)
            .unwrap()
            .amount_cents,
        80_000
    );
    i.rates[0].cents_per_million += 1;
    assert!(approve(&mut db, &i, day("2026-12-05"), "reviewer", None).is_err());
}

#[derive(Default)]
struct Fake {
    attempts: Cell<usize>,
    observed: RefCell<Option<Observation>>,
    lose_ack: Cell<bool>,
    caller: String,
}
impl RefundProvider for Fake {
    fn caller(&self) -> &str {
        &self.caller
    }
    fn retry_window(&self) -> std::time::Duration {
        std::time::Duration::from_secs(23 * 3600)
    }
    fn observe(&self, _: &RefundIntent) -> Result<Option<Observation>, Error> {
        Ok(self.observed.borrow().clone())
    }
    fn submit(&self, i: &RefundIntent) -> Result<(), Error> {
        self.attempts.set(self.attempts.get() + 1);
        assert_eq!(i.amount_cents, 200_000);
        if self.lose_ack.get() {
            return Err(Error::Provider("connection closed after acceptance".into()));
        }
        Ok(())
    }
}
#[test]
fn lost_ack_and_worker_restart_reconcile_one_refund() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("credits.sqlite");
    let mut db = open_journal(&file).unwrap();
    let whop = Fake::default();
    whop.lose_ack.set(true);
    let id = approve(&mut db, &invoice(), day(AS_OF), "finance", Some("pay_demo"))
        .unwrap()
        .credit_id;
    assert!(deliver(&mut db, &id, &whop, || 100).is_err());
    drop(db);
    let mut restarted = open_journal(&file).unwrap();
    *whop.observed.borrow_mut() = Some(Observation::Confirmed("rf_demo".into()));
    assert_eq!(
        deliver(&mut restarted, &id, &whop, || 100_000).unwrap(),
        Delivery::Confirmed("rf_demo".into())
    );
    *whop.observed.borrow_mut() = None;
    assert_eq!(
        deliver(&mut restarted, &id, &whop, || 200_000).unwrap(),
        Delivery::Confirmed("rf_demo".into())
    );
    assert_eq!(whop.attempts.get(), 1);
}

#[test]
fn ambiguous_refund_after_retry_window_or_caller_rotation_never_resubmits() {
    for rotate in [false, true] {
        let mut db = db();
        let mut whop = Fake::default();
        whop.lose_ack.set(true);
        let id = approve(&mut db, &invoice(), day(AS_OF), "finance", Some("pay_demo"))
            .unwrap()
            .credit_id;
        assert!(deliver(&mut db, &id, &whop, || 100).is_err());
        if rotate {
            whop.caller = "rotated".into();
        }
        let now = if rotate { 110 } else { 100 + 23 * 3600 };
        assert_eq!(
            deliver(&mut db, &id, &whop, || now).unwrap(),
            Delivery::Review
        );
        assert_eq!(whop.attempts.get(), 1);
    }
}

#[test]
fn unpaid_invoice_creates_a_credit_without_cash_movement() {
    let mut db = db();
    let whop = Fake::default();
    let id = approve(&mut db, &invoice(), day(AS_OF), "finance", None)
        .unwrap()
        .credit_id;
    assert_eq!(
        deliver(&mut db, &id, &whop, || 0).unwrap(),
        Delivery::OpenCredit
    );
    assert_eq!(whop.attempts.get(), 0);
    assert!(approve(
        &mut db,
        &invoice(),
        day(AS_OF),
        "finance",
        Some("pay_other")
    )
    .is_err());
}

#[test]
fn concurrent_approvals_create_one_credit_with_one_approver() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("journal.sqlite");
    let db = open_journal(&file).unwrap();
    let gate = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let workers: Vec<_> = ["reviewer_a", "reviewer_b"]
            .into_iter()
            .map(|actor| {
                let file = &file;
                let gate = &gate;
                scope.spawn(move || {
                    let mut db = open_journal(file).unwrap();
                    gate.wait();
                    approve(&mut db, &invoice(), day(AS_OF), actor, None).unwrap()
                })
            })
            .collect();
        let approvals: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        assert_eq!(approvals[0].actor, approvals[1].actor);
        assert_eq!(approvals[0].credit_id, approvals[1].credit_id);
    });
    assert_eq!(
        db.query_row("SELECT SUM(amount) FROM invoice_credit", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        200_000
    );
}

#[test]
fn a_submitted_refund_is_polled_and_never_dispatched_again_while_settling() {
    let mut db = db();
    let whop = Fake::default();
    let id = approve(&mut db, &invoice(), day(AS_OF), "finance", Some("pay_demo"))
        .unwrap()
        .credit_id;
    assert_eq!(
        deliver(&mut db, &id, &whop, || 100).unwrap(),
        Delivery::Submitted
    );
    assert_eq!(
        deliver(&mut db, &id, &whop, || 120).unwrap(),
        Delivery::Pending
    );
    assert_eq!(
        deliver(&mut db, &id, &whop, || 100_000).unwrap(),
        Delivery::Review
    );
    assert_eq!(whop.attempts.get(), 1);
}

#[test]
fn a_pending_observation_cannot_clear_a_review_but_confirmation_can() {
    let mut db = db();
    let provider = Fake::default();
    let id = approve(&mut db, &invoice(), day(AS_OF), "finance", Some("pay_demo"))
        .unwrap()
        .credit_id;

    for (observation, expected) in [
        (Some(Observation::Review), Delivery::Review),
        (Some(Observation::Pending), Delivery::Review),
        (None, Delivery::Review),
        (
            Some(Observation::Confirmed("rf_verified".into())),
            Delivery::Confirmed("rf_verified".into()),
        ),
    ] {
        *provider.observed.borrow_mut() = observation;
        assert_eq!(deliver(&mut db, &id, &provider, || 100).unwrap(), expected);
    }
    assert_eq!(provider.attempts.get(), 0);
}
