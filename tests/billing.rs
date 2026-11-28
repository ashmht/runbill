use runbill::{
    checkout, connect, init, reconcile, reprice, reserve, settle, snapshot, BillingError,
};
use std::error::Error;

type TestResult = Result<(), Box<dyn Error + Send + Sync>>;
use std::sync::{Arc, Barrier};

#[test]
fn concurrent_budget_and_late_delivery() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("test.sqlite");
    let mut db = connect(&path)?;
    init(&mut db)?;
    assert!(!reserve(&mut db, "before-purchase")?);
    checkout(&db)?;
    checkout(&db)?;
    let gate = Arc::new(Barrier::new(100));
    let mut workers = Vec::new();
    let start = std::time::Instant::now();
    for i in 0..100 {
        let (gate, path) = (gate.clone(), path.clone());
        workers.push(std::thread::spawn(move || {
            gate.wait();
            let mut db = connect(&path)?;
            reserve(&mut db, &i.to_string())
        }));
    }
    let mut winners = Vec::new();
    for (i, w) in workers.into_iter().enumerate() {
        if w.join().unwrap()? {
            winners.push(i.to_string())
        }
    }
    eprintln!("100 attempts completed in {:?}", start.elapsed());
    assert_eq!(winners.len(), 1);
    let id = &winners[0];
    reprice(&db)?;
    assert!(reserve(&mut db, id)?);
    assert_eq!(settle(&mut db, id, 17000, 12000)?, 530000);
    drop(db);
    let mut db = connect(&path)?;
    assert_eq!(settle(&mut db, id, 17000, 12000)?, 530000);
    assert!(settle(&mut db, id, 1, 1).is_err());
    let state = snapshot(&mut db)?;
    assert_eq!(state.available, 470000);
    assert_eq!(state.reserved, 0);
    assert!(reconcile(&db)?);
    Ok(())
}

#[test]
fn conflicting_workers_cannot_replace_a_final_charge() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("race.db");
    let mut db = connect(&path)?;
    init(&mut db)?;
    checkout(&db)?;
    assert!(reserve(&mut db, "run")?);

    let gate = Barrier::new(2);
    std::thread::scope(|scope| -> TestResult {
        let deliver = |inputs| {
            gate.wait();
            settle(&mut connect(&path)?, "run", inputs, 0)
        };
        let first = scope.spawn(move || deliver(10));
        let second = scope.spawn(move || deliver(20));
        let results = [
            first.join().expect("worker panicked"),
            second.join().expect("worker panicked"),
        ];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert!(results
            .iter()
            .any(|r| matches!(r, Err(BillingError::ConflictingUsage))));
        Ok(())
    })?;
    let state = snapshot(&mut db)?;
    assert!(matches!(state.spent, 100 | 200));
    assert_eq!(state.reserved, 0);
    assert!(reconcile(&db)?);
    Ok(())
}

#[test]
fn invalid_usage_and_failed_writes_preserve_the_hold() -> TestResult {
    let mut db = rusqlite::Connection::open_in_memory()?;
    init(&mut db)?;
    checkout(&db)?;
    assert!(reserve(&mut db, "held")?);
    assert!(matches!(
        settle(&mut db, "held", -1, 0),
        Err(BillingError::InvalidUsage)
    ));
    assert!(matches!(
        settle(&mut db, "held", 0, 20001),
        Err(BillingError::InvalidUsage)
    ));
    // Interrupt the second write (the counter update) inside the settlement statement.
    db.execute_batch("CREATE TRIGGER fail_write BEFORE UPDATE ON budget_usage BEGIN SELECT RAISE(ABORT, 'injected failure'); END;")?;
    assert!(matches!(
        settle(&mut db, "held", 0, 0),
        Err(BillingError::Database(_))
    ));
    let state = snapshot(&mut db)?;
    assert_eq!(state.reserved, 800_000);
    assert_eq!(state.runs[0].charge, None);
    db.execute_batch("DROP TRIGGER fail_write")?;
    assert_eq!(settle(&mut db, "held", 0, 0)?, 0);
    assert_eq!(snapshot(&mut db)?.available, 1_000_000);
    assert!(reconcile(&db)?);
    Ok(())
}

#[test]
fn migration_backfills_legacy_holds_once_and_detects_drift() -> TestResult {
    let mut db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(include_str!("../src/schema.sql"))?;
    db.execute_batch(
        "INSERT INTO run VALUES ('settled',1,800000,1,10,0,100),
        ('held',1,800000,1,NULL,NULL,NULL), ('declined',1,800000,0,NULL,NULL,NULL)",
    )?;
    init(&mut db)?;
    init(&mut db)?;
    let state = snapshot(&mut db)?;
    assert_eq!((state.reserved, state.spent), (800_000, 100));
    assert_eq!(settle(&mut db, "settled", 10, 0)?, 100);
    assert!(matches!(
        settle(&mut db, "missing", 0, 0),
        Err(BillingError::UnknownRun)
    ));
    assert!(matches!(
        settle(&mut db, "declined", 0, 0),
        Err(BillingError::Declined)
    ));
    assert!(reconcile(&db)?);
    db.execute("UPDATE budget_usage SET spent = spent + 1", [])?;
    assert!(!reconcile(&db)?);
    Ok(())
}

#[test]
fn an_invalid_published_price_cannot_reserve_budget() -> TestResult {
    let mut db = rusqlite::Connection::open_in_memory()?;
    init(&mut db)?;
    checkout(&db)?;
    for (version, input_rate) in [(2, -1), (3, i64::MAX)] {
        db.execute("INSERT INTO price VALUES (?, ?, 30)", (version, input_rate))?;
        assert!(matches!(
            reserve(&mut db, "unpriced"),
            Err(BillingError::InvalidPrice)
        ));
    }
    let state = snapshot(&mut db)?;
    assert_eq!(state.reserved, 0);
    assert!(state.runs.is_empty());
    Ok(())
}
