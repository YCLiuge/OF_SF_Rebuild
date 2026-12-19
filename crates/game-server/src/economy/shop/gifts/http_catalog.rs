use super::*;
use serde_json::json;
use crate::economy::shop::{season,staged};

pub(crate) fn catalogue()->Result<Value,sqlx::Error>{
    let rules=rules()?;
    let labels=&cfg()?.labels;
    let now=crate::management::calendar::now();
    let date=super::super::calendar::format(now);
    let policy=crate::management::calendar::policy();
    let seasons=season::active(&policy,now,false)?;
    let mut gifts=Vec::new();
    for board in &rules.board_order{
        if staged::by_shop(*board).is_some_and(|event|staged::window(event,&date,&policy,false).is_none()){continue}
        let pass=if season::is_shop(*board){
            let mut active=seasons.iter().filter(|s|s.shop==*board);
            match (active.next(),active.next()){(Some(s),None)=>Some(s.store_date(&date)),_=>continue}
        }else{None};
        for grid in list(&rules.boards[board],"items"){
            if grid["goods_i_d"].as_str().unwrap_or("").is_empty(){continue}
            let pool=n(grid,"shop_pool_i_d",0);
            if pass.as_ref().is_some_and(|d|!rules.pools.get(&pool).is_some_and(|p|list(p,"items").iter().any(|r|open(r,d)))){continue}
            gifts.push(json!({"shop":board,"grid":n(grid,"grid_i_d",0),"pool":pool,
                "title":labels["titles"][pool.to_string()],"section":labels["sections"][board.to_string()]}));
        }
    }
    Ok(json!({"ok":true,"gifts":gifts}))
}

pub(crate) async fn http_delivery(tx:&mut Tx<'_>,uid:i64,board:u32,grid:u32,pool:u32,request:&str)->Result<Option<Frames>,sqlx::Error>{
    let Ok(delivery)=execute(tx,uid,board,grid,pool,request).await? else{return Ok(None)};
    let mut frames=vec![(2104,0,delivery.data.encode_to_vec()),(1400,0,delivery.pack.encode_to_vec())];
    frames.extend(delivery.extra);
    Ok(Some(frames))
}
