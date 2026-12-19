"""Exercise the original retail wire against the test-only synthetic issuer."""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import socket
import sys

legacy = Path(sys.argv[1])
sys.path[:0] = [str(legacy / path) for path in ("app", "app/upstream", "tests", "vendor/common", "vendor/win64")]
from test_online_identity import attempt
from local_game_service import MsgId, pb
from local_game_wire import encode, receive
from test_game_realm import join


def accepted_player(port, uid, expected_scene, *, reconnect=False):
    with socket.create_connection(("127.0.0.1",port),timeout=8) as stream:
        proof=pb.VerifyLoginTokenReq(sdk_uid=uid,login_token="synthetic-"+uid,account_type=1)
        stream.sendall(encode(MsgId.VerifyLoginTokenReq,proof.SerializeToString(),1))
        head,body=receive(stream)
        assert (head.msg_id,head.packet_id)==(MsgId.VerifyLoginTokenRsp,1)
        verified=pb.VerifyLoginTokenRsp.FromString(body)
        assert verified.status==pb.StatusCode_OK and verified.sdk_uid==uid and verified.account_type==1
        stream.sendall(encode(MsgId.PlayerLoginReq,pb.PlayerLoginReq(is_reconnect=reconnect).SerializeToString(),2))
        head,body=receive(stream)
        assert (head.msg_id,head.packet_id)==(MsgId.PlayerLoginRsp,2)
        login=pb.PlayerLoginRsp.FromString(body)
        assert login.status==pb.StatusCode_OK
        main,scene=join(stream)
        # r13.33 sends first arrival to 100, then ordinary logins to the home room.
        assert login.scene_id==main.scene_id==scene.data.scene_id==expected_scene
        assert scene.data.channel_id==1 and verified.user_id==main.player_id and login.player_name==main.player_name
        return verified.user_id,login.player_name

port = int(sys.argv[2])
attempt(port, "19372", "bad")
attempt(port, "invalid/name", "synthetic-invalid/name")
with ThreadPoolExecutor(max_workers=2) as workers:
    # The integration harness re-runs this client on the same roles after a process restart.
    first_scene=9999 if "OFSF_TEST_SDK_RESTART_DB" in os.environ else 100
    first, second = list(workers.map(lambda uid: accepted_player(port,uid,first_scene),
                                     ("19372", "19373")))
assert first[0] != second[0] and first[1] != second[1]
assert accepted_player(port,"19372",9999)==first
assert accepted_player(port,"19372",9999,reconnect=True)==first
print("original 1001/1003/1005 accepted two isolated SDK accounts, first arrival in 100, returning login and resume in 9999")
