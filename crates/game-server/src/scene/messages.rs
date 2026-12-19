//! Native OF 1.1.12 scene fields. Nested recorder payloads use Bytes to retain unknown Mod fields.
use prost::{bytes::Bytes, Message};

#[derive(Clone, PartialEq, Message)]
pub(super) struct RecordReq {
    #[prost(bytes = "bytes", tag = "1")]
    pub data: Bytes,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct Record {
    #[prost(bytes = "bytes", repeated, tag = "1")]
    pub actors: Vec<Bytes>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct ActorRecord {
    #[prost(uint32, tag = "1")]
    pub char_id: u32,
    #[prost(bytes = "bytes", repeated, tag = "2")]
    pub frames: Vec<Bytes>,
    #[prost(bytes = "bytes", optional, tag = "3")]
    pub pos: Option<Bytes>,
    #[prost(bytes = "bytes", optional, tag = "4")]
    pub rot: Option<Bytes>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct MotionFrame {
    #[prost(int32, tag = "1")]
    pub kind: i32,
    #[prost(int32, tag = "2")]
    pub frame_stamp: i32,
    #[prost(int32, tag = "14")]
    pub command_type: i32,
    #[prost(bool, tag = "3")]
    pub stationary: bool,
    #[prost(bytes = "bytes", optional, tag = "5")]
    pub pos: Option<Bytes>,
    #[prost(bytes = "bytes", optional, tag = "6")]
    pub rot: Option<Bytes>,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct MovementActor {
    #[prost(uint32, tag = "1")]
    pub player_id: u32,
    #[prost(bytes = "bytes", tag = "2")]
    pub data: Bytes,
}

#[derive(Clone, PartialEq, Message)]
pub(super) struct MovementNotice {
    #[prost(uint32, tag = "1")]
    pub status: u32,
    #[prost(message, optional, tag = "2")]
    pub data: Option<MovementActor>,
}
