use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub fn connect(path: &Path) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(10))?;
    db.execute_batch("PRAGMA foreign_keys=ON")?;
    Ok(db)
}

pub fn init(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("schema.sql"))?;
    Ok(())
}

pub fn checkout(db: &Connection) -> Result<()> {
    db.execute("UPDATE workspace SET team=1 WHERE team=0", [])?;
    Ok(())
}

pub fn reprice(db: &Connection) -> Result<()> {
    db.execute("INSERT OR IGNORE INTO price VALUES(2,20,60)", [])?;
    Ok(())
}

// Each run requests at most 20k input and 20k output tokens.
pub fn reserve(db: &mut Connection, id: &str) -> Result<bool> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(prior) = tx.query_row("SELECT admitted FROM run WHERE id=?",[id],|r| r.get::<_,bool>(0)).optional()? {
        return Ok(prior);
    }
    let (team, free): (bool,i64) = tx.query_row("SELECT team,budget-spent-reserved FROM balance",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let (version, hold): (i64,i64) = tx.query_row("SELECT version,20000*(input_rate+output_rate) FROM price ORDER BY version DESC LIMIT 1",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
    let admitted = team && free >= hold;
    tx.execute("INSERT INTO run(id,version,hold,admitted) VALUES(?,?,?,?)",params![id,version,hold,admitted])?;
    tx.commit()?;
    Ok(admitted)
}

pub fn settle(db: &mut Connection,id:&str,inputs:i64,outputs:i64)->Result<i64>{
    if !(0..=20000).contains(&inputs) || !(0..=20000).contains(&outputs){
        return Err("usage outside authorized token limits".into());
    }
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (old_in,old_out,amount):(Option<i64>,Option<i64>,i64)=tx.query_row(
        "SELECT inputs,outputs,?2*input_rate+?3*output_rate FROM run JOIN price USING(version) WHERE id=?1 AND admitted=1",
        params![id,inputs,outputs],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    if old_in.is_some() && (old_in!=Some(inputs)||old_out!=Some(outputs)){
        return Err("conflicting final usage for run".into());
    }
    tx.execute("UPDATE run SET inputs=?,outputs=?,charge=? WHERE id=? AND charge IS NULL",params![inputs,outputs,amount,id])?;
    tx.commit()?;
    Ok(amount)
}

pub fn snapshot(db:&mut Connection)->Result<Value>{
    let tx=db.transaction()?;
    let (team,budget,reserved,spent):(bool,i64,i64,i64)=tx.query_row("SELECT * FROM balance",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    let mut stmt=tx.prepare("SELECT id,admitted,version,input_rate,output_rate,inputs,outputs,charge,hold FROM run JOIN price USING(version) ORDER BY run.rowid DESC")?;
    let rows=stmt.query_map([],|r|Ok(json!({
        "id":r.get::<_,String>(0)?, "admitted":r.get::<_,bool>(1)?, "version":r.get::<_,i64>(2)?,
        "input_rate":r.get::<_,i64>(3)?, "output_rate":r.get::<_,i64>(4)?,
        "inputs":r.get::<_,Option<i64>>(5)?, "outputs":r.get::<_,Option<i64>>(6)?,
        "charge":r.get::<_,Option<i64>>(7)?, "hold":r.get::<_,i64>(8)?
    })))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let version:i64=tx.query_row("SELECT max(version) FROM price",[],|r|r.get(0))?;
    Ok(json!({"team":team,"available":budget-reserved-spent,"reserved":reserved,"spent":spent,"runs":rows,"version":version}))
}
