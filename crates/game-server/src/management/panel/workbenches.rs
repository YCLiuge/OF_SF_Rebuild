use super::super::identity::Principal;
use serde_json::{json, Value};

enum Access {
    AnySet(&'static [&'static [&'static str]]),
    Operations(&'static [&'static str]),
    Any(&'static [&'static str]),
    Root,
    Authenticated,
}

struct Workbench {
    id: &'static str,
    title: &'static str,
    group: &'static str,
    description: &'static str,
    access: Access,
}

const fn view(
    id: &'static str,
    title: &'static str,
    group: &'static str,
    description: &'static str,
    access: Access,
) -> Workbench {
    Workbench {
        id,
        title,
        group,
        description,
        access,
    }
}

const MONITOR: &str = "监控与治理";
const WORLD: &str = "世界与排期";
const OPERATIONS: &str = "运营与系统";
use Access::{Any, Authenticated, Operations, Root};

const WORKBENCHES: &[Workbench] = &[
    view(
        "overview",
        "运行总览",
        MONITOR,
        "运行指标、在线人数和世界状态",
        Operations(&["realm.telemetry"]),
    ),
    view(
        "sakura",
        "游戏线路与流量",
        MONITOR,
        "Sakura FRP 玩家入口、单线用量与账号流量",
        Operations(&["sakura.lines"]),
    ),
    view(
        "partners",
        "跨服互通",
        MONITOR,
        "管理合作服、广场互见、附近与世界频道和跨服限流",
        Operations(&["partners.view"]),
    ),
    view(
        "duty",
        "在线值班",
        MONITOR,
        "在线玩家、异常告警、禁言封禁、检测阈值与审计",
        Any(&["realm.online", "accounts.bans", "accounts.ban", "accounts.unban",
              "accounts.mutes", "accounts.mute", "accounts.unmute", "incidents.list", "safety.get",
              "maintenance.get", "maintenance.set", "audit.list"]),
    ),
    view(
        "players",
        "玩家与权限",
        MONITOR,
        "查找玩家、维护账号与角色、管理 GM",
        Any(&["accounts.list", "accounts.find", "gm.list"]),
    ),
    view(
        "moderation",
        "社区内容审核",
        MONITOR,
        "处理玩家举报与照片",
        Any(&["reports.list", "photos.list"]),
    ),
    view(
        "gacha",
        "招募卡池工作台",
        WORLD,
        "查看和调整招募卡池",
        Operations(&["gacha.catalog", "gacha.get", "gacha.set", "gacha.enable"]),
    ),
    view(
        "events",
        "活动排期工作台",
        WORLD,
        "管理活动时间与奖励",
        Operations(&["events.catalog", "events.get", "events.set"]),
    ),
    view(
        "world",
        "舞台与祈愿树",
        WORLD,
        "设置广场、祈愿树与烟花",
        Access::AnySet(&[
            &["plaza.catalog", "plaza.get", "plaza.set"],
            &["blessings.catalog", "blessings.get", "blessings.set"],
            &["scenery.get"],
            &["fireworks.get"],
        ]),
    ),
    view(
        "deck",
        "训练甲板",
        WORLD,
        "查看 PC 枪战对局，临时调整招募、房间上限和信标区域",
        Operations(&[super::super::deck::VIEW]),
    ),
    view(
        "rewards",
        "邮件与兑换码",
        OPERATIONS,
        "投递邮件、发行兑换码与查看记录",
        Any(&[
            "mail.send",
            "mail.list",
            "codes.issue",
            "codes.list",
            "rewards.catalog",
        ]),
    ),
    view(
        "notices",
        "公告与版本分发",
        OPERATIONS,
        "管理游戏内跑马灯、公告和下载信息",
        Any(&["maintenance.list", "notice.publish", "banner.list", "banner.publish", "update-warning", "mod.publish", "delivery.manage"]),
    ),
    view(
        "operators",
        "管理员权限",
        OPERATIONS,
        "管理运维账号及授权",
        Any(&[super::super::identity::delegation::CREATE, super::super::identity::delegation::DELETE]),
    ),
    view(
        "granted",
        "管理操作目录",
        OPERATIONS,
        "查询或执行当前账号获授权的区服操作",
        Authenticated,
    ),
    view(
        "settings",
        "区服参数与维护",
        OPERATIONS,
        "维护规则、连接上限和资源版本",
        Root,
    ),
];

pub(in crate::management) fn workbenches(user: &Principal) -> Value {
    let views: Vec<_> = WORKBENCHES.iter().filter(|view| match view.access {
        Access::AnySet(groups) => groups.iter().any(|required| required.iter().all(|name| user.can(name))),
        Operations(required) => required.iter().all(|name| user.can(name)),
        Any(required) => required.iter().any(|name| user.can(name)),
        Root => user.root,
        Authenticated => true,
    }).map(|view| json!({"id":view.id,"title":view.title,"group":view.group,"description":view.description})).collect();
    json!({"version":1, "workbenches":views})
}
