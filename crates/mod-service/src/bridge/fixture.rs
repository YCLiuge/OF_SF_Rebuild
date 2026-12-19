// Drive the real IPC dispatcher and binding watch registry over an in-memory pipe.
use super::*;
use crate::player_ws::RelayBinding;
use ipc::{client_frame::Body, reply::Result as Reply, server_frame::Body as Update};
use tokio::io::{duplex, DuplexStream};

pub(crate) struct Game {
    bridge: Bridge,
    pipe: DuplexStream,
}

impl Game {
    pub(crate) async fn new() -> Self {
        let (stream, pipe) = duplex(8192);
        let (calls, mut rx) = mpsc::channel(CALL_LIMIT);
        tokio::spawn(async move {
            let config = Config {
                pipe: String::new(),
                realm: "isolated".into(),
                module: "test".into(),
                game_sid: String::new(),
                game_image: None,
            };
            let _ = connection(stream, &config, &mut rx).await;
        });
        let mut game = Self {
            bridge: Bridge { calls },
            pipe,
        };
        let hello = game.read().await;
        assert!(matches!(hello.body, Some(Body::Hello(_))));
        game.reply(
            hello.request_id,
            Reply::Welcome(ipc::Welcome {
                major_version: 1,
                realm_id: "isolated".into(),
                module_id: "test".into(),
                allowed: vec![
                    ipc::Capability::RoleBind as i32,
                    ipc::Capability::ChatPublicSend as i32,
                ],
            }),
        )
        .await;
        game
    }

    async fn read(&mut self) -> ipc::ClientFrame {
        let size = self.pipe.read_u32().await.unwrap() as usize;
        let mut buf = vec![0; size];
        self.pipe.read_exact(&mut buf).await.unwrap();
        ipc::ClientFrame::decode(&buf[..]).unwrap()
    }

    async fn send(&mut self, body: Update) {
        let buf = ipc::ServerFrame { body: Some(body) }.encode_to_vec();
        self.pipe.write_u32(buf.len() as u32).await.unwrap();
        self.pipe.write_all(&buf).await.unwrap();
    }

    async fn reply(&mut self, request_id: u64, result: Reply) {
        self.send(Update::Reply(ipc::Reply {
            request_id,
            result: Some(result),
        }))
        .await;
    }

    pub(crate) async fn bind(&mut self, id: u64, channel: u32) -> RelayBinding {
        let bridge = self.bridge.clone();
        let (result, ()) = tokio::join!(bridge.bind(vec![0; 32]), async {
            let req = self.read().await;
            assert!(matches!(req.body, Some(Body::BindRole(_))));
            self.reply(
                req.request_id,
                Reply::RoleBinding(ipc::RoleBinding {
                    binding_id: id,
                    role_uid: u32::try_from(id + 100).unwrap(),
                    wire_uid: u32::try_from(id + 10000).unwrap(),
                    allowed: vec![ipc::Capability::ChatPublicSend as i32],
                    public_chat_send_scopes: vec![ipc::PublicChatSendScope {
                        stream: Some(ipc::PublicChatStream {
                            kind: 1,
                            channel_id: channel,
                        }),
                        access_generation: 1,
                    }],
                }),
            )
            .await;
        });
        let (Reply::RoleBinding(binding), updates) = result.unwrap() else {
            panic!("expected bound role")
        };
        RelayBinding::new(bridge, &binding, (channel, 1), updates)
    }

    pub(crate) async fn speech(&mut self, sender: u64, channel: u32) -> (u64, [u8; 32]) {
        let req = self.read().await;
        let Some(Body::CheckRelaySpeech(check)) = req.body else {
            panic!("expected relay authorization")
        };
        assert_eq!(check.binding_id, sender);
        assert_eq!((check.channel_id, check.access_generation), (channel, 1));
        (req.request_id, check.fingerprint.try_into().unwrap())
    }

    pub(crate) async fn allow_speech(&mut self, id: u64) {
        self.reply(id, Reply::RelaySpeechAllowed(ipc::RelaySpeechAllowed {}))
            .await;
    }

    pub(crate) async fn check(&mut self, sender: (u64, &str), target: (u64, &str)) -> u64 {
        let req = self.read().await;
        let Some(Body::CheckPrivateEmoji(check)) = req.body else {
            panic!("expected private authorization")
        };
        assert_eq!(
            (check.sender_binding_id, check.sender_nick.as_str()),
            sender
        );
        assert_eq!(
            (check.target_binding_id, check.target_nick.as_str()),
            target
        );
        req.request_id
    }

    pub(crate) async fn authorize(&mut self, id: u64, permit: bool) {
        self.reply(
            id,
            if permit {
                Reply::PrivateEmojiAllowed(ipc::PrivateEmojiAllowed {
                    sender_checked: true,
                })
            } else {
                Reply::Failure(ipc::Failure::default())
            },
        )
        .await;
    }

    pub(crate) async fn legacy_approval(&mut self, id: u64) {
        self.reply(
            id,
            Reply::PrivateEmojiAllowed(ipc::PrivateEmojiAllowed::default()),
        )
        .await;
    }

    pub(crate) async fn revoke(&mut self, id: u64) {
        self.send(Update::BindingScopeUpdate(ipc::BindingScopeUpdate {
            binding_id: id,
            public_chat_send_scopes: Vec::new(),
            ended: Some(ipc::Failure::default()),
        }))
        .await;
    }

    pub(crate) async fn change_scope(&mut self, id: u64, channel: u32) {
        self.send(Update::BindingScopeUpdate(ipc::BindingScopeUpdate {
            binding_id: id,
            public_chat_send_scopes: vec![ipc::PublicChatSendScope {
                stream: Some(ipc::PublicChatStream {
                    kind: 1,
                    channel_id: channel,
                }),
                access_generation: 2,
            }],
            ended: None,
        }))
        .await;
    }
}

#[test]
fn queued_relay_calls_cannot_cross_pipe_generations() {
    let (sender, from) = watch::channel(None);
    let (target, to) = watch::channel(None);
    let public = BindingUse::RelaySpeech((1, from.clone()));
    let pending = BindingUse::PrivateEmoji([(1, from), (2, to)]);
    let mut live = HashMap::from([(1, sender), (2, target)]);
    assert!(pending.current(&live));
    assert!(public.current(&live));
    // The new pipe happens to allocate the same two IDs. Keep old publishers
    // alive to ensure this test checks channel identity, not just liveness.
    let (replacement, _watch) = watch::channel(None);
    let old = live.insert(1, replacement).unwrap();
    assert!(!pending.current(&live));
    assert!(!public.current(&live));
    live.insert(1, old);
    let (replacement, _watch) = watch::channel(None);
    let _old = live.insert(2, replacement);
    assert!(!pending.current(&live));
    assert!(public.current(&live));
}
