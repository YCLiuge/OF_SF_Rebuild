mod retail;
pub(crate) mod discovery;
pub(crate) mod routes;
use crate::{
    accounts::{challenge, Failure, REALM},
    runtime::Runtime,
};
use serde_json::{json, Value};
use std::{io, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{watch, Semaphore},
    task::JoinSet,
    time::timeout,
};

async fn public_payload(stream:&mut TcpStream,method:&str,mime:&str,body:&[u8])->io::Result<()> {
    stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",body.len()).as_bytes()).await?;
    if method!="HEAD"{stream.write_all(body).await?}
    Ok(())
}
async fn response(stream: &mut TcpStream, code: u16, value: Value) -> io::Result<()> {
    let body = serde_json::to_vec(&value)?;
    let reason = match code {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Content Too Large",
        429 => "Too Many Requests",
        _ => "Service Unavailable",
    };
    let header=format!("HTTP/1.1 {code} {reason}\r\nConnection: close\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\r\n",body.len());
    timeout(Duration::from_secs(8), async {
        stream.write_all(header.as_bytes()).await?;
        stream.write_all(&body).await
    }).await?
}
async fn serve_one(
    mut stream: TcpStream,
    rt: &Runtime,
    discovery: &discovery::Discovery,
    key: &[u8; 32],
    retail: &retail::Retail,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let endpoints=(stream.peer_addr()?,stream.local_addr()?);
    let mut input = BufReader::new(&mut stream);
    let mut head = Vec::new();
    let read_head=timeout(Duration::from_secs(8), async {
        while head.len() < 8192 {
            let read = (&mut input)
                .take((8193 - head.len()) as u64)
                .read_until(b'\n', &mut head)
                .await?;
            if read == 0 {
                break;
            }
            if head.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        Ok::<_, io::Error>(())
    });
    tokio::select! {
        biased;
        _=shutdown.wait_for(|stop|*stop)=>return Ok(()),
        result=read_head=>result??,
    }
    if head.len() > 8192 || !head.ends_with(b"\r\n\r\n") {
        return response(&mut stream, 400, json!({"error":"bad_header"})).await;
    }
    let Some(head) = std::str::from_utf8(&head).ok() else {
        return Ok(());
    };
    let mut lines = head.lines();
    let mut request = lines.next().unwrap_or("").split_ascii_whitespace();
    let method = request.next().unwrap_or("");
    let path = request.next().unwrap_or("");
    let mut length = None;
    let mut signed = None;
    let mut credentials = false;
    let mut modern_calendar=false;
    let mut include_plaza=false;
    let mut ranges=Vec::new();
    let mut condition=None;
    let mut host=None;let mut origin=false;let mut content_type=None;
    for line in lines.filter(|line| !line.is_empty()) {
        let Some((key, value)) = line.split_once(':') else {
            return Ok(());
        };
        if key.eq_ignore_ascii_case("host")&&host.replace(value.trim()).is_some(){return response(input.get_mut(),403,json!({"error":"request rejected"})).await}
        if key.eq_ignore_ascii_case("origin"){origin=true;}
        if key.eq_ignore_ascii_case("content-type"){content_type=Some(value.trim());}
        if key.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Ok(());
            }
            length = Some(value.trim().parse::<usize>().map_err(io::Error::other)?);
        }
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Ok(());
        }
        if key.eq_ignore_ascii_case("x-of-activity-calendar"){modern_calendar=value.trim()=="2";}
        if key.eq_ignore_ascii_case("x-of-resource-plan"){include_plaza=value.trim()=="plaza";}
        if key.eq_ignore_ascii_case("range"){ranges.push(value.trim());}
        if key.eq_ignore_ascii_case("if-none-match"){condition=Some(value.trim());}
        if ["cookie", "authorization", "proxy-authorization"]
            .iter()
            .any(|h| key.eq_ignore_ascii_case(h))
        {
            credentials = true
        }
        if key.eq_ignore_ascii_case("x-of-gateway-rate") {
            if signed.replace(value.trim()).is_some() {
                return Ok(());
            }
        }
    }
    let size = length.unwrap_or(0);
    let trusted=host.and_then(|h|{
        if h.contains(['/', '\\','@','#','?',',',' ','\t']){return None}
        let u=url::Url::parse(&format!("http://{h}")).ok()?;
        let host=u.host_str()?;
        Some(host.eq_ignore_ascii_case("localhost")||discovery.accepts(host)||retail.advertised_host(host)||host.trim_matches(|c|c=='['||c==']').parse::<std::net::IpAddr>().ok().is_some_and(|ip|ip.is_loopback()))
    }).unwrap_or(false);
    if origin||!trusted{return response(input.get_mut(),403,json!({"error":"request rejected"})).await}
    let preview=method=="POST" && path=="/local/v1/accounts/import-preview";
    let max=if preview{rebuild_gateway::IMPORT_PREVIEW_LIMIT}else if path=="/local/v1/accounts/change-password"{4096}else if path.starts_with("/local/v1/accounts/"){2048}else{32768};
    if size > max {
        // Windows resets a TCP socket closed with an unread request, discarding the 413.
        // Half-close the response immediately, then discard a bounded prefix without allocating the declared length.
        response(input.get_mut(),413,json!({"error":"body_too_large"})).await?;
        input.get_mut().shutdown().await?;
        let mut rejected=input.take(size.min(max+8192) as u64);
        let _=timeout(Duration::from_secs(1),tokio::io::copy(&mut rejected,&mut tokio::io::sink())).await;
        return Ok(());
    }
    if matches!(method, "GET" | "HEAD") && path.starts_with("/private/releases/") {
        if credentials {
            return response(&mut stream, 403, json!({"error":"no_credentials"})).await;
        }
        let transfer=timeout(
            Duration::from_secs(2 * 3600),
            async {
                if crate::feature_assets::download(&mut stream,method,path,condition).await? {return Ok(());}
                crate::management::download(&rt.accounts.pool,&mut stream,method,path).await
            },
        );
        return tokio::select! { _=shutdown.changed()=>Ok(()), result=transfer=>result? };
    }
    let _upload=if preview {
        match crate::accounts::import::UPLOADS.try_acquire(){Ok(v)=>Some(v),Err(_)=>return response(&mut stream,429,json!({"error":"rate_limited"})).await}
    }else{None};
    let mut body=vec![0;size];
    if method=="POST" {
        tokio::select! {
            biased;
            _=shutdown.changed()=>return Ok(()),
            result=timeout(Duration::from_secs(if preview{30}else{8}),input.read_exact(&mut body))=>{ result??; }
        }
    }
    drop(input);
    if let Some(route)=retail::Retail::route(path){
        let transfer=timeout(Duration::from_secs(600),retail.serve(&rt.accounts.pool,&mut stream,method,route,credentials,&ranges));
        return tokio::select! { _=shutdown.changed()=>Ok(()), result=transfer=>result? };
    }
    let dispatch=async {
    if matches!(method,"GET"|"HEAD") && (path=="/private/resource-plan"||path.starts_with("/private/resource-deltas/")){
        if credentials{return response(&mut stream,403,json!({"error":"no_credentials"})).await}
        if path=="/private/resource-plan"{
            let mut plan=json!({"release":crate::management::resources::selected()});
            if include_plaza{
                let (calendar, stage)=crate::management::calendar::client_projection(true);
                plan["plaza"]=calendar;
                plan["plaza_scenery"]=crate::management::calendar::client_scenery();
                plan["plaza_stage"]=json!(stage);
                plan["plaza_stage_path"]=crate::management::calendar::DATA["stage_paths"][stage.to_string()].clone();
                return public_payload(&mut stream,method,"application/json; charset=utf-8",&crate::feature_assets::plan(&mut plan)?).await
            }
            return public_payload(&mut stream,method,"application/json; charset=utf-8",&serde_json::to_vec(&plan)?).await
        }
        let Ok(_slot)=crate::management::resources::TRANSFERS.try_acquire()else{return response(&mut stream,429,json!({"error":"busy"})).await};
        let data=crate::management::resources::delta(&rt.accounts.pool,&path["/private/resource-deltas/".len()..]).await.map_err(io::Error::other)?;
        return if let Some(data)=data{public_payload(&mut stream,method,"application/octet-stream",&data).await}else{response(&mut stream,404,json!({"error":"not_found"})).await};
    }
    if matches!(method,"GET"|"HEAD") && (path.starts_with("/private/photos/") || path.starts_with("/private-game/photos/")){
        if credentials{return response(&mut stream,403,json!({"error":"no_credentials"})).await}
        return crate::management::photos::serve(&rt.accounts.pool,&mut stream,method,path).await
    }
    if matches!(method,"GET"|"HEAD") && path=="/private/plaza" {
        if credentials{return response(&mut stream,403,json!({"error":"no_credentials"})).await}
        return public_payload(&mut stream,method,"application/json; charset=utf-8",&serde_json::to_vec(&crate::management::calendar::client_plan(modern_calendar))?).await;
    }
    if matches!(method,"GET"|"HEAD") && (path=="/private/maintenance" || path.starts_with("/private/notice-images/") || path.starts_with("/private-game/private/notice-images/")) {
        if credentials{return response(&mut stream,403,json!({"error":"no_credentials"})).await}
        return crate::management::public_http(&rt.accounts.pool,&mut stream,method,path).await;
    }
    if method=="POST" && (routes::known_account(path)||matches!(path,"/local/v1/profiles"|"/local/v1/sessions")){
        if length.is_none(){return response(&mut stream,400,json!({"error":"expected fixed-length JSON body"})).await}
        if content_type.and_then(|s|s.split(';').next()).is_none_or(|s|!s.trim().eq_ignore_ascii_case("application/json")){
            return response(&mut stream,415,json!({"error":"expected application/json"})).await
        }
    }
    let region=||discovery.document.clone();
    let (code,result)=match (method,path){
        ("GET","/private/gifts") if credentials=>(403,json!({"error":"public catalog does not take credentials"})),
        ("GET","/private/gifts")=>(200,crate::economy::gift_catalogue().map_err(io::Error::other)?),
        ("GET","/healthz")=>{
            let session=std::env::var("OF_NATIVE_SESSION").ok().filter(|v|v.len()<=128 && v.bytes().all(|v|v.is_ascii_alphanumeric()||b"._-".contains(&v))).unwrap_or_default();
            (200,json!({"ok":true,"service":REALM,"nativeBuild":"online-pc-1.1.12","nativeSession":session,"status":"ok","engine":"rust","requests":rt.requests(),"unimplemented_requests":rt.unimplemented()}))
        },
        // Older launchers compare this object verbatim with local_profile.region.
        // Keep live display policy out of the stable discovery document.
        ("GET","/local/v1/region")=>(200,region()),
        ("POST","/local/v1/profiles"|"/local/v1/sessions")=>match serde_json::from_slice(&body){
            Ok(v)=>rt.accounts.local_profile(path.ends_with("/profiles"),v,region()).await.unwrap_or_else(|Failure(code,why)|(code,json!({"error":why}))),
            Err(_)=>(400,json!({"error":"invalid_request"})),
        },
        ("GET","/of-contracts/v1/realm"|"/of-contracts/v1/content") if credentials=>(403,json!({"error":"public catalog does not take credentials"})),
        ("GET","/of-contracts/v1/realm"|"/of-contracts/v1/content")=>match rt.catalog.page(path.ends_with("/realm")).await {
            Ok(bytes)=>return public_payload(&mut stream,method,"application/json; charset=utf-8",&bytes).await,
            Err(_)=>(503,json!({"error":"content_catalog_unavailable"})),
        },
        ("POST",path) if routes::known_account(path)=>{
            let source=if let Some(header)=signed{
                let Some(id)=challenge::source(header,key,path,&body) else{return response(&mut stream,403,json!({"error":"invalid_gateway"})).await};
                Some(id)
            }else{None};
            match serde_json::from_slice(&body){
                Ok(v) if matches!(path,"/local/v1/accounts/mod-bind"|"/local/v1/accounts/mod-revoke")=>{
                    let Some(extension)=rt.mod_extension.as_ref() else{
                        return response(&mut stream,503,json!({"error":"mod_unavailable"})).await;
                    };
                    extension.launcher_control(&rt.accounts.pool,&rt.scene,path.ends_with("/mod-revoke"),v)
                        .await.unwrap_or_else(|Failure(code,why)|(code,json!({"error":why})))
                },
                Ok(v) if matches!(path,"/local/v1/accounts/prepare"|"/local/v1/accounts/attach")=>{
                    if source.is_some(){(403,json!({"error":"native_account_mode_disabled"}))}
                    else{crate::accounts::seats::request(&rt.accounts,path.rsplit('/').next().unwrap(),v,endpoints).await.unwrap_or_else(|Failure(code,why)|(code,json!({"error":why})))}
                },
                Ok(v) if path=="/local/v1/accounts/claim-gift"=>crate::accounts::gifts::claim(&rt.accounts.pool,&rt.scene,v).await.unwrap_or_else(|Failure(code,why)|(code,json!({"error":why}))),
                Ok(v)=>{
                    let action=&path["/local/v1/accounts/".len()..];
                    match rt.accounts.request(action,v,source.as_deref()).await {
                        Ok((code,mut reply))=>{
                            if matches!(action,"login"|"register") && reply.get("ticket").is_some(){
                                reply["plaza_scenery"]=crate::management::calendar::client_scenery();
                            }
                            (code,reply)
                        }
                        Err(Failure(code,why))=>(code,json!({"error":why})),
                    }
                },
                Err(_)=>(400,json!({"error":"invalid_request"})),
            }
        },
        _=>(404,json!({"error":"unknown_route"})),
    };
    response(&mut stream,code,result).await };
    // A complete POST can already own a SQL transaction or owe a post-commit effect.
    // Its driver and socket writes have their own bounds. Finish before releasing the realm lease.
    if method=="POST" { return dispatch.await; }
    tokio::select! { _=shutdown.changed()=>Ok(()), result=timeout(Duration::from_secs(12),dispatch)=>result? }
}
pub async fn serve(
    listener: TcpListener,
    rt: Arc<Runtime>,
    mut close: watch::Receiver<bool>,
    port: u16,
    key: [u8; 32],
) -> io::Result<()> {
    let permits = Arc::new(Semaphore::new(256));
    let discovery=Arc::new(discovery::Discovery::open(&rt.accounts.pool,port).await.map_err(io::Error::other)?);
    let retail=Arc::new(retail::Retail::new(listener.local_addr()?.port(),port).await.map_err(io::Error::other)?);
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            _=close.changed()=>break,
            Some(_)=clients.join_next()=>{},
            next=listener.accept()=>{
                let (stream,_)=next?;
                let Ok(ticket)=permits.clone().try_acquire_owned() else{continue};
                let rt=rt.clone();let retail=retail.clone();let discovery=discovery.clone();
                let shutdown=close.clone();
                clients.spawn(async move{let _ticket=ticket; let _=serve_one(stream,&rt,&discovery,&key,&retail,shutdown).await;});
            }
        }
    }
    drop(listener);
    while clients.join_next().await.is_some() {}
    Ok(())
}
