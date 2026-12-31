//! Deliberately small field set for RemoteLink v2. Unknown game fields are discarded.
//! Nothing received here is forwarded as a serialized client or server message.

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Hello {
    #[prost(uint32, tag = "1")]
    pub kind: u32,
    #[prost(uint32, tag = "2")]
    pub conv: u32,
    #[prost(string, tag = "3")]
    pub server_name: String,
    #[prost(bool, tag = "4")]
    pub is_public: bool,
    #[prost(uint32, tag = "5")]
    pub protocol_version: u32,
    #[prost(string, tag = "6")]
    pub instance_id: String,
    #[prost(string, tag = "7")]
    pub challenge: String,
    #[prost(string, tag = "8")]
    pub challenge_for: String,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Packet {
    #[prost(uint32, tag = "1")]
    pub conv: u32,
    #[prost(bytes, tag = "2")]
    pub kcp_data: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct ServerAddr {
    #[prost(string, tag = "1")]
    pub host: String,
    #[prost(uint32, tag = "2")]
    pub port: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Link {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub origin: String,
    #[prost(uint32, tag = "3")]
    pub kind: u32,
    #[prost(bytes, repeated, tag = "4")]
    pub addrs: Vec<Vec<u8>>,
    #[prost(message, optional, tag = "5")]
    pub player_info: Option<Info>,
    #[prost(uint32, repeated, tag = "6")]
    pub datas: Vec<u32>,
    #[prost(uint32, tag = "7")]
    pub msg_id: u32,
    #[prost(bytes, tag = "8")]
    pub payload: Vec<u8>,
    #[prost(string, repeated, tag = "9")]
    pub relay_to: Vec<String>,
    #[prost(string, repeated, tag = "10")]
    pub peer_names: Vec<String>,
    #[prost(uint64, repeated, tag = "11")]
    pub subs: Vec<u64>,
    #[prost(bool, tag = "12")]
    pub has_state: bool,
    #[prost(string, tag = "13")]
    pub channel_owner_server: String,
    #[prost(uint32, tag = "14")]
    pub channel_owner_id: u32,
    #[prost(uint64, tag = "15")]
    pub state_version: u64,
    #[prost(string, repeated, tag = "16")]
    pub player_servers: Vec<String>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Info {
    #[prost(uint32, tag = "1")]
    pub player_id: u32,
    #[prost(string, tag = "2")]
    pub player_name: String,
    #[prost(uint32, tag = "3")]
    pub scene_id: u32,
    #[prost(uint32, tag = "4")]
    pub channel_id: u32,
    #[prost(uint32, tag = "5")]
    pub chat_channel_id: u32,
    #[prost(uint32, tag = "6")]
    pub avatar_id: u32,
    #[prost(uint32, tag = "7")]
    pub badge_id: u32,
    #[prost(bytes, tag = "8")]
    pub scene_player: Vec<u8>,
    #[prost(string, tag = "9")]
    pub channel_owner_server: String,
    #[prost(uint32, tag = "10")]
    pub channel_owner_id: u32,
    #[prost(uint32, tag = "11")]
    pub dungeon_id: u32,
    #[prost(bool, tag = "12")]
    pub offline: bool,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Vector {
    #[prost(int32, tag = "1")]
    pub x: i32,
    #[prost(int32, tag = "2")]
    pub y: i32,
    #[prost(int32, tag = "3")]
    pub z: i32,
    #[prost(uint32, tag = "4")]
    pub decimal_places: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct ScenePlayer {
    #[prost(uint32, tag = "1")]
    pub player_id: u32,
    #[prost(string, tag = "2")]
    pub player_name: String,
    #[prost(message, optional, tag = "3")]
    pub team: Option<Team>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Team {
    #[prost(message, optional, tag = "1")]
    pub char1: Option<Hero>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Preset {
    #[prost(uint32, tag = "1")]
    pub hat: u32,
    #[prost(uint32, tag = "2")]
    pub hair: u32,
    #[prost(uint32, tag = "3")]
    pub clothes: u32,
}
#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Hero {
    #[prost(message, optional, tag = "2")]
    pub preset: Option<Preset>,
    #[prost(uint32, tag = "1")]
    pub char_id: u32,
    #[prost(message, optional, tag = "5")]
    pub pos: Option<Vector>,
    #[prost(message, optional, tag = "6")]
    pub rot: Option<Vector>,
    #[prost(uint32, tag = "7")]
    pub weapon_id: u32,
    #[prost(uint32, tag = "9")]
    pub char_lv: u32,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Movement {
    #[prost(int32, tag = "1")]
    pub status: i32,
    #[prost(message, repeated, tag = "2")]
    pub data: Vec<Sync>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Sync {
    #[prost(uint32, tag = "1")]
    pub player_id: u32,
    #[prost(message, repeated, tag = "2")]
    pub data: Vec<Record>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Record {
    #[prost(message, repeated, tag = "1")]
    pub characters: Vec<Character>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Character {
    #[prost(uint32, tag = "1")]
    pub char_id: u32,
    #[prost(message, repeated, tag = "2")]
    pub properties: Vec<Property>,
    #[prost(message, optional, tag = "3")]
    pub pos: Option<Vector>,
    #[prost(message, optional, tag = "4")]
    pub rot: Option<Vector>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Property {
    #[prost(message, optional, tag = "5")]
    pub pos: Option<Vector>,
    #[prost(message, optional, tag = "6")]
    pub rot: Option<Vector>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct Chat {
    #[prost(int32, tag = "1")]
    pub status: i32,
    #[prost(int32, tag = "2")]
    pub kind: i32,
    #[prost(message, optional, tag = "3")]
    pub msg: Option<MessageBody>,
}

#[derive(Clone, PartialEq, prost::Message)]
pub(super) struct MessageBody {
    #[prost(uint32, tag = "1")]
    pub player_id: u32,
    #[prost(uint32, tag = "2")]
    pub head: u32,
    #[prost(uint32, tag = "3")]
    pub badge: u32,
    #[prost(string, tag = "4")]
    pub name: String,
    #[prost(string, tag = "5")]
    pub text: String,
    #[prost(uint32, tag = "6")]
    pub expression: u32,
    #[prost(int64, tag = "7")]
    pub send_time: i64,
}
