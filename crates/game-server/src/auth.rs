use crate::proto::{PlayerLoginRsp, StatusCode, VerifyLoginTokenRsp};
use prost::{bytes::Bytes, Message};
use std::time::{SystemTime, UNIX_EPOCH};

pub const VERIFY_REQ: u32 = 1001;
pub const VERIFY_RSP: u32 = 1002;
pub const LOGIN_REQ: u32 = 1003;
pub const LOGIN_RSP: u32 = 1004;
pub const ARCHIVE_REQ: u32 = 1213;

#[derive(Debug, Clone)]
pub struct Player {
    pub uid: u32,
    pub epoch: i64,
    pub explorer: bool,
    pub slot: String,
    pub name: String,
    pub registered_at: i64,
    pub timezone: i32,
    pub scene: u32,
    pub channel: u32,
}

pub(crate) fn verified(player: Option<&Player>) -> Bytes {
    let reply = match player {
        Some(p) => VerifyLoginTokenRsp {
            status: StatusCode::Ok as i32,
            user_id: p.uid,
            sdk_uid: p.slot.clone(),
            is_server_open: true,
            ..Default::default()
        },
        None => VerifyLoginTokenRsp {
            status: StatusCode::Fail as i32,
            ..Default::default()
        },
    };
    reply.encode_to_vec().into()
}
pub(crate) fn verified_channel(p:&Player,channel:Option<(String,u32,i32)>)->Bytes{
    let Some((uid,account_type,os))=channel else{return verified(Some(p))};
    VerifyLoginTokenRsp{status:StatusCode::Ok as i32,user_id:p.uid,sdk_uid:if uid.is_empty(){p.slot.clone()}else{uid},account_type,os,is_server_open:true,..Default::default()}.encode_to_vec().into()
}

pub(crate) fn logged_in(player: &Player) -> Bytes {
    PlayerLoginRsp {
        status: StatusCode::Ok as i32,
        server_time_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64,
        region_name: "private".into(),
        register_time: player.registered_at.clamp(0, u32::MAX as i64) as u32,
        server_time_zone: player.timezone as u32,
        player_name: player.name.clone(),
        scene_id: player.scene,
        channel_id: player.channel,
        ..Default::default()
    }
    .encode_to_vec()
    .into()
}
