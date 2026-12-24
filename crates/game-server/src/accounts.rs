pub mod challenge;
mod password_workers;
mod registration;
mod recovered;
mod fresh_launch;
use registration::Work;
pub(crate) mod import;
pub(crate) mod sdk;
pub(crate) mod gifts;
use crate::{auth::Player, economy};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Row, Transaction};
use std::{collections::HashMap, sync::Mutex, time::{Duration, Instant}};
use tokio::sync::Semaphore;
use unicode_normalization::UnicodeNormalization;

pub const REALM: &str = "overfield-local-v1";
const RESUME_GRACE: Duration = Duration::from_secs(15 * 60);
pub struct Accounts {
    pub pool: PgPool,
    hashes: password_workers::PasswordWorkers,
    registrations: registration::Limit,
    fresh_launches: fresh_launch::Limit,
    open: bool,
    local_registration: bool,
    challenges:challenge::Challenges,
    require_challenge:bool,
    // Only for a confirmed disconnect whose final SQL write failed. Absence
    // from the online list alone is not proof (a verification may be in flight).
    failed_releases: Mutex<HashMap<(i64, i64), Instant>>,
}
pub struct Failure(pub u16, pub &'static str);
type Result<T> = std::result::Result<T, Failure>;
impl From<sqlx::Error> for Failure {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &e {
            if db.is_unique_violation() {
                return Failure(409, match db.constraint() {
                    Some("of_native_usernames") => "username_taken",
                    _ => "nickname_taken",
                });
            }
        }
        eprintln!("account database operation failed ({:?})",e.as_database_error().and_then(|x|x.code()));
        Failure(503,"database_unavailable")
    }
}
fn invalid() -> Failure { Failure(401,"invalid_credentials") }
fn field<'a>(v:&'a Value,k:&str)->Result<&'a str> {v.get(k).and_then(Value::as_str).ok_or(Failure(400,"invalid_request"))}
pub(crate) fn token(prefix:&str)->String {
    let mut bytes=[0u8;32];
    OsRng.fill_bytes(&mut bytes);
    format!("{prefix}{}",URL_SAFE_NO_PAD.encode(bytes))
}
pub(crate) fn digest(value:&str)->Vec<u8>{Sha256::digest(value.as_bytes()).to_vec()}
pub(crate) fn folded_name(name:&str)->String{
    case_fold(name.trim().nfkc())
}
pub(crate) fn case_fold(chars: impl Iterator<Item = char>) -> String {
    use std::{collections::HashMap,sync::LazyLock};
    static FOLD:LazyLock<HashMap<char,String>>=LazyLock::new(||serde_json::from_str(include_str!("../content/name-fold.json")).expect("Unicode case-fold table"));
    let mut key=String::new();
    for c in chars {
        if let Some(expansion)=FOLD.get(&c){key.push_str(expansion)}else{key.extend(c.to_lowercase())}
    }
    key
}
pub(crate) fn name_key(name:&str)->Result<String>{
    let n=folded_name(name);
    if n.is_empty() || name.trim().chars().count()>16 || n.chars().any(char::is_control)
        || n.chars().all(|c|c.is_whitespace()||matches!(c,'\u{115f}'|'\u{1160}'|'\u{2800}'|'\u{3164}'|'\u{ffa0}')) {return Err(Failure(400,"invalid_nickname"))}
    Ok(n)
}
async fn issue(tx:&mut Transaction<'_,Postgres>,uid:i64,kind:&str,prefix:&str,seconds:i32)->Result<String>{
    let value=token(prefix);
    sqlx::query("INSERT INTO of_native_tickets(digest,uid,kind,expires) VALUES($1,$2,$3,now()+make_interval(secs=>$4::int))")
        .bind(digest(&value)).bind(uid).bind(kind).bind(seconds).execute(&mut **tx).await?;
    Ok(value)
}
async fn access_tokens(tx:&mut Transaction<'_,Postgres>,uid:i64,reply:&mut Value)->Result<()>{
    reply["import_ticket"]=issue(tx,uid,"import","ofi_",600).await?.into();
    reply["import_expires_in"]=600.into();
    reply["gift_ticket"]=issue(tx,uid,"gift","ofg_",300).await?.into();
    reply["gift_expires_in"]=300.into();
    Ok(())
}
pub(crate) async fn create_profile(tx:&mut Transaction<'_,Postgres>,nickname:Option<&str>)->Result<Value>{
    let slot=format!("ofp_{:032x}",rand::random::<u128>());
    let proof=token("ofk_");
    let name=match nickname {
        Some(value) if crate::profile::visible_nickname(value) => value.trim().nfc().collect(),
        Some(_) => return Err(Failure(400,"invalid request for local realm")),
        None => format!("队长{}",&slot[slot.len()-12..]),
    };
    let key=name_key(&name).map_err(|_|Failure(400,"invalid request for local realm"))?;
    let uid:i64=sqlx::query_scalar("INSERT INTO of_native_players(uid,slot,username,name,name_key,salt,verifier)
        VALUES(of_native_next_uid(),$1,'~'||$1,$2,$3,''::bytea,''::bytea) RETURNING uid")
        .bind(&slot).bind(&name).bind(key).fetch_one(&mut **tx).await.map_err(|e| {
            let error=Failure::from(e);
            if error.0==409 { Failure(409,"nickname in use") } else {error}
        })?;
    sqlx::query("INSERT INTO of_native_legacy_profiles VALUES($1,true,true,$2)")
        .bind(uid).bind(vec![digest(&proof)]).execute(&mut **tx).await?;
    economy::enroll_starter(tx,uid).await?;
    Ok(json!({"realm":REALM,"slot":slot,"nickname":name,"profile_key":proof}))
}
impl Accounts {
    fn check_admission(reason:Option<String>)->Result<()>{
        match reason.as_deref(){
            None=>Ok(()),
            Some("account_banned")=>Err(Failure(403,"account_banned")),
            _=>Err(Failure(503,"realm_maintenance")),
        }
    }
    pub fn new(pool:PgPool)->anyhow::Result<Self> {
        let policy = |name, fallback| -> anyhow::Result<bool> {
            match std::env::var(name).as_deref() {
                Ok("open") => Ok(true),
                Ok("closed") => Ok(false),
                Err(std::env::VarError::NotPresent) => Ok(fallback),
                _ => anyhow::bail!("{name} must be open or closed"),
            }
        };
        let local_registration = policy("OF_REGISTRATION", true)?;
        let open = policy("OF_ACCOUNT_REGISTRATION", local_registration)?;
        let hashes=password_workers::PasswordWorkers::configured()?;
        let registrations=registration::Limit::configured(hashes.capacity())?;
        let fresh_launches=fresh_launch::Limit::configured()?;
        Ok(Self {pool,hashes,registrations,fresh_launches,open,local_registration,challenges:Default::default(),require_challenge:std::env::var("OFSF_REQUIRE_ACCOUNT_CHALLENGE").as_deref()==Ok("1"),failed_releases:Default::default()})
    }
    pub(crate) async fn release_resume(&self, player: &Player) {
        let uid = i64::from(player.uid);
        let closed = Instant::now();
        if let Err(e) = sqlx::query("UPDATE of_native_tickets SET epoch=NULL,
               reconnect_until=least(expires,now()+make_interval(secs=>$3::int))
               WHERE uid=$1 AND kind='resume' AND epoch=$2")
            .bind(uid).bind(player.epoch).bind(RESUME_GRACE.as_secs() as i32)
            .execute(&self.pool).await
        {
            self.failed_releases.lock().expect("resume releases").insert((uid, player.epoch), closed);
            eprintln!("resume cleanup uid={uid} failed: {e}");
        }
    }
    pub(crate) fn prune_releases(&self) {
        self.failed_releases.lock().expect("resume releases").retain(|_, at| at.elapsed() < RESUME_GRACE);
    }
    pub(crate) fn password_workers(&self)->Value{self.hashes.telemetry()}
    pub(crate) fn registration_limits(&self)->Value{self.registrations.telemetry()}
    pub(crate) fn fresh_launch_limits(&self)->Value{self.fresh_launches.telemetry()}
    pub(crate) fn registration_open(&self) -> bool { self.open }
    async fn hash(&self,password:&str,salt:Vec<u8>,work:Work)->Result<Vec<u8>>{
        if !(8..=128).contains(&password.chars().count()){return Err(Failure(400,"invalid_password"))}
        let registration=self.registrations.admit(work)?;
        let permit=self.hashes.acquire().await?;
        let pass=password.as_bytes().to_vec();
        tokio::task::spawn_blocking(move ||{
            let _permits=(permit,registration);
            derive_legacy(&pass,&salt).map(|v|v.to_vec()).map_err(|_|Failure(500,"hash_failed"))
        }).await.map_err(|_| Failure(500,"hash_failed"))?
    }
    pub(crate) async fn local_profile(&self,create:bool,v:Value,region:Value)->Result<(u16,Value)>{
        if create{
            if !self.local_registration{return Err(Failure(403,"new profile registration is closed"))}
            let nickname=v.get("nickname").map(|n|n.as_str().ok_or(Failure(400,"invalid request for local realm"))).transpose()?;
            let mut tx=self.pool.begin().await?;
            let profile=create_profile(&mut tx,nickname).await?;
            tx.commit().await?;
            return Ok((201,profile))
        }
        let slot=field(&v,"slot")?;let key=field(&v,"profile_key")?;
        let mut tx=self.pool.begin().await?;
        let row=sqlx::query("SELECT p.uid,p.name,l.key_hashes FROM of_native_players p JOIN of_native_legacy_profiles l USING(uid)
            WHERE p.slot=$1 FOR NO KEY UPDATE OF p").bind(slot).fetch_optional(&mut *tx).await?.ok_or_else(invalid)?;
        let proof=digest(key);
        if !row.get::<Vec<Vec<u8>>,_>("key_hashes").iter().any(|h|bool::from(subtle::ConstantTimeEq::ct_eq(h.as_slice(),proof.as_slice()))){return Err(invalid())}
        let ticket=issue(&mut tx,row.get("uid"),"game","oft_",90).await?;
        tx.commit().await?;
        Ok((200,json!({"realm":REALM,"ticket":ticket,"expires_in":90,"nickname":row.get::<String,_>("name"),"region":region})))
    }
    async fn bind_imported(&self,v:&Value,user:&str)->Result<(u16,Value)>{
        let slot=field(v,"slot")?;
        let proof=field(v,"profile_key")?;
        if slot.len()!=36 || !slot.starts_with("ofp_") || proof.len()!=47 || !proof.starts_with("ofk_"){return Err(invalid())}
        let proof=digest(proof);
        let find="SELECT p.uid,l.needs_binding,l.key_hashes FROM of_native_players p JOIN of_native_legacy_profiles l USING(uid) WHERE p.slot=$1";
        let row=sqlx::query(find).bind(slot).fetch_optional(&self.pool).await?.ok_or_else(invalid)?;
        let hashes:Vec<Vec<u8>>=row.get("key_hashes");
        if !hashes.iter().any(|h|bool::from(subtle::ConstantTimeEq::ct_eq(h.as_slice(),proof.as_slice()))){return Err(invalid())}
        if !row.get::<bool,_>("needs_binding"){return Err(Failure(409,"profile_already_bound"))}
        let uid:i64=row.get("uid");
        let name=field(v,"nickname")?.trim();
        let key=name_key(name)?;
        let salt=rand::random::<[u8;16]>().to_vec();
        let hash=self.hash(field(v,"password")?,salt.clone(),Work::Existing).await?;
        let mut tx=self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock_shared(0,3951)").execute(&mut *tx).await?;
        let bound:Option<i64>=sqlx::query_scalar("UPDATE of_native_legacy_profiles SET needs_binding=false WHERE uid=$1 AND needs_binding AND $2=ANY(key_hashes) RETURNING uid")
            .bind(uid).bind(proof).fetch_optional(&mut *tx).await?;
        if bound.is_none(){return Err(Failure(409,"profile_already_bound"))}
        sqlx::query("UPDATE of_native_players SET username=$2,salt=$3,verifier=$4,name=$5,name_key=$6 WHERE uid=$1")
            .bind(uid).bind(user).bind(salt).bind(hash).bind(name).bind(key).execute(&mut *tx).await?;
        let ticket=issue(&mut tx,uid,"login","oft_",300).await?;
        let mut reply=json!({"realm":REALM,"nickname":name,"slot":slot,"first_profile_required":false,"ticket":ticket,"expires_in":300,"created":true});
        access_tokens(&mut tx,uid,&mut reply).await?;
        tx.commit().await?;
        Ok((201,reply))
    }
    pub async fn request(&self,action:&str,v:Value,source:Option<&challenge::VerifiedSource>)->Result<(u16,Value)>{
        if matches!(action,"import-preview"|"import-apply"|"import-undo"){return import::request(&self.pool,action,v).await}
        if action=="launch" {return Ok((200,self.launch(&v).await?))}
        if action=="check-nickname" {
            let name=field(&v,"nickname")?.trim();
            let key=name_key(name)?;
            let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_players WHERE name_key=$1 AND slot<>$2
                UNION ALL SELECT FROM of_native_import_name_holds h JOIN of_native_players p USING(uid) WHERE h.name_key=$1 AND p.slot<>$2)")
                .bind(key).bind(v["slot"].as_str().unwrap_or("")).fetch_one(&self.pool).await?;
            return Ok((200,if used{json!({"available":false,"code":"nickname_taken"})}else{json!({"available":true,"nickname":name})}));
        }
        if !matches!(action,"challenge"|"lookup"|"register"|"bind"|"login"|"change-password"){return Err(Failure(404,"unknown_route"))}
        let normalized:String=field(&v,"username")?.nfkc().collect();
        let user=normalized.as_str();
        if !(3..=40).contains(&user.chars().count()) || !user.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c) || ('\u{3400}'..='\u{9fff}').contains(&c)) {return Err(Failure(400,"invalid_username"))}
        let bucket=source.map_or("local",|s|s.bucket.as_str());
        let subject=user.to_lowercase();
        if action=="challenge"{
            return Ok((200,self.challenges.issue(bucket,&subject,field(&v,"purpose")?)?));
        }
        let purpose=if action=="bind"{"register"}else{action};
        self.challenges.verify(&v,bucket,&subject,purpose,self.require_challenge && source.is_some() && matches!(purpose,"lookup"|"register"|"change-password"))?;
        if action=="bind"{return self.bind_imported(&v,user).await}
        if action=="lookup"{
            let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_players WHERE lower(username)=lower($1))")
                .bind(user).fetch_one(&self.pool).await?;
            return Ok((200,self.challenges.proof(bucket,&subject,used)?));
        }
        let pwd=field(&v,"password")?;
        let mut label_changed=false;
        let (mut tx,uid,slot,mut name,mut birthday)=if action=="register"{
            if !self.open{return Err(Failure(403,"registration_closed"))}
            let slot=format!("ofp_{:032x}",rand::random::<u128>());
            let name=v["nickname"].as_str().unwrap_or("").trim();
            let name=if name.is_empty(){format!("队长{:012x}",rand::random::<u64>()>>16)}else{name.to_owned()};
            let key=name_key(&name)?;
            let salt=rand::random::<[u8;16]>().to_vec();
            let hash=self.hash(pwd,salt.clone(),Work::Register(source.and_then(|s|s.individual))).await?;
            let mut tx=self.pool.begin().await?;
            let pending=recovered::prepare(&mut tx).await?;
            let uid=sqlx::query_scalar("INSERT INTO of_native_players(uid,username,slot,name,name_key,salt,verifier) VALUES(of_native_next_uid(),$1,$2,$3,$4,$5,$6) RETURNING uid")
                .bind(user).bind(&slot).bind(&name).bind(key).bind(salt).bind(hash).fetch_one(&mut *tx).await?;
            if pending {label_changed=recovered::claim(&mut tx,uid,"register").await?;}
            economy::enroll_starter(&mut tx,uid).await?;
            (tx,uid,slot,name,String::new())
        }else{
            let row=sqlx::query("SELECT uid,salt,verifier FROM of_native_players WHERE lower(username)=lower($1)").bind(user).fetch_optional(&self.pool).await?;
            let salt=row.as_ref().map_or_else(||vec![0;16],|r|r.get("salt"));
            let computed=self.hash(pwd,salt,Work::Existing).await?;
            let row=row.ok_or_else(invalid)?;
            let previous:Vec<u8>=row.get("verifier");
            if !bool::from(subtle::ConstantTimeEq::ct_eq(previous.as_slice(),computed.as_slice())){return Err(invalid())}
            let uid:i64=row.get("uid");
            let replacement=if action=="change-password"{
                let next=field(&v,"new_password")?;
                if next==pwd{return Err(Failure(400,"password_unchanged"))}
                let salt=rand::random::<[u8;16]>().to_vec();
                Some((self.hash(next,salt.clone(),Work::Existing).await?,salt))
            }else{None};
            let mut tx=self.pool.begin().await?;
            if v.get("first_profile").is_some(){sqlx::query("SELECT pg_advisory_xact_lock_shared(0,3951)").execute(&mut *tx).await?;}
            let data=sqlx::query("SELECT slot,name,birthday,of_native_admission(uid) AS admission FROM of_native_players WHERE uid=$1 AND verifier=$2 FOR UPDATE")
                .bind(uid).bind(previous).fetch_optional(&mut *tx).await?.ok_or_else(invalid)?;
            if let Some((hash,salt))=replacement {
                sqlx::query("UPDATE of_native_players SET salt=$2,verifier=$3,password_version=password_version+1,reservation_epoch=greatest(epoch,reservation_epoch)+1 WHERE uid=$1").bind(uid).bind(salt).bind(hash).execute(&mut *tx).await?;
                sqlx::query("DELETE FROM of_native_tickets WHERE uid=$1").bind(uid).execute(&mut *tx).await?;
                tx.commit().await?;
                return Ok((200,json!({"changed":true,"reauthenticate":true})));
            }
            Self::check_admission(data.get("admission"))?;
            if action=="login" && !crate::moderation::admission(uid as u32,0) {
                return Err(Failure(429,"rate_limited"));
            }
            (tx,uid,data.get("slot"),data.get("name"),data.get("birthday"))
        };
        if let Some(profile)=v.get("first_profile"){
            let new_name=field(profile,"nickname")?.trim();
            let key=name_key(new_name)?;
            let date=field(profile,"birthday")?;
            let normalized:Option<String>=sqlx::query_scalar("SELECT CASE WHEN pg_input_is_valid($1,'date') AND $1 ~ '^[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}$' THEN to_char($1::date,'YYYY-MM-DD') END")
                .bind(date).fetch_one(&mut *tx).await?;
            let date=normalized.ok_or(Failure(400,"invalid_birthday"))?;
            if !birthday.is_empty() && (birthday!=date || new_name!=name) {return Err(Failure(409,"first_profile_closed"))}
            sqlx::query("UPDATE of_native_players SET name=$2,name_key=$3,birthday=$4 WHERE uid=$1")
                .bind(uid).bind(new_name).bind(key).bind(&date).execute(&mut *tx).await?;
            name=new_name.to_owned();birthday=date;
        }
        let is_local_origin=if birthday.is_empty() && action!="register"{
            sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT FROM of_native_legacy_profiles WHERE uid=$1 AND local_origin AND NOT needs_binding)").bind(uid).fetch_one(&mut *tx).await?
        }else{false};
        let ticket=issue(&mut tx,uid,"login","oft_",300).await?;
        let mut reply=json!({"realm":REALM,"nickname":name,"slot":slot,"first_profile_required":birthday.is_empty() && !is_local_origin,"ticket":ticket,"expires_in":300});
        access_tokens(&mut tx,uid,&mut reply).await?;
        recovered::finish(&self.pool,tx,label_changed).await?;
        if action=="register"{reply["created"]=Value::Bool(true);}
        Ok((if action=="register"{201}else{200},reply))
    }
    async fn launch(&self,v:&Value)->Result<Value>{
        let slot=field(v,"slot")?;
        let keys:Vec<_>=["ticket","prepare","pending","resume"].into_iter().filter(|k|v.get(k).is_some()).collect();
        if keys.len()!=1{return Err(invalid())}
        let key=keys[0];
        let value=field(v,key)?;
        let kind=match key{"ticket"|"prepare"=>"login",x=>x};
        let mut waited = false;
        let (mut tx, uid, grant) = loop {
            let mut tx=self.pool.begin().await?;
            let owner=sqlx::query("SELECT uid,of_native_admission(uid) AS admission,
                birthday='' AS incomplete,level,exp,registered_at,extract(epoch FROM now())::bigint AS clock,
                source_local_uid IS NULL AND main_snapshot IS NULL AND party IS NULL AND world_selected IS NULL AS untouched
                FROM of_native_players WHERE slot=$1 FOR UPDATE").bind(slot).fetch_optional(&mut *tx).await?.ok_or_else(invalid)?;
            let uid:i64=owner.get("uid");
            let grant=sqlx::query("SELECT epoch,economic_session,explorer,coalesce(reconnect_until>now(),false) AS in_grace,extract(epoch FROM expires-now())::int AS ttl FROM of_native_tickets WHERE uid=$1 AND digest=$2 AND kind=$3 AND expires>now() FOR UPDATE")
                .bind(uid).bind(digest(value)).bind(kind).fetch_optional(&mut *tx).await?.ok_or_else(invalid)?;
            if kind == "resume" {
                if let Some(epoch) = grant.get::<Option<i64>, _>("epoch") {
                    let released = self.failed_releases.lock().expect("resume releases")
                        .get(&(uid, epoch)).is_some_and(|at| at.elapsed() < RESUME_GRACE);
                    if !released {
                        // Readers leave the registry before their final checkpoint.
                        // Never wait for that checkpoint while holding PG row locks.
                        if epoch > 0 && !waited && !crate::network::online(uid as u32) {
                            tx.rollback().await?;
                            if let Ok(Some(_)) = crate::network::acquire_owner(uid as u32).await {
                                waited = true;
                                continue; // revalidate ticket, expiry and admission
                            }
                        }
                        return Err(Failure(409,"game_session_active"));
                    }
                } else if !grant.get::<bool,_>("in_grace") {
                    return Err(invalid());
                }
            }
            Self::check_admission(owner.get("admission"))?;
            // The validated grant and its owner are locked. Refusing a fresh
            // launch here preserves the ticket, pending grant and live session.
            self.fresh_launches.check(&mut tx,key,uid,&owner).await?;
            break (tx,uid,grant);
        };
        sqlx::query("DELETE FROM of_native_tickets WHERE digest=$1").bind(digest(value)).execute(&mut *tx).await?;
        // Negotiate a capability for one launch only. A stale game cache or
        // reconnect must never opt in a previously ordinary session.
        let explorer = v.get("explorer").and_then(Value::as_u64)
            == Some(u64::from(crate::profile::roster::EXPLORER))
            && (kind == "login" || grant.get::<bool, _>("explorer"));
        if key=="prepare" {
            sqlx::query("DELETE FROM of_native_tickets WHERE uid=$1 AND kind='pending'").bind(uid).execute(&mut *tx).await?;
            let pending=issue(&mut tx,uid,"pending","ofh_",3600).await?;
            if explorer {
                sqlx::query("UPDATE of_native_tickets SET explorer=true WHERE uid=$1 AND kind='pending'")
                    .bind(uid).execute(&mut *tx).await?;
            }
            tx.commit().await?;
            return Ok(json!({"realm":REALM,"slot":slot,"pending":pending,"expires_in":3600}));
        }
        sqlx::query("DELETE FROM of_native_tickets WHERE uid=$1 AND kind IN ('game','resume','pending')").bind(uid).execute(&mut *tx).await?;
        let game=issue(&mut tx,uid,"game","oft_",300).await?;
        let lineage=if kind=="resume"{grant.get::<Option<i64>,_>("economic_session")}else{None};
        let resume=issue(&mut tx,uid,"resume","ofr_",if kind=="resume"{grant.get("ttl")}else{28800}).await?;
        sqlx::query("UPDATE of_native_tickets SET explorer=$4,economic_session=$2,continued=(kind='game' AND $3),epoch=CASE WHEN kind='resume' THEN 0 ELSE NULL END WHERE uid=$1 AND kind IN ('game','resume')")
            .bind(uid).bind(lineage).bind(kind=="resume").bind(explorer).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(json!({"realm":REALM,"slot":slot,"ticket":game,"resume":resume,"expires_in":300}))
    }
    pub async fn consume(&self,token:&str,slot:Option<&str>)->std::result::Result<Option<Player>,sqlx::Error>{
        // Another process may have committed a registration or an import
        // since our last journal refresh. Preserve the one-time grant until
        // this process publishes the same mapping as the locked player row.
        let mut refreshed = false;
        let (mut tx,uid) = loop {
            let mut tx=self.pool.begin().await?;
            let identity:Option<(i64,i64,i64)>=sqlx::query_as("SELECT p.uid,coalesce(p.wire_id,p.uid),coalesce(p.public_label,p.uid)
                FROM of_native_players p JOIN of_native_tickets t USING(uid)
                WHERE t.digest=$1 AND t.kind='game' AND t.expires>now()
                AND ($2::text IS NULL OR slot=$2) AND of_native_admission(p.uid) IS NULL FOR UPDATE OF p")
                .bind(digest(token)).bind(slot).fetch_optional(&mut *tx).await?;
            let Some((uid,wire,label))=identity else{return Ok(None)};
            if crate::identities::published(uid as u32,wire as u32,label as u32) {break (tx,uid)}
            tx.rollback().await?;
            if refreshed {return Ok(None)}
            crate::identities::refresh(&self.pool).await?;
            refreshed = true;
        };
        let grant:Option<(bool,Option<i64>,bool)>=sqlx::query_as("DELETE FROM of_native_tickets WHERE digest=$1 AND uid=$2 AND kind='game' AND expires>now() RETURNING continued,economic_session,explorer")
            .bind(digest(token)).bind(uid).fetch_optional(&mut *tx).await?;
        let Some((continued,lineage,explorer))=grant else{return Ok(None)};
        // Reject only this new admission. Consuming a one-time grant must not
        // reserve a new epoch or change the current owner's reconnect lineage.
        if !crate::moderation::admission(uid as u32, crate::auth::VERIFY_REQ) {
            tx.commit().await?;
            return Ok(None);
        }
        let row=sqlx::query("UPDATE of_native_players SET reservation_epoch=greatest(epoch,reservation_epoch)+1,reserved_continued=$2,reserved_economic_session=coalesce($3,greatest(epoch,reservation_epoch)+1) WHERE uid=$1 RETURNING slot,name,registered_at,scene,channel,reservation_epoch,reserved_economic_session")
            .bind(uid).bind(continued).bind(lineage).fetch_one(&mut *tx).await?;
        let epoch:i64=row.get("reservation_epoch");
        sqlx::query("UPDATE of_native_tickets SET epoch=$2,economic_session=$3 WHERE uid=$1 AND kind='resume'")
            .bind(uid).bind(epoch).bind(row.get::<i64,_>("reserved_economic_session")).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Some(Player{uid:uid as u32,slot:row.get("slot"),name:row.get("name"),registered_at:row.get("registered_at"),timezone:28800,scene:row.get::<i32,_>("scene") as u32,channel:row.get::<i64,_>("channel") as u32,epoch,explorer}))
    }
}
pub(crate) mod secondary;
pub(crate) mod seats;
pub(crate) fn derive_legacy(pass:&[u8],salt:&[u8])->anyhow::Result<[u8;32]>{
    let mut output=[0u8;32];
    scrypt::scrypt(pass,salt,&scrypt::Params::new(15,8,1,32).expect("legacy scrypt parameters"),&mut output).map_err(|_|anyhow::anyhow!("incorrect scrypt verifier length"))?;
    Ok(output)
}
