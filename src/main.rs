use runbill::*;
use std::path::Path;
use tiny_http::{Header, Method, Request, Response, Server};

fn route(req:&Request, path:&Path)->Result<(u16,&'static str,String)>{
    if req.method()==&Method::Get && req.url()=="/" {
        return Ok((200,"text/html; charset=utf-8",include_str!("index.html").into()));
    }
    let mut db=connect(path)?;
    if req.method()==&Method::Get && req.url()=="/state"{
        return Ok((200,"application/json",snapshot(&mut db)?.to_string()));
    }
    if req.method()!=&Method::Post {return Ok((404,"text/plain","Unknown endpoint".into()))}
    // Custom header keeps cross-origin browser forms from mutating the demo.
    if !req.headers().iter().any(|h|h.field.equiv("X-Runbill") && h.value.as_str()=="demo"){
        return Ok((403,"text/plain","Missing demo header".into()));
    }
    let parts:Vec<_>=req.url().trim_start_matches('/').split('/').collect();
    match parts.as_slice(){
        ["checkout"]=>checkout(&db)?,
        ["reprice"]=>reprice(&db)?,
        [action,id] if id.len()<=64 && !id.is_empty() && id.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-')=>{
            match *action {
                "reserve"=>{reserve(&mut db,id)?;},
                "settle"=>{settle(&mut db,id,17000,12000)?;},
                _=>return Ok((404,"text/plain","Unknown operation".into()))
            }
        },
        _=>return Ok((404,"text/plain","Unknown endpoint".into()))
    }
    Ok((200,"application/json",snapshot(&mut db)?.to_string()))
}
fn main()->Result<()>{
    let path=std::env::args().nth(1).unwrap_or_else(||"runbill.sqlite".into());
    init(&connect(Path::new(&path))?)?;
    let server=Server::http("127.0.0.1:8080")?;
    println!("Runbill is ready at http://127.0.0.1:8080");
    let server=std::sync::Arc::new(server);
    std::thread::scope(|scope|{
        for _ in 0..8{
            let server=&server;
            let path=Path::new(&path);
            scope.spawn(move ||for req in server.incoming_requests(){
                let (code,mime,body)=route(&req,path).unwrap_or_else(|e|(500,"text/plain",e.to_string()));
                let header=Header::from_bytes("Content-Type",mime).unwrap();
                let _=req.respond(Response::from_string(body).with_status_code(code).with_header(header));
            });
        }
    });
    Ok(())
}
