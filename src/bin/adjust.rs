//! Command-line review, approval and delivery of metered invoice credits.
mod adjust_view;
use runbill::adjustments::{approve, audit, deliver, open_journal, preview, whop::Whop, Invoice};
use serde::Serialize;
use std::{
    env,
    error::Error,
    fs::File,
    io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const USAGE: &str = "adjust review INVOICE.json AS_OF\n\
adjust preview INVOICE.json AS_OF\n\
adjust approve JOURNAL.sqlite INVOICE.json AS_OF REVIEWER [PAYMENT_ID]\n\
adjust audit JOURNAL.sqlite CREDIT_ID\n\
adjust deliver-whop JOURNAL.sqlite CREDIT_ID";

fn print_json(value: &impl Serialize) -> Result<(), Box<dyn Error>> {
    serde_json::to_writer_pretty(io::stdout().lock(), value)?;
    println!();
    Ok(())
}
fn read_invoice(path: &str) -> Result<Invoice, Box<dyn Error>> {
    Ok(serde_json::from_reader(File::open(path)?)?)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [command, path, date] if command == "review" => {
            let invoice = read_invoice(path)?;
            print!(
                "{}",
                adjust_view::html(&invoice, &preview(&invoice, date.parse()?)?)
            );
            Ok(())
        }
        [command, path, date] if command == "preview" => {
            let invoice = read_invoice(path)?;
            print_json(&preview(&invoice, date.parse()?)?)
        }
        [command, db, path, date, actor, rest @ ..] if command == "approve" && rest.len() <= 1 => {
            let invoice = read_invoice(path)?;
            let payment = rest.first().map(String::as_str);
            print_json(&approve(
                &mut open_journal(Path::new(db))?,
                &invoice,
                date.parse()?,
                actor,
                payment,
            )?)
        }
        [command, db, id] if command == "audit" => {
            let connection = rusqlite::Connection::open_with_flags(
                db,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            print_json(&audit(&connection, id)?)
        }
        [command, db, id] if command == "deliver-whop" => {
            let whop = Whop::sandbox(
                env::var("WHOP_SANDBOX_API_KEY")?,
                env::var("WHOP_SANDBOX_ACCOUNT_ID")?,
            )?;
            let clock = || {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(i64::MIN)
            };
            print_json(&deliver(
                &mut open_journal(Path::new(db))?,
                id,
                &whop,
                clock,
            )?)
        }
        _ => Err(USAGE.into()),
    }
}
