/**
 * Markumo 用户流程回归测试
 * 在已安装项目依赖和 Playwright Chromium 的仓库根目录运行 node tests/ux-regression.mjs
 * 仅使用临时 Chromium 和内存数据。退出时关闭 Vite 服务。
 * 1–3 检验生产控制器，模拟原生磁盘、移交和恢复存储。4 模拟剪贴板内容。
 * 5–10 通过应用界面操作，其中 5 通过合成粘贴事件传入两段文本。
 */
import { createRequire } from 'node:module'
import { pathToFileURL } from 'node:url'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
const require = createRequire(path.resolve('package.json'))
const { chromium } = require('playwright')
const { createServer } = await import(pathToFileURL(path.resolve('node_modules/vite/dist/node/index.js')))
const cacheDir = await mkdtemp(path.join(tmpdir(), 'markumo-ux-'))
const results = []
let server, browser, root
const checks = {
  1: rows => rows.every(t=>t.sourceDirty && t.accepted && t.targetDirty && t.close==='dirty'),
  2: d => d.during==='old new' && d.after===d.during && d.dirty,
  3: d => d.atClose==='base' && d.close==='closed' && !d.offered.length && d.restored &&
    !d.writesAfterOpeningWithAutoSave.length && d.afterEdit[0]==='draft!',
  4: d => d.afterCut==='' && d.html.includes('README.md') && d.original===d.pasted,
  5: d => d.count===1 && d.source.includes('h1First<br><br>Second') && d.source.includes('| c | d |'),
  6: d => d.text.trim()==='hello',
  7: trace => trace.at(-1)==='cats cats cats',
  8: d => d.asked.includes('Untitled-1') && d.second.includes('Untitled-2') &&
    d.third.includes('Untitled-3') && !d.remaining.includes('Untitled-'),
  9: d => d.frames>0 && !d.blanks,
  10: d => d.links[1][1]==='#here' && d.links[2][1]==='https://example.org/' &&
    d.navigation.paths[0]==='b.md' && d.navigation.line?.includes('Here')
}
const observe = (id, name, detail) => {
  const pass = checks[id](detail)
  if (!pass) process.exitCode=1
  results.push({id,name,result:pass?'通过':'失败',detail})
}
async function page(fixture = false) {
  const p = await browser.newPage({ viewport: {width:1200, height:780} })
  p.setDefaultTimeout(12000)
  p.on('pageerror', error => console.error(error.message))
  await p.route('**/*', r => {
    const url = new URL(r.request().url())
    if (url.hostname !== '127.0.0.1') return r.abort()
    if (url.pathname === '/ux-fixture') return r.fulfill({
      contentType:'text/html', body:'<!doctype html><main style="height:650px;width:980px"></main>'
    })
    return r.continue()
  })
  await p.goto(root + (fixture ? 'ux-fixture' : ''))
  if (!fixture) await p.getByText('文件', { exact:true }).first().waitFor()
  return p
}
async function newMarkdown(p) {
  await p.getByText('文件',{exact:true}).first().click()
  await p.getByText('新建 Markdown',{exact:true}).first().click()
  await p.locator('.md-prose').first().waitFor()
  await p.waitForTimeout(250)
}
async function check(ids, fn, fixture=false) {
  let p
  try { p = await page(fixture); await fn(p) }
  catch (error) {
    for (const id of ids) if (!results.some(x => x.id === id)) results.push({id,result:'脚本异常',detail:String(error)})
    process.exitCode = 1
  } finally { await p?.close() }
}
try {
  server = await createServer({ cacheDir, logLevel:'error', server:{host:'127.0.0.1',port:18442,strictPort:false,hmr:false,watch:null,open:false} })
  await server.listen()
  root = server.resolvedUrls.local[0]
  browser = await chromium.launch({headless:true})
  await check([1,2,3,4],async p=>{
    const rows = await p.evaluate(async()=>{
      const { DocumentManager } = await import('/src/editor/core/DocumentManager.ts')
      const { FileController } = await import('/src/features/files/FileController.ts')
      const { AutoSaveController } = await import('/src/features/files/AutoSaveController.ts')
      const { RecoveryController } = await import('/src/features/recovery/RecoveryController.ts')
      const { buildDetachPayload } = await import('/src/features/windows/tabDetach.ts')
      const { textClipboard } = await import('/src/features/shell/clipboard.ts')
      const host = document.querySelector('main')
      const wait = ms => new Promise(resolve=>setTimeout(resolve,ms))
      const file = (text, name='example.txt', encoding='UTF-8') => ({
        text, name, path:'C:/test/'+name, token:'test-file', kind:'text', encoding, version:'v1',
        readOnly:false, eol:'LF', bom:false
      })
      const db = new Map(), writes = [], notices = [], rows = []
      const api = {
        save: async input => {
          const record = { ...input, id:input.id || 'r'+(db.size+1), diskExists:true, version:'v1' }
          db.set(record.id,record)
          return { record, version:'v1', warnings:[] }
        },
        remove:async id=>db.delete(id),
        list:async()=>({records:Array.from(db.values()),warnings:[]}),
        read:async id=>db.get(id)
      }
      function session(auto=false,extra={}) {
        const m=new DocumentManager([])
        const fc=new FileController(m,{
          release:async()=>{}, historyTransactional:true,
          save:async(token,text)=>{writes.push(text);return {...file(text), token,version:'v2'}}, ...extra
        }, s=>notices.push(s))
        const rc=new RecoveryController(m,fc,api,s=>notices.push(s),{debounceMs:60})
        fc.setSavedHandler(id=>rc.onSaved(id))
        const ac=new AutoSaveController(m,fc)
        ac.configure(auto,500)
        return {m,fc,rc,dispose(){ac.dispose();rc.dispose();fc.dispose();m.dispose();host.replaceChildren()}}
      }

      // 1. 按 useAppShell 中接收文件标签的顺序调用控制器，跳过操作系统窗口握手。
      const transfers=[]
      for (const encoding of ['UTF-8','Hex']) {
        const src = new DocumentManager([])
        const id = src.openFile(file(encoding==='Hex'?'41 42':'disk','example.txt',encoding))
        src.dispatch(id,{changes:{from:0,insert:encoding==='Hex'?'43 ':'added '},userEvent:'input.type'})
        const payload = buildDetachPayload(src,id,'main',true)
        const {m,fc,rc,dispose} = session()
        fc.accept({...payload,token:payload.fileToken},false,'main',false)
        const key=m.activeId
        const accepted = m.markTransferredDirty(key)
        m.mountPane(host,'main')
        const unlock=m.holdForHandoff(key)
        await rc.start(false)
        await rc.protectHandoff(key)
        unlock()
        if (encoding==='UTF-8') {
          m.activeEditorView.dispatch({changes:{from:0,insert:'X'},selection:{anchor:1},userEvent:'input.type'})
          m.command('undo')
        }
        transfers.push({encoding, sourceDirty:payload.dirty,accepted,targetDirty:m.activeDocument.dirty,
          text:m.getText(key),close:fc.close(key),snapshots:db.size})
        dispose();src.dispose();db.clear()
      }
      rows.push([1,'未保存标签跨窗口后误报已保存',transfers])

      // 2. 在读请求和返回之间插入一次编辑。
      {
        let resolve
        const {m,fc,dispose}=session(false,{reopen:()=>new Promise(r=>resolve=r)})
        const id=m.openFile(file('old'))
        m.mountPane(host,'main')
        const task=fc.reopen('GB18030',true)
        m.activeEditorView.dispatch({changes:{from:3,insert:' new'},userEvent:'input.type'})
        const during=m.getText(id)
        resolve({...file('old'),encoding:'GB18030',token:'other'})
        await task
        const after=m.getText(id)
        rows.push([2,'重开文件时输入的文字被覆盖',{during,after,dirty:m.activeDocument.dirty,notices:[...notices]}])
        dispose()
      }

      // 3. 确保快照已产生，撤销到干净状态后正常关闭，再开始第二次会话。
      {
        const first=session()
        const id=first.m.openFile(file('base'))
        await first.rc.start(false)
        first.m.dispatch(id,{changes:{from:4,insert:' wrong'},userEvent:'input.type'})
        await first.rc.flushForClose()
        first.m.command('undo')
        const atClose=first.m.getText(id)
        const close=first.fc.close(id)
        await first.rc.flushForClose()
        first.dispose()
        const second=session(true)
        second.m.openFile(file('base'))
        await second.rc.start(true)
        const offered=second.rc.records.value.map(row=>row.text)
        await api.save({...file('draft'),diskVersion:'v1',panes:[]})
        await second.rc.reload()
        const restored=await second.rc.restore(second.rc.records.value[0])
        await wait(750)
        const writesAfterOpeningWithAutoSave=[...writes]
        second.m.dispatch(second.m.activeId,{changes:{from:5,insert:'!'},userEvent:'input.type'})
        await wait(750)
        rows.push([3,'撤销后正常关闭，旧稿仍被列为待恢复',{atClose,close,offered,restored,writesAfterOpeningWithAutoSave,afterEdit:[...writes]}])
        second.dispose()
      }

      // 4. 只模拟桌面剪贴板返回的纯文本，保留剪切事件的两种实际输出。
      {
        const {m,dispose}=session()
        const original='[guide](README.md)'
        const id=m.openFile(file(original,'doc.md'))
        m.mountPane(host,'main')
        for(let i=0;i<300&&!m.activeLiveEditor;i++)await wait(25)
        const editor=m.activeLiveEditor
        editor.view.focus()
        await editor.clipboard('select-all')
        const data=new DataTransfer()
        editor.view.dom.dispatchEvent(new ClipboardEvent('cut',{clipboardData:data,bubbles:true,cancelable:true}))
        const afterCut=m.getText(id)
        const plain=data.getData('text/plain'),html=data.getData('text/html')
        const old=textClipboard.readText
        textClipboard.readText=async()=>plain
        try {await editor.clipboard('paste')} finally {textClipboard.readText=old}
        const pasted=m.getText(id)
        rows.push([4,'单段链接剪切后按桌面粘贴流程丢失地址',
          {original,afterCut,plain,html,pasted}])
        dispose()
      }
      return rows
    })
    for(const row of rows)observe(...row)
  },true)

  await check([5],async p=>{
    await newMarkdown(p)
    await p.getByTitle('源码',{exact:true}).first().click()
    const ed=p.locator('.cm-content').first()
    await ed.click()
    await p.keyboard.insertText('| h1 | h2 |\n|---|---|\n| a | b |\n| c | d |')
    await p.getByTitle('实时排版',{exact:true}).first().click()
    const cell=p.locator('.md-prose th p').first()
    await cell.waitFor();await p.waitForTimeout(350)
    await cell.click();await p.keyboard.press('End')
    const location=await p.evaluate(()=>{
      const location=getSelection().focusNode?.textContent
      const data=new DataTransfer()
      data.setData('text/plain','First\n\nSecond')
      document.activeElement.dispatchEvent(new ClipboardEvent('paste',{clipboardData:data,bubbles:true,cancelable:true}))
      return location
    })
    await p.waitForTimeout(150)
    const count=await p.locator('.md-prose table').count()
    await p.getByTitle('源码',{exact:true}).first().click()
    observe(5,'向首个表头粘贴两段文本拆散表格',{location,count,source:await ed.innerText()})
  })
  await check([6,7],async p=>{
    await newMarkdown(p)
    await p.keyboard.type('hello')
    const text=await p.locator('.md-prose').innerText()
    const focus=await p.evaluate(()=>document.activeElement?.tagName)
    observe(6,'新建 Markdown 后直接打字没有录入正文',{focus,text})
    await p.locator('.md-prose').click()
    await p.keyboard.press('Control+a')
    await p.keyboard.type('cat cat cat')
    await p.keyboard.press('Control+Home')
    await p.keyboard.press('Control+r')
    await p.locator('.md-live-search input[name="search"]').fill('cat')
    await p.locator('.md-live-search input[name="replace"]').fill('cats')
    const trace=[]
    for(let i=0;i<3;i++){
      await p.locator('.md-live-search button[name="replace"]').click()
      await p.waitForTimeout(100)
      trace.push(await p.locator('.md-prose').innerText())
    }
    observe(7,'逐个替换反复命中刚替换的文本',trace)
  })
  await check([8],async p=>{
    await p.getByText('新建文件',{exact:true}).first().click()
    for(let i=0;i<3;i++){
      if(i)await p.keyboard.press('Control+n')
      await p.locator('.cm-content').first().click()
      await p.keyboard.type('Draft'+i)
    }
    await p.getByText('Untitled-1.txt',{exact:true}).first().click({button:'right'})
    await p.getByText('关闭全部标签',{exact:true}).first().click()
    const asked=await p.locator('#discard-message').innerText()
    await p.getByText('放弃并关闭',{exact:true}).first().click()
    await p.waitForTimeout(300)
    const second=await p.locator('#discard-message').innerText()
    await p.getByText('放弃并关闭',{exact:true}).first().click()
    await p.locator('#discard-message').filter({hasText:'Untitled-3'}).waitFor()
    const third=await p.locator('#discard-message').innerText()
    await p.getByText('放弃并关闭',{exact:true}).first().click()
    await p.locator('.discard-dialog').waitFor({state:'hidden'})
    const remaining=await p.locator('.tabs').first().innerText()
    observe(8,'关闭全部仅询问最后一个未保存文档',{asked,second,third,remaining})
  })
  await check([9,10],async p=>{
    await newMarkdown(p)
    await p.getByTitle('双栏',{exact:true}).first().click()
    await p.locator('.cm-content').first().click()
    await p.keyboard.insertText('Follow [local](b.md), [section](#here), [site](https://example.org/).\n\n# Here\n\nHello World')
    await p.locator('.split-preview-content a').first().waitFor()
    await p.waitForTimeout(300)
    const links=await p.locator('.split-preview-content a').evaluateAll(nodes=>nodes.map(a=>[a.textContent,a.dataset.mdLink || a.getAttribute('href')]))
    await p.evaluate(()=>{
      let frames=0,blanks=0
      window.sampling=true
      window.countFrames=()=>({frames,blanks})
      function sample(){
        if(!window.sampling)return
        frames++
        if(!document.querySelector('.split-preview-content'))blanks++
        requestAnimationFrame(sample)
      }
      sample()
    })
    await p.keyboard.type('abcdefghijklmnopqrst',{delay:90})
    const sample=await p.evaluate(()=>{window.sampling=false;return window.countFrames()})
    observe(9,'双栏连续输入时预览短暂消失',sample)
    await p.waitForFunction(()=>document.querySelector('.split-preview-content')?.textContent.includes('abcdefghijklmnopqrst'))
    const navigation=await p.evaluate(()=>{
      const paths=[]
      window.addEventListener('markdown-open-relative',e=>paths.push(e.detail.href))
      for (const a of document.querySelectorAll('a[data-md-link]')) {
        a.dispatchEvent(new MouseEvent('click',{ctrlKey:true,bubbles:true,cancelable:true}))
      }
      return {paths,line:getSelection()?.focusNode?.parentElement?.closest('.cm-line')?.textContent}
    })
    observe(10,'双栏预览的本地链接和页内锚点丢失目标',{links,navigation})
  })
} finally {
  await browser?.close()
  await server?.close()
  // 仅移除本次运行由 mkdtemp 唯一创建的 Vite 缓存。
  if (path.dirname(cacheDir)===path.resolve(tmpdir()) && path.basename(cacheDir).startsWith('markumo-ux-')) {
    await rm(cacheDir,{recursive:true,force:true,maxRetries:3})
  }
}
console.log(JSON.stringify(results.sort((a,b)=>a.id-b.id),null,2))
