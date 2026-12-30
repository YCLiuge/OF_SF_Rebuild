"""Exercise the embedded login notice composer in a disposable loopback realm."""
from argparse import ArgumentParser
from contextlib import ExitStack
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from rust_manager_mod_browser import ROOT, isolated_postgres, wait
from rust_manager_partners import open_manager
from rust_manager_sakura import Realm


def exercise(page, realm, temp):
    js = page.js

    def login(name):
        js("""(([name,password])=>{
            document.getElementById('admin-username').value=name;
            document.getElementById('admin-password').value=password;
            document.getElementById('login').requestSubmit();
        })(""" + json.dumps([name, realm.password]) + ")")
        wait(lambda: js("!!document.querySelector('#operations [data-nav=notices]') && !document.getElementById('workspace').hidden"))
        if js("location.hash!=='#notices'"):
            page.click('#operations [data-nav=notices]')
        page.route('notices')
        wait(lambda: js("!!document.querySelector('#publish-notices .panel')"))

    def logout():
        page.click('#logout')
        wait(lambda: js("document.getElementById('workspace').hidden"))

    def fill(selector, value):
        js("""(([selector,value])=>{
            const field=document.querySelector(selector);
            field.value=value; field.dispatchEvent(new Event('input',{bubbles:true}));
        })(""" + json.dumps([selector, value]) + ")")

    def order():
        return js("Array.from(document.querySelectorAll('.notice-editor .notice-paper>*'),el=>el.tagName)")

    def dismiss_toast():
        if js("!document.getElementById('toast').hidden"):
            js("document.getElementById('toast-close').click()")

    def images(count):
        wait(lambda: js("!document.querySelector('.notice-editor').inert && "
                        "document.querySelectorAll('.notice-block[data-kind=image]').length===" + str(count)))

    def attach(files):
        document = page.command('DOM.getDocument', {})['root']['nodeId']
        node = page.command('DOM.querySelector', {'nodeId': document, 'selector': '.notice-editor input[type=file]'})['nodeId']
        page.command('DOM.setFileInputFiles', {'nodeId': node, 'files': [str(path) for path in files]})

    def drop_on_first_paragraph(invalid=False):
        return js("""(async invalid=>{
            const card=document.querySelector('.notice-block[data-kind=text]');
            const field=card.querySelector('textarea');
            const canvas=document.createElement('canvas');canvas.width=120;canvas.height=76;
            const data=new DataTransfer();
            data.items.add(new File([await new Promise(r=>canvas.toBlob(r))],'drop.png',{type:'image/png'}));
            if(invalid)data.items.add(new File(['text'],'unsupported.txt',{type:'text/plain'}));
            const dispatch=type=>field.dispatchEvent(new DragEvent(type,{dataTransfer:data,bubbles:true,cancelable:true}));
            if(dispatch('dragover') || !card.classList.contains('notice-drop'))return false;
            return !dispatch('drop')&&!card.classList.contains('notice-drop');
        })(""" + json.dumps(invalid) + ")")

    def published():
        wait(lambda: js("!document.querySelector('.notice-editor') && !!document.querySelector('#publish-notices .world-row')"))
        dismiss_toast()
        return realm.call(realm.root, 'operations/maintenance.list')['notices'][0]

    def edit():
        page.click('#publish-notices .world-row button', '编辑')
        wait(lambda: js("!!document.getElementById('field-body')"))

    def submit():
        dismiss_toast()
        page.click('.notice-editor [type=submit]')

    def local_picture(name, width, color):
        # Use a synthetic fixture with a known width to verify ordering after a round trip.
        from base64 import b64decode
        data = js("""(([width,color])=>{
            const c=document.createElement('canvas');c.width=width;c.height=84;
            const g=c.getContext('2d');g.fillStyle=color;g.fillRect(0,0,width,84);
            g.fillStyle='#f6cc70';g.beginPath();g.arc(width-52,28,15,0,Math.PI*2);g.fill();
            g.fillStyle='#184054';g.beginPath();g.moveTo(0,84);g.lineTo(64,39);
            g.lineTo(96,63);g.lineTo(154,21);g.lineTo(width,84);g.fill();
            return c.toDataURL().split(',')[1];
        })(""" + json.dumps([width, color]) + ")")
        path = temp / name
        path.write_bytes(b64decode(data, validate=True))
        return path

    page.viewport(1440, 1000)
    login('root')
    first = local_picture('coast.png', 288, '#72aede')
    second = local_picture('sunset.png', 312, '#e59776')
    page.command('Page.setInterceptFileChooserDialog', {'enabled': True})
    js("""(()=>{
        const localFetch=window.fetch.bind(window);
        window.noticeProbe={uploads:0,fail:false,confirm:false,edits:[]};
        window.confirm=()=>noticeProbe.confirm;
        window.fetch=async(path,init)=>{
            if(path==='/admin/v1/notice-images'&&init.method==='POST')noticeProbe.uploads++;
            if(path==='/admin/v1/operations/notice.edit')noticeProbe.edits.push(JSON.parse(init.body));
            if(path==='/admin/v1/operations/notice.publish'&&noticeProbe.fail){
                noticeProbe.fail=false;
                return Response.json({ok:false,error:{code:'storage_error'}},{status:503});
            }
            return localFetch(path,init);
        };
    })()""")
    page.click('#workbench .wb-actions button', '+ 发布新公告')
    fill('#field-title', '题'*97)
    fill('#field-body', '公告正文')
    assert js("document.querySelector('.notice-editor [type=submit]').disabled")
    title = '海上舞台开放日'
    fill('#field-title', title)
    for text in ['<img src=x>', '文'*1601, '   ']:
        fill('#field-body', text)
        assert js("document.querySelector('.notice-editor [type=submit]').disabled && !document.querySelector('.notice-paper img')")
    intro, ending = '欢迎参加本周的海上舞台演出。', '请在开场前抵达广场。\n祝大家玩得开心！'
    fill('#field-body', intro + ending)
    assert js("document.querySelector('#dirty-save').textContent==='查看提交区'")
    # Inserting from the file picker also splits the paragraph at the caret.
    js("document.getElementById('field-body').setSelectionRange(%d,%d)" % (len(intro), len(intro)))
    page.click('.notice-block button','插图')
    attach([first])
    images(1)
    assert order()==['H3','P','FIGURE','P']
    assert js("Array.from(document.querySelectorAll('.notice-paper p'),p=>p.textContent)")==[intro,ending]
    assert drop_on_first_paragraph(invalid=True)
    wait(lambda:js("document.querySelector('.notice-status').textContent.includes('请选择 PNG')"))
    dismiss_toast()
    images(1)
    assert drop_on_first_paragraph()
    images(2)
    assert order()==['H3','P','FIGURE','FIGURE','P']
    assert js("Array.from(document.querySelectorAll('.notice-asset strong'),n=>n.textContent)")==['drop.png','coast.png']
    assert not js('noticeProbe.uploads')
    js('noticeProbe.confirm=true')
    page.click('.notice-editor .panel-foot button','取消')
    assert js("document.querySelector('#dirty-save').textContent==='保存更改' && document.querySelector('#dirty-banner').hidden")
    js('noticeProbe.confirm=false')
    page.click('#workbench .wb-actions button', '+ 发布新公告')
    fill('#field-title', title)
    fill('#field-body', intro + ending)
    js("""(async cursor=>{
        const field=document.getElementById('field-body');
        field.setSelectionRange(cursor,cursor);
        const canvas=document.createElement('canvas');canvas.width=200;canvas.height=80;
        const blob=await new Promise(resolve=>canvas.toBlob(resolve,'image/jpeg'));
        const data=new DataTransfer();data.items.add(new File([blob],'paste.jpg',{type:'image/jpeg'}));
        field.dispatchEvent(new ClipboardEvent('paste',{clipboardData:data,bubbles:true,cancelable:true}));
    })(""" + str(len(intro)) + ")")
    images(1)
    assert order()==['H3','P','FIGURE','P']
    assert js("Array.from(document.querySelectorAll('.notice-paper p'),p=>p.textContent)")==[intro,ending]
    page.click('.notice-block[data-kind=image] button','替换')
    attach([first])
    wait(lambda: js("document.querySelector('.notice-asset strong')?.textContent==='coast.png'"))
    page.click('.notice-insert button','＋ 添加图片')
    attach([second])
    images(2)
    assert order()==['H3','P','FIGURE','P','FIGURE']
    page.click('.notice-insert button','＋ 添加图片')
    attach([first, second, first])
    wait(lambda:js("document.querySelector('.notice-status').textContent.includes('最多 4 张')"))
    images(2)
    dismiss_toast()
    page.click('.notice-insert button','＋ 添加段落')
    assert js("document.querySelector('.notice-editor [type=submit]').disabled")
    page.click('.notice-block:last-of-type button','移除')
    page.click('.notice-editor .notice-preview button','手机')
    assert js("!!document.querySelector('.notice-viewport.mobile')")
    page.click('.notice-editor .notice-preview button','宽版')
    page.click('#publish-releases-tab')
    page.click('#dirty-save')
    wait(lambda: js("!document.getElementById('publish-notices').hidden"))
    dismiss_toast()
    assert not js("noticeProbe.uploads")
    page.click('.notice-editor .panel-foot button','取消')
    assert order()==['H3','P','FIGURE','P','FIGURE']
    page.click('#workbench .wb-actions button','刷新')
    wait(lambda: js("document.getElementById('field-title')?.value===" + json.dumps(title)))
    for width in (1440,1024,768,390,320):
        page.viewport(width,960)
        page.fits('notice composer '+str(width))
        if width in (1440,390):
            js("document.querySelector('.notice-editor').scrollIntoView({block:'start'})")
            if width==390:
                page.screenshot('notices-editor-390')
                page.click('.notice-editor .notice-jump')
                assert js("document.querySelector('.notice-paper').getBoundingClientRect().top < innerHeight")
            page.screenshot('notices-'+str(width))
    page.viewport(1440,1000)
    js("noticeProbe.fail=true")
    submit()
    wait(lambda:js("document.querySelector('.notice-status')?.textContent.includes('草稿已保留')"))
    assert order()==['H3','P','FIGURE','P','FIGURE']
    assert not realm.call(realm.root,'operations/maintenance.list')['notices']
    submit()
    article = published()
    assert article['content']==intro+'\n\n'+ending
    assert article['blocks']==[dict(text=intro),dict(image=0),dict(text=ending),dict(image=1)]
    assert [b['width'] for b in article['images']]==[288,312]
    assert js('noticeProbe.uploads')==4
    edit()
    wait(lambda:js("Array.from(document.querySelectorAll('.notice-paper img'),i=>i.naturalWidth).join(',')==='288,312'"))
    assert js("""Array.from(document.querySelectorAll('.notice-editor img')).every(img=>{
        const prefix=location.origin+'/admin/v1/notice-images/';
        return img.src.startsWith(prefix) && /^[a-f0-9]{64}$/.test(img.src.slice(prefix.length));
    })""")
    page.click('.notice-block:nth-child(4) button','上移')
    page.click('.notice-block:nth-child(3) button','上移')
    submit()
    article = published()
    assert [b['width'] for b in article['images']]==[312,288] and js('noticeProbe.uploads')==4
    assert article['blocks']==[dict(text=intro),dict(image=0),dict(image=1),dict(text=ending)]
    edit()
    page.click('.notice-block[data-kind=image] button','移除')
    images(1)
    page.click('.notice-local summary')
    fill('#field-images','../picture.png')
    page.click('.notice-local button')
    assert js("document.querySelector('.notice-status').textContent.includes('上级目录') && "
              "document.querySelector('.notice-editor [type=submit]').disabled")
    fill('#field-images',str(second))
    js('noticeProbe.confirm=true')
    page.click('.notice-local button')
    submit()
    assert [b['width'] for b in published()['images']]==[312]
    logout()
    login('notice-viewer')
    assert js("!document.querySelector('#publish-notices form') && document.querySelector('.wb-actions button').hidden")
    assert js("Array.from(document.querySelectorAll('#publish-notices .world-row button'),b=>b.textContent)")==['预览']
    page.click('#publish-notices .world-row button','预览')
    wait(lambda:js("document.querySelector('.notice-reader img')?.naturalWidth===312"))
    page.viewport(320,800)
    page.fits('read-only notice 320')
    page.screenshot('notices-reader-320')
    page.click('.notice-reader button','关闭')
    page.viewport(1440,1000)
    logout()
    login('notice-editor')
    edit()
    assert js("!document.querySelector('#field-images,.notice-editor [type=file]')")
    fill('#field-title','仅修改标题')
    submit()
    assert len(published()['images'])==1 and js("!Object.hasOwn(noticeProbe.edits.at(-1),'images')")
    edit()
    page.click('#clear-images')
    assert 'FIGURE' not in order()
    submit()
    assert not published().get('images') and js('noticeProbe.edits.at(-1).images.length===0')
    print('PASS mixed notice publishing, paste, drag and drop, caret insertion, validation, draft recovery, layouts, image reuse, path import and roles')


def main(args):
    with ExitStack() as stack:
        stack.enter_context(isolated_postgres(args.pg_bin))
        temp=Path(stack.enter_context(TemporaryDirectory(prefix='notice-ui-'))).resolve()
        realm=Realm(stack,args,temp/'realm',21800)
        realm.create(realm.root,'notice-viewer',['maintenance.list'])
        realm.create(realm.root,'notice-editor',['maintenance.list','notice.edit','notice.publish'])
        page=open_manager(stack,realm.port,args.screenshots)
        exercise(page,realm,temp)


if __name__=='__main__':
    cli=ArgumentParser(description=__doc__)
    cli.add_argument('--binary',type=Path,default=ROOT/'target/debug/of-game-server.exe')
    cli.add_argument('--pg-bin',type=Path,default=ROOT/'.local/pg/bin')
    cli.add_argument('--resources',type=Path,default=ROOT.parent/'OF_SF/OverField-Server/resources')
    cli.add_argument('--screenshots',type=Path)
    main(cli.parse_args())
