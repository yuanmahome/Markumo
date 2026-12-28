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
      seen:[{id:'B',ip:'192.168.110.218',name:'记录电脑'},{id:'A',ip:'192.168.110.219',name:'记录电脑'}],
      reports:{}, addresses:['192.168.110.166','172.23.208.1','100.67.0.78'],
    }
    window.updatePeers = peers=>{state.seen=peers}
    window.updateAddresses = addresses=>{state.addresses=addresses}
    const calls = window.calls = []
    Object.defineProperty(navigator, 'clipboard', {value:{writeText:async text=>{window.copied=text}}})
    window.addEventListener('editor-notice', event=>{window.notice=event.detail})
    window.__TAURI_INTERNALS__ = {
      async invoke(cmd, args) {
        if (cmd === 'lan_status') return structuredClone(state)
        const a = args.action
        calls.push(a)
        if (a.op === 'enable') state.config.enabled = a.enabled
        if (a.op === 'pair') {
          const device = a.id ? state.seen.find(p=>p.id===a.id) : {id:'T',ip:a.ip,name:'移动电脑'}
          state.pending = {...device,code:'1234ABCD5678EF90',waiting:false}
        }
        if (a.op === 'confirm') {
          if (!a.accept) { state.pending=null; return true }
          state.seen = state.seen.filter(p=>p.id===state.pending.id)
          state.config.peers = [...state.seen]
          state.pending = null
          state.config.inbox = ['实操.txt','运营.txt','截图.png'].map(file=>({file,from:'记录电脑'}))
        }
        if (a.op === 'browse') return !a.root ? [{id:'notes',name:'工作记录',writable:true}] :
          !a.dir ? [{name:'子目录',folder:true}] : [{name:'记录.md',folder:false,size:1024}]
        if (a.op === 'download') {
          await new Promise(resolve=>{window.finishDownload=resolve})
          state.config.inbox.push({file:'记录.md',from:'记录电脑'})
          return '记录.md'
        }
        if (a.op === 'subscribe') state.config.jobs.push({...a,id:'job',remote:'notes',name:'工作记录',dir:'D:/接收目录'})
        if (a.op === 'share') state.config.shares.push({...a,id:'share',dir:'D:/共享目录'})
        if (a.op === 'saveAs') {
          if (a.file === '运营.txt') throw '接收文件已移动'
          if (a.file === '实操.txt') return null
          await new Promise(resolve=>{window.finishSave=resolve})
          return true
        }
        if (a.op === 'open') {
          if (a.file === '截图.png') await new Promise(resolve=>{window.finishOpen=resolve})
          if (a.file === '运营.txt') throw '接收文件已移动'
          return {name:a.file}
        }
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
    if (process.env.MARKUMO_TEST_OUTPUT) await page.locator('.devices').screenshot({path:path.join(process.env.MARKUMO_TEST_OUTPUT,name+'.png')})
    assert.equal(await page.locator('main').evaluate(el=>el.scrollWidth<=el.clientWidth),true)
    assert.equal(await page.locator('.address').evaluateAll(nodes=>nodes.every(el=>
      el.scrollWidth<=el.clientWidth && el.clientHeight<=Math.ceil(parseFloat(getComputedStyle(el).lineHeight))
    )),true, name+' 内的 IP 应完整显示在一行')
  }
  await page.getByRole('switch').click()
  const local = page.locator('.local')
  const list = local.locator('.local-address')
  const more = local.getByRole('button',{name:'更多',exact:true})
  await local.getByText('192.168.110.166',{exact:true}).waitFor()
  assert.deepEqual(await list.allTextContents(),['192.168.110.166'])
  await page.setViewportSize({width:190,height:740})
  await more.click()
  assert.deepEqual(await list.allTextContents(),['192.168.110.166','172.23.208.1','100.67.0.78'])
  await capture('expanded-narrow')
  await page.getByTitle('复制 100.67.0.78').click()
  assert.equal(await page.evaluate(()=>window.copied),'100.67.0.78')
  await page.getByText('172.23.208.1',{exact:true}).waitFor()
  await page.locator('.nearby').getByText('192.168.110.219').waitFor()
  await page.getByTitle('复制 172.23.208.1').click()
  assert.equal(await page.evaluate(()=>window.copied),'172.23.208.1')
  await local.getByRole('button',{name:'收起',exact:true}).click()
  assert.deepEqual(await list.allTextContents(),['192.168.110.166'])
  await capture('nearby')
  await page.getByRole('button',{name:'配对 记录电脑 192.168.110.219'}).click()
  await page.getByText('1234 ABCD 5678 EF90').waitFor()
  await page.locator('.pair').getByText('192.168.110.219').waitFor()
  await capture('pair')
  await click('一致，配对')
  const peer = page.getByRole('button',{name:'浏览 记录电脑 的共享目录'})
  await peer.waitFor()
  await peer.getByText('192.168.110.219').waitFor()
  await capture('send')
  await click('发送')
  await page.setViewportSize({width:254,height:740})
  assert.match(await peer.getAttribute('title'),/在线.*192\.168\.110\.219/)
  assert.equal(await page.getByText('附近设备').count(),0)
  await page.getByTitle('输入 IP 配对').click()
  assert.equal(await page.getByLabel('对方内网 IP').evaluate(el=>el === document.activeElement),true)
  await page.getByLabel('对方内网 IP').fill(' 100.67.0.78 ')
  await page.keyboard.press('Enter')
  await page.locator('.pair').getByText('100.67.0.78').waitFor()
  assert.equal(await page.evaluate(()=>window.calls.filter(a=>a.op==='pair').at(-1).ip),'100.67.0.78')
  await click('拒绝')
  await page.locator('.pair').waitFor({state:'hidden'})
  await page.evaluate(()=>document.body.classList.add('light'))
  await page.mouse.move(0,0)
  await capture('inbox')
  await more.click()
  await page.mouse.move(0,0)
  await capture('expanded')
  await local.getByRole('button',{name:'收起',exact:true}).click()
  const picture = page.getByRole('button',{name:'截图.png',exact:true})
  assert.match(await picture.getAttribute('title'),/来自 记录电脑/)
  assert.equal(await page.locator('.receipt small').count(),0)
  const positions = () => page.locator('.receipt .clip').evaluateAll(nodes=>nodes.map(el=>{
    const {x,y,width,height}=el.getBoundingClientRect()
    return [x,y,width,height]
  }))
  const before = await positions()
  assert.equal(before.length,3)
  const menu=page.getByRole('menu',{name:'接收文件操作'})
  const text=page.getByRole('button',{name:'实操.txt',exact:true})
  const saveAs=menu.getByRole('menuitem',{name:'另存为…'})
  await page.evaluate(()=>{window.notice='';document.addEventListener('contextmenu',e=>{window.menuEvent=e},{capture:true,once:true})})
  await picture.click({button:'right'})
  await menu.waitFor()
  assert.equal(await page.evaluate(()=>window.menuEvent.defaultPrevented),true)
  assert.deepEqual(await menu.getByRole('menuitem').allTextContents(),['打开','另存为…','在文件管理器中显示'])
  await saveAs.hover()
  if (process.env.MARKUMO_TEST_OUTPUT) await page.screenshot({path:path.join(process.env.MARKUMO_TEST_OUTPUT,'save-receipt-menu.png')})
  await saveAs.click()
  await menu.waitFor({state:'hidden'})
  await picture.locator('.spinner').waitFor()
  assert.deepEqual(await page.evaluate(()=>window.calls.at(-1)),{op:'saveAs',file:'截图.png'})
  assert.equal(await page.evaluate(()=>window.opened),undefined)
  assert.deepEqual(await positions(),before)
  await page.evaluate(()=>window.finishSave())
  await page.waitForFunction(()=>window.notice==='已保存副本')
  await picture.locator('.spinner').waitFor({state:'hidden'})
  await page.evaluate(()=>{window.notice=''})
  await text.focus()
  await page.keyboard.press('Shift+F10')
  await menu.waitFor()
  await page.keyboard.press('ArrowDown')
  await page.keyboard.press('Enter')
  await page.waitForFunction(()=>window.calls.at(-1).op==='saveAs' && window.calls.at(-1).file==='实操.txt')
  assert.equal(await page.evaluate(()=>window.notice),'')
  assert.equal(await page.evaluate(()=>window.opened),undefined)
  await page.getByRole('button',{name:'运营.txt',exact:true}).click({button:'right'})
  await saveAs.click()
  await page.waitForFunction(()=>window.notice==='接收文件已移动')
  await page.evaluate(()=>{window.notice=''})
  assert.deepEqual(await page.evaluate(()=>window.calls.filter(a=>a.op==='saveAs').map(a=>a.file)),['截图.png','实操.txt','运营.txt'])
  await text.click({button:'right'})
  await menu.getByRole('menuitem',{name:'在文件管理器中显示'}).click()
  await page.waitForFunction(()=>window.calls.at(-1).op==='reveal'&&window.calls.at(-1).file==='实操.txt')
  await picture.click({button:'right'})
  await page.keyboard.press('Escape')
  await menu.waitFor({state:'hidden'})
  assert.deepEqual(await positions(),before)
  console.log('接收列表右键、取消网页菜单、原文件另存、Shift+F10、取消、错误和定位通过')
  await click('实操.txt')
  await page.waitForFunction(()=>window.opened==='实操.txt')
  assert.deepEqual(await positions(),before,'直接打开文本时文件列表不得移动')
  await picture.click()
  await picture.locator('.spinner').waitFor()
  assert.deepEqual(await positions(),before,'慢速打开时文件列表不得移动')
  await capture('opening')
  await picture.click()
  await page.evaluate(()=>window.finishOpen())
  await page.waitForFunction(()=>window.opened==='截图.png')
  assert.deepEqual(await positions(),before,'打开结束时文件列表不得移动')
  assert.equal(await page.evaluate(()=>window.calls.filter(a=>a.op==='open' && a.file==='截图.png').length),1)
  await click('运营.txt')
  await page.waitForFunction(()=>window.notice==='接收文件已移动')
  assert.deepEqual(await positions(),before,'打开出错时文件列表不得移动')
  await page.getByRole('button',{name:'定位 实操.txt'}).focus()
  await page.keyboard.press('Enter')
  assert.equal(await page.evaluate(()=>window.calls.some(a=>a.op==='reveal' && a.file==='实操.txt')),true)
  await page.evaluate(()=>document.body.classList.remove('light'))
  await page.evaluate(()=>window.updatePeers([{id:'A',ip:'192.168.110.220',name:'记录电脑'}]))
  await peer.getByText('192.168.110.220').waitFor()
  await peer.click()
  await page.getByText('工作记录',{exact:true}).waitFor()
  await page.locator('.header').getByText('192.168.110.220').waitFor()
  await page.setViewportSize({width:190,height:740})
  await capture('detail')
  await page.setViewportSize({width:254,height:740})
  await click('共享只读文件夹…')
  await click('工作记录')
  await click('子目录')
  const remote = page.getByText('记录.md',{exact:true})
  await remote.waitFor()
  const fileBox = await remote.boundingBox()
  await remote.click()
  await page.locator('.file .spinner').waitFor()
  assert.deepEqual(await remote.boundingBox(),fileBox,'下载并打开时文件名位置不得变化')
  await page.evaluate(()=>window.finishDownload())
  await page.waitForFunction(()=>window.opened==='记录.md')
  await page.locator('[title="上一级"]').click()
  await page.getByText('子目录',{exact:true}).waitFor()
  await page.locator('[title="上一级"]').click()
  await click('双向同步…')
  await page.getByText('同步文件夹',{exact:true}).waitFor()
  await page.setViewportSize({width:190,height:740})
  await page.evaluate(()=>document.body.classList.add('light'))
  await capture('home')
  await page.evaluate(()=>window.updatePeers([]))
  await peer.getByText('已保存').waitFor()
  await peer.getByText('192.168.110.219').waitFor()
  await capture('saved')
  await more.click()
  await page.evaluate(()=>window.updateAddresses(['100.67.0.78']))
  await local.getByText('100.67.0.78',{exact:true}).waitFor()
  await local.locator('.address-toggle').waitFor({state:'hidden'})
  assert.deepEqual(await list.allTextContents(),['100.67.0.78'])
  await page.evaluate(()=>window.updateAddresses(['192.168.5.6','100.67.0.78']))
  await more.waitFor()
  assert.deepEqual(await list.allTextContents(),['192.168.5.6'])
  await click('接收目录')
  assert.equal(await page.evaluate(()=>window.folder),'D:/接收目录')
  const calls = await page.evaluate(()=>window.calls)
  assert.deepEqual(calls.find(a=>a.op==='pair'),{op:'pair',id:'A',ip:'192.168.110.219'})
  assert.equal(calls.find(a=>a.op==='send').peer,'A')
  assert.deepEqual(calls.find(a=>a.op==='send').source, {kind:'document',name:'临时记录.md',text:'草稿\r\n正文',encoding:'UTF-8',bom:false})
  assert.equal(calls.find(a=>a.op==='download').path,'子目录/记录.md')
  assert.equal(calls.find(a=>a.op==='subscribe').both,true)
  assert.equal(calls.find(a=>a.op==='share').writable,false)
  assert.deepEqual(errors,[])
  console.log('设备 IP 常显、地址更新与复制、配对、草稿快传、共享、浏览、文件打开位置与同步操作通过')
} finally {
  await browser?.close()
  await server?.close()
  await rm(cacheDir,{recursive:true,force:true})
}
