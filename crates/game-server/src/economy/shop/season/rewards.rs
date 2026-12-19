use super::*;
struct Goal {
    id: u32,
    period: String,
    track: usize,
    xp: u32,
    need: u64,
    have: u64,
}
struct State {
    key: String,
    week: String,
    total: i64,
    weekly: i64,
    paid: i64,
    card: i64,
    goals: Vec<Goal>,
    levels: Set<String>,
    claimed: Set<String>,
}
async fn read(tx: &mut Tx<'_>, uid: i64, s: &Season, now: i64) -> Result<State, sqlx::Error> {
    let cfg = ruleset()?;
    let template = &cfg.templates[&s.template];
    let key = s.id_key(s.id);
    let paidkey = s.id_key(s.template);
    let (day, week) = super::super::calendar::periods(now);
    let week_key = format!("{key}:{week}");
    let prefix = format!("{key}:");
    let end = format!("{key};");
    let mut rows = vec![];
    let mut draw_limit = 0i64;
    let mut ids = vec![];
    for (track, (which, p)) in [
        ("day_quest_i_d", day.as_str()),
        ("week_quest_i_d", week.as_str()),
        ("season_quest_i_d", "season"),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(group) = cfg.quests.get(&n(template, which, 0)) {
            for goal in list(group, "battle_pass_queset_item") {
                let id = n(goal, "achieve_i_d", 0);
                let rule = cfg
                    .achieves
                    .get(&id)
                    .ok_or_else(|| invalid("missing pass achievement"))?;
                let need = n(rule, "count_param", 0);
                let condition = n(rule, "new_achieve_condition", 0);
                if condition == 38 && track == 2 {
                    draw_limit = draw_limit.max(i64::from(need))
                }
                ids.push(i64::from(id));
                rows.push((id, condition, need, n(goal, "exp", 0), track, p.to_owned()));
            }
        }
    }
    let goal_keys: Vec<_> = rows
        .iter()
        .map(|(id, _, _, _, _, period)| format!("{key}:{id}:{period}"))
        .collect();
    let data:Vec<(String,String,i64)>=sqlx::query_as("SELECT series,key,value FROM of_native_econ_pass_data WHERE uid=$1 AND
        ((series IN ('pass_card','private_pass','pass_xp','pass_week_xp','pass_period_count') AND key=ANY($2)) OR (series='pass_goal_base' AND key=ANY($3)))")
        .bind(uid).bind(vec![key.clone(),paidkey.clone(),format!("116:{day}"),format!("85:{week}"),week_key.clone()]).bind(&goal_keys).fetch_all(&mut **tx).await?;
    let recorded: Map<_, _> = data.into_iter().map(|(s, k, v)| ((s, k), v)).collect();
    let val = |series: &str, k: &str| {
        recorded
            .get(&(series.into(), k.into()))
            .copied()
            .unwrap_or(0)
    };
    let total = val("pass_xp", &key);
    let weekly = val("pass_week_xp", &week_key);
    let claims: Vec<(String, String)> = sqlx::query_as(
        "SELECT series,key FROM of_native_econ_pass_claims WHERE uid=$1 AND
          ((series='pass_level' AND key >= $2 AND key < $3) OR (series='pass_goal' AND key=ANY($4)))",
    )
    .bind(uid)
    .bind(&prefix)
    .bind(&end)
    .bind(&goal_keys)
    .fetch_all(&mut **tx)
    .await?;
    let mut levels = Set::new();
    let mut claimed = Set::new();
    for (series, k) in claims {
        if series == "pass_level" {
            levels.insert(k);
        } else if series == "pass_goal" {
            claimed.insert(k);
        }
    }
    let achievements:Vec<(i64,i64)>=sqlx::query_as("SELECT achievement,count FROM of_native_econ_achievements WHERE uid=$1 AND achievement=ANY($2)").bind(uid).bind(ids).fetch_all(&mut **tx).await?;
    let counts: Map<_, _> = achievements.into_iter().collect();
    let draws = if draw_limit > 0 {
        sqlx::query_scalar::<_,i64>("SELECT count(*) FROM (SELECT 1 FROM of_native_econ_recruit_log WHERE uid=$1 AND at BETWEEN $2 AND $3 LIMIT $4) recent").bind(uid).bind(s.start-28800).bind(now-28800).bind(draw_limit).fetch_one(&mut **tx).await?
    } else {
        0
    };
    let mut baseline_keys = vec![];
    let mut baseline_values = vec![];
    let periods = [
        format!("{key}:{day}"),
        format!("{key}:{week}"),
        format!("{key}:season"),
    ];
    let previous:Vec<(String,Vec<i64>)>=sqlx::query_as("SELECT period, goals FROM of_native_econ_pass_zero_baselines WHERE uid=$1 AND period=ANY($2)").bind(uid).bind(&periods[..]).fetch_all(&mut **tx).await?;
    let zeros: Map<_, Set<_>> = previous
        .into_iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect();
    let mut zero_periods = vec![];
    let mut zero_goals = vec![];
    let mut goals = vec![];
    for (id, condition, need, xp, track, period) in rows {
        let have = match condition {
            82 if need == 1 => 1,
            38 if track == 2 => draws,
            85 | 116 => val("pass_period_count", &format!("{condition}:{period}")),
            _ => {
                let bkey = format!("{key}:{id}:{period}");
                let now = counts.get(&i64::from(id)).copied().unwrap_or(0);
                match recorded.get(&("pass_goal_base".into(), bkey.clone())) {
                    Some(prior) => (now - prior).max(0),
                    None if zeros
                        .get(&periods[track])
                        .is_some_and(|v| v.contains(&i64::from(id))) =>
                    {
                        now
                    }
                    None if now == 0 => {
                        zero_periods.push(periods[track].clone());
                        zero_goals.push(i64::from(id));
                        0
                    }
                    None => {
                        baseline_keys.push(bkey);
                        baseline_values.push(now);
                        0
                    }
                }
            }
        };
        goals.push(Goal {
            id,
            period,
            track,
            xp,
            need: u64::from(need),
            have: have.clamp(0, i64::from(need)) as u64,
        });
    }
    if !baseline_keys.is_empty() {
        sqlx::query("INSERT INTO of_native_econ_pass_data SELECT $1,'pass_goal_base',* FROM unnest($2::text[],$3::bigint[]) ON CONFLICT DO NOTHING").bind(uid).bind(baseline_keys).bind(baseline_values).execute(&mut **tx).await?;
    }
    if !zero_periods.is_empty() {
        sqlx::query("INSERT INTO of_native_econ_pass_zero_baselines SELECT $1,k,array_agg(DISTINCT g) FROM unnest($2::text[],$3::bigint[]) AS observed(k,g) GROUP BY k
            ON CONFLICT(uid,period) DO UPDATE SET goals=of_native_econ_pass_zero_baselines.goals || EXCLUDED.goals").bind(uid).bind(zero_periods).bind(zero_goals).execute(&mut **tx).await?;
    }
    let paid = val("private_pass", &paidkey);
    let card = val("pass_card", &key);
    Ok(State {
        key,
        week: week_key,
        total,
        weekly,
        paid,
        card,
        goals,
        levels,
        claimed,
    })
}
impl State {
    fn append(&self, s: &Season, template: &Value, out: &mut ActivityBattlePassInfoNotice) {
        let (lv, xp) = level(template, self.total);
        let mut info = PlayerActivityBattlePass {
            activity_id: s.id,
            open_time: (s.start - 28800) * 1000,
            close_time: (s.end - 28800) * 1000,
            total_exp: self.total as u32,
            level: lv,
            current_exp: xp,
            week_exp: self.weekly as u32,
            has_buy: self.paid > 0 || self.card > 0,
            ..Default::default()
        };
        for tier in list(template, "battle_pass_level_ups") {
            let lv = n(tier, "level", 0);
            let free = format!("{}:{lv}:free", self.key);
            let paid = format!("{}:{lv}:paid", self.key);
            if self.levels.contains(&free) {
                info.free_lv_reward_lst.push(lv)
            }
            if self.paid == 1 && list(tier, "battle_pass_reward").len() > 1
                || self.levels.contains(&paid)
            {
                info.payment_lv_reward_lst.push(lv)
            }
        }
        for g in &self.goals {
            if self
                .claimed
                .contains(&format!("{}:{}:{}", self.key, g.id, g.period))
            {
                match g.track {
                    0 => &mut info.daily_achieve_reward_lst,
                    1 => &mut info.weekly_achieve_reward_lst,
                    _ => &mut info.season_achieve_reward_lst,
                }
                .push(g.id)
            }
            out.quest_info_lst.push(pb::Achieve {
                achieve_id: g.id,
                count: g.have,
            });
        }
        out.info.push(info);
    }
}
pub(super) async fn login(
    tx: &mut Tx<'_>,
    uid: i64,
    now: i64,
    active: &[Season],
) -> Result<Frames, sqlx::Error> {
    let mut view = ActivityBattlePassInfoNotice {
        status: OK,
        ..Default::default()
    };
    for s in active {
        read(tx, uid, s, now)
            .await?
            .append(s, &ruleset()?.templates[&s.template], &mut view);
    }
    Ok(if view.info.is_empty() {
        vec![]
    } else {
        vec![(2138, 0, view.encode_to_vec())]
    })
}
fn failed(cmd: u32, p: u32, status: i32) -> Frames {
    let raw = match cmd {
        2131 => pb::ActivityBattlePassBuyExpRsp {
            status,
            ..Default::default()
        }
        .encode_to_vec(),
        2133 => pb::GetActivityBattlePassLevelRewardRsp {
            status,
            ..Default::default()
        }
        .encode_to_vec(),
        _ => pb::GetActivityBattlePassQuestRewardRsp {
            status,
            ..Default::default()
        }
        .encode_to_vec(),
    };
    vec![(cmd + 1, p, raw)]
}
pub(in crate::economy) async fn handle(
    tx: &mut Tx<'_>,
    uid: i64,
    cmd: u32,
    p: u32,
    raw: &[u8],
    now: &str,
) -> Result<Frames, sqlx::Error> {
    let id = match cmd {
        2131 => decode::<pb::ActivityBattlePassBuyExpReq>(raw)?.activity_battle_pass_id,
        2133 => decode::<pb::GetActivityBattlePassLevelRewardReq>(raw)?.activity_battle_pass_id,
        _ => decode::<pb::GetActivityBattlePassQuestRewardReq>(raw)?.activity_battle_pass_id,
    };
    let list_active = seasons(tx, now, false).await?;
    let exact = ruleset()?.editions.iter().any(|e| e.id == id);
    let mut found = list_active
        .iter()
        .filter(|s| if exact { s.id == id } else { s.template == id });
    let s = found.next();
    if s.is_none() || found.next().is_some() {
        let known = ruleset()?
            .editions
            .iter()
            .any(|e| e.id == id || e.template == id);
        return Ok(failed(cmd, p, if known { 310 } else { 12 }));
    }
    let s = s.unwrap();
    let clock = time(now).ok_or_else(|| invalid("invalid pass clock"))?;
    let cfg = ruleset()?;
    let t = &cfg.templates[&s.template];
    let tiers = list(t, "battle_pass_level_ups");
    let max = tiers.iter().map(|v| i64::from(n(v, "exp", 0))).sum::<i64>();
    let mut st = read(tx, uid, s, clock).await?;
    let (lv, _) = level(t, st.total);
    let mut frames = vec![];
    let notice = |st: &State| {
        let mut msg = ActivityBattlePassInfoNotice {
            status: OK,
            ..Default::default()
        };
        st.append(s, t, &mut msg);
        (2138, 0, msg.encode_to_vec())
    };
    if cmd == 2131 {
        if st.total >= max {
            return Ok(failed(cmd, p, 1502));
        }
        let (item, cost, amount) = cfg.price;
        let mut trade = Trade::load(tx, uid, &[i64::from(item)]).await?;
        if trade.change(item, -cost).is_err() {
            return Ok(failed(cmd, p, 13));
        }
        st.total = (st.total + i64::from(amount)).min(max);
        write(tx, uid, "pass_xp", &st.key, st.total).await?;
        let (lv, xp) = level(t, st.total);
        frames.push((1400, 0, trade.save(tx, uid).await?.encode_to_vec()));
        frames.push((
            2132,
            p,
            pb::ActivityBattlePassBuyExpRsp {
                status: OK,
                activity_battle_pass_id: id,
                battle_pass_lv: lv,
                total_exp: st.total as u32,
                current_exp: xp,
            }
            .encode_to_vec(),
        ));
    } else if cmd == 2135 {
        let q = decode::<pb::GetActivityBattlePassQuestRewardReq>(raw)?;
        let matches: Vec<_> = st
            .goals
            .iter()
            .filter(|g| q.achieve_id == 0 || g.id == q.achieve_id)
            .collect();
        if q.achieve_id != 0 && matches.is_empty() {
            return Ok(failed(cmd, p, 12));
        }
        let mut keys = vec![];
        let mut added = 0;
        for g in matches {
            let k = format!("{}:{}:{}", st.key, g.id, g.period);
            if st.claimed.contains(&k) {
                if q.achieve_id != 0 {
                    return Ok(failed(cmd, p, 1501));
                }
                continue;
            }
            if g.have < g.need {
                if q.achieve_id != 0 {
                    return Ok(failed(cmd, p, 2));
                }
                continue;
            }
            let award = i64::from(g.xp)
                .min(i64::from(n(t, "max_exp", 0)) - st.weekly - added)
                .min(max - st.total - added);
            if award <= 0 {
                if q.achieve_id != 0 {
                    return Ok(failed(cmd, p, if st.total >= max { 1502 } else { 2 }));
                }
                break;
            }
            added += award;
            st.claimed.insert(k.clone());
            keys.push(k);
            if q.achieve_id != 0 {
                break;
            }
        }
        if added > 0 {
            sqlx::query(
                "INSERT INTO of_native_econ_pass_claims SELECT $1,'pass_goal',unnest($2::text[])",
            )
            .bind(uid)
            .bind(keys)
            .execute(&mut **tx)
            .await?;
            st.weekly += added;
            st.total += added;
            write(tx, uid, "pass_xp", &st.key, st.total).await?;
            write(tx, uid, "pass_week_xp", &st.week, st.weekly).await?
        }
        let (lv, xp) = level(t, st.total);
        if q.achieve_id == 0 {
            frames.push(notice(&st))
        }
        frames.push((
            2136,
            p,
            pb::GetActivityBattlePassQuestRewardRsp {
                status: OK,
                add_exp: added as u32,
                current_total_exp: st.total as u32,
                current_week_exp: st.weekly as u32,
                current_lv: lv,
                current_exp: xp,
            }
            .encode_to_vec(),
        ));
    } else {
        let q = decode::<pb::GetActivityBattlePassLevelRewardReq>(raw)?;
        let activated = st.paid != 1 && (st.paid > 0 || st.card > 0);
        if q.level > 0 {
            if !tiers.iter().any(|v| n(v, "level", 0) == q.level) {
                return Ok(failed(cmd, p, 12));
            }
            if !q.is_get_free_reward && !activated {
                return Ok(failed(cmd, p, if st.paid == 1 { 1504 } else { 1500 }));
            }
            if lv < q.level {
                return Ok(failed(cmd, p, 1503));
            }
        }
        let mut earned = vec![];
        for tier in tiers
            .iter()
            .filter(|v| n(v, "level", 0) <= lv && (q.level == 0 || q.level == n(v, "level", 0)))
        {
            let rank = n(tier, "level", 0);
            let entries = list(tier, "battle_pass_reward");
            if q.level > 0 && entries.len() <= usize::from(!q.is_get_free_reward) {
                return Ok(failed(cmd, p, 12));
            }
            for (idx, v) in entries
                .iter()
                .take(if activated { 2 } else { 1 })
                .enumerate()
            {
                if q.level > 0 && ((idx == 0) != q.is_get_free_reward) {
                    continue;
                }
                let key = format!(
                    "{}:{rank}:{}",
                    st.key,
                    if idx == 0 { "free" } else { "paid" }
                );
                if !st.levels.contains(&key) {
                    earned.push((key, n(v, "item_i_d", 0), i64::from(n(v, "item_num", 0))));
                }
            }
        }
        if earned.is_empty() && q.level > 0 {
            return Ok(failed(cmd, p, 1504));
        }
        let mut rsp = pb::GetActivityBattlePassLevelRewardRsp {
            status: OK,
            ..Default::default()
        };
        if !earned.is_empty() {
            let keys = earned.iter().map(|e| i64::from(e.1)).collect::<Vec<_>>();
            let mut trade = Trade::load(tx, uid, &keys).await?;
            let mut grants = vec![];
            for (k, id, qty) in earned {
                match trade.grant_many(id, qty, None) {
                    Ok(v) => rsp.rewards.extend(v),
                    Err(_) => return Ok(failed(cmd, p, 12)),
                }
                st.levels.insert(k.clone());
                grants.push(k);
            }
            sqlx::query(
                "INSERT INTO of_native_econ_pass_claims SELECT $1,'pass_level',unnest($2::text[])",
            )
            .bind(uid)
            .bind(grants)
            .execute(&mut **tx)
            .await?;
            let pack = trade.save(tx, uid).await?;
            if !pack.items.is_empty() {
                frames.push((1400, 0, pack.encode_to_vec()))
            }
        }
        if q.level == 0 {
            frames.push(notice(&st))
        }
        frames.push((2134, p, rsp.encode_to_vec()));
    }
    Ok(frames)
}
