import { h, notify } from '../../api.js';
import { maxImages, maxBlocks, isText, imagesOf, lengthOf, bodyOf, contentOf, problem, localImage,
  imageName, picture, previewPane, payloadOf } from './notice-content.js';

const button = (label,onClick,props={}) => h('button',{type:'button',class:'ghost-btn sm',onClick,...props},label);
const note = text => h('p','muted-note',text);

export function createComposer(ctx, original, { canImportImages, cancel, save, reveal }) {
  const editing = Boolean(original);
  const blocks = contentOf(original);
  const initialImages = imagesOf(blocks);
  const preview = previewPane();
  const title = h('input',{type:'text',id:'field-title',required:true,value:original?.title||'',
    placeholder:'输入玩家看到的标题',onInput:changed,
    onKeydown:e=>{
      if(e.key==='Enter'&&!e.isComposing){e.preventDefault();editor.querySelector('textarea')?.focus();}
    }});
  const titleCount = h('small');
  const totals = h('span','muted-note');
  const editor = h('div','notice-blocks');
  const status = h('p',{class:'notice-status',role:'status'});
  const badge = h('span','tag');
  const paths = h('textarea',{id:'field-images',rows:2,class:'mono',
    placeholder:'每行填写一个游戏服务器上的本地图片路径',onInput:changed});
  const clear = h('input',{type:'checkbox',id:'clear-images',onChange:()=>{
    paths.disabled=clear.checked; draw();
  }});
  const picker = h('input',{type:'file',accept:'image/png,image/jpeg',multiple:true,
    hidden:true,'aria-label':'选择公告图片',onChange:()=>{
      const files = Array.from(picker.files);
      picker.value='';
      importFiles(files,destination);
    }});
  const submit = h('button',{type:'submit',class:'solid-btn'},editing?'保存公告修改':'立即发布公告');
  // The workbench's generic save action only navigates to the final review here.
  const dirtyLabels = [['dirty-text','公告草稿尚未提交'],['dirty-save','查看提交区']].map(([id,label])=>{
    const node=document.getElementById(id), original=node.textContent;
    return active=>{node.textContent=active?label:original;};
  });
  let dirty=false, disposed=false, busy=false, destination, fileSerial=0;
  const snapshot = () => JSON.stringify([title.value,clear.checked,paths.value,
    blocks.map(b=>isText(b)?['text',b.text]:[b.asset?.sha256,b.path,b.serial])]);
  const initial = snapshot();
  const preventLoss = e=>{ e.preventDefault();e.returnValue=true; };
  const form = h('form',{class:'panel notice-editor',dataset:{id:original?.id||''}},
    h('header','panel-head',h('h2',null,editing?'编辑公告 #'+original.id:'撰写新公告'),
      h('div','notice-tools',badge,button('查看预览',()=>preview.pane.scrollIntoView({block:'center'}),{class:'ghost-btn sm notice-jump'}))),
    h('div','panel-body notice-workspace',
      h('div','notice-writing',
        h('label','field',h('span',null,'公告标题',titleCount),title),
        h('div','notice-row',h('strong',null,'公告正文'),totals),
        editor,
        canImportImages ? note('将光标放在正文里，点击「插图」或粘贴图片。也可以将图片拖到某一段后面。支持静态 PNG、JPEG，每张最多 4 MiB，宽高均不超过 4096 像素。')
          : note('可编辑纯文本和段落。只有核心管理员可以导入图片。'),
        canImportImages && h('details','notice-local',
          h('summary',null,'从服务器本机导入图片'),
          note('仅适用于已放在游戏服务器上的文件。替换后原图从草稿移除，发布时才会读取文件。'),
          h('label','field',h('span',null,'本机图片路径'),paths),
          button('用这些路径替换草稿附图',usePaths)),
        initialImages.length>0 && h('label','check-line',clear,'移除全部附图（取消勾选可恢复）')),
      preview.pane),
    h('footer','panel-foot',status,h('div','notice-tools',button('取消',cancel,{class:'ghost-btn'}),submit)),
    canImportImages && picker);
  function visibleBlocks(){return clear.checked ? blocks.filter(isText) : blocks;}
  function message(text,error=false){
    status.textContent=text;
    status.classList.toggle('problem',error);
  }
  function changed(){
    if(disposed)return;
    const shown=visibleBlocks();
    const textLength=lengthOf(bodyOf(shown)),imageCount=imagesOf(shown).length;
    const invalid=problem(title.value,shown);
    const pending=canImportImages&&!clear.checked&&paths.value.trim();
    const next=snapshot()!==initial;
    if(next!==dirty){
      dirty=next;
      dirtyLabels.forEach(update=>update(dirty));
      ctx.setDirty(dirty,{save:reveal,discard:cancel});
      if(dirty)window.addEventListener('beforeunload',preventLoss);
      else window.removeEventListener('beforeunload',preventLoss);
    }
    titleCount.textContent=lengthOf(title.value.trim())+' / 96';
    totals.textContent=textLength+' / 1600 字 · '+imageCount+' / '+maxImages+' 张图片 · '+shown.length+' / '+maxBlocks+' 块';
    badge.textContent=dirty?'有未保存的更改':editing?'已发布':'草稿';
    submit.disabled=busy||!!invalid||!!pending;
    if(pending)message('请先将服务器图片路径放入草稿，或清空路径。',true);
    else if(invalid&&dirty)message(invalid,true);
    else message(editing?'保存后将更新在线公告。':'发布后玩家可在登录公告中查看。');
    preview.update(title.value,shown);
  }
  function draw(focus){
    const shown=visibleBlocks();
    const canAdd=canImportImages&&!clear.checked&&imagesOf(shown).length<maxImages&&shown.length<maxBlocks;
    const texts=shown.filter(isText);
    const cards=shown.map((block,index)=>{
      const text=isText(block);
      const position=blocks.indexOf(block);
      const number=index+1;
      function move(offset){
        const next=blocks.indexOf(shown[index+offset]);
        [blocks[position],blocks[next]]=[blocks[next],blocks[position]];
        draw(block);
      }
      const action=(label,fn,disabled=false)=>button(label,fn,{class:'ghost-btn xs',disabled,
        'aria-label':'第 '+number+' 块'+label});
      const tools=h('div','notice-tools',
        text&&canImportImages&&action('插图',()=>choose(position,false,field.selectionStart),!canAdd),
        !text&&canImportImages&&action('替换',()=>choose(position,true)),
        (text||canImportImages)&&[
          action('上移',()=>move(-1),index===0),
          action('下移',()=>move(1),index===shown.length-1),
          action('移除',()=>{
            if(text&&block.text.trim()&&!window.confirm('移除这段文字？'))return;
            blocks.splice(position,1);draw();
          },text&&texts.length===1)]);
      const field=text?h('textarea',{id:block===texts[0]?'field-body':undefined,'aria-label':'第 '+number+' 块正文',
          rows:shown.length===1?6:3,value:block.text,placeholder:'输入正文，可直接换行…',
          onInput:e=>{block.text=e.target.value;changed();},
          onPaste:e=>paste(e,{position,caret:e.target.selectionStart})})
          :h('div','notice-asset',picture(block),h('div',null,h('strong',null,imageName(block)),
            note(block.path?'提交时从服务器读取':(block.width||block.asset.width)+' × '+(block.height||block.asset.height)+
              ' 像素 · '+(block.file?'待上传':'已保存'))));
      return h('section',{class:'notice-block',dataset:{kind:text?'text':'image',position}},
        h('div','notice-row',h('strong',null,number+' · '+(text?'段落':'图片')),tools),field);
    });
    editor.replaceChildren(...cards,h('div','notice-tools notice-insert',
      button('＋ 添加段落',()=>{const block={text:''};blocks.push(block);draw(block);},{disabled:shown.length>=maxBlocks}),
      canImportImages&&button('＋ 添加图片',()=>choose(blocks.length),{disabled:!canAdd})));
    changed();
    if(focus){
      const card=cards[shown.indexOf(focus)];
      card?.scrollIntoView({block:'nearest'});
      card?.querySelector(isText(focus)?'textarea':'button')?.focus({preventScroll:true});
    }
  }
  function choose(position,replace=false,caret){
    destination={position,replace,caret};
    picker.multiple=!replace;picker.click();
  }
  function paste(e,target){
    if(!canImportImages||!e.clipboardData?.files.length)return;
    e.preventDefault();e.stopPropagation();
    importFiles(Array.from(e.clipboardData.files),target);
  }
  async function importFiles(files,{position=blocks.length,replace=false,caret}={}){
    if(!canImportImages||!files.length||busy||disposed)return;
    function reject(reason){message(reason,true);notify(reason,5000,'danger');}
    if(clear.checked)return reject('如需添加图片，请先取消勾选「移除全部附图」。');
    if(replace&&files.length!==1)return reject('一次只能替换一张图片。');
    if(files.length+imagesOf(blocks).length-Number(replace)>maxImages){
      return reject('每篇公告最多 4 张图片，本次未添加。');
    }
    const split=caret!==undefined&&blocks[position].text.slice(0,caret).trim()&&blocks[position].text.slice(caret).trim();
    if(blocks.length+files.length-Number(replace)+(split?1:0)>maxBlocks)
      return reject('段落和图片合计不能超过 32 块，本次未添加。');
    busy=form.inert=true;
    message('正在检查图片…');
    try{
      const incoming=[];
      for(const file of files){
        const image=await localImage(file);
        if(disposed)return;
        incoming.push({...image,serial:++fileSerial});
      }
      if(caret!==undefined){
        const current=blocks[position], left=current.text.slice(0,caret),right=current.text.slice(caret);
        if(left.trim()){
          position++;
          if(right.trim()){current.text=left;incoming.push({text:right});}
        }
      }
      blocks.splice(position,replace?1:0,...incoming);
      busy=form.inert=false;
      draw(incoming.at(-1));
      message('图片已加入草稿，提交公告时上传。');
    }catch(e){if(!disposed)reject(e.message);}
    finally{busy=form.inert=false;}
  }
  function usePaths(){
    if(!canImportImages||clear.checked||busy)return;
    const files=paths.value.split(/\r?\n/).map(v=>v.trim()).filter(Boolean).map(path=>({path}));
    if(!files.length){paths.focus();return;}
    const error=problem('路径',[{text:'路径'},...files]);
    if(error){message(error,true);paths.focus();return;}
    if(blocks.filter(isText).length+files.length>maxBlocks){message('请先合并部分段落，图文合计最多 32 块。',true);return;}
    if(imagesOf(blocks).length&&!window.confirm('用指定路径替换草稿中的全部附图？'))return;
    blocks.splice(0,blocks.length,...blocks.filter(isText),...files);
    paths.value=''; draw(files[0]);
  }
  form.onpaste=e=>paste(e);
  let dropTarget;
  function highlight(target){
    if(dropTarget===target)return;
    dropTarget?.classList.remove('notice-drop');
    dropTarget=target;
    target?.classList.add('notice-drop');
  }
  form.ondragover=e=>{
    if(!e.dataTransfer.types.includes('Files'))return;
    e.preventDefault();
    if(canImportImages&&!clear.checked)highlight(e.target.closest('.notice-block')||editor.querySelector('.notice-insert'));
  };
  form.ondragleave=e=>{if(!form.contains(e.relatedTarget))highlight();};
  form.ondrop=e=>{
    highlight();
    if(!e.dataTransfer.files.length)return;
    e.preventDefault();
    const card=e.target.closest('.notice-block');
    importFiles(Array.from(e.dataTransfer.files),{position:card?Number(card.dataset.position)+1:blocks.length});
  };
  form.onsubmit=async e=>{
    e.preventDefault();
    if(busy||disposed)return;
    changed();
    if(submit.disabled)return;
    busy=form.inert=submit.disabled=true;
    message(editing?'正在保存公告…':'正在发布公告…');
    try{
      const payload=await payloadOf(original,title.value,visibleBlocks(),canImportImages,ctx.signal,message);
      if(!disposed){
        message(editing?'正在保存公告…':'正在发布公告…');
        await save(payload);
      }
    }catch(err){
      if(disposed)return;
      busy=form.inert=submit.disabled=false;
      const reason=err.message+' 草稿已保留。';
      message(reason,true);notify(reason,5200,'danger');
    }
  };
  function dispose(){
    disposed=true;
    if(dirty)dirtyLabels.forEach(update=>update(false));
    window.removeEventListener('beforeunload',preventLoss);
    ctx.signal.removeEventListener('abort',dispose);
    if(!ctx.signal.aborted&&dirty)ctx.setDirty(false);
    form.remove();
  }
  ctx.signal.addEventListener('abort',dispose,{once:true});
  draw();
  return {form,dispose,get dirty(){return dirty;},focus:()=>title.focus()};
}
