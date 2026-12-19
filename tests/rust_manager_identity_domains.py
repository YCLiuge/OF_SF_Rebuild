"""Exercise same-name game and operator accounts in independent disposable databases."""
import argparse
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch

from rust_native_tls import ROOT, http_json, of_rebuild, serving, test_ports
from rust_scene_federation import database


def exercise(args):
    of_rebuild.load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy / 'tests'))
    from player_tls_channels import PlayerTlsChannels
    from test_native_player_gateway import certificates

    root_pwd, staff_pwd, player_pwd = [secrets.token_urlsafe(24) for _ in range(3)]
    staff = 'domain-test'
    with database() as (game_dsn, game_query), database() as (operator_dsn, operator_query), TemporaryDirectory() as folder:
        certs = certificates(Path(folder))
        game, http, public, manager = ports = test_ports(4)
        tls = PlayerTlsChannels(f'https://localhost:{public}', str(certs / 'ca.pem'), account_port=http, game_port=game)

        def admin(path, body=None, cookie=''):
            with closing(HTTPConnection('127.0.0.1', manager, timeout=10)) as conn:
                conn.request('POST' if body is not None else 'GET', '/admin/v1/' + path,
                             json.dumps(body) if body is not None else None,
                             {'Content-Type':'application/json', 'Cookie':cookie})
                res = conn.getresponse()
                return res.status, json.loads(res.read()), (res.getheader('Set-Cookie') or '').split(';')[0]

        def sign_in(username, password):
            return admin('auth/login', {'username':username, 'password':password})

        def player(action, password):
            body = {'username':staff,'password':password}
            if action == 'register':
                body['nickname'] = 'IdentityTest'
            with tls.open(http) as channel:
                return http_json(channel, 'POST', '/local/v1/accounts/' + action, body)[0]

        with patch.dict(os.environ, {'OFSF_OPERATOR_DATABASE_URL':operator_dsn,'OFSF_ADMIN_INITIAL_PASSWORD':root_pwd}), \
             serving(args, game_dsn, certs, ports, False, secrets.token_urlsafe(32)):
            code, identity, root = sign_in('root', root_pwd)
            assert code == 200 and root and identity['result']['role'] == 'root'
            user = {'username':staff,'password':staff_pwd,'operations':[]}
            code, created, _ = admin('operators', user, root)
            assert code == 200 and created['result']['role'] == 'operator'
            assert operator_query("SELECT count(*) FROM of_manager_operators WHERE username='domain-test' AND NOT is_root") == ['1']
            assert game_query("SELECT count(*) FROM of_native_players WHERE username='domain-test'") == ['0']
            assert player('login', staff_pwd) == 401
            assert player('register', player_pwd) == 201 and player('login', player_pwd) == 200
            assert sign_in(staff, player_pwd)[0] == 401 and player('login', staff_pwd) == 401
            code, _, empty = sign_in(staff, staff_pwd)
            assert code == 200 and empty
            assert admin('schema', cookie=empty)[1]['result']['operations'] == {}
            assert admin('operators', cookie=empty)[0] == 403
            assert admin('operators', dict(user,username='second-staff'),empty)[0] == 403
            edit = {'username':staff,'operations':['realm.status'],'revision':created['result']['revision']}
            assert admin('operators/permissions', edit, empty)[0] == 403
            code, updated, _ = admin('operators/permissions', edit, root)
            assert code == 200 and admin('auth/session',cookie=empty)[0] == 401
            code, _, restricted = sign_in(staff, staff_pwd)
            assert code == 200 and set(admin('schema',cookie=restricted)[1]['result']['operations']) == {'realm.status'}
            assert admin('operations/realm.status',cookie=restricted)[0] == 200
            assert admin('operators/permissions', edit, restricted)[0] == 403
            assert admin('operations/capacity.set', {'limit':8000},restricted)[0] == 403
            edit.update(operations=[],revision=updated['result']['revision'])
            assert admin('operators/permissions',edit,root)[0] == 200
            assert admin('auth/session',cookie=restricted)[0] == 401 and player('login',player_pwd) == 200
            assert operator_query("SELECT count(*) FROM of_manager_identity_audit WHERE actor='root' AND target='domain-test'") == ['3']
            assert game_query("SELECT count(*) FROM of_native_players WHERE username='domain-test'") == ['1']
            CREATE, DELETE, STATUS = "operators.create", "operators.delete", "realm.status"
            def add(owner, name, grants):
                code, response, _ = admin('operators', dict(user, username=name, operations=grants), owner)
                assert code == 200, response
                return response['result']
            def delete(actor, row, expected):
                code, response, _ = admin('operators/delete', {
                    'username':row['username'], 'revision':row['revision'],
                }, actor)
                assert code == expected, response
                return response.get('result')
            directory = admin('operators', cookie=root)[1]['result']
            assert DELETE in directory['grantable_operations']
            core = next(o for o in directory['accounts'] if o['username'] == 'root')
            assert not core['can_delete']
            delete(root, dict(core, username='ＲＯＯＴ'), 403)
            assert admin('operators/permissions',dict(edit,username='root',revision=core['revision']),root)[0] == 403
            creator = add(root, 'branch-ops', [CREATE, DELETE, STATUS])
            peer = add(root, 'peer-ops', [DELETE])
            branch = sign_in(creator['username'], staff_pwd)[2]
            independent = sign_in(peer['username'], staff_pwd)[2]
            assert admin('operators',cookie=independent)[1]['result']['can_create'] is False
            assert admin('operators',dict(user,username='blocked'),independent)[0] == 403
            child = add(branch, 'child-ops', [CREATE, STATUS])
            child_session = sign_in(child['username'], staff_pwd)[2]
            leaf = add(child_session, 'leaf-ops', [STATUS])
            assert admin('operators/permissions',dict(username=leaf['username'],revision=leaf['revision'],
                operations=[STATUS,'accounts.find']),root)[0] == 200
            leaf_session = sign_in(leaf['username'], staff_pwd)[2]
            delete(branch, peer, 403)
            delete(branch, creator, 403)
            delete(independent, child, 403)
            assert 'post' in admin('openapi.json',cookie=branch)[1]['paths']['/admin/v1/operators/delete']
            assert admin('operators',cookie=branch)[1]['result']['accounts'][0]['can_delete']
            stale_child = dict(child)
            removed = delete(branch, child, 200)
            assert removed['affected_descendants'] == 1
            assert admin('auth/session',cookie=child_session)[0] == 401
            assert admin('auth/session',cookie=leaf_session)[0] == 401
            assert sign_in(leaf['username'],staff_pwd)[1]['result']['operations'] == ['accounts.find']
            assert operator_query("SELECT count(*) FROM of_manager_operators WHERE username='leaf-ops' AND created_by IS NULL AND delegated_by IS NULL") == ['1']
            child = add(branch, 'child-ops', [STATUS])
            assert child['revision'] != stale_child['revision']
            delete(branch, stale_child, 409)
            assert admin('operators',cookie=branch)[1]['result']['accounts'][0]['username'] == 'child-ops'
            staff_row = next(o for o in admin('operators',cookie=root)[1]['result']['accounts'] if o['username'] == staff)
            staff_session = sign_in(staff,staff_pwd)[2]
            delete(root, staff_row, 200)
            assert admin('auth/session',cookie=staff_session)[0] == 401
            assert player('login', player_pwd) == 200
            assert operator_query("SELECT count(*) FROM of_manager_identity_audit WHERE action='operators.delete'") == ['2']
    print('PASS root and ordinary operator boundaries, administrator deletion and session invalidation, retained direct root grants, stale revision and independent same-name game account')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',type=Path,default=ROOT / 'target/release/of-game-server.exe')
    parser.add_argument('--legacy',type=Path,default=ROOT.parent / 'OverField-Server')
    args = parser.parse_args()
    args.binary = args.binary.resolve(strict=True)
    args.legacy = args.legacy.resolve(strict=True)
    args.manager, args.package = True, None
    exercise(args)
