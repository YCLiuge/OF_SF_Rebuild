use super::{token,Failure,Result};
use base64::{engine::general_purpose::STANDARD,Engine};
use hmac::{Hmac,Mac};
use rand::Rng;
use serde_json::{json,Value};
use sha2::{Digest,Sha256};
use std::{collections::HashMap,sync::Mutex,time::{Duration,Instant,SystemTime,UNIX_EPOCH}};
const TTL:u64=120;
struct Grant{source:String,user:String,purpose:String,answer:Option<[u8;32]>,expires:Instant}
#[derive(Default)]
pub struct Challenges(Mutex<HashMap<String,Grant>>);

pub struct VerifiedSource {
    pub(super) bucket: String,
    pub(super) individual: Option<[u8; 32]>,
}

// Both supported gateways attest their socket peer. A local relay identifies
// the whole relay, even though its signed bucket must still bind the CAPTCHA.
fn individual(key: &[u8; 32], bucket: &str) -> Option<[u8; 32]> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let value: [u8; 32] = hex::decode(bucket).ok()?.try_into().ok()?;
    for ip in [Ipv4Addr::LOCALHOST.octets().as_slice(), Ipv6Addr::LOCALHOST.octets().as_slice()] {
        let mut h = Hmac::<Sha256>::new_from_slice(key).ok()?;
        h.update(b"limit-source\0");
        h.update(ip);
        if h.verify_slice(&value).is_ok() { return None; }
    }
    Some(value)
}

pub fn source(header:&str,key:&[u8;32],path:&str,body:&[u8])->Option<VerifiedSource>{
    let mut fields=header.split('.');
    let time=fields.next()?;let source=fields.next()?;let mac=fields.next()?;
    if fields.next().is_some() || source.len()!=64 || !source.bytes().all(|b|b.is_ascii_hexdigit()) || mac.len()!=64{return None}
    let now=SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    if now.abs_diff(time.parse::<u64>().ok()?)>30{return None}
    let digest=Sha256::digest(body);
    let data=format!("OF-SF-account-rate/1\nPOST\n{path}\n{digest:x}\n{time}\n{source}");
    let mut h=Hmac::<Sha256>::new_from_slice(key).ok()?;h.update(data.as_bytes());h.verify_slice(&hex::decode(mac).ok()?).ok()?;
    let individual=if path=="/local/v1/accounts/register"{individual(key,source)}else{None};
    Some(VerifiedSource{bucket:source.into(),individual})
}

#[cfg(test)]
#[test]
fn registration_classifies_authenticated_proxy_buckets_without_changing_challenges() {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let key = [7; 32];
    for (ip, shared) in [
        (Ipv4Addr::LOCALHOST.octets().to_vec(), true),
        (Ipv6Addr::LOCALHOST.octets().to_vec(), true),
        (Ipv4Addr::new(192, 0, 2, 1).octets().to_vec(), false),
    ] {
        let mut h = Hmac::<Sha256>::new_from_slice(&key).unwrap();
        h.update(b"limit-source\0");
        h.update(&ip);
        let bucket = hex::encode(h.finalize().into_bytes());
        let path = "/local/v1/accounts/register";
        let body = b"{}";
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let digest = Sha256::digest(body);
        let data = format!("OF-SF-account-rate/1\nPOST\n{path}\n{digest:x}\n{stamp}\n{bucket}");
        let mut h = Hmac::<Sha256>::new_from_slice(&key).unwrap();
        h.update(data.as_bytes());
        let header = format!("{stamp}.{bucket}.{}", hex::encode(h.finalize().into_bytes()));
        let verified = source(&header, &key, path, body).unwrap();
        assert_eq!(verified.bucket, bucket);
        assert_eq!(verified.individual.is_none(), shared);
        assert!(source(&header, &key, path, b"changed").is_none());
    }
}
impl Challenges{
    fn put(&self,source:&str,user:&str,purpose:&str,answer:Option<[u8;32]>)->Result<String>{
        let mut store=self.0.lock().expect("challenge registry");
        let now=Instant::now();
        if store.len()>=2048 {store.retain(|_,v|v.expires>now);}
        if store.len()>=2048{return Err(Failure(429,"rate_limited"))}
        let value=token("");
        store.insert(value.clone(),Grant{source:source.into(),user:user.into(),purpose:purpose.into(),answer,expires:now+Duration::from_secs(TTL)});
        Ok(value)
    }
    pub fn issue(&self,source:&str,user:&str,purpose:&str)->Result<Value>{
        if !matches!(purpose,"register"|"lookup"|"login"|"change-password"){return Err(Failure(400,"invalid_request"))}
        let mut rng=rand::thread_rng();let digits:[u8;5]=std::array::from_fn(|_|rng.gen_range(2..=9));
        let answer:Vec<_>=digits.iter().map(|n|n+b'0').collect();
        let id=self.put(source,user,purpose,Some(Sha256::digest(&answer).into()))?;
        Ok(json!({"challenge_id":id,"image_png":picture(digits)?,"expires_in":TTL}))
    }
    pub fn verify(&self,body:&Value,source:&str,user:&str,purpose:&str,required:bool)->Result<()>{
        let id=body["challenge_id"].as_str();
        let proof=body["account_proof"].as_str();
        let answer=body["answer"].as_str();
        if id.is_none() && proof.is_none() && answer.is_none(){
            return if required{Err(Failure(428,"captcha_required"))}else{Ok(())};
        }
        let bad=||Failure(400,"captcha_invalid");
        if proof.is_some()&&(id.is_some()||answer.is_some()||purpose=="lookup"){return Err(bad())}
        let key=proof.or(id).ok_or_else(bad)?;
        let mut store=self.0.lock().expect("challenge registry");
        let grant=store.get(key).ok_or_else(bad)?;
        if grant.source!=source || grant.user!=user || grant.purpose!=purpose{return Err(bad())}
        let g=store.remove(key).expect("verified entry");
        let submitted=answer.map(|s|<[u8;32]>::from(Sha256::digest(s.as_bytes())));
        if g.expires<=Instant::now() || g.answer!=submitted{return Err(bad())}
        Ok(())
    }
    pub fn proof(&self,source:&str,user:&str,exists:bool)->Result<Value>{
        Ok(json!({"exists":exists,"expires_in":TTL,"account_proof":self.put(source,user,if exists{"login"}else{"register"},None)?}))
    }
}
fn picture(digits:[u8;5])->Result<String>{
    const FONT:[[u8;7];8]=[[14,17,1,2,4,8,31],[30,1,1,14,1,1,30],[2,6,10,18,31,2,2],[31,16,16,30,1,1,30],[14,16,16,30,17,17,14],[31,1,2,4,8,8,8],[14,17,17,14,17,17,14],[14,17,17,15,1,1,14]];
    const W:usize=164;const H:usize=52;
    let mut raw=vec![248;W*H];let mut rng=rand::thread_rng();
    for _ in 0..260{raw[rng.gen_range(0..W*H)]=rng.gen_range(140..216)}
    for (i,digit) in digits.into_iter().enumerate(){
        let x0=6+30*i+rng.gen_range(0..5);let y0=rng.gen_range(6..13);
        for (y,row) in FONT[usize::from(digit-2)].iter().enumerate(){for x in 0..5{
            if row & (16>>x)==0{continue}
            for dy in 0..5{let at=(y0+5*y+dy)*W+x0+4*x;raw[at..at+4].fill(40);}
        }}
    }
    let mut png=Vec::new();
    {let mut encoder=png::Encoder::new(&mut png,W as u32,H as u32);encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().and_then(|mut w|w.write_image_data(&raw)).map_err(|_|Failure(500,"image_unavailable"))?;}
    Ok(STANDARD.encode(png))
}
