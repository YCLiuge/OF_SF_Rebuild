//! The national desktop bootstrap runs on the private HTTP listener. The TLS proxy has its own route allowlist.
use super::{public_payload,response};
use anyhow::{Context,Result};
use serde_json::{json,Value};
use sqlx::PgPool;
use std::{io,path::PathBuf,sync::Arc,time::{SystemTime,UNIX_EPOCH}};
use tokio::{io::{AsyncReadExt,AsyncSeekExt,AsyncWriteExt,SeekFrom},net::TcpStream,sync::Semaphore};
mod mount;
mod overlay;
use mount::{Source,BASE,PATCH};
use overlay::Mirror;
pub(super) const ROUTES:&[&str]=&["/dispatch/get_login_url_list","/dispatch/client_hot_update","/dispatch/region_info","/dispatch/get_notice_list","/dispatch/get_notice_url_list"];

pub(super) struct Retail{origin:String,port:u16,resources:Option<Arc<Mirror>>,transfers:Semaphore,metadata:Semaphore}
fn slots(variable:&str,default:usize,maximum:usize)->Result<Semaphore>{
    let limit=match std::env::var(variable){
        Ok(v)=>v.parse::<usize>().with_context(||format!("invalid {variable}"))?,
        Err(std::env::VarError::NotPresent)=>default,
        Err(e)=>return Err(e.into()),
    };
    anyhow::ensure!((1..=maximum).contains(&limit),"{variable} must be 1..={maximum}");
    Ok(Semaphore::new(limit))
}
impl Retail{
    pub(super) fn advertised_host(&self,host:&str)->bool{
        url::Url::parse(&self.origin).ok().and_then(|url|url.host_str().map(|origin|origin.eq_ignore_ascii_case(host))).unwrap_or(false)
    }
    pub(super) async fn new(http:u16,port:u16)->Result<Self>{
        let origin=std::env::var("OF_DISPATCH_URL").unwrap_or_else(|_|format!("http://127.0.0.1:{http}"));
        let url=url::Url::parse(&origin)?;
        anyhow::ensure!(matches!(url.scheme(),"http"|"https")&&url.username().is_empty()&&url.password().is_none()&&url.path()=="/"&&url.query().is_none()&&url.fragment().is_none(),"invalid private dispatch origin");
        let host=url.host_str().context("missing dispatch host")?.trim_matches(|c|c=='['||c==']');
        let ips=tokio::net::lookup_host((host,url.port_or_known_default().unwrap())).await?.collect::<Vec<_>>();
        anyhow::ensure!(!ips.is_empty()&&ips.iter().all(|v|match v.ip(){std::net::IpAddr::V4(ip)=>ip.is_loopback()||ip.is_private()||ip.is_link_local()||(ip.octets()[0]==100 && (64..128).contains(&ip.octets()[1])),std::net::IpAddr::V6(ip)=>ip.is_loopback()||ip.is_unique_local()||ip.is_unicast_link_local()}),"dispatch URL must resolve to private addresses");
        let resources=if let Some(root)=std::env::var_os("OF_CLIENT_ROOT"){
            let overlays=std::env::var_os("OF_CLIENT_OVERLAYS").map(PathBuf::from);
            let stock_only=std::env::var("OF_RETAIL_STOCK_ONLY").is_ok_and(|v|v=="1");
            Some(Arc::new(tokio::task::spawn_blocking(move||Mirror::new(&PathBuf::from(root),overlays,stock_only)).await??))
        }else{None};
        Ok(Self{origin:origin.trim_end_matches('/').to_owned(),port,resources,
            transfers:slots("OF_RETAIL_DOWNLOADS",8,192)?,metadata:slots("OF_RETAIL_METADATA",16,32)?})
    }
    pub(super) fn route(path:&str)->Option<&str>{
        let path=path.split('?').next()?;let path=path.strip_prefix("/private-game/").map(|v|&path[path.len()-v.len()-1..]).unwrap_or(path);
        (ROUTES.contains(&path)||path.starts_with("/Resources/")).then_some(path)
    }
    pub(super) async fn serve(&self,db:&PgPool,stream:&mut TcpStream,method:&str,route:&str,credentials:bool,ranges:&[&str])->io::Result<()>{
        if credentials{return response(stream,403,json!({"error":"credentials are not accepted by public game discovery"})).await}
        if route.starts_with("/Resources/"){
            if !matches!(method,"GET"|"HEAD"){return response(stream,405,json!({"error":"method not allowed"})).await}
            return self.file(stream,method,route,ranges).await;
        }
        if method!="POST"{return response(stream,405,json!({"error":"method not allowed"})).await}
        let now=SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
        let build=self.resources.as_ref().map_or(BASE,|m|m.stock.build.as_str());
        let (patch,suffix)=match &self.resources{
            Some(m) if matches!(route,"/dispatch/region_info"|"/dispatch/client_hot_update")=>match m.discover().await{
                Ok(view)=>view,Err(_)=>return response(stream,503,json!({"status":false,"message":"Private resource plan unavailable"})).await
            },
            _=>(PATCH.to_owned(),String::new())
        };
        let version=format!("{build}_{patch}");
        let origin=&self.origin;
        let value=match route{
            "/dispatch/get_notice_url_list"=>json!({"data":[]}),
            "/dispatch/get_notice_list"=>json!({"data":native_notices(crate::management::public_feed(db).await?,origin),"serverTime":now}),
            "/dispatch/get_login_url_list"=>match build{
                "2026-10-24-12-00-58"=>return public_payload(stream,method,"application/octet-stream",&[]).await,
                BASE=>json!({"LoginUrlList":[{"loginUrl":origin,"name":"本地区服"}]}),
                _=>json!({"LoginUrlList":[]})
            },
            "/dispatch/region_info"=>json!({"status":true,"message":"success","gate_tcp_ip":"127.0.0.1","gate_tcp_port":self.port,"is_server_open":true,"text":"","client_log_tcp_ip":"","client_log_tcp_port":0,"currentVersion":version,"photo_share_cdn_url":format!("{origin}/private-game/photos")}),
            "/dispatch/client_hot_update" if self.resources.is_none()=>return response(stream,503,json!({"status":false,"message":"1.1.12 client assets are not mounted on this server"})).await,
            "/dispatch/client_hot_update"=>{
                let steam=build=="2026-10-24-12-00-58";
                json!({"status":true,"message":"success","hotOssUrl":format!("{origin}/Resources{suffix}"),"currentVersion":version,"server":"private","server_id":"10001","ssAppId":if steam{"00000000000000000000000000000000"}else{""},"ssServerUrl":if steam{origin.as_str()}else{""},"open_gm":false,"open_error_log":false,"open_netConnecting_log":false,"ipAddress":"","payUrl":"","isTestServer":false,"error_log_level":2,"open_cs":false,"serverTime":now})
            }
            _=>return response(stream,404,json!({"error":"route not found"})).await,
        };
        response(stream,200,value).await
    }
    async fn file(&self,s:&mut TcpStream,method:&str,route:&str,ranges:&[&str])->io::Result<()>{
        let missing=json!({"error":"resource not found"});
        let Some(m)=self.resources.clone()else{return response(s,404,missing).await};
        let extension=route.rsplit_once('.').map(|(_,extension)|extension);
        let limit=if method=="HEAD" || matches!(extension,Some("version"|"bytes"|"hash")){&self.metadata}else{&self.transfers};
        let Ok(_slot)=limit.try_acquire()else{return response(s,429,json!({"error":"busy"})).await};
        let route=route.to_owned();
        let file=tokio::task::spawn_blocking(move||m.file(&route)).await.map_err(io::Error::other)?;
        match file{
            Ok(Some(file))=>send_file(s,method,file,ranges).await,
            Ok(None)=>response(s,404,missing).await,
            Err(_)=>response(s,503,json!({"error":"original resource unavailable or changed"})).await,
        }
    }
}
fn native_notices(feed:Value,origin:&str)->Vec<Value>{
    let mut entries=feed["notices"].as_array().cloned().unwrap_or_default();let r=&feed["release"];
    if let Some(hash)=r["sha256"].as_str().and_then(|s|s.get(..7)).and_then(|h|i64::from_str_radix(h,16).ok()){
        entries.insert(0,json!({"id":0x40000000+hash,"title":format!("私服版本 {}",r["version"].as_str().unwrap_or("")),"content":format!("{}\n可在私服启动器的区服公告中查看更新包。",r["notes"].as_str().unwrap_or("")),"published":r["published"]}));
    }
    entries.into_iter().map(|e|{
        let mut blocks=vec![];let block=|n,text:&str,url:String,height|json!({"orderId":n,"title":"","subtitle":"","text":text,"imageUrl":url,"imageHeight":height,"jumpType":0,"jumpValue":"","inGameJumpType":0,"inGameJumpValue":0});
        let image = |order, img: &Value| {
            let height = img["height"].as_i64().unwrap_or(0);
            let size = [232_i64,432,732].into_iter().min_by_key(|n| n.abs_diff(height)).unwrap();
            block(order, "", format!("{origin}/private-game{}",img["url"].as_str().unwrap_or("")), size)
        };
        // The feed validates each layout against the stored text and attachment positions.
        if let Some(layout) = e["blocks"].as_array() {
            for (i, part) in layout.iter().enumerate() {
                if let Some(index) = part["image"].as_u64() {
                    blocks.push(image(i+1, &e["images"][index as usize]));
                } else {
                    blocks.push(block(i+1, part["text"].as_str().unwrap_or(""), String::new(), 0));
                }
            }
        } else {
            blocks.push(block(1,e["content"].as_str().unwrap_or(""),String::new(),0));
            for (i, img) in e["images"].as_array().into_iter().flatten().enumerate() {
                blocks.push(image(i+2, img));
            }
        }
        let id=&e["id"];let t=e["published"].as_i64().unwrap_or(0);
        json!({"oriNoticeId":id,"noticeId":id,"type":0,"isMaintenance":false,"title":e["title"],"content":blocks,"startTime":t-1,"endTime":4102444799000_i64,"imageUrl":"","isPopup":false,"lastUpdTime":t,"orderId":id,"priority":false,"beforeLoginPopup":true,"afterLoginPopup":true,"jumpType":0,"jumpValue":"","imageHeight":0,"condition":[],"refreshRedPoint":true,"todayOnceNotice":false,"inGameJumpType":0,"inGameJumpValue":0})
    }).collect()
}
#[test]
fn native_notice_content_respects_interleaving_and_plain_legacy_entries() {
    let picture = json!({"url":"/private/notice-images/test","height":401});
    let feed = json!({"notices":[
        {"id":2,"title":"Mixed","content":"A\n\nB","published":42,"images":[picture],
            "blocks":[{"text":"A"},{"image":0},{"text":"B"}]},
        {"id":1,"title":"Legacy","content":"Full text","published":41,"images":[picture]}
    ]});
    let notices = native_notices(feed, "https://local");
    let content = &notices[0]["content"];
    assert_eq!(content[0]["text"], "A");
    assert_eq!(content[1]["orderId"], 2);
    assert_eq!(content[1]["imageUrl"], "https://local/private-game/private/notice-images/test");
    assert_eq!(content[1]["imageHeight"], 432);
    assert_eq!(content[2]["text"], "B");
    assert_eq!(notices[1]["content"][0]["text"], "Full text");
    assert_eq!(notices[1]["content"][1]["imageHeight"], 432);
}
fn range(ranges:&[&str],n:u64)->Option<(u64,u64)>{
    if ranges.is_empty(){return Some((0,n))}
    let [one]=ranges else{return None};let (a,b)=one.strip_prefix("bytes=")?.split_once('-')?;
    let parse=|s:&str|if s.is_empty()||s.len()>19||!s.bytes().all(|b|b.is_ascii_digit()){None}else{s.parse::<u64>().ok()};
    let start=parse(a)?;let last=n.checked_sub(1)?;let end=if b.is_empty(){last}else{parse(b)?.min(last)};
    (start<=end).then_some((start,end+1))
}
async fn send_file(s:&mut TcpStream,method:&str,file:Source,ranges:&[&str])->io::Result<()>{
    let size=file.len();let Some((first,end))=range(ranges,size)else{return response(s,416,json!({"error":"range outside resource"})).await};
    let (code,range)=if ranges.is_empty(){("200 OK",String::new())}else{("206 Partial Content",format!("Content-Range: bytes {first}-{}/{size}\r\n",end-1))};
    let count=end-first;s.write_all(format!("HTTP/1.1 {code}\r\nAccept-Ranges: bytes\r\n{range}Content-Type: application/octet-stream\r\nContent-Length: {count}\r\nConnection: close\r\n\r\n").as_bytes()).await?;
    if method=="HEAD"{return Ok(())}
    match file{
        Source::Memory(data)=>s.write_all(&data[first as usize..end as usize]).await,
        Source::Shared(data)=>s.write_all(&data[first as usize..end as usize]).await,
        Source::File(file,_)=>{let mut f=tokio::fs::File::from_std(file);f.seek(SeekFrom::Start(first)).await?;let n=tokio::io::copy(&mut f.take(count),s).await?;if n<count{return Err(io::Error::from(io::ErrorKind::UnexpectedEof))}Ok(())}
    }
}
