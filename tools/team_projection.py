"""Read durable multiplayer team rows from the offline copy. Invitations retain absolute expiry."""
def project(db):
    from realm_uids import wire_uid
    if not db.execute("SELECT 1 FROM sqlite_schema WHERE name='private_mp_teams'").fetchone():
        return {}
    seq = dict(db.execute("SELECT name,seq FROM sqlite_sequence WHERE name IN ('private_mp_teams','private_mp_members')"))
    return {
        "teams": [[i,n,wire_uid(lead),m,s] for i,n,lead,m,s in db.execute("SELECT id,name,leader,mode,sub_mode FROM private_mp_teams ORDER BY id")],
        "members": [[j,wire_uid(p),t,c] for j,p,t,c in db.execute("SELECT joined,player,team,character FROM private_mp_members ORDER BY joined")],
        "invites": [[t,wire_uid(p),wire_uid(by),until] for t,p,by,until in db.execute("SELECT team,player,inviter,expires FROM private_mp_invites")],
        "kicks": [[t,wire_uid(p),until] for t,p,until in db.execute("SELECT team,player,expires FROM private_mp_kicks")],
        "team_sequence": seq.get("private_mp_teams",0), "member_sequence": seq.get("private_mp_members",0),
    }
