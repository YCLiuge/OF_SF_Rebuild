use super::*;
use anyhow::ensure;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;

#[derive(Deserialize, Default)]
pub(crate) struct Imported {
    pin: Option<(String, String, i32, i64)>,
    supply: Option<i64>,
    areas: Vec<(bool, i64, i64, i64, bool, bool, Vec<i64>)>,
    offered: bool,
    offer: Option<(i64, i64, i64)>,
    runs: Vec<(i64, i64, i64, i64, bool)>,
    members: Vec<(i64, i64, i64, bool)>,
    full: Option<bool>,
    #[serde(default)]
    studied: Vec<(i64, i64)>,
    #[serde(default)]
    fires: Vec<(i64, i64, i64, i64, i64, i64, i64, String)>,
}
impl Imported {
    pub(crate) async fn apply(self, tx: &mut Tx<'_>, uid: i64) -> Result<()> {
        if let Some(all) = self.full {
            sqlx::query("UPDATE of_native_players SET full_teaching=$2 WHERE uid=$1")
                .bind(uid)
                .bind(all)
                .execute(&mut **tx)
                .await?;
        }
        let (clips, ends): (Vec<_>, Vec<_>) = self.studied.into_iter().unzip();
        sqlx::query("INSERT INTO of_native_studied_actions SELECT $1,* FROM unnest($2::bigint[],$3::bigint[])").bind(uid).bind(clips).bind(ends).execute(&mut **tx).await?;
        if !self.fires.is_empty() {
            for (id, map, ch, expires, x, y, z, b) in self.fires {
                let mut f = pb::CampFire::decode(STANDARD.decode(b)?.as_slice())?;
                f.id = u32::try_from(id)?;
                f.player_id = u32::try_from(uid)?;
                sqlx::query("INSERT INTO of_native_campfires VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
                    .bind(id)
                    .bind(uid)
                    .bind(map)
                    .bind(ch)
                    .bind(expires)
                    .bind(x)
                    .bind(y)
                    .bind(z)
                    .bind(f.encode_to_vec())
                    .execute(&mut **tx)
                    .await?;
            }
            sqlx::query("SELECT setval(pg_get_serial_sequence('of_native_campfires','id'),(SELECT max(id) FROM of_native_campfires))").execute(&mut **tx).await?;
        }
        if let Some((s, v, misses, blocked)) = self.pin {
            let salt = STANDARD.decode(s)?;
            let verifier = STANDARD.decode(v)?;
            ensure!(
                salt.len() == 16
                    && verifier.len() == 32
                    && (0..5).contains(&misses)
                    && blocked >= 0,
                "invalid original secondary PIN revision"
            );
            sqlx::query("INSERT INTO of_native_secondary_pin VALUES($1,$2,$3,$4,$5,NULL)")
                .bind(uid)
                .bind(salt)
                .bind(verifier)
                .bind(misses)
                .bind(blocked)
                .execute(&mut **tx)
                .await?;
        }
        if self.supply.is_some() || self.offered {
            sqlx::query(
                "UPDATE of_native_players SET supply_next=$2,interval_offered=$3 WHERE uid=$1",
            )
            .bind(uid)
            .bind(self.supply)
            .bind(self.offered)
            .execute(&mut **tx)
            .await?;
        }
        for (act, id, n, start, quick, claimed, finds) in self.areas {
            sqlx::query("INSERT INTO of_native_explorations VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
                .bind(uid)
                .bind(act)
                .bind(id)
                .bind(n)
                .bind(start)
                .bind(quick)
                .bind(claimed)
                .bind(finds)
                .execute(&mut **tx)
                .await?;
        }
        if let Some((kind, expires, area)) = self.offer {
            sqlx::query("INSERT INTO of_native_interval_offers VALUES($1,$2,$3,$4)")
                .bind(uid)
                .bind(kind)
                .bind(expires)
                .bind(area)
                .execute(&mut **tx)
                .await?;
        }
        for (created, k, finish, area, claimed) in self.runs {
            sqlx::query("INSERT INTO of_native_interval_runs VALUES($1,$2,$3,$4,$5,$6)")
                .bind(uid)
                .bind(created)
                .bind(k)
                .bind(finish)
                .bind(area)
                .bind(claimed)
                .execute(&mut **tx)
                .await?;
        }
        for (created, player, joined, claimed) in self.members {
            sqlx::query("INSERT INTO of_native_interval_members VALUES($1,$2,$3,$4,$5)")
                .bind(uid)
                .bind(created)
                .bind(player)
                .bind(joined)
                .bind(claimed)
                .execute(&mut **tx)
                .await?;
        }
        Ok(())
    }
}
