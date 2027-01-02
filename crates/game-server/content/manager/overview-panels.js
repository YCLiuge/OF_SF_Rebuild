import { h, fmtNum, fmtBytes, fmtDuration, fmtPlayerActivity, copyText, LIFECYCLE_LABELS } from './api.js';

// The DOM of the summary and all of its controls stays mounted between samples.
function setText(node, value) {
  if (node.textContent !== value) node.textContent = value;
}

const measured = value => Number.isFinite(value) && value >= 0;
const bytes = value => !measured(value) ? '—' : value >= 1073741824
  ? (value / 1073741824).toFixed(2) + ' GiB' : fmtBytes(value);

export function runtimeView() {
  const status = h('span');
  const usage = h('strong');
  const meter = h('progress', {class:'cap-meter', 'aria-label':'连接占用'});
  const registration = h('strong');
  const uptime = h('strong');
  const fields = [
    ['进程', t => 'Rust · PID ' + (t.runtime?.pid ?? '—')],
    ['工作线程', t => '游戏 ' + (t.runtime?.worker_threads ?? '—') + ' · 管理 ' + (t.runtime?.admin_worker_threads ?? '—')],
    ['服务端口', t => 'HTTP ' + (t.runtime?.http_port ?? '—') + ' · TCP ' + (t.runtime?.game_port ?? '—')],
    ['数据库', t => 'PostgreSQL ' + (t.database?.version ?? '—')],
    ['游戏连接池', t => {
      const p = t.persistence || {};
      return '已建 ' + fmtNum(p.game_pool_size) + ' · 空闲 ' + fmtNum(p.game_pool_idle) + ' · 上限 ' + fmtNum(p.game_pool_limit);
    }],
    ['数据库大小', t => {
      const size = t.database?.total_bytes ?? t.storage?.total_bytes;
      return bytes(size) + ' · 锁等待 ' + fmtNum(t.database?.lock_waiters);
    }],
    ['系统资源', t => '逻辑 CPU ' + fmtNum(t.runtime?.logical_cpus) + ' · 密码线程 ' + fmtNum(t.runtime?.password_workers)],
    ['数据库事务', t => '提交 ' + fmtNum(t.database?.committed_transactions) + ' · 回滚 ' + fmtNum(t.database?.rolled_back_transactions)],
    ['接入限制', t => '连接拒绝 ' + fmtNum(t.network?.admission_rejections) + ' · TLS 拒绝 ' + fmtNum(t.network?.tls_admission_rejections)],
  ].map(([label, read]) => ({label, read, value:h('dd')}));
  const node = h('details','runtime-details',
    h('summary', null,
      status,
      h('span','cap-bar-wrap', '连接', usage, meter),
      h('span','runtime-value','运行时长', uptime),
      h('span','runtime-value','账号注册', registration),
      h('span','runtime-toggle','运行详情')
    ),
    h('dl', 'runtime-strip', ...fields.map(f => h('div', null, h('dt', null, f.label), f.value)))
  );
  function update(t) {
    const {used, limit} = t.capacity || {};
    const lifecycle = t.status?.lifecycle;
    const tone = lifecycle === 'running' ? 'ok' : !lifecycle || ['stopping','busy'].includes(lifecycle) ? 'warn' : 'danger';
    const mode = t.runtime?.registration;
    const cls = 'tag ' + tone;
    if (status.className !== cls) status.className = cls;
    setText(status, LIFECYCLE_LABELS[lifecycle] || lifecycle || '未知');
    setText(registration, mode === 'open' ? '开放' : mode === 'closed' ? '关闭' : '未知');
    setText(uptime, fmtDuration(t.runtime?.uptime_seconds));
    setText(usage, fmtNum(used) + ' / ' + fmtNum(limit));
    const valid = limit > 0 && measured(used);
    if (meter.hidden !== !valid) meter.hidden = !valid;
    if (valid) {
      if (meter.max !== limit) meter.max = limit;
      if (meter.value !== Math.min(used, limit)) meter.value = used;
      meter.classList.toggle('warn', used >= limit * .9);
      meter.setAttribute('aria-valuetext', `已连接 ${used}，上限 ${limit}`);
    }
    for (const field of fields) setText(field.value, field.read(t));
  }
  function markStale() {
    status.className = 'tag warn';
    setText(status, '上次采样');
  }
  return {node, update, markStale};
}

export function metricsView(link) {
  const pending = h('span', {class:'tag warn', hidden:true}, '待审');
  const cells = [
    ['在线角色', 'duty', 'online'],
    ['注册账号', 'players', 'directory'],
    ['社区举报', 'moderation', 'reports', pending],
    ['游戏数据库', 'settings'],
    ['邮件批次', 'rewards', 'history'],
    ['在线公告', 'notices'],
  ].map(([label, route, tab, badge]) => {
    const value = h('b','kpi-val');
    const note = h('span','kpi-sub');
    const cls = badge ? 'kpi-cell tone-rose' : 'kpi-cell';
    const control = link(route, cls + ' interactive', {tab});
    const node = control || h('div',cls);
    node.append(h('span','kpi-heading',h('span','kpi-label',label), badge,
      control && h('span',{class:'kpi-arrow','aria-hidden':'true'},'↗')), value, note);
    return {node, value, note};
  });
  const node = h('section', {class:'kpi-strip','aria-label':'区服指标'}, ...cells.map(c => c.node));
  function update(t) {
    const s = t.status || {}, c = t.counts || {}, db = t.database || {};
    const size = db.total_bytes ?? t.storage?.total_bytes;
    const accounts = s.accounts ?? c.accounts;
    const ratio = accounts && s.characters != null ? ' · ' + Math.round(s.characters * 100 / accounts) + '%' : '';
    const values = [
      [fmtNum(c.online ?? c.online_characters), '当前连接 ' + fmtNum(t.capacity?.used)],
      [fmtNum(accounts), '已建角 ' + fmtNum(s.characters) + ratio],
      [fmtNum(c.pending_reports), '结案 ' + fmtNum(c.resolved_reports) + ' · 照片 ' + fmtNum(c.photos)],
      [bytes(size), '锁等待 ' + fmtNum(db.lock_waiters)],
      [fmtNum(c.mail_batches), '有效签发码 ' + fmtNum(c.active_codes) + ' / ' + fmtNum(c.total_codes)],
      [fmtNum(c.active_notices), 'GM 授权 ' + fmtNum(c.gm_grants)],
    ];
    const hidePending = !(c.pending_reports > 0);
    if (pending.hidden !== hidePending) pending.hidden = hidePending;
    values.forEach(([value, note], i) => {
      setText(cells[i].value, value);
      setText(cells[i].note, note);
      cells[i].node.classList.toggle('wide-value',value.length > 9);
    });
  }
  return {node, update};
}

export function worldView(link) {
  function row(title, ...actions) {
    const badge = h('span', 'tag');
    const note = h('p','world-row-desc');
    const main = h('div','world-row-main', h('h3','world-row-title',title,badge), note);
    const node = h('div','world-row', main, h('div','row-actions', ...actions));
    return {node, main, badge, note};
  }
  const stage = row('海上舞台', link('world','ghost-btn xs',{tab:'plaza'},'配置舞台'));
  const pools = row('招募卡池', link('gacha','ghost-btn xs',{},'管理卡池'));
  const calendar = row('活动与祈愿树',
    link('events','ghost-btn xs',{},'活动排期'),
    link('world','ghost-btn xs',{tab:'blessings'},'祈愿树'));
  const feed = row('公告与版本', link('notices','ghost-btn xs',{},'查看公告'));
  const cloud = h('div', 'pill-cloud');
  pools.main.append(cloud);
  const rows = h('div','world-rows', stage.node, pools.node, calendar.node, feed.node);
  const unavailable = h('p','panel-body overview-empty','本次未返回世界排期，请稍后刷新。');
  const node = h('section','panel world-panel',
    h('div','panel-head', h('h2',null,'世界排期'), h('span','muted-note','北京时间')),
    rows,unavailable);
  let poolLabels;
  function update(t) {
    const w = t.world || {};
    const {plaza, events, blessings} = w;
    rows.hidden = !t.world;
    unavailable.hidden = !!t.world;
    if (!t.world) return;
    const active = Array.isArray(w.enabled_pools) ? w.enabled_pools : [];
    setText(stage.badge, plaza ? '自定义' : '默认');
    setText(stage.note, plaza
      ? `${plaza.theme_name || '未命名舞台'} · 街机 ${plaza.arcade_name || '—'} · ${fmtNum(plaza.activities_count)} 个入口\n${plaza.opens_at || '—'} 至 ${plaza.closes_at || '—'}`
      : '按客户端默认排期轮换');
    setText(pools.badge, Array.isArray(w.enabled_pools)
      ? '开启 ' + active.length + ' / ' + (w.configured_pools ?? active.length) : '未采集');
    setText(pools.note, '角色池 ' + active.filter(p=>p.actor).length + ' 期 · 累计招募 ' + fmtNum(t.counts?.gacha_draws) + ' 次');
    const labels = active.slice(0,8).map(p => [p.name || '未命名卡池',p.actor].filter(Boolean).join(' · '));
    if (active.length > 8) labels.push('另 ' + (active.length - 8) + ' 期');
    if (!poolLabels || labels.length !== poolLabels.length || labels.some((label,i) => label !== poolLabels[i])) {
      cloud.replaceChildren(...labels.map(label => h('span','tag',label)));
      poolLabels = labels;
    }
    const total = (events?.total || 0) + (blessings?.total || 0);
    setText(calendar.badge, total ? '自定义 ' + total + ' 项' : '默认');
    setText(calendar.note, total
      ? `活动开启 ${events?.enabled || 0} / ${events?.total || 0} · 祈愿树开启 ${blessings?.enabled || 0} / ${blessings?.total || 0}`
      : '使用默认活动和祈愿树排期');
    setText(feed.badge, w.release?.version != null ? '客户端 v' + w.release.version : '未托管更新包');
    const notices = Array.isArray(w.recent_notices) ? w.recent_notices.map(n=>n.title).filter(Boolean) : [];
    setText(feed.note, notices.join(' · ') || '暂无在线公告');
  }
  return {node, update};
}

function playerRow(p, link) {
  const copy = p.uid && h('button', {type:'button', class:'uid-link mono',
    title:'点击复制 UID', onClick:()=>copyText(p.uid, '已复制 UID ' + p.uid)}, 'UID ' + p.uid);
  return h('li','recent-player',
    h('div','recent-name',
      h('div','player-primary', h('strong',null,p.nickname || '未建角色'),
        p.is_online && h('span','tag ok','在线'), p.is_gm && h('span','tag accent','GM')),
      h('div','player-meta',h('span',null,p.username),copy || h('span',null,'待进图'))),
    h('div','recent-activity',
      p.level ? 'Lv.' + p.level + ' / W' + (p.world_level ?? 0) : '—',
      h('span','muted-note',fmtPlayerActivity(p))),
    h('div','row-actions',
      link('rewards','ghost-btn xs',{tab:'mail', recipient:p.username},'发信'),
      link('players','ghost-btn xs',{tab:'directory', query:p.username},'管理')));
}

export function playersView(link) {
  const list = h('ul','recent-players');
  const empty = h('p','panel-body muted-note overview-empty');
  const node = h('section','panel players-panel',
    h('div','panel-head', h('h2',null,'近期活跃角色'),
      link('players','ghost-btn xs',{tab:'directory'},'全部玩家 →')),
    list, empty);
  let previous = [];
  let deferred;
  function update({recent_players:players}) {
    const rows = Array.isArray(players) ? players : [];
    if (!rows.length) setText(empty, players == null ? '本次未返回活跃角色列表。' : '暂无玩家记录。玩家进入游戏后会出现在这里。');
    const keys = rows.map(p => JSON.stringify([p.username,p.uid,p.nickname,p.is_online,p.is_gm,p.level,p.world_level,p.last_active_time]));
    if (previous.length === keys.length && previous.every((key,i)=>key === keys[i])) {
      deferred = null;
      return;
    }
    // Re-sorting under a focused row could retarget an operator's next action.
    if (list.contains(document.activeElement)) {
      deferred = rows;
      return;
    }
    deferred = null;
    rows.forEach((p,i) => {
      if (previous[i] === keys[i]) return;
      const row = playerRow(p,link);
      if (list.children[i]) list.children[i].replaceWith(row);
      else list.append(row);
    });
    while (list.children.length > rows.length) list.lastElementChild.remove();
    empty.hidden = rows.length > 0;
    previous = keys;
  }
  list.addEventListener('focusout', () => queueMicrotask(() => {
    if (deferred && node.isConnected) update({recent_players:deferred});
  }));
  return {node, update};
}

function loads(t) {
  const p = t.persistence || {};
  const busy = measured(p.game_pool_size) && measured(p.game_pool_idle) && p.game_pool_idle <= p.game_pool_size
    ? p.game_pool_size - p.game_pool_idle : null;
  return [
    [t.capacity?.used, t.capacity?.limit],
    [busy, p.game_pool_limit],
    [p.chat_queued_commands_and_publications, p.chat_queue_slots],
  ];
}

function capacityRow(label, hint) {
  const ratio = h('strong');
  const reading = h('span','load-count');
  const bar = h('progress', {'aria-label':label});
  const node = h('div',{class:'load-row',title:hint},
    h('span','load-label',label), bar, reading, ratio);
  function update([used,limit]) {
    const valid = measured(used) && measured(limit) && limit > 0;
    node.dataset.level = !valid ? 'missing' : used >= limit ? 'full' : used >= limit * .9 ? 'high' : 'normal';
    setText(reading, fmtNum(used) + ' / ' + fmtNum(limit));
    bar.hidden = !valid;
    if (!valid) return setText(ratio,'—');
    const percent = used * 100 / limit;
    setText(ratio, percent > 0 && percent < 1 ? '<1%' : Math.floor(percent) + '%');
    bar.max = limit;
    bar.value = Math.min(used,limit);
    bar.setAttribute('aria-valuetext', reading.textContent);
  }
  return {node,update};
}

function svg(name, attrs) {
  const node = document.createElementNS('http://www.w3.org/2000/svg', name);
  for (const [key,value] of Object.entries(attrs)) node.setAttribute(key, value);
  return node;
}

// Only samples from this mounted overview are retained. Positions come from actual
// timestamps, not the configured refresh interval. Missing samples interrupt a line.
function historyView(clock) {
  const series = ['游戏连接','在线角色','数据库占用','聊天队列'];
  const select = h('select',{'aria-label':'选择趋势指标'},
    ...series.map((label,i)=>h('option',{value:i},label)));
  const summary = h('span','trend-reading');
  const chart = h('div',{class:'trend-chart',role:'slider',tabindex:0,'aria-valuemin':1,
    'aria-describedby':'trend-help'});
  const tip = h('span',{id:'trend-help',class:'sr'},'左右方向键逐次查看，Home 和 End 跳到首尾');
  const empty = h('p','overview-empty');
  const node = h('div',{class:'trend-view',hidden:true},
    h('div','trend-tools',select,summary),chart,empty,tip);
  let samples = [];
  let interrupted = false;
  let selectedAt;
  let cursor;
  chart.addEventListener('pointerdown', event=>cursor?.point(event.clientX));
  chart.addEventListener('pointermove', event=>{
    if (event.pointerType === 'mouse') cursor?.point(event.clientX);
  });
  chart.addEventListener('pointerleave', ()=>{
    if (document.activeElement !== chart) cursor?.reset();
  });
  chart.addEventListener('blur', ()=>cursor?.reset());
  chart.addEventListener('keydown', event=>{
    if (!cursor || !['Home','End','ArrowLeft','ArrowRight','ArrowDown','ArrowUp'].includes(event.key)) return;
    event.preventDefault();
    cursor.move(event.key);
  });
  function draw() {
    const key = Number(select.value);
    const points = samples.filter(item=>measured(item.values[key]));
    const latest = points.at(-1);
    const ready = points.length >= 2;
    chart.hidden = !ready;
    empty.hidden = ready;
    if (!ready) {
      cursor = null;
      selectedAt = null;
      setText(empty, latest ? '已记录一次。再次刷新或开启自动刷新后即可比较。' : '暂未采集此指标。');
      setText(summary, latest ? '首次 ' + fmtNum(latest.values[key]) : '—');
      return;
    }
    const high = Math.max(...points.map(p=>p.values[key]));
    const step = 10 ** Math.max(0,Math.floor(Math.log10(high || 1)) - 1);
    const max = Math.max(1, Math.ceil(high / step) * step);
    const start = samples[0].at;
    const end = samples.at(-1).at;
    const current = samples.at(-1).values[key];
    const description = '最近 ' + fmtNum(current) + ' · 峰值 ' + fmtNum(high) + ' · ' + points.length + ' 次';
    const stamp = at => clock.format(at) + (end - start < 1000 ? '.' + String(at % 1000).padStart(3,'0') : '');
    const plot = svg('svg',{viewBox:'0 0 500 80',preserveAspectRatio:'none','aria-hidden':'true'});
    plot.append(svg('path',{class:'trend-lines',d:'M0 6H500 M0 40H500 M0 74H500'}));
    let line = '', connected = false;
    const dots = [];
    for (const sample of samples) {
      const value = sample.values[key];
      if (!measured(value)) { connected = false; continue; }
      const x = 5 + 490 * (sample.at - start) / (end - start);
      const y = 74 - 68 * value / max;
      line += (connected && !sample.gap ? 'L' : 'M') + x + ' ' + y;
      const dot = svg('circle',{cx:x,cy:y,r:sample === latest ? 4 : 2.8});
      const title = svg('title',{});
      title.textContent = stamp(sample.at) + ' · ' + fmtNum(value);
      dot.append(title);
      dots.push(dot);
      connected = true;
    }
    const mark = svg('path',{class:'trend-marker'});
    plot.append(mark, svg('path',{class:'trend-path',d:line}), ...dots);
    chart.setAttribute('aria-label', series[key] + '，北京时间 ' + stamp(start) + ' 至 ' + stamp(end) + '，' + description);
    chart.setAttribute('aria-valuemax',points.length);
    function read(index,preview=true) {
      const sample = points[index];
      const label = stamp(sample.at) + ' · ' + fmtNum(sample.values[key]);
      selectedAt = preview ? sample.at : null;
      setText(summary, preview ? label + ' · 峰值 ' + fmtNum(high) : description);
      chart.setAttribute('aria-valuenow',index+1);
      chart.setAttribute('aria-valuetext',label);
      mark.setAttribute('d',preview ? 'M' + dots[index].getAttribute('cx') + ' 0V80' : '');
      dots.forEach((dot,i)=>dot.classList.toggle('selected',preview && i===index));
    }
    const index = () => points.findIndex(p=>p.at === selectedAt);
    cursor = {
      reset:()=>read(points.length-1,false),
      move(key) {
        const from = index() === -1 ? points.length-1 : index();
        const delta = key==='ArrowLeft' || key==='ArrowDown' ? -1 : 1;
        read(key==='Home' ? 0 : key==='End' ? points.length-1 : Math.max(0,Math.min(points.length-1,from+delta)));
      },
      point(x) {
        const box = plot.getBoundingClientRect();
        const at = start + (end-start)*((x-box.left)*500/box.width-5)/490;
        const closest = points.reduce((best,p,i)=>Math.abs(p.at-at)<Math.abs(points[best].at-at)?i:best,0);
        if (index()!==closest) read(closest);
      },
    };
    if (index() >= 0) read(index());
    else cursor.reset();
    chart.replaceChildren(h('div','trend-scale',h('span',null,fmtNum(max)),h('span',null,'0')),plot,
      h('div','trend-times',h('time',null,stamp(start)),h('span',null,'北京时间'),h('time',null,stamp(end))));
  }
  function record(t, at, rows) {
    const previous = samples.at(-1);
    const {pid, uptime_seconds:uptime} = t.runtime || {};
    if (previous && (previous.pid !== pid || previous.uptime > uptime || at < previous.at)) samples = [];
    if (samples.at(-1)?.at === at) samples.pop();
    const values = [rows[0][0], t.counts?.online ?? t.counts?.online_characters, rows[1][0], rows[2][0]];
    samples.push({at,values,pid,uptime,gap:interrupted || at - previous?.at > 60000});
    interrupted = false;
    if (samples.length > 30) samples.shift();
    if (!node.hidden) draw();
  }
  select.addEventListener('change',draw);
  return {node,draw,record,interrupt:()=>{ interrupted = true; }};
}

function performanceView() {
  const groups = {
    requests: ['请求与心跳', {session_gate:'会话等待', dispatch:'消息处理', game_queue:'发送排队',
      socket_write:'批次写入', pong_queue:'心跳排队', pong_batch_flush:'心跳至批次结束'}],
    locks: ['房间锁', {movement_read_wait:'移动读取等锁', movement_read_held:'移动读取持锁',
      movement_apply_wait:'移动更新等锁', movement_apply_held:'移动更新持锁', attach_wait:'入房等锁', attach_held:'入房持锁'}],
    scene: ['进场与换线', {transfer_destination:'进入目标房间', scene_snapshot:'快照总耗时',
      snapshot_projection:'快照组装', snapshot_encode:'快照编码', snapshot_map_and_enqueue:'映射与入队', transfer_departure:'原房间清理'}],
    delivery: ['发送结果'],
    deck: ['枪战', {deck_active_late:'调度延迟', deck_check_lock_wait:'状态检查等锁',
      deck_tick_lock_wait:'更新等锁', deck_tick_work:'执行更新'}],
    save: ['位置存档', {checkpoint_scan:'定期扫描', checkpoint_sql:'分批写库', transfer_checkpoint:'换线存档'}],
    garden: ['家园', {furniture_room_wait:'房间等锁', furniture_begin:'开启事务',
      furniture_db_wait:'数据库等锁', furniture_commit:'提交事务', layout_prepare:'布局预处理'}],
  };
  const select = h('select',{'aria-label':'选择性能诊断组'},
    ...Object.entries(groups).map(([key,[label]])=>h('option',{value:key},label)));
  const table = h('table');
  const hint = h('p');
  const node = h('div',{class:'diagnostic-perf',hidden:true},
    h('div','perf-tools',select,h('span',null,'本进程累计')),table,hint);
  let performance, cache;
  function draw() {
    const group = select.value;
    const [label,metrics] = groups[group];
    const notes = [], rows = [];
    let headings;
    if (group === 'delivery') {
      const frames = performance?.delivery?.frames;
      const kinds = ['movement_1206','presence_1208','snapshot_1016','other'];
      headings = ['帧数','移动 1206','场景 1208','快照 1016','其他'];
      const counts = {attempted:'尝试', queued:'已入队', skipped:'跳过', rejected:'拒绝',
        flushed:'本机写出', write_failed:'写入失败', unconfirmed:'未确认'};
      for (const [key,name] of Object.entries(counts)) {
        const values = kinds.map(k=>frames?.[k]?.[key]);
        if (values.some(measured)) rows.push([name,...values.map(v=>measured(v) ? fmtNum(v) : '—')]);
      }
      if (rows.length) notes.push('计数并发更新，瞬时可能有差异。本机写出不代表对端已收到。未确认含在途帧和断开时未写出的帧。');
      const probe = performance?.delivery?.movement_probe;
      if (probe?.enabled) {
        notes.push('移动观测已开启，仍逐条发送。普通移动 ' + fmtNum(probe.ready_publications) +
          ' 次，其中已同时就绪 ' + fmtNum(probe.overlapping_publications) +
          ' 次。同一收件人写出候选 ' + fmtNum(probe.candidate_frames) +
          ' 帧，其中同批相邻 ' + fmtNum(probe.adjacent_frames) + ' 帧。');
      }
    } else {
      headings = ['阶段','P95 上界','P99 上界','样本数'];
      let few = false;
      for (const [key,name] of Object.entries(metrics)) {
        const sample = performance?.timings?.[key];
        if (!measured(sample?.samples)) continue;
        const {samples, one_in:rate} = sample;
        // A populated histogram with a null quantile reached the open-ended bucket.
        const bound = us => !samples ? '—' : us === null ? '超范围' : !measured(us) ? '—'
          : us < 1000 ? us + ' µs' : fmtNum(us / 1000) + ' ms';
        const low = samples > 0 && samples < 100;
        few ||= low;
        rows.push([h('span',null,name,rate>1 && h('small',null,'抽样 1/'+rate)),
          bound(sample.p95_le_us),bound(sample.p99_le_us),
          low ? h('span','has-pressure',fmtNum(samples)+'*') : fmtNum(samples)]);
      }
      if (few) notes.push('* 样本少于 100，分位值仅供参考。');
      if (group === 'garden' && cache) {
        notes.push(cache.capacity_bytes === 0 ? '布局缓存已关闭。' :
          '布局缓存 ' + bytes(cache.used_bytes) + ' / ' + bytes(cache.capacity_bytes) +
          ' · 预编码 ' + fmtNum(cache.prepared) + ' · 使用 ' + fmtNum(cache.served) +
          (measured(cache.reused) ? ' · 其中复用 ' + fmtNum(cache.reused) : '') +
          ' · 超预算 ' + fmtNum(cache.over_budget));
      }
    }
    table.hidden = !rows.length;
    table.setAttribute('aria-label',label);
    table.replaceChildren(h('thead',null,h('tr',null,...headings.map(v=>h('th',{scope:'col'},v)))),
      h('tbody',null,...rows.map(([name,...data])=>h('tr',null,h('th',{scope:'row'},name),...data.map(v=>h('td',null,v))))));
    if (!rows.length && !notes.length) notes.push('本次未返回该组指标。');
    hint.hidden = !notes.length;
    setText(hint,notes.join(' '));
  }
  select.addEventListener('change',draw);
  function update(t) {
    performance = t.network?.performance;
    cache = t.garden_cache;
    if (node.hidden && !performance && !cache) return;
    if (node.hidden && !performance) select.value = 'garden';
    node.hidden = false;
    draw();
  }
  return {node,update};
}

function diagnosticView(link) {
  const fields = [
    ['累计请求', t => fmtNum(t.runtime?.requests)],
    ['未实现请求', t => fmtNum(t.runtime?.unimplemented_requests)],
    ['累计拒接', t => fmtNum(t.network?.admission_rejections)],
    ['TLS 连接', t => fmtNum(t.network?.tls_connections)],
    ['待发数据', t => bytes(t.network?.shared_queued_output_bytes)],
    ['锁等待', t => fmtNum(t.database?.lock_waiters)],
  ].map(([name,read])=>({name,read,value:h('dd')}));
  const detail = h('details','diagnostic-details', h('summary',null,'慢请求与未实现消息'));
  const stages = [['session_gate','会话等待'],['dispatch','消息处理'],['pong_queue','心跳排队'],['socket_write','网络写入']];
  const rows = stages.map(([key,label])=>({key,label,value:h('dd')}));
  const missing = h('p','diagnostic-missing');
  const advice = h('p','diagnostic-advice');
  const performance = performanceView();
  detail.append(advice,h('p','muted-note','本进程中超过 100 ms 的次数及各阶段峰值'),
    h('dl','diagnostic-stages',...rows.map(row=>h('div',null,h('dt',null,row.label),row.value))),performance.node,missing);
  const node = h('section','panel diagnostic-panel',
    h('div','panel-head',h('h2',null,'网络与请求'),link('sakura','ghost-btn xs',{},'游戏线路 →')),
    h('dl','diagnostic-stats',...fields.map(f=>h('div',null,h('dt',null,f.name),f.value))),detail);
  function update(t) {
    performance.update(t);
    for (const field of fields) setText(field.value,field.read(t));
    fields.at(-1).value.classList.toggle('has-pressure', t.database?.lock_waiters > 0);
    const notes = [];
    for (const [i,[used,limit]] of loads(t).entries()) {
      if (!(limit > 0 && used >= limit * .9)) continue;
      notes.push([
        '连接余量 ' + fmtNum(Math.max(0,limit-used)) + '。对照在线角色和累计拒接值确认是否持续拥堵。',
        '游戏连接池接近上限。可在运行详情查看空闲连接和事务变化。',
        '聊天队列接近上限。检查待发数据及网络写入是否同时上升。',
      ][i]);
    }
    if (t.database?.lock_waiters > 0) notes.push('出现数据库锁等待。再次采样确认是否持续，再排查长事务。');
    advice.hidden = notes.length === 0;
    setText(advice,notes.join(' '));
    for (const row of rows) {
      const stage = t.network?.slow_stages?.[row.key];
      setText(row.value, stage ? fmtNum(stage.over_100ms) + ' 次 · ' + fmtNum(stage.peak_ms) + ' ms' : '—');
    }
    const list = t.runtime?.frequent_missing_requests;
    setText(missing, list?.length ? '高频未实现消息 · ' + list.slice(0,3).map(
      m => (m.name || '#' + m.id) + ' × ' + fmtNum(m.count)).join('，')
      : t.runtime?.unimplemented_requests === 0 ? '本进程未收到未实现请求。' : '暂无可列出的未实现消息。');
  }
  return {node,update,inspect:()=>{ detail.open = true; }};
}

export function operationsView(link, clock) {
  const diagnostics = diagnosticView(link);
  const history = historyView(clock);
  const gauges = [
    capacityRow('游戏连接','连接数 / 同时连接上限'),
    capacityRow('数据库连接','游戏连接池中正在使用的连接 / 连接池上限'),
    capacityRow('聊天队列','排队命令和待发布消息 / 队列总槽位'),
  ];
  const rows = h('div','load-rows',...gauges.map(g=>g.node));
  const now = h('button',{type:'button',onClick:()=>show(false)},'当前占用');
  const trend = h('button',{type:'button',onClick:()=>show(true)},'本页趋势');
  const title = h('h2',{tabindex:'-1'},'资源负载');
  const help = h('p','load-caption');
  const panel = h('section','panel load-panel',h('div','panel-head',title,
    h('div',{class:'load-switch',role:'group','aria-label':'负载视图'},now,trend)),rows,history.node,help);
  const node = h('div','overview-operations',panel,diagnostics.node);
  function show(collect) {
    rows.hidden = collect;
    history.node.hidden = !collect;
    trend.setAttribute('aria-pressed',String(collect));
    now.setAttribute('aria-pressed',String(!collect));
    setText(help,collect ? '本页最近 30 次采样。中断或间隔超过 60 秒时断开。' : '已用 / 上限，达到 90% 时提示。');
    if (collect) history.draw();
  }
  show(false);
  return {
    node,
    record(t, at) {
      node.dataset.state = 'current';
      const values = loads(t);
      values.forEach((value,i)=>gauges[i].update(value));
      history.record(t,at,values);
      diagnostics.update(t);
    },
    markStale() { node.dataset.state = 'stale'; history.interrupt(); },
    updateCapacity(t) { gauges[0].update([t.capacity.used,t.capacity.limit]); diagnostics.update(t); },
    inspect() { show(false); diagnostics.inspect(); title.focus(); },
  };
}
