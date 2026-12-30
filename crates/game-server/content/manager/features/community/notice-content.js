import { h } from '../../api.js';

export const maxImages = 4;
export const maxBlocks = 32;
export const maxBytes = 4 * 1024 * 1024;
export const isText = block => typeof block?.text === 'string';
export const lengthOf = text => [...text].length;
export const bodyOf = blocks => blocks.filter(isText).map(b => b.text.trim()).filter(Boolean).join('\n\n');
export const imagesOf = blocks => blocks.filter(b => !isText(b));
export const imageName = block => block.file?.name || block.path?.split(/[\\/]/).pop() || '已发布图片';
const pathBytes = new TextEncoder();

export function contentOf(notice) {
  const text = { text:notice?.content || '' };
  const images = (notice?.images || []).map(asset => ({ asset }));
  if (!Array.isArray(notice?.blocks)) return [text, ...images];
  const parts = notice.blocks.map(b => isText(b) ? { text:b.text } : images[b?.image]);
  if (parts.some(b => !b) || !parts.some(isText) || imagesOf(parts).length !== images.length ||
      imagesOf(parts).some((b,i)=>b!==images[i]))
    return [text, ...images];
  return parts;
}

export function problem(title, blocks) {
  if (!title.trim()) return '请输入公告标题。';
  if (lengthOf(title.trim()) > 96) return '标题最多 96 个字。';
  if (/[<>\p{Cc}]/u.test(title)) return '标题不能包含尖括号、换行或控制字符。';
  if (blocks.length > maxBlocks) return '每篇公告最多 32 个段落和图片块。';
  const body = bodyOf(blocks);
  if (!body) return '请至少写一段公告正文。';
  if (blocks.some(b => isText(b) && !b.text.trim())) return '请填写空段落，或将它移除。';
  if (lengthOf(body) > 1600) return '正文连同段落间的换行最多 1600 个字。';
  if (/[<>\p{Cc}]/u.test(body.replaceAll('\n',''))) return '正文只支持纯文本和换行，请移除尖括号、制表符和控制字符。';
  const images = imagesOf(blocks);
  if (images.length > maxImages) return '每篇公告最多添加 4 张图片。';
  for (const { path } of images) {
    if (path !== undefined && (!/\.(png|jpe?g)$/i.test(path) ||
      /^(?:\\|\/\/)|:\/\/|\p{Cc}|(?:^|[\\/])\.\.[\\/]/u.test(path) ||
      path.replace(/^[a-z]:/i,'').includes(':') || pathBytes.encode(path).length >= 32768))
      return '请填写游戏服务器上的 PNG 或 JPEG 路径，不支持网络地址和上级目录。';
  }
  return '';
}

export async function localImage(file) {
  if (!file.size || file.size > maxBytes) throw Error('单张图片须大于 0 字节且不超过 4 MiB。');
  const head = new Uint8Array(await file.slice(0,24).arrayBuffer());
  const png = [137,80,78,71,13,10,26,10].every((b,i)=>head[i]===b);
  const jpeg = head[0]===255 && head[1]===216 && head[2]===255;
  if (!png && !jpeg) throw Error('请选择 PNG 或 JPEG 图片。');
  if (png && head.length===24) {
    const header = new DataView(head.buffer);
    if (header.getUint32(16)>4096 || header.getUint32(20)>4096)
      throw Error('图片宽高均不能超过 4096 像素。');
  }
  let bitmap;
  try { bitmap = await createImageBitmap(file); }
  catch { throw Error('无法读取图片，请检查文件是否完整。'); }
  try {
    const { width, height } = bitmap;
    if (!width || !height || width > 4096 || height > 4096)
      throw Error('图片宽高均不能超过 4096 像素。');
    // A small in-memory preview keeps the original file intact and needs no data: or blob: URLs.
    const scale = Math.min(1, 1000 / Math.max(width,height));
    const thumbnail = h('canvas',{width:Math.max(1,Math.round(width*scale)),height:Math.max(1,Math.round(height*scale))});
    thumbnail.getContext('2d').drawImage(bitmap,0,0,thumbnail.width,thumbnail.height);
    return { file, thumbnail, width, height, mime:png?'image/png':'image/jpeg' };
  } finally { bitmap.close(); }
}

async function upload(block,signal) {
  let response, json;
  try {
    response = await fetch('/admin/v1/notice-images',{
      method:'POST',headers:{'Content-Type':block.mime},body:block.file,
      credentials:'same-origin',cache:'no-store',redirect:'error',
      signal:AbortSignal.any([signal,AbortSignal.timeout(30000)])
    });
    json = await response.json();
  } catch {
    throw Error('图片未上传成功，请检查连接后重试。');
  }
  if (response.status === 401) document.dispatchEvent(new Event('manager-session-ended'));
  if (response.status === 403) document.dispatchEvent(new Event('manager-permissions-changed'));
  if (!response.ok || !json.ok || !/^[a-f0-9]{64}$/.test(json.result?.sha256)) {
    const reason = {401:'登录已失效。',403:'当前账号无权上传公告图片。',413:'图片超过服务器大小限制。',
      429:'图片处理繁忙，请稍后重试。'};
    throw Error(reason[response.status] || '服务器未接受这张图片，请检查文件格式和大小。');
  }
  return json.result.sha256;
}

export async function payloadOf(original,title,blocks,canImport,signal,progress) {
  const error=problem(title,blocks);
  if(error)throw Error(error);
  const images=imagesOf(blocks), saved=original?.images||[];
  let index=0;
  const payload={title:title.trim(),body:bodyOf(blocks),
    blocks:blocks.map(b=>isText(b)?{text:b.text.trim()}:{image:index++})};
  if(original)payload.id=original.id;
  // Omitting images preserves existing assets, including for delegated text edits.
  if(images.length===saved.length && images.every((b,i)=>b.asset===saved[i]))return payload;
  if(!canImport&&images.length)throw Error('当前账号无权替换公告图片。');
  payload.images=[];
  for(const [i,b] of images.entries()){
    signal.throwIfAborted();
    if(b.file){
      progress('正在上传第 '+(i+1)+' 张图片…');
      payload.images.push({sha256:await upload(b,signal)});
    }else if(b.path)payload.images.push(b.path);
    else payload.images.push({sha256:b.asset.sha256});
  }
  return payload;
}

export function picture(block) {
  const thumb = block.thumbnail;
  if (thumb) {
    const canvas = h('canvas',{width:thumb.width,height:thumb.height,role:'img','aria-label':imageName(block)});
    canvas.getContext('2d').drawImage(thumb,0,0);
    return canvas;
  }
  const digest = block.asset?.sha256;
  if (/^[a-f0-9]{64}$/.test(digest)) {
    return h('img',{alt:'公告附图',src:'/admin/v1/notice-images/'+digest,
      onError:e=>e.target.replaceWith(h('span','notice-placeholder','图片暂时无法预览'))});
  }
  return h('span','notice-placeholder',block.path?'服务器图片 · '+imageName(block):'图片暂时无法预览');
}

export function previewPane() {
  const title = h('h3');
  const article = h('article','notice-paper',title);
  const area = h('div','notice-viewport',article);
  const sizes = h('div',{class:'seg-tabs','aria-label':'预览宽度',role:'group'});
  for (const [mode,label] of [['wide','宽版'],['mobile','手机']]) {
    const button = h('button',{type:'button',class:'seg-tab','aria-pressed':String(mode==='wide'),onClick:()=>{
      area.classList.toggle('mobile',mode==='mobile');
      for (const item of sizes.children) item.setAttribute('aria-pressed',String(button===item));
    }},label);
    sizes.append(button);
  }
  const pane = h('aside','notice-preview',
    h('div','notice-row',h('strong',null,'阅读预览'),sizes),area,
    h('p','muted-note','图片按原比例预览，实际尺寸随客户端屏幕调整。旧版客户端先显示正文，再显示全部附图。'));
  const views = new WeakMap();
  function update(name,blocks) {
    title.textContent = name.trim() || '公告标题';
    const nodes = blocks.map(block=>{
      let view = views.get(block);
      if (!view) {
        view = isText(block) ? h('p') : h('figure',null,picture(block));
        views.set(block,view);
      }
      if (isText(block)) {
        view.classList.toggle('empty',!block.text.trim());
        view.textContent = block.text.trim() || '在编辑区输入正文后，这里会同步显示。';
      }
      return view;
    });
    if (nodes.length+1!==article.children.length || nodes.some((n,i)=>article.children[i+1]!==n))
      article.replaceChildren(title,...nodes);
  }
  return {pane,update};
}

export function showNotice(notice,signal) {
  const preview = previewPane();
  preview.update(notice.title,contentOf(notice));
  const box = h('dialog',{class:'panel notice-reader','aria-label':'预览在线公告'},
    h('header','panel-head',h('h2',null,'在线公告 #'+notice.id),
      h('button',{type:'button',class:'ghost-btn sm',onClick:()=>box.close()},'关闭')),
    h('div','panel-body',preview.pane));
  const close = ()=>box.close();
  signal.addEventListener('abort',close,{once:true});
  box.addEventListener('close',()=>{
    signal.removeEventListener('abort',close);
    box.remove();
  },{once:true});
  document.body.append(box);
  box.showModal();
}
