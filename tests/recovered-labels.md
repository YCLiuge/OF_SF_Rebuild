# 主服注册展示号回收

服务启动时创建空表，不扫描历史空号，不降低序列。新普通注册与通过验证的 SDK 首次建档可以领取展示号。原有账号、已有 SDK 绑定、私有建档、补绑和个人存档导入都不领号。没有可领取的候选号时，新账号使用正常的新序号。

## 投放接口

投放作业独立审核原始清理记录，为每个号提供一条对应的管理审计记录和整批证据文件的 SHA-256。核实清理批次、清理成功状态、原角色身份及关联业务记录后，仅将准入记录写入本次会话的临时表。服务不自动生成或补全名单。

~~~sql
BEGIN;
SELECT pg_advisory_xact_lock(0,3951);
CREATE TEMP TABLE reviewed_labels (
    label bigint PRIMARY KEY,
    evidence_sha256 text NOT NULL,
    audit_seq bigint NOT NULL UNIQUE
) ON COMMIT DROP;
-- 在本事务内由投放作业装入审核结果，校验批次、摘要、数量和冲突。
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM reviewed_labels) OR EXISTS (
        SELECT FROM reviewed_labels s
        LEFT JOIN public.of_native_management_audit a
          ON a.seq=s.audit_seq AND a.uid=s.label AND a.operation='accounts.delete'
        WHERE a.seq IS NULL OR EXISTS (
            SELECT FROM public.of_native_management_audit x
            WHERE x.uid=s.label AND x.seq<>s.audit_seq
        )
    ) THEN RAISE EXCEPTION 'invalid review receipts'; END IF;
    INSERT INTO public.of_native_recovered_labels(label,evidence_sha256,audit_seq)
        SELECT label,evidence_sha256,audit_seq FROM reviewed_labels
        ON CONFLICT(label) DO NOTHING;
    IF EXISTS (
        SELECT FROM reviewed_labels s LEFT JOIN public.of_native_recovered_labels r USING(label)
        WHERE r.audit_seq IS DISTINCT FROM s.audit_seq
           OR r.evidence_sha256 IS DISTINCT FROM s.evidence_sha256
    ) THEN RAISE EXCEPTION 'review evidence changed'; END IF;
END $$;
COMMIT;
~~~

摘要使用小写的 64 位十六进制字符串。唯一审计序号对应 public.of_native_management_audit.seq。重复投放相同证据不会重置认领记录。仅可在相同事务锁下按批次撤回尚未领取的记录，条件为 evidence_sha256 匹配且 claimed_uid IS NULL。已领取行禁止更新或删除，账号注销、改名和更换展示号都保留认领凭证。请将此表与角色库一起备份和恢复，避免清空或回退已发记录。回滚程序版本前先停止新增投放，确认旧版本对已发号的处理方式。

## 分配和缓存

候选号必须低于刚分配的内部 UID，且达到服务端起始值并高于公共频道范围。认领时按展示号升序取首个可用行，跳过锁定行。重查原始删除审计、其他审计、举报双方、在用 UID、展示号、协议编号、原始本地编号、导入保留、身份日志与历史认领人的内部编号。临时冲突消失后，未撤回的候选号会再次参与检查。

存在未领取行时，先取得身份命名空间的排他事务锁，再插入新角色并认领。认领人、领取时间、入口、角色展示号、初始背包和登录票据同事务提交。失败回滚只可能跳过一个或多个新 UID。数据库序列不倒退。客户端使用新 UID 作为玩家和频道的协议编号，以回收号作为标签。旧协议编号不能定位新角色。按展示号手工搜索会指向现在的持有人，操作人员应结合账号引用和领取记录核对对象。

提交时刷新身份索引。新登录在消费一次性票据前核对本进程索引和已锁定的数据库角色。若发现差异，释放事务后重新加载增量并再核对一次。仍有差异则保留票据，等待身份索引恢复。多进程的其他查询仍按已有后台日志刷新周期收敛。回收展示号自身不能证明有权修复历史成就和地图。

## 本机离线验证

在源码根目录配置已缓存依赖的 CARGO_HOME 和 CARGO_TARGET_DIR，使用本机 PostgreSQL 的 bin 目录和 psql.exe 路径。

~~~powershell
python.exe -I -B tests/recovered_labels.py --pg-bin $PgBin --psql $Psql
~~~

测试脚本离线编译，使用临时凭据与临时目录启动仅监听回环地址的 PostgreSQL，校验数据目录后运行忽略标记的专用集成测试，退出时停止并清理本次实例。SDK 验证由测试函数模拟，不调用真实签发端。覆盖注册和回滚、重复及并发请求、冲突、删号后重投、旧数据隔离、缓存缺失重试、协议映射和池耗尽。压力阶段使用 8,874 个模拟候选号、16,000 个背景角色、12 条连接、256 个并发 SDK 请求。
