use super::Archive;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Error;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Command {
    Prepare,
    Ready,
    Import {
        rows: Vec<(String, i64, String)>,
    },
    Page {
        slot: String,
        position: i64,
    },
    Read {
        slot: String,
    },
    Change {
        slot: String,
        rows: Vec<(i64, Option<String>)>,
    },
}

pub(super) async fn execute(
    store: &Archive,
    realm: &str,
    command: Command,
) -> Result<Value, Error> {
    let mut tx = store.pool.begin().await?;
    store.check_active(realm, &mut tx).await?;
    if let Command::Read { slot } | Command::Change { slot, .. } = &command {
        // A worker that lost the commit acknowledgement can read the home from
        // another connection. Wait until its earlier transaction has resolved.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || ':' || $2,3933))")
            .bind(realm)
            .bind(slot)
            .execute(&mut *tx)
            .await?;
    }
    if matches!(command, Command::Prepare) {
        sqlx::query(
            "INSERT INTO ofsf_preferences.decor_realms VALUES($1,false) ON CONFLICT DO NOTHING",
        )
        .bind(realm)
        .execute(&mut *tx)
        .await?;
    }
    let ready: bool =
        sqlx::query_scalar("SELECT ready FROM ofsf_preferences.decor_realms WHERE realm=$1")
            .bind(realm)
            .fetch_one(&mut *tx)
            .await?;
    let result = match command {
        Command::Prepare => {
            if !ready {
                sqlx::query("DELETE FROM ofsf_preferences.room_decor WHERE realm=$1")
                    .bind(realm)
                    .execute(&mut *tx)
                    .await?;
            }
            json!(ready)
        }
        Command::Ready if !ready => {
            sqlx::query("UPDATE ofsf_preferences.decor_realms SET ready=true WHERE realm=$1")
                .bind(realm)
                .execute(&mut *tx)
                .await?;
            Value::Null
        }
        Command::Import { rows } if !ready => {
            for (slot, pos, raw) in rows {
                sqlx::query("SELECT 1 WHERE NOT EXISTS(SELECT 1 FROM ofsf_preferences.retired_slots WHERE realm=$1 AND slot=$2)")
                    .bind(realm).bind(&slot).fetch_one(&mut *tx).await?;
                sqlx::query(
                    "INSERT INTO ofsf_preferences.roles VALUES($1,$2) ON CONFLICT DO NOTHING",
                )
                .bind(realm)
                .bind(&slot)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO ofsf_preferences.room_decor VALUES($1,$2,$3,decode($4,'hex'))",
                )
                .bind(realm)
                .bind(slot)
                .bind(pos)
                .bind(raw)
                .execute(&mut *tx)
                .await?;
            }
            Value::Null
        }
        Command::Page { slot, position } if ready => {
            let page: Vec<(String, i64, String)> = sqlx::query_as(
                "SELECT slot,position,encode(payload,'hex') FROM ofsf_preferences.room_decor
                WHERE realm=$1 AND (slot,position)>($2,$3) ORDER BY slot,position LIMIT 256",
            )
            .bind(realm)
            .bind(slot)
            .bind(position)
            .fetch_all(&mut *tx)
            .await?;
            json!(page)
        }
        Command::Read { slot } if ready => {
            let items:Vec<(i64,String)>=sqlx::query_as("SELECT position,encode(payload,'hex') FROM ofsf_preferences.room_decor WHERE realm=$1 AND slot=$2 ORDER BY position")
                .bind(realm).bind(slot).fetch_all(&mut *tx).await?;
            json!(items)
        }
        Command::Change { slot, rows } if ready => {
            sqlx::query("SELECT 1 WHERE NOT EXISTS(SELECT 1 FROM ofsf_preferences.retired_slots WHERE realm=$1 AND slot=$2)")
                .bind(realm).bind(&slot).fetch_one(&mut *tx).await?;
            sqlx::query("INSERT INTO ofsf_preferences.roles VALUES($1,$2) ON CONFLICT DO NOTHING")
                .bind(realm)
                .bind(&slot)
                .execute(&mut *tx)
                .await?;
            let (positions, payloads): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
            sqlx::query(
                "WITH patch AS (SELECT * FROM unnest($3::bigint[], $4::text[]) AS p(pos,raw)),
                cleared AS (DELETE FROM ofsf_preferences.room_decor d USING patch
                    WHERE d.realm=$1 AND d.slot=$2 AND d.position=patch.pos AND patch.raw IS NULL)
                INSERT INTO ofsf_preferences.room_decor
                SELECT $1,$2,pos,decode(raw,'hex') FROM patch WHERE raw IS NOT NULL
                ON CONFLICT(realm,slot,position) DO UPDATE SET payload=EXCLUDED.payload",
            )
            .bind(realm)
            .bind(slot)
            .bind(positions)
            .bind(payloads)
            .execute(&mut *tx)
            .await?;
            Value::Null
        }
        _ => return Err(Error::Protocol("wrong decor migration phase".into())),
    };
    tx.commit().await?;
    Ok(result)
}
