import { h, fmtTime, notify, state, readScope } from '../../api.js';
import { mountBanners } from './banners.js';
import { mountDelivery } from './delivery.js';

export async function renderNoticesHub(host, ctx, opts = {}) {
  const api = ctx.api;
  const can = name => Boolean(state.operations[name]);
  let before = null;
  const canList = can('maintenance.list');
  const canImportImages = state.identity?.role === 'root';
  const reads = readScope(ctx.signal);
  let composer = null;
  let releaseForm = null;

  const hasNotices = canList || can('notice.publish');
  const hasReleases = canList || can('release.publish');
  const delivery = h('section', 'panel');
  const content = h('div'), releases = h('div'), banners = h('section', 'panel'), mods = h('div');
  const publish = h('button', { type:'button', class:'solid-btn sm', onClick:() => compose() }, '+ 发布新公告');
  const reload = h('button', { type:'button', class:'ghost-btn sm', onClick:() => load() }, '刷新');
  const header = h('div', 'wb-header', h('h1', 'wb-title', '公告与版本分发'), h('div', 'wb-actions', publish, reload));
  const tabs = h('div', { class:'seg-tabs notice-tabs', role:'tablist', 'aria-label':'发布内容' });
  const sections = [
    hasNotices && ['notices', '登录公告', content],
    ['banner.publish','banner.list','update-warning'].some(can) && ['banners', '游戏横幅', banners],
    hasReleases && ['releases', '版本分发', releases],
    can('delivery.manage') && ['delivery', '下载限速', delivery],
    can('mod.publish') && ['mods', '受管 Mod', mods],
  ].filter(Boolean);
  let bannerPanel, modPanel, deliveryPanel, loaded = false;
  const buttons = sections.map(([id, title, panel], i) => {
    panel.id = 'publish-' + id;
    panel.setAttribute('role', 'tabpanel');
    panel.setAttribute('aria-labelledby', panel.id + '-tab');
    panel.hidden = true;
    return h('button', { class:'seg-tab', type:'button', role:'tab', id:panel.id + '-tab',
      'aria-controls':panel.id, onClick:() => select(i) }, title);
  });
  tabs.append(...buttons);
  tabs.hidden = sections.length < 2;
  tabs.onkeydown = event => {
    const current = buttons.indexOf(event.target);
    const n = sections.length;
    const next = {ArrowLeft:(current+n-1)%n, ArrowRight:(current+1)%n, Home:0, End:n-1}[event.key];
    if (current < 0 || next === undefined) return;
    event.preventDefault();
    buttons[next].focus();
    select(next);
  };
  host.replaceChildren(header, tabs, ...sections.map(s => s[2]));

  async function select(index) {
    ctx.selectTab?.(sections[index][0]);
    const [name] = sections[index];
    sections.forEach(([, , panel], i) => {
      buttons[i].setAttribute('aria-selected', String(index === i));
      buttons[i].tabIndex = index === i ? 0 : -1;
      panel.hidden = index !== i;
    });
    publish.hidden = name !== 'notices' || !can('notice.publish') || !canList;
    reload.hidden = !canList || !['notices','releases'].includes(name);
    if (tabs.getBoundingClientRect().top < 0) header.scrollIntoView({block:'start'});
    if (name !== 'delivery') deliveryPanel?.pause();
    if (name === 'banners') {
      bannerPanel ??= mountBanners(banners, ctx);
      return bannerPanel.resume();
    }
    bannerPanel?.pause();
    if (name === 'delivery') {
      deliveryPanel ??= mountDelivery(delivery, ctx);
      return deliveryPanel.resume();
    }
    if (name === 'mods') {
      modPanel ??= import('./mod-publish.js').then(module => {
        if (!ctx.signal.aborted) return module.mountPublisher(mods, ctx);
      });
      return modPanel;
    }
    if (!loaded) await load();
  }

  let feedData = { notices: [], release: null };

  async function load() {
    if (!canList) { loaded = true; draw(); return; }
    const signal = reads.next();
    try {
      const next = await api('maintenance.list', { limit: 30, before: before || undefined }, {signal});
      if (signal.aborted) return;
      loaded = true;
      feedData = next;
      draw();
    } catch (err) {
      if (!signal.aborted) notify(err.message, 5000, 'danger');
    }
  }

  function compose(notice) {
    if (composer?.inert) return;
    if (composer && composer.dataset.id === String(notice?.id || '')) {
      composer.querySelector('input').focus();
      return;
    }
    if (composer && !window.confirm('放弃正在编辑的公告草稿？')) return;
    composer = buildNoticeForm(notice);
    draw();
    composer.querySelector('input').focus();
  }

  function buildNoticeForm(editingNotice) {
    const isEdit = !!editingNotice;
    const titleInput = h('input', { type: 'text', id: 'field-title', required: true, value: editingNotice?.title || '', placeholder: '输入公告标题…' });
    const bodyInput = h('textarea', { id: 'field-body', rows: '5', required: true, placeholder: '输入公告正文（纯文本，支持多段落换行）…' }, editingNotice?.content || '');
    const imgInput = h('textarea', { id: 'field-images', class: 'mono', rows: '2', placeholder: '可选：每行填写 1 个宿主机本地图片路径（最多 4 张，自动转 PNG 入库）' });
    const clearCheck = h('input', { type: 'checkbox', id: 'clear-images' });
    if (isEdit) {
      clearCheck.onchange = () => { imgInput.disabled = clearCheck.checked; };
    }
    const submitBtn = h('button', { type: 'submit', class: 'solid-btn sm' }, isEdit ? '保存公告修改' : '立即发布公告');

    const form = h('form', { class:'drawer', dataset:{ id:editingNotice?.id || '' } },
      h('div', 'toolbar',
        h('strong', null, isEdit ? `编辑公告 #${editingNotice.id}` : '撰写新公告'),
        isEdit && editingNotice.images?.length > 0 && h('span', 'tag', `当前含附图 ${editingNotice.images.length} 张`)
      ),
      h('div', 'field-grid',
        h('label', 'field span-2', h('span', null, '公告标题 *'), titleInput),
        h('label', 'field span-2', h('span', null, '公告正文 *'), bodyInput),
        canImportImages && h('label', 'field span-2', h('span', null, isEdit ? '替换附图路径（留空保持原附图不变）' : '本地附图路径（可选，最多 4 张）'), imgInput),
        isEdit && editingNotice.images?.length > 0 && h('label', 'check-line span-2', clearCheck, h('span', null, '移除该公告的全部附图'))
      ),
      h('div', 'preset-chips',
        submitBtn,
        h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => { composer = null; draw(); } }, '取消')
      )
    );

    form.onsubmit = async e => {
      e.preventDefault();
      if (form.inert) return;
      form.inert = submitBtn.disabled = true;
      try {
        const lines = canImportImages ? imgInput.value.split(/\r?\n/).map(s => s.trim()).filter(Boolean) : [];
        if (isEdit) {
          const payload = { id: editingNotice.id, title: titleInput.value.trim(), body: bodyInput.value };
          if (clearCheck.checked) payload.images = [];
          else if (lines.length) payload.images = lines;
          await api('notice.edit', payload);
          notify(`公告 #${editingNotice.id} 修改已保存`);
        } else {
          const payload = { title: titleInput.value.trim(), body: bodyInput.value };
          if (lines.length) payload.images = lines;
          await api('notice.publish', payload);
          before = null;
          notify('新公告已发布上线');
        }
        composer = null;
        form.remove();
        await load();
      } catch (err) {
        notify(err.message);
        form.inert = submitBtn.disabled = false;
      }
    };
    return form;
  }

  function buildReleaseForm() {
    const verInput = h('input', { type: 'text', class: 'mono', placeholder: '例如 1.1.13', required: true });
    const fileInput = h('input', { type: 'text', class: 'mono', placeholder: '宿主机上的压缩包路径 (.zip/.7z/.exe)', required: true });
    const shaInput = h('input', { type: 'text', class: 'mono', pattern: '[a-fA-F0-9]{64}', placeholder: '完整 64 位 SHA-256 摘要', required: true });
    const notesInput = h('textarea', { rows: '3', placeholder: '版本更新说明…', required: true });
    const pubBtn = h('button', { type: 'submit', class: 'solid-btn sm' }, '校验并发布版本');

    const form = h('form', 'drawer',
      h('strong', null, '发布客户端更新包'),
      h('div', 'field-grid',
        h('label', 'field', h('span', null, '版本号 *'), verInput),
        h('label', 'field', h('span', null, '宿主机文件路径 *'), fileInput),
        h('label', 'field span-2', h('span', null, 'SHA-256 校验值 *'), shaInput),
        h('label', 'field span-2', h('span', null, '更新说明 *'), notesInput)
      ),
      h('div', 'preset-chips',
        pubBtn,
        h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => { releaseForm = null; draw(); } }, '取消')
      )
    );
    form.onsubmit = async e => {
      e.preventDefault();
      if (form.inert) return;
      form.inert = pubBtn.disabled = true;
      try {
        await api('release.publish', {
          version: verInput.value.trim(),
          file: fileInput.value.trim(),
          sha256: shaInput.value.trim().toLowerCase(),
          notes: notesInput.value,
        });
        releaseForm = null;
        form.remove();
        notify('客户端版本包已校验并发布');
        await load();
      } catch (err) {
        notify(err.message);
        form.inert = pubBtn.disabled = false;
      }
    };
    return form;
  }

  function buildReleasePanel() {
    const rel = feedData.release;
    return h('aside', 'panel',
      h('div', 'panel-head',
        h('h2', null, '客户端版本托管'),
        h('div', 'row-actions',
          can('release.publish') && !releaseForm && h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => { releaseForm = buildReleaseForm(); draw(); } }, '发布新包'),
          rel && can('release.withdraw') && h('button', {
            type: 'button', class: 'danger-btn xs',
            onClick: async event => {
              if (!window.confirm(`确认撤回当前托管的客户端版本 v${rel.version}？`)) return;
              const button = event.currentTarget;
              button.disabled = true;
              try {
                await api('release.withdraw', { version: rel.version });
                notify(`已撤回客户端版本 v${rel.version}`);
                await load();
              } catch (err) {
                notify(err.message);
                if (err.status === 409) await load();
              } finally { button.disabled = false; }
            },
          }, '撤回版本')
        )
      ),
      h('div', 'panel-body',
        releaseForm,
        rel
          ? h('dl', 'kv-list',
              h('div', 'kv-row', h('dt', null, '当前版本'), h('dd', 'mono', `v${rel.version}`)),
              h('div', 'kv-row', h('dt', null, '文件名'), h('dd', 'mono', rel.filename)),
              h('div', 'kv-row', h('dt', null, '体积'), h('dd', 'mono', `${(Number(rel.size) / 1048576).toFixed(2)} MiB`)),
              h('div', 'kv-row', h('dt', null, '发布时间'), h('dd', 'mono', fmtTime(rel.published))),
              h('div', 'kv-row', h('dt', null, 'SHA-256'), h('dd', 'mono', `${rel.sha256.slice(0, 16)}…`)),
              h('div', 'kv-row', h('dt', null, '说明'), h('dd', null, rel.notes))
            )
          : h('p', 'muted-note', canList ? '当前未托管客户端更新包。' : '可在此发布新的客户端更新包。')
      )
    );
  }

  function draw() {
    if (hasReleases) releases.replaceChildren(buildReleasePanel());
    if (!canList) {
      if (hasNotices) content.replaceChildren(composer ??= buildNoticeForm());
      return;
    }
    const notices = feedData.notices || [];
    const noticesPanel = h('section', 'panel',
      h('div', 'panel-head',
        h('h2', null, `在线公告列表（当前页 ${notices.length} 篇，客户端展示最新 12 篇）`),
        before && h('button', { type: 'button', class: 'ghost-btn xs', onClick: () => { before = null; load(); } }, '返回最新')
      ),
      h('div', 'panel-body',
        composer,
        notices.length === 0
          ? h('p', 'muted-note', '暂无已发布公告。')
          : h('div', 'world-rows',
              ...notices.map(n =>
                h('div', 'world-row',
                  h('div', 'world-row-main',
                    h('div', 'world-row-title',
                      h('span', 'mono muted-note', `#${n.id}`),
                      h('strong', null, n.title),
                      n.images?.length > 0 && h('span', 'tag accent', `附图 ${n.images.length}`)
                    ),
                    h('small', 'mono muted-note', fmtTime(n.published)),
                    h('p', { class: 'world-row-desc', style: undefined }, n.content)
                  ),
                  h('div', 'row-actions',
                    can('notice.edit') && h('button', {
                      type: 'button', class: 'ghost-btn xs',
                      onClick: () => compose(n),
                    }, '编辑'),
                    can('notice.withdraw') && h('button', {
                      type: 'button', class: 'danger-btn xs',
                      onClick: async event => {
                        if (!window.confirm(`确认撤回公告「${n.title}」？`)) return;
                        const button = event.currentTarget;
                        button.disabled = true;
                        try {
                          await api('notice.withdraw', { id: n.id });
                          if (composer?.dataset.id === String(n.id)) composer = null;
                          notify('公告已撤回');
                          await load();
                        } catch (err) { notify(err.message); }
                        finally { button.disabled = false; }
                      },
                    }, '撤回')
                  )
                )
              )
            )
      ),
      notices.length === 30 && h('div', 'panel-foot',
        h('span', 'muted-note', '分页浏览历史公告'),
        h('button', { type: 'button', class: 'ghost-btn sm', onClick: () => { before = notices.at(-1).id; load(); } }, '加载更早公告')
      )
    );

    content.replaceChildren(noticesPanel);
  }

  if (sections.length) await select(Math.max(0, sections.findIndex(([key])=>key === opts.tab)));
}
