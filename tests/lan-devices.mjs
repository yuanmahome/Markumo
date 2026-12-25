// node tests/lan-devices.mjs — panel interaction only. Rust tests cover real TCP.
import assert from 'node:assert/strict'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import { chromium } from 'playwright'
import { createServer } from 'vite'

const cacheDir = await mkdtemp(path.join(tmpdir(), 'markumo-devices-'))
let browser, server
try {
  server = await createServer({
    cacheDir, logLevel:'error', server:{ host:'127.0.0.1', port:18446, strictPort:false, hmr:false, watch:null },
    plugins:[{ name:'devices-fixture', resolveId:id=>id==='/fixture.js'?id:null, load:id=>id==='/fixture.js'?'export { createApp, h, ref } from "vue"':null }],
  })
  await server.listen()
  browser = await chromium.launch()
  const page = await browser.newPage({ viewport:{ width:254, height:740 } })
  page.setDefaultTimeout(8000)
  const errors = []
  page.on('pageerror', e => errors.push(e.message))
  await page.route('**/*', route => {
    const url = new URL(route.request().url())
    if (url.hostname !== '127.0.0.1') return route.abort()
    if (url.pathname === '/panel') return route.fulfill({contentType:'text/html',body:'<!doctype html><main style="background:var(--sidebar);height:100%;overflow:auto"></main>'})
    return route.continue()
  })
  await page.goto(server.resolvedUrls.local[0]+'panel')
  await page.evaluate(async () => {
    const state = {
      config:{enabled:false,name:'办公室电脑',peers:[],shares:[],jobs:[],inbox:[]},
      seen:[{id:'A',ip:'192.168.1.9',name:'记录电脑'}], reports:{}, addresses:['192.168.1.8'],
    }
    const calls = window.calls = []
    window.__TAURI_INTERNALS__ = {
      async invoke(cmd, args) {
        if (cmd === 'lan_status') return structuredClone(state)
        const a = args.action
        calls.push(a)
        if (a.op === 'enable') state.config.enabled = a.enabled
        if (a.op === 'pair') state.pending = {...state.seen[0],code:'1234ABCD5678EF90',waiting:false}
        if (a.op === 'confirm') { state.config.peers = [...state.seen]; state.pending = null }
        if (a.op === 'browse') return !a.root ? [{id:'notes',name:'工作记录',writable:true}] :
          !a.dir ? [{name:'子目录',folder:true}] : [{name:'记录.md',folder:false,size:1024}]
        if (a.op === 'download') {
          state.config.inbox.push({file:'记录.md',from:'记录电脑'})
          return '记录.md'
        }
        if (a.op === 'subscribe') state.config.jobs.push({...a,id:'job',remote:'notes',name:'工作记录',dir:'D:/接收目录'})
        if (a.op === 'share') state.config.shares.push({...a,id:'share',dir:'D:/共享目录'})
        if (a.op === 'open') return {name:a.file}
        return true
      },
    }
    await Promise.all(['/src/styles/reset.css','/src/styles/variables.css','/src/styles/main.css'].map(url=>import(url)))
    const {default: Panel} = await import('/src/components/layout/DevicesPanel.vue')
    const {createApp,h,ref} = await import('/fixture.js')
    const doc = {id:'untitled',name:'临时记录.md',dirty:true,bom:false,encoding:'UTF-8'}
    const target = ref(doc)
    const files = {manager:{metadata:()=>doc,saveSnapshot:()=>({text:'草稿\r\n正文',complete:()=>{ throw new Error('不应保存') }})},accept:file=>{window.opened=file.name}}
    createApp({render:()=>h(Panel,{files,activeDoc:doc,target:target.value,onClear:()=>{target.value=undefined},onOpenFolder:dir=>{window.folder=dir}})}).mount('main')
  })
  const click = label => page.getByText(label,{exact:true}).first().click()
  const capture = async name => {
    if (process.env.MARKUMO_TEST_OUTPUT) await page.screenshot({path:path.join(process.env.MARKUMO_TEST_OUTPUT,name+'.png')})
    assert.equal(await page.locator('main').evaluate(el=>el.scrollWidth<=el.clientWidth),true)
  }
  await page.getByRole('switch').click()
  await click('配对')
  await page.getByText('1234 ABCD 5678 EF90').waitFor()
  await capture('pair')
  await click('一致，配对')
  await click('发送')
  await click('浏览')
  await page.getByText('工作记录',{exact:true}).waitFor()
  await capture('detail')
  await click('共享只读文件夹…')
  await click('工作记录')
  await click('子目录')
  await click('记录.md')
  await page.waitForFunction(()=>window.opened==='记录.md')
  await page.locator('[title="上一级"]').click()
  await page.getByText('子目录',{exact:true}).waitFor()
  await page.locator('[title="上一级"]').click()
  await click('双向同步…')
  await page.getByText('同步文件夹',{exact:true}).waitFor()
  await page.setViewportSize({width:190,height:740})
  await page.evaluate(()=>document.body.classList.add('light'))
  await capture('home')
  await click('接收目录')
  assert.equal(await page.evaluate(()=>window.folder),'D:/接收目录')
  const calls = await page.evaluate(()=>window.calls)
  assert.deepEqual(calls.find(a=>a.op==='send').source, {kind:'document',name:'临时记录.md',text:'草稿\r\n正文',encoding:'UTF-8',bom:false})
  assert.equal(calls.find(a=>a.op==='download').path,'子目录/记录.md')
  assert.equal(calls.find(a=>a.op==='subscribe').both,true)
  assert.equal(calls.find(a=>a.op==='share').writable,false)
  assert.deepEqual(errors,[])
  console.log('设备侧栏、配对、草稿快传、共享、浏览、下载打开与同步操作通过')
} finally {
  await browser?.close()
  await server?.close()
  await rm(cacheDir,{recursive:true,force:true})
}
