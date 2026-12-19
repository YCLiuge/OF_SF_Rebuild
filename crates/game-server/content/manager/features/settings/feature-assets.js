import { h, state } from '../../api.js';

const number = new Intl.NumberFormat('zh-CN', { maximumFractionDigits: 1 });
const size = n => number.format(n / 1048576) + ' MiB';
const titles = { 'hidden-role-portraits': '隐藏角色立绘', 'phone-case-previews': '手机壳预览', 'zongzi-wheel': '粽子转盘' };

// The public resource plan and the operator catalog describe the same
// immutable revision. Inspect metadata here without downloading game assets.
export function featureAssets(catalog, ctx) {
  const data = catalog?.feature_assets;
  const published = data?.published ?? data?.available;
  const heading = h('div', 'panel-head', h('h2', null, '区服特色资源'), h('span', 'tag ' + (data?.available ? 'ok' : 'warn'),
    published ? (data.file_count ? '已发布' : '已停用') : '待发布'));
  const panel = h('section', 'panel feature-assets', heading);
  const body = h('div', 'panel-body');
  panel.append(body);
  if (ctx && state.operations['resources.features.reload']) {
    const result = h('p', { role: 'status', class: 'form-feedback' });
    const publish = h('button', {
      type: 'button', class: 'ghost-btn sm', onClick: async () => {
        if (publish.disabled || !window.confirm('从服务器的特色资源目录发布新清单？')) return;
        publish.disabled = true; result.textContent = '';
        try {
          await ctx.api('resources.features.reload', {});
          const latest = await ctx.api('resources.catalog');
          if (!panel.isConnected) return;
          const next = featureAssets(latest, ctx);
          panel.replaceWith(next); next.querySelector('button')?.focus();
          next.querySelector('[role=status]').textContent = data?.revision === latest.feature_assets?.revision ? '已检查，当前为最新清单。' : '新区服资源清单已发布。';
        } catch (err) { result.textContent = err.message; }
        finally { publish.disabled = false; }
      }
    }, '从服务器目录发布');
    heading.append(publish);
    panel.append(result);
  }
  if (!published) {
    body.append(h('p', 'muted-note', '当前区服尚未发布特色资源包。'));
    return panel;
  }
  const numbered = Array.isArray(data.packs) ? data.packs : [];
  body.append(h('div', 'asset-totals', h('strong', null, numbered.length + ' 个资源包'),
    h('span', null, data.file_count + ' 个文件'), h('span', null, size(data.bytes))));
  for (const pack of numbered) {
    const files = pack.files || [];
    const details = h('details', 'asset-pack', h('summary', null, h('strong', null, titles[pack.id] || pack.title || pack.id),
      h('span', 'muted-note', files.length + ' 个文件 · ' + size(files.reduce((n, f) => n + f.size, 0)))));
    details.append(h('ul', null, ...files.map(file => h('li', null, h('span', 'mono', file.name), h('span', null, size(file.size))))));
    body.append(details);
  }
  body.append(h('details', 'asset-pack', h('summary', null, '发布指纹（SHA-256）'), h('code', null, data.revision)));
  return panel;
}
