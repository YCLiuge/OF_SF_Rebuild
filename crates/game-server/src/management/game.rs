use crate::{network::Peer, proto as pb, scene::Scene, wire::Packet};
use prost::{bytes::Bytes, Message};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::io;
use unicode_normalization::UnicodeNormalization;

pub async fn gm_command(db: &PgPool, scene: &Scene, peer: &Peer, p: &Packet) -> io::Result<bool> {
    let (command, source) = match p.msg_id {
        1013 => (
            pb::GmCodeReq::decode(p.body.clone())
                .map_err(io::Error::other)?
                .param,
            "native",
        ),
        1933 => {
            let chat = pb::SendChatMsgReq::decode(p.body.clone()).map_err(io::Error::other)?;
            if !chat
                .text
                .chars()
                .take(180)
                .nfkc()
                .collect::<String>()
                .trim_start()
                .to_lowercase()
                .starts_with("/gm")
            {
                return Ok(false);
            }
            if chat.expression != 0 || !(0..=2).contains(&chat.r#type) {
                peer.send(
                    1934,
                    p.packet_id,
                    pb::SendChatMsgRsp {
                        status: 3,
                        ..Default::default()
                    }
                    .encode_to_vec()
                    .into(),
                )?;
                return Ok(true);
            }
            (chat.text, "chat")
        }
        _ => return Ok(false),
    };
    let uid = i64::from(peer.player.uid);
    let normalized: String = if command.len() > 1024 || command.chars().any(char::is_control) {
        String::new()
    } else {
        command.nfkc().collect()
    };
    let mut words = normalized.trim().splitn(2, char::is_whitespace);
    let head = words.next().unwrap_or("");
    let cmd = if head.eq_ignore_ascii_case("/gm") || head.eq_ignore_ascii_case("gm") {
        words.next().unwrap_or("help").trim()
    } else {
        normalized.trim()
    };
    let mut words = cmd.splitn(2, char::is_whitespace);
    let verb = words.next().unwrap_or("").to_ascii_lowercase();
    let arg = words.next().unwrap_or("").trim();
    let mut notice = None;
    let mut pack = None;
    let mut mail = None;
    let mut beacon = None;
    let mut challenge = None;
    let mut rewards = Vec::new();
    let mail_target = if verb == "mail" {
        arg.split_once(' ')
            .and_then(|(label, _)| label.parse::<u32>().ok())
            .filter(|n| *n > 0 && *n < u32::MAX)
            .map(i64::from)
    } else {
        None
    };
    let mut tx = db.begin().await.map_err(io::Error::other)?;
    // Acquire player rows in stable UID order, then the grant. Administrative
    // revocations and reciprocal mail deliveries use a compatible lock order.
    let mut targets = vec![uid];
    let challenge_target=(verb=="challenge").then(||arg.parse::<u32>().ok().filter(|n|*n>0&&*n<u32::MAX)).flatten();
    if let Some(target) = mail_target.or(challenge_target.map(i64::from)).filter(|target| *target != uid) {
        let may_send: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM of_native_gm WHERE uid=$1)")
                .bind(uid)
                .fetch_one(&mut *tx)
                .await
                .map_err(io::Error::other)?;
        if may_send {
            targets.push(target);
        }
    }
    let owned:Vec<(i64,i64,i64)>=sqlx::query_as("SELECT uid,epoch,coalesce(economic_session,epoch) FROM of_native_players WHERE uid=ANY($1) ORDER BY uid FOR NO KEY UPDATE")
        .bind(targets).fetch_all(&mut *tx).await.map_err(io::Error::other)?;
    let Some((_, _, session)) = owned
        .iter()
        .find(|(id, epoch, _)| *id == uid && *epoch == peer.player.epoch)
    else {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "expired owner",
        ));
    };
    let allowed =
        sqlx::query_scalar::<_, i64>("SELECT uid FROM of_native_gm WHERE uid=$1 FOR SHARE")
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await
            .map_err(io::Error::other)?
            .is_some();
    let digest = Sha256::digest(normalized.trim().as_bytes()).to_vec();
    if allowed && p.packet_id != 0 {
        let prior:Option<Vec<u8>>=sqlx::query_scalar("SELECT response FROM of_native_gm_receipts WHERE uid=$1 AND session=$2 AND source=$3 AND packet=$4 AND command_hash=$5")
            .bind(uid).bind(session).bind(source).bind(i64::from(p.packet_id)).bind(&digest).fetch_optional(&mut *tx).await.map_err(io::Error::other)?;
        if let Some(prior) = prior {
            tx.commit().await.map_err(io::Error::other)?;
            peer.send(
                if p.msg_id == 1013 { 1014 } else { 1934 },
                p.packet_id,
                prior.into(),
            )?;
            return Ok(true);
        }
    }
    let (status, text, outcome) = if !allowed {
        (2, "没有本服 GM 权限".to_owned(), "denied")
    } else {
        match (verb.as_str(), arg) {
            ("help", "") => (
                1,
                "服管命令：help、whoami、online、announce 正文、mail UID 正文、give 代币ID 数量、moonspot place、moonspot move/remove 编号、challenge UID。"
                    .into(),
                "ok",
            ),
            ("whoami", "") => (1, format!("本服管理员 UID {uid}"), "ok"),
            ("moonspot",s)=>{
                beacon=super::moonspots::command(&mut tx,scene,peer,s).await.map_err(io::Error::other)?;
                if let Some(b)=&beacon{(1,format!("祈愿石信标 #{}",b.id),"ok")}else{(3,"祈愿石信标操作无效".into(),"rejected")}
            },
            ("challenge",_)=>{
                let online=challenge_target.and_then(|id|scene.online_peer(id)).filter(|v|owned.iter().any(|(id,epoch,_)|*id==i64::from(v.player.uid)&&*epoch==v.player.epoch));
                if let Some(target)=online{
                    let code=crate::dungeon::challenge::renew(&mut tx,&target).await.map_err(io::Error::other)?;
                    let text=format!("已向 UID {} 发送本服操作验证",target.player.uid);challenge=Some((target,code));(1,text,"ok")
                }else{(3,"目标角色不在线".into(),"rejected")}
            },
            ("online", "") => (
                1,
                format!("本服在线 {} 人", scene.active_peers().len()),
                "ok",
            ),
            ("give", s) => {
                let tokens: Vec<_> = s.split_ascii_whitespace().collect();
                let grant = if let [a, b] = tokens.as_slice() {
                    a.parse::<u32>().ok().zip(b.parse::<i64>().ok())
                } else {
                    None
                };
                if let Some((item, count)) =
                    grant.filter(|(i, n)| (101..=103).contains(i) && (1..=1000).contains(n))
                {
                    match crate::economy::gm_award(&mut tx, uid, item, count)
                        .await
                        .map_err(io::Error::other)?
                    {
                        Ok(change) => {
                            pack = Some(change);
                            rewards.push(pb::GmRewardInfo {
                                item_id: item,
                                num: count,
                                ..Default::default()
                            });
                            (1, format!("已向自己的角色发放 {item} × {count}"), "ok")
                        }
                        Err(_) => (3, "数量超过背包上限".into(), "rejected"),
                    }
                } else {
                    (
                        3,
                        "请输入代币 101、102 或 103 和数量 1 至 1000".into(),
                        "rejected",
                    )
                }
            }
            ("mail", s) => {
                let text = s.split_once(' ').map(|(_, body)| body.trim()).unwrap_or("");
                if let Some(target) = mail_target.filter(|target| {
                    owned.iter().any(|(uid, _, _)| uid == target)
                        && !text.is_empty()
                        && text.chars().count() <= 120
                        && !text.to_lowercase().starts_with("/gm")
                        && !text.contains(['<', '>'])
                }) {
                    let sent = crate::economy::gm_mail(&mut tx, target, text)
                        .await
                        .map_err(io::Error::other)?;
                    let id = sent.mail_id;
                    mail = Some((target, sent));
                    (1, format!("已向 UID {target} 投递邮件 #{id}"), "ok")
                } else {
                    (3, "收件人或邮件正文无效".into(), "rejected")
                }
            }
            ("announce", s)
                if !s.is_empty()
                    && s.chars().count() <= 120
                    && !s.chars().any(char::is_control)
                    && !s.contains(['<', '>'])
                    && !s.to_lowercase().starts_with("/gm") =>
            {
                notice = Some(Bytes::from(
                    pb::GmNotice {
                        status: 1,
                        notice: vec![s.to_string()],
                        ..Default::default()
                    }
                    .encode_to_vec(),
                ));
                (1, "已发送全服公告".into(), "ok")
            }
            _ => (3, "命令或参数无效，请用 /gm help".into(), "rejected"),
        }
    };
    let verb = match verb.as_str() {
        "help" | "whoami" | "online" | "announce" | "give" | "mail" | "moonspot" | "challenge" => verb.as_str(),
        _ => "invalid",
    };
    if allowed {
        sqlx::query("INSERT INTO of_native_management_audit(actor,operation,uid,outcome,detail) VALUES($1,$2,$3,$4,$5)")
            .bind(source).bind(format!("gm.{verb}")).bind(uid).bind(outcome).bind(if outcome=="ok"{arg}else{""}).execute(&mut *tx).await.map_err(io::Error::other)?;
    } else {
        sqlx::query("INSERT INTO of_native_gm_denials(uid,utc_day,source) VALUES($1,floor(extract(epoch FROM now())/86400)::bigint,$2)
            ON CONFLICT(uid,utc_day,source) DO UPDATE SET attempts=of_native_gm_denials.attempts+1").bind(uid).bind(source).execute(&mut *tx).await.map_err(io::Error::other)?;
    }
    let reply = if p.msg_id == 1013 {
        pb::GmCodeRsp {
            status,
            result: text,
            reward_infos: rewards,
            ..Default::default()
        }
        .encode_to_vec()
    } else {
        pb::SendChatMsgRsp { status, text }.encode_to_vec()
    };
    if status == 1 && p.packet_id != 0 {
        sqlx::query("INSERT INTO of_native_gm_receipts(uid,session,source,packet,command_hash,response) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(uid).bind(session).bind(source).bind(i64::from(p.packet_id)).bind(digest).bind(&reply).execute(&mut *tx).await.map_err(io::Error::other)?;
        sqlx::query("DELETE FROM of_native_gm_receipts WHERE uid=$1 AND session<>$2")
            .bind(uid)
            .bind(session)
            .execute(&mut *tx)
            .await
            .map_err(io::Error::other)?;
    }
    tx.commit().await.map_err(io::Error::other)?;
    if let Some(change)=beacon{change.publish(scene);}
    if let Some((target,code))=challenge{let _=crate::dungeon::challenge::publish(&target,code);}
    if let Some(body) = notice {
        for target in scene.active_peers() {
            let _ = target.send(1722, 0, body.clone());
        }
    }
    if let Some(changed) = pack {
        peer.send(1400, 0, changed.encode_to_vec().into())?
    }
    if let Some((id, mail)) = mail {
        if let Some(target) = scene.online_peer(id as u32) {
            let _ = target.send(
                1128,
                0,
                pb::ReceiveMailNotice {
                    status: 1,
                    mail: Some(mail),
                    ..Default::default()
                }
                .encode_to_vec()
                .into(),
            );
        }
    }
    peer.send(
        if p.msg_id == 1013 { 1014 } else { 1934 },
        p.packet_id,
        reply.into(),
    )?;
    Ok(true)
}
