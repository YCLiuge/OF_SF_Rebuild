//! Single index from an original client request to the domain that owns it.
use crate::{management,message_ids};
#[derive(Clone,Copy,PartialEq,Eq,Debug)]
pub enum Domain{Admission,Login,Offline,Scene,Plaza,Profile,Chat,Operator,Story,Social,Housing,Dungeon,Multiplayer,Training,Gear,Life,Achievements,Recovery,Economy,Recruit}

pub fn domain(id:u32)->Option<Domain>{
    use Domain::*;
    Some(match id{
        1911|1913|1919|1923|1967|1977|1999|2003|2209|2671|2673=>Plaza,
        1991=>Economy,
        2695=>Profile,
        1861|1863|1865=>Dungeon,
        1819|1821|1823|1825|1827|1829|1833|1835|1837|1839|1841|1843|1891|1893=>Economy,
        2743=>Operator,
        1645|1647|1651|1653|1655|2301=>Economy,
        1479|1481|1483|1485|2575|2577|2581=>Economy,
        2585|2587=>Economy,
        4531|4533|4535|4541=>Economy,
        2731|2733|2735|2739=>Life,
        1743|1749|1751=>Life,
        2681|2683|2685|2689=>Economy,
        4521|4523|4525|4527=>Economy,
        1365|1369|1379|1381|1383|1385|1387|1389|1391|1393|1395|1397=>Life,
        1001|1003=>Admission,
        2305|2406|2412|2414|2419|2422|2441|2443|2445|2447|2449|2451|2469|2431|2501|2505|2517|4700=>Multiplayer,
        1005=>Login,
        1009=>Offline,
        1007|1201|1203|2307=>Scene,
        1211|1213|1423|1511|1513|1515|1517|1523|1525|1527|1529|1539|1611|1641|1657|1659|1661|1671|1997|2631=>Profile,
        1930|1933|2013=>Chat,
        1013|2170|2551|2553|2555|2557|2559|2561|2563=>Operator,
        1681|1683|1685|1687|1693|2205|2507|2509|2611|2615|2617|2619|2621|2623|2625|1801|2765|2315|2511|2747|2515|4600|4602|4604|4609|4611|4614|4617=>Housing,
        1331|1333|1335|1337|1339|1341|1343|1345|1407|1409|1411|1413|1953|2213|1347|2111|2113|2115|2117|2119|2661|1301|1321|2535|2701|2703|2705|2707|2709|2711|2713|2715|2717|1353|1355|1531|2303|1323|1325|1327|1329|1951=>Dungeon,
        1451|1589|1613|1631|1633|1635|1637|1723|1725|1741|1745|1747|1803|1851|1871|1901|1903|1905|1907=>Story,
        1521|1727|1729|1731|1733|1735|1739|1781|1965|2313|2317|2651=>Social,
        1035|1037|1039|1041=>Training,
        1415|1417|1419|1421|1425|1427|1701|1703|1955|1957|1961|1963=>Gear,
        1755|1757|1759|1761=>Achievements,
        1051|1053|1621|1623|2531|2602=>Recovery,
        1121|1125|1401|1403|1405|1675|1677|1959|1985|1995|2101|2121|2131|2133|2135|2151|2252|2254|2309|2635|2637|3001|4501|4503|4511|4513|4515|4519|4539=>Economy,
        1443|1445|1447|1449|2207|4543=>Recruit,
        _=>return None
    })
}
pub fn manifest()->serde_json::Value{
    let game:Vec<_>=(1..=u16::MAX.into()).filter_map(|id|{
        let owner=domain(id)?;let (response,name)=message_ids::legacy_response(id)?;
        Some(serde_json::json!({"id":id,"name":name,"response":response,"domain":format!("{owner:?}")}))
    }).collect();
    serde_json::json!({"game":game,"management":management::operation_names(),"http":crate::http::routes::names()})
}
