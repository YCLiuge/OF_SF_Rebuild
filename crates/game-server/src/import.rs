//! Import the offline projector's stream into an empty realm. A missing footer
//! (including a failed projector) rolls back every account in the operation.
use crate::{economy,proto};
use anyhow::{bail,ensure,Context,Result};
use base64::{engine::general_purpose::STANDARD,Engine};
use prost::Message;
use serde_json::Value;
use sqlx::{Connection, PgConnection, PgPool};
use std::io::{self,BufRead};
mod wish_refs;

fn s<'a>(v:&'a Value,k:&str)->Result<&'a str>{v[k].as_str().with_context(||format!("missing snapshot field {k}"))}
fn n(v:&Value,k:&str)->Result<i64>{v[k].as_i64().with_context(||format!("missing number {k}"))}
fn blob(v:&Value,k:&str)->Result<Vec<u8>>{STANDARD.decode(s(v,k)?).context("invalid snapshot bytes")}
async fn table_exists(connection: &mut PgConnection, name: &str) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL").bind(name).fetch_one(connection).await?)
}

pub async fn ensure_ready(pool: &PgPool) -> Result<()> {
    ensure!(!table_exists(&mut *pool.acquire().await?, "public.of_native_pending_import").await?,
        "unfinished offline import: retry the same backup before starting this realm");
    Ok(())
}

// Caller holds this database's service lease. Only an untouched database, a retry
// of this specific interrupted import, or a replay with its original receipt may get this far.
async fn target(lease: &mut PgConnection, source:&str) -> Result<bool> {
    if table_exists(lease,"public.of_native_imports").await? {
        let done: bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM public.of_native_imports WHERE source=$1)")
            .bind(source).fetch_one(&mut *lease).await?;
        if done {return Ok(true)}
    }
    if table_exists(lease,"public.of_native_pending_import").await? {
        let same: bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM public.of_native_pending_import WHERE source=$1)")
            .bind(source).fetch_one(&mut *lease).await?;
        ensure!(same,"unfinished import belongs to a different backup");
        return Ok(false)
    }
    let empty: bool=sqlx::query_scalar(include_str!("empty_database.sql")).fetch_one(&mut *lease).await?;
    ensure!(empty,"import requires an empty native realm: create a new database");
    let mut tx=lease.begin().await?;
    sqlx::query("CREATE TABLE public.of_native_pending_import(source text PRIMARY KEY)").execute(&mut *tx).await?;
    sqlx::query("INSERT INTO public.of_native_pending_import VALUES ($1)").bind(source).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(false)
}

/// A backup can contain hundreds of MiB of private data. Identify a failing
/// record without printing the role's UID, name, credential or payload.
pub(crate) struct SnapshotReader<'a> {
    lines: io::Lines<io::StdinLock<'a>>,
    number: usize,
    role: usize,
    section: &'static str,
}
impl SnapshotReader<'_> {
    pub(crate) fn stdin() -> Self {
        Self { lines: io::stdin().lock().lines(), number: 0, role: 0, section: "header" }
    }
    pub(crate) fn position(&self) -> String {
        format!("native import record {} ({}; {} player records read)",self.number,self.section,self.role)
    }
    fn next(&mut self)->Result<Value>{
        self.number+=1;
        self.section="input";
        let line=self.lines.next().context("incomplete snapshot stream")??;
        let item:Value=serde_json::from_str(&line)?;
        self.section=if self.number==1 {"header"} else if item.get("managed_entry").is_some() {"operations"} else if item.get("end").is_some() {"footer"} else {
            self.role+=1;
            "player"
        };
        Ok(item)
    }
}

pub(crate) async fn read(lease:&mut PgConnection,options:sqlx::postgres::PgConnectOptions,connections:u32,resources:&std::path::Path,reader:&mut SnapshotReader<'_>)->Result<()>{
    let header=reader.next()?;
    ensure!(header["format"]=="ofsf.native.import/1","unknown snapshot format");
    let source=s(&header,"source")?;
    ensure!(source.len()==64 && source.bytes().all(|c|c.is_ascii_hexdigit()),"invalid source fingerprint");
    let replay = target(lease, source).await?;
    // Hold the catalog and its services during row projection. A receipt replay
    // skips startup housekeeping and never re-applies player data.
    let _runtime=if !replay {
        let generation=crate::realm_lease::Generation::start(lease,true).await?;
        let bootstrap=generation.pool(connections,std::time::Duration::from_secs(10))
            .connect_with(options.application_name("ofsf-import-bootstrap")).await?;
        let runtime=Box::pin(crate::runtime::Runtime::open(bootstrap.clone(),resources)).await?;
        bootstrap.close().await;
        crate::realm_lease::resume_exclusive(lease).await?;
        Some(runtime)
    }else{None};
    // Losing the session that owns the realm lease must also roll back its import.
    let mut tx=lease.begin().await?;
    if replay {sqlx::raw_sql(crate::accounts::import::fishing_recovery::SCHEMA).execute(&mut *tx).await?;}
    let done:Option<i64>=sqlx::query_scalar("SELECT roles FROM of_native_imports WHERE source=$1").bind(source).fetch_optional(&mut *tx).await?;
    let mut wish_refs=wish_refs::Restore::prepare(&mut tx,source).await?;
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM of_native_players").fetch_one(&mut *tx).await?;
    ensure!(done.is_some()||count==0,"import requires an empty native realm");
    let mut total=0i64;
    if done.is_none(){
        crate::accounts::sdk::restore_salt(&mut tx,&header["sdk_salt"]).await?;
        economy::import_recruit_policy(&mut tx,header["recruit_policy"].as_str(),header["permanent"].as_bool().unwrap_or(false)).await?;
        economy::import_offer_policy(&mut tx,&header).await?;
    }
    // A receipt from an earlier release may predate the original identity-name and played fields.
    let recover_profile_selection = if replay {
        sqlx::query(crate::management::profile_issue::UPGRADE).execute(&mut *tx).await?;
        sqlx::query_scalar::<_,bool>("SELECT EXISTS (SELECT FROM of_native_players WHERE source_local_uid IS NOT NULL AND legacy_identity_name_key IS NULL)")
            .fetch_one(&mut *tx).await?
    } else { false };
    let mut highest=1_000_000i64;
    let next_uid=loop{
        let mut row=reader.next()?;
        if let Some(kind)=row["managed_entry"].as_str(){
            if done.is_none(){crate::management::import::entry(&mut tx,kind,&row["data"]).await?;}
            continue;
        }
        if row["end"].is_i64(){
            ensure!(row["end"]==total && row["source"]==source,"incomplete role count");
            if done.is_none(){
                crate::multiplayer::import::load(&mut tx,&row["teams"]).await?;
                for hold in row["held_ids"].as_array().into_iter().flatten(){
                    sqlx::query("INSERT INTO of_native_import_uid_holds(label,uid) VALUES($1,$2)")
                        .bind(hold[0].as_i64().context("held public UID")?).bind(hold[1].as_i64().context("held UID owner")?).execute(&mut *tx).await?;
                }
                for hold in row["held_names"].as_array().into_iter().flatten(){
                    let inserted=sqlx::query("INSERT INTO of_native_import_name_holds(name_key,uid) SELECT $1,uid FROM of_native_players WHERE slot=$2")
                        .bind(hold[0].as_str().context("held name")?).bind(hold[1].as_str().context("held name owner")?).execute(&mut *tx).await?;
                    ensure!(inserted.rows_affected()==1,"held name missing its owner");
                }
            }
            break row["next_uid"].as_i64();
        }
        total+=1;
        if let Some(ref mut refs)=wish_refs {
            let uid=n(&row,"uid")?;
            let local=row["source_local_uid"].as_i64().unwrap_or(uid);
            refs.stage(&mut tx,local,uid,&mut row["economy"]).await?;
        }
        if done.is_some(){
            crate::accounts::import::fishing_recovery::restore(&mut tx,n(&row,"uid")?,&row["personal_import"]).await?;
            // Earlier projectors used the registration timestamp as a placeholder.
            // Restore the original login only while a migrated role has not yet
            // admitted a Rust session. Replaying a backup must preserve live progress.
            if let Some(original)=row["source_last_login"].as_i64(){
                sqlx::query("UPDATE of_native_players SET last_join=$3 WHERE uid=$1 AND slot=$2 AND epoch=0
                    AND source_local_uid IS NOT NULL AND last_join=registered_at AND last_join<>$3")
                    .bind(n(&row,"uid")?).bind(s(&row,"slot")?).bind(original).execute(&mut *tx).await?;
            }
            if let (true,Some(played),Some(name))=(recover_profile_selection,row["source_played"].as_bool(),row["identity_name_key"].as_str()){
                sqlx::query("UPDATE of_native_players SET profile_played=coalesce(profile_played,$3),legacy_identity_name_key=coalesce(legacy_identity_name_key,$4) WHERE uid=$1 AND slot=$2 AND (profile_played IS NULL OR legacy_identity_name_key IS NULL)")
                    .bind(n(&row,"uid")?).bind(s(&row,"slot")?).bind(played).bind(name).execute(&mut *tx).await?;
            }
            continue;
        }
        let uid=n(&row,"uid")?;
        let main=blob(&row,"main")?;
        let main_data=proto::PlayerMainDataRsp::decode(main.as_slice())?;
        ensure!(uid>0 && uid<i64::from(u32::MAX) && i64::from(main_data.player_id)==uid && (1..u32::MAX).contains(&main_data.player_label),"invalid archived role identity");
        let salt=blob(&row,"salt")?;let verifier=blob(&row,"verifier")?;
        let local_only=row["local_only"].as_bool().unwrap_or(false);
        ensure!(if local_only{salt.is_empty() && verifier.is_empty() && s(&row,"username")?==format!("~{}",s(&row,"slot")?)}else{salt.len()==16 && verifier.len()==32},"invalid account login data");
        highest=highest.max(uid);
        let registered=n(&row,"registered_at")?;
        let last_join=row["source_last_login"].as_i64().unwrap_or_else(||{
            if row["source_played"].as_bool()==Some(false){0}else{registered}
        });
        sqlx::query("INSERT INTO of_native_players(uid,slot,username,name,name_key,salt,verifier,birthday,registered_at,scene,channel,position,rotation,level,exp,head,sign,main_snapshot,last_join)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)")
            .bind(uid).bind(s(&row,"slot")?).bind(s(&row,"username")?).bind(&main_data.player_name).bind(s(&row,"name_key")?)
            .bind(salt).bind(verifier).bind(&main_data.birthday).bind(registered).bind(main_data.scene_id as i32)
            .bind(i64::from(main_data.channel_id)).bind(blob(&row,"position")?).bind(blob(&row,"rotation")?).bind(main_data.level as i32)
            .bind(i64::from(main_data.exp)).bind(i64::from(main_data.head)).bind(&main_data.sign).bind(&main).bind(last_join).execute(&mut *tx).await?;
        sqlx::query("UPDATE of_native_players SET public_label=nullif($2,uid),source_local_uid=$3,profile_played=$4,legacy_identity_name_key=$5 WHERE uid=$1")
            .bind(uid).bind(i64::from(main_data.player_label)).bind(row["source_local_uid"].as_i64())
            .bind(row["source_played"].as_bool()).bind(row["identity_name_key"].as_str()).execute(&mut *tx).await?;
        economy::seed_role(&mut tx,uid,&row["economy"]).await?;
        economy::permanent::import_field(&mut tx,uid,&row["field_history"]).await?;
        let dye=main_data.un_save_outfit_dye_scheme.as_ref().filter(|d|d.outfit_id!=0).map(Message::encode_to_vec);
        sqlx::query("UPDATE of_native_players SET dye_misses=$2,dye_pending=$3 WHERE uid=$1").bind(uid).bind(i32::try_from(main_data.total_guarantee_dye_num)?).bind(dye).execute(&mut *tx).await?;
        crate::management::import::role(&mut tx,uid,&row["managed"]).await?;
        if let Some(keys)=row["profile_key_hashes"].as_array(){
            let mut hashes=Vec::new();
            for k in keys{let v=STANDARD.decode(k.as_str().context("profile key encoding")?)?;ensure!(v.len()==32,"invalid profile key digest");hashes.push(v);}
            ensure!(!hashes.is_empty(),"missing profile proof");
            sqlx::query("INSERT INTO of_native_legacy_profiles VALUES($1,$2,$2,$3)").bind(uid).bind(local_only).bind(hashes).execute(&mut *tx).await?;
        }else{ensure!(!local_only,"missing local profile proof");}
        for saved in row["economy"]["prayer_daily"].as_array().into_iter().flatten(){
            let ids:Vec<i64>=saved[1].as_array().into_iter().flatten().filter_map(|v|v.as_i64()).take(4).collect();
            sqlx::query("INSERT INTO of_native_prayer(uid,day,selected) VALUES($1,$2,$3)")
                .bind(uid).bind(saved[0].as_str().context("prayer date")?).bind(ids).execute(&mut *tx).await?;
        }
        for raw in row["economy"]["prayer_quests"].as_array().into_iter().flatten(){
            let bytes=STANDARD.decode(raw.as_str().context("prayer quest")?)?;
            let quest=proto::Quest::decode(bytes.as_slice())?;
            sqlx::query("INSERT INTO of_native_prayer_quests VALUES($1,$2,$3)").bind(uid).bind(i64::from(quest.quest_id)).bind(bytes).execute(&mut *tx).await?;
        }
        for entry in row["economy"]["recovery"].as_array().into_iter().flatten() {
            sqlx::query("INSERT INTO of_native_recovery(uid,kind,key,value) VALUES($1,$2,$3,$4)")
                .bind(uid).bind(entry[0].as_str().context("recovery group")?).bind(entry[1].as_str().context("recovery key")?)
                .bind(entry[2].as_str().context("recovery value")?).execute(&mut *tx).await?;
        }
        for c in row["economy"]["goal_claims"].as_array().into_iter().flatten(){
            sqlx::query("INSERT INTO of_native_goal_claims(uid,system,key) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
                .bind(uid).bind(c[0].as_str().context("goal claim kind")?).bind(c[1].as_i64().context("goal claim id")?).execute(&mut *tx).await?;
        }
        for m in row["economy"]["map_points"].as_array().into_iter().flatten(){
            sqlx::query("INSERT INTO of_native_map_progress VALUES($1,$2,$3)").bind(uid)
                .bind(m[0].as_i64().context("scene id")?).bind(m[1].as_i64().context("scene points")?).execute(&mut *tx).await?;
        }
        for d in row["economy"]["achievement_dates"].as_array().into_iter().flatten(){
            let id=d[1].as_i64().context("achievement ID")?;let stamp=d[2].as_i64().context("achievement date")?;
            let finished=match d[0].as_str(){Some("achieve_finish")=>true,Some("achieve_first_observed")=>false,_=>bail!("unknown achievement date kind")};
            sqlx::query("INSERT INTO of_native_achievement_dates(uid,achievement,finished,observed) VALUES($1,$2,$3,$4)
                ON CONFLICT(uid,achievement) DO UPDATE SET finished=coalesce(EXCLUDED.finished,of_native_achievement_dates.finished),
                observed=coalesce(EXCLUDED.observed,of_native_achievement_dates.observed)")
                .bind(uid).bind(id).bind(finished.then_some(stamp)).bind((!finished).then_some(stamp)).execute(&mut *tx).await?;
        }
        if row["brief"].is_string(){
            let brief=blob(&row,"brief")?;
            ensure!(proto::PlayerBriefInfo::decode(brief.as_slice())?.player_id==main_data.player_id,"social identity mismatch");
            sqlx::query("UPDATE of_native_players SET brief=$2,sex=$3,hide_value=$4,hide_birthday=$5 WHERE uid=$1")
                .bind(uid).bind(brief).bind(main_data.sex).bind(main_data.hide_value as i32).bind(main_data.is_hide_birthday)
                .execute(&mut *tx).await?;
        }
        if let Some(friends)=row["friends"].as_array(){
            for friend in friends{
                sqlx::query("INSERT INTO of_native_friends(owner,other_uid,status,alias,tag,intimacy,background) VALUES ($1,$2,$3,$4,$5,$6,$7)")
                    .bind(uid).bind(friend[0].as_i64().context("missing friend UID")?).bind(i32::try_from(friend[1].as_i64().context("invalid relationship")?)?)
                    .bind(friend[2].as_str().unwrap_or_default()).bind(friend[3].as_i64().unwrap_or_default())
                    .bind(friend[4].as_i64().unwrap_or_default()).bind(friend[5].as_i64().unwrap_or_default()).execute(&mut *tx).await?;
            }
        }
        if let Some(g)=row["friend_gifts"].as_array(){
            sqlx::query("INSERT INTO of_native_friend_gifts VALUES ($1,$2::text::date,$3)")
                .bind(uid).bind(g.first().and_then(Value::as_str).context("invalid gift day")?)
                .bind(i32::try_from(g.get(1).and_then(Value::as_i64).context("invalid daily gift count")?)?).execute(&mut *tx).await?;
        }
        crate::story::import(&mut tx,uid,&row["intro"]).await?;
        if let Some(ids)=row["wardrobe_starter"].as_array(){
            let ids=ids.iter().map(|v|v.as_i64().context("invalid wardrobe starter")).collect::<Result<Vec<_>>>()?;
            sqlx::query("INSERT INTO of_native_wardrobe_starter SELECT $1,unnest($2::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(ids).execute(&mut *tx).await?;
        }
        for v in row["dungeons"].as_array().into_iter().flatten(){let raw=STANDARD.decode(v.as_str().context("dungeon data")?)?;let d=proto::DungeonData::decode(raw.as_slice())?;
            sqlx::query("INSERT INTO of_native_dungeons VALUES($1,$2,$3)").bind(uid).bind(i64::from(d.dungeon_id)).bind(raw).execute(&mut *tx).await?;
        }
        for v in row["dungeon_facts"].as_array().into_iter().flatten(){sqlx::query("INSERT INTO of_native_dungeon_facts VALUES($1,$2,$3,$4,$5)").bind(uid).bind(v[0].as_i64().context("dungeon")?).bind(v[1].as_str().context("fact")?).bind(v[2].as_i64().context("point")?).bind(v[3].as_i64().context("template")?).execute(&mut *tx).await?;}
        crate::housing::import(&mut tx,uid,&row["home"]).await?;
        crate::dungeon::import::exploration(&mut tx,uid,main_data.pet_instance_id,&row["exploration"]).await?;
        if let Some(panels)=row.get("panels"){
            if panels.get("AbilityBadgeList").is_some(){
                let projection=proto::AbilityBadgeListRsp::decode(blob(panels,"AbilityBadgeList")?.as_slice())?;
                crate::story::badges::import(&mut tx,uid,projection).await?;
            }
            let ability=blob(panels,"PlayerAbilityList")?;
            let gallery=blob(panels,"PosterIllustrationList")?;
            let tier=blob(panels,"WorldLevelAchieveList")?;
            let wish=blob(panels,"WishListByFriendId")?;
            let week=proto::WishListByFriendIdRsp::decode(wish.as_slice())?;
            let highest=proto::WorldLevelAchieveListRsp::decode(tier.as_slice())?.unlock_world_levels.into_iter().max().unwrap_or(0).max(main_data.world_level);
            ensure!(i64::from(week.player_id)==uid && week.status==1 && proto::PlayerAbilityListRsp::decode(ability.as_slice())?.status==1
                && proto::PosterIllustrationListRsp::decode(gallery.as_slice())?.status==1 && proto::WorldLevelAchieveListRsp::decode(tier.as_slice())?.status==1,"invalid role panel snapshot");
            sqlx::query("INSERT INTO of_native_panel_state(uid,abilities,gallery,tiers,wishes,wish_week,week_sent) VALUES($1,$2,$3,$4,$5,$6,$7)")
                .bind(uid).bind(ability).bind(gallery).bind(tier).bind(wish).bind(panels["wish_week"].as_str().unwrap_or("")).bind(i64::from(week.week_send_count)).execute(&mut *tx).await?;
            crate::economy::wishes::panel(&mut tx,uid,&week,panels["wish_week"].as_str().unwrap_or("")).await?;
            sqlx::query("UPDATE of_native_players SET world_selected=$2,world_highest=$3 WHERE uid=$1").bind(uid).bind(i32::try_from(main_data.world_level)?).bind(i32::try_from(highest)?).execute(&mut *tx).await?;
        }
        if row["login_notices"].is_string(){
            let notices=blob(&row,"login_notices")?;
            crate::profile::validate_notices(&notices)?;
            sqlx::query("UPDATE of_native_players SET login_notices=$2 WHERE uid=$1").bind(uid).bind(notices).execute(&mut *tx).await?;
        }
        let prefs=row["preferences"].as_object().context("missing preferences")?;
        let mut keys=Vec::new();let mut vals=Vec::new();
        for (k,v) in prefs{
            keys.push(k.as_bytes());vals.push(v.as_str().context("invalid preference")?.as_bytes());
        }
        sqlx::query("INSERT INTO of_native_archive SELECT $1,k,v FROM unnest($2::bytea[],$3::bytea[]) p(k,v)")
            .bind(uid).bind(keys).bind(vals).execute(&mut *tx).await?;
        if let Some(guides)=row["derived_guides"].as_object(){
            for (key,value) in guides{
                sqlx::query("INSERT INTO of_native_import_guides VALUES ($1,$2,$3)")
                    .bind(uid).bind(key.as_bytes()).bind(value.as_str().context("invalid imported guide")?.as_bytes())
                    .execute(&mut *tx).await?;
            }
        }
        crate::accounts::sdk::restore_binding(&mut tx,uid,&row["sdk_subject"]).await?;
        if !row["personal_import"].is_null(){
            crate::accounts::import::restore_cold(&mut tx,uid,&row["personal_import"]).await?;
            crate::accounts::import::fishing_recovery::restore(&mut tx,uid,&row["personal_import"]).await?;
        }
    };
    if reader.lines.next().is_some(){bail!("unexpected rows after snapshot footer")}
    if let Some(already)=done { ensure!(already==total,"source role count changed"); }
    if let Some(refs)=wish_refs {refs.finish(&mut tx,replay).await?;}
    crate::gateway_key::restore(&mut tx, &header["gateway_key"]).await?;
    crate::scene::federation::restore_epochs(&mut tx,&header["world_boot"]).await?;
    crate::http::discovery::restore(&mut tx, &header["public_realm_id"]).await?;
    crate::catalog::restore(&mut tx, &header["public_mod_catalog"]).await?;
    if done.is_some(){
        sqlx::query("UPDATE of_native_imports SET wish_refs_mapped=true WHERE source=$1 AND NOT wish_refs_mapped").bind(source).execute(&mut *tx).await?;
        tx.commit().await?;println!("Already imported {total} roles");return Ok(())
    }
    let next_uid=next_uid.unwrap_or(highest+1);
    ensure!((1..i64::from(u32::MAX)).contains(&next_uid),"UID range exhausted");
    crate::management::import::finish(&mut tx).await?;
    sqlx::raw_sql(&format!("ALTER TABLE of_native_players ALTER COLUMN uid RESTART WITH {next_uid}")).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO of_native_imports(source,roles,wish_refs_mapped) VALUES($1,$2,true)").bind(source).bind(total).execute(&mut *tx).await?;
    sqlx::query("DROP TABLE public.of_native_pending_import").execute(&mut *tx).await?;
    tx.commit().await?;
    println!("Imported {total} native roles");Ok(())
}
