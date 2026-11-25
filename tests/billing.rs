use runbill::*;
use std::sync::{Arc, Barrier};

#[test]
fn concurrent_budget_and_late_delivery() -> Result<()> {
    let dir=tempfile::tempdir()?;
    let path=dir.path().join("test.sqlite");
    let mut db=connect(&path)?;
    init(&db)?;
    assert!(!reserve(&mut db,"before-purchase")?);
    checkout(&db)?;
    checkout(&db)?;
    let gate=Arc::new(Barrier::new(100));
    let mut workers=Vec::new();
    let start=std::time::Instant::now();
    for i in 0..100 {
        let (gate,path)=(gate.clone(),path.clone());
        workers.push(std::thread::spawn(move ||{
            gate.wait();
            let mut db=connect(&path)?;
            reserve(&mut db,&i.to_string())
        }));
    }
    let mut winners=Vec::new();
    for (i,w) in workers.into_iter().enumerate(){
        if w.join().unwrap()? {winners.push(i.to_string())}
    }
    eprintln!("100 attempts completed in {:?}",start.elapsed());
    assert_eq!(winners.len(),1);
    let id=&winners[0];
    reprice(&db)?;
    assert!(reserve(&mut db,id)?);
    assert_eq!(settle(&mut db,id,17000,12000)?,530000);
    drop(db);
    let mut db=connect(&path)?;
    assert_eq!(settle(&mut db,id,17000,12000)?,530000);
    assert!(settle(&mut db,id,1,1).is_err());
    let state=snapshot(&mut db)?;
    assert_eq!(state["available"],470000);
    assert_eq!(state["reserved"],0);
    Ok(())
}
