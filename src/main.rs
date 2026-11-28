use std::{error::Error, io::Read, path::Path, thread};

use runbill::{
    checkout, connect, init, reconcile, reprice, reserve, settle, snapshot, BillingError,
};
use serde::Deserialize;
use tiny_http::{Header, Method, Request, Response, Server};

const LISTEN_ADDR: &str = "127.0.0.1:8080";
const MAX_BODY_BYTES: u64 = 1024;
type AppResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

struct Reply {
    status: u16,
    mime: &'static str,
    body: String,
}

impl Reply {
    fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            mime: "text/plain; charset=utf-8",
            body: body.into(),
        }
    }

    fn from_error(error: BillingError) -> Self {
        use BillingError::*;
        let status = match &error {
            InvalidId | InvalidUsage => 422,
            UnknownRun => 404,
            Declined | ConflictingUsage => 409,
            Database(rusqlite::Error::SqliteFailure(code, _))
                if matches!(
                    code.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                ) =>
            {
                503
            }
            Database(_) | SchemaVersion(_) | InvalidPrice => 500,
        };
        if status >= 500 {
            eprintln!("billing request failed: {error:?}");
        }
        Self::text(status, error.to_string())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Usage {
    inputs: i64,
    outputs: i64,
}

fn read_usage(request: &mut Request) -> Result<Usage, Reply> {
    let mut body = Vec::new();
    request
        .as_reader()
        .take(MAX_BODY_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|_| Reply::text(400, "Could not read usage"))?;
    if body.len() as u64 > MAX_BODY_BYTES {
        return Err(Reply::text(413, "Usage payload too large"));
    }
    if body.is_empty() {
        // The original demo button sends an empty request with these fixture counts.
        return Ok(Usage {
            inputs: 17_000,
            outputs: 12_000,
        });
    }
    serde_json::from_slice(&body)
        .map_err(|_| Reply::text(400, "Expected integer inputs and outputs"))
}

fn has_header(request: &Request, name: &'static str, value: &str) -> bool {
    request
        .headers()
        .iter()
        .any(|h| h.field.equiv(name) && h.value.as_str() == value)
}

fn state_reply(db: &mut rusqlite::Connection) -> Result<Reply, Reply> {
    let state = snapshot(db).map_err(Reply::from_error)?;
    let body =
        serde_json::to_string(&state).expect("workspace contains only JSON-compatible values");
    Ok(Reply {
        status: 200,
        mime: "application/json",
        body,
    })
}

fn route(request: &mut Request, path: &Path) -> Result<Reply, Reply> {
    match (request.method(), request.url()) {
        (&Method::Get, "/") => {
            return Ok(Reply {
                status: 200,
                mime: "text/html; charset=utf-8",
                body: include_str!("index.html").into(),
            })
        }
        (&Method::Get, "/state") => {
            return state_reply(&mut connect(path).map_err(Reply::from_error)?)
        }
        (&Method::Post, _) => {}
        _ => return Err(Reply::text(404, "Unknown endpoint")),
    }
    if !has_header(request, "X-Runbill", "demo") {
        return Err(Reply::text(403, "Missing demo header"));
    }

    let minimal = has_header(request, "Prefer", "return=minimal");
    let mut db = connect(path).map_err(Reply::from_error)?;
    let endpoint = request.url().to_owned();
    match endpoint.as_str() {
        "/checkout" => checkout(&db),
        "/reprice" => reprice(&db),
        route => match route.trim_start_matches('/').split_once('/') {
            Some(("reserve", id)) => {
                let admitted = reserve(&mut db, id).map_err(Reply::from_error)?;
                if minimal && !admitted {
                    return Err(Reply::from_error(BillingError::Declined));
                }
                Ok(())
            }
            Some(("settle", id)) => {
                let usage = read_usage(request)?;
                settle(&mut db, id, usage.inputs, usage.outputs).map(|_| ())
            }
            _ => return Err(Reply::text(404, "Unknown endpoint")),
        },
    }
    .map_err(Reply::from_error)?;

    if minimal {
        Ok(Reply::text(204, ""))
    } else {
        state_reply(&mut db)
    }
}

fn serve(server: &Server, path: &Path) {
    for mut request in server.incoming_requests() {
        let reply = route(&mut request, path).unwrap_or_else(|reply| reply);
        let content_type =
            Header::from_bytes("Content-Type", reply.mime).expect("static MIME type");
        let response = Response::from_string(reply.body)
            .with_status_code(reply.status)
            .with_header(content_type);
        if let Err(error) = request.respond(response) {
            eprintln!("response delivery failed: {error}");
        }
    }
}

fn main() -> AppResult<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (check_only, path) = match args.as_slice() {
        [] => (false, Path::new("runbill.sqlite")),
        [flag] if flag == "--reconcile" => (true, Path::new("runbill.sqlite")),
        [path] => (false, Path::new(path)),
        [flag, path] if flag == "--reconcile" => (true, Path::new(path)),
        _ => return Err("usage: runbill [--reconcile] [database]".into()),
    };
    if check_only {
        let db = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        if !reconcile(&db)? {
            return Err("budget counters differ from run history".into());
        }
        println!("Budget counters match run history.");
        return Ok(());
    }
    init(&mut connect(path)?)?;
    let server = Server::http(LISTEN_ADDR)?;
    println!("Runbill is ready at http://{LISTEN_ADDR}");
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| serve(&server, path));
        }
    });
    Ok(())
}
