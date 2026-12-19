// Charts use the server sample clock. All timestamps and day boundaries use Beijing time.
const beijing = new Intl.DateTimeFormat('zh-CN', {
  timeZone:'Asia/Shanghai', month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hourCycle:'h23'
});
export function when(seconds) {
  return seconds > 0 ? beijing.format(seconds * 1000) : '未采集';
}

export function bytes(value) {
  if (!Number.isFinite(value)) return '—';
  if (value === 0) return '0 B';
  let n = Math.abs(value), i = 0;
  while (n >= 1024 && i < 5) { n /= 1024; i++; }
  return (value < 0 ? '−' : '') + Number(n.toFixed(n >= 100 || !i ? 0 : n >= 10 ? 1 : 2))
    + ' ' + ['B','KiB','MiB','GiB','TiB','PiB'][i];
}

export function sum(points) {
  let value = null;
  for (const [,used] of points) if (Number.isFinite(used)) value=(value ?? 0)+used;
  return value;
}

export function buckets(line, days = false) {
  if (!line?.traffic_at) return [];
  const span = days ? 86400 : 3600;
  const count = days ? 7 : 24;
  const tz = 8 * 3600;
  const start = (Math.floor((line.traffic_at + tz) / span) - count + 1) * span - tz;
  const slots = Array.from({length:count}, (_,i) => {
    const label=when(start + i * span);
    return [days ? label.split(' ')[0] : label, null];
  });
  for (const [time,used] of line.traffic) {
    const i = Math.floor((time - start) / span);
    if (i >= 0 && i < count && Number.isFinite(used)) slots[i][1]=(slots[i][1] ?? 0) + used;
  }
  return slots;
}

export function health(line) {
  if (line.restricted) return ['bad','受限'];
  return line.online ? ['good','在线'] : ['bad','离线'];
}

export function loadSummary(lines) {
  return {
    online:lines.filter(l=>l.online && !l.restricted).length,
    marked:lines.filter(l=>l.maintenance).length,
    blocked:lines.filter(l=>l.restricted).length
  };
}
