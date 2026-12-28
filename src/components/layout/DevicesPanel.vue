<template>
  <div class="devices">
    <p v-if="!status && !error">正在读取设备…</p>
    <div v-if="config && status" class="row header">
      <button v-if="selected" class="subject endpoint" @click="up" :title="folder ? '上一级' : '返回设备'">
        <span class="row">
          <span v-if="slow && busy && !busy.file" class="spinner" :title="busy.label" aria-hidden="true" />
          <Icon v-else class="back" name="chevron-right" />
          <b class="clip">{{ selected.name }}</b>
          <small v-if="!online(selected)" class="saved">已保存</small>
        </span>
        <small class="address">{{ online(selected) || selected.ip }}</small>
      </button>
      <b v-else class="subject">局域网互联</b>
      <span v-if="!selected && slow && busy && !busy.file" class="spinner" :title="busy.label" aria-hidden="true" />
      <button class="switch" role="switch" aria-label="局域网互联" :aria-checked="config.enabled"
        @click="toggleEnabled(!config.enabled)"><span /></button>
    </div>

    <section v-if="pending" class="pair" aria-label="配对确认">
      <b>{{ pending.name }}</b> <small class="address">{{ pending.ip }}</small>
      <code>{{ pending.code.match(/.{4}/g)?.join(' ') }}</code>
      <p v-if="pending.waiting">等待对方确认…</p>
      <template v-else>
        <p>请核对两台电脑的配对码</p>
        <div class="row">
          <button class="primary" @click="decide(true)">一致，配对</button>
          <button @click="decide(false)">拒绝</button>
        </div>
      </template>
    </section>
    <p v-else-if="pairing" role="status">正在连接…</p>
    <div v-if="target" class="row selected-file">
      <FileIcon :name="target.name" />
      <span class="clip subject" :title="target.name">{{ target.name }}</span>
      <button class="tool" title="取消发送" @click="emit('clear')"><Icon name="close" /></button>
    </div>
    <span class="sr-only" role="status">{{ slow ? busy?.label : '' }}</span>
    <p v-if="error || (status?.error && !pending)" class="warning" role="alert">{{ error || status?.error }}</p>

    <template v-if="status && config">
      <template v-if="!selected">
        <section v-if="!config.enabled" class="empty">
          <Icon name="devices" />
          <p>在两台电脑上开启互联，即可配对、发送和同步文件。</p>
        </section>
        <template v-else>
          <section class="local">
            <div v-if="rename === undefined" class="row">
              <button class="row subject" :title="config.name + ' · 修改设备名'" @click="rename = config.name">
                <Icon name="system" /><span class="clip">{{ config.name }}</span>
              </button>
              <button v-if="addresses.length > 1" class="row link address-toggle" :aria-expanded="showAddresses"
                :title="showAddresses ? '收起其他本机 IP' : '显示更多本机 IP'" @click="showAddresses = !showAddresses">
                {{ showAddresses ? '收起' : '更多' }}<Icon :name="showAddresses ? 'chevron-down' : 'chevron-right'" />
              </button>
            </div>
            <form v-else class="row" @submit.prevent="changeName">
              <input v-model="rename" maxlength="48" aria-label="本机设备名" @keydown.esc="rename = undefined" />
              <button class="tool" title="保存设备名"><Icon name="check" /></button>
              <button type="button" class="tool" title="取消" @click="rename = undefined"><Icon name="close" /></button>
            </form>
            <p v-if="!addresses.length">正在查找内网地址…</p>
            <button v-for="address in visibleAddresses" :key="address" class="row wide local-address"
              :title="'复制 ' + address" :aria-label="'复制本机 IP ' + address" @click="copyAddress(address)">
              <small class="address subject">{{ address }}</small>
              <Icon :name="copied === address ? 'check' : 'copy'" />
            </button>
          </section>
          <section>
            <div class="row">
              <h4 class="subject">{{ config.peers.length ? (target ? '发送到' : '已配对') : '附近设备' }}</h4>
              <button :class="config.peers.length ? 'tool' : 'link'" :aria-expanded="manual"
                :title="manual ? '收起' : '输入 IP 配对'" @click="toggleManual">
                <Icon v-if="config.peers.length" :name="manual ? 'close' : 'plus'" />
                <template v-else>{{ manual ? '收起' : '输入 IP' }}</template>
              </button>
            </div>
            <form v-if="manual" class="row" @submit.prevent="pair(ip)" @keydown.esc="manual = false">
              <input ref="ipInput" v-model="ip" placeholder="对方 IPv4 地址" title="局域网或 Tailscale IPv4 地址" aria-label="对方内网 IP" autocomplete="off" />
              <button class="primary" :disabled="!ip.trim() || !!pending || pairing">配对</button>
            </form>
            <div v-for="peer in config.peers" :key="peer.id" class="row">
              <button class="subject row peer" :title="peerTitle(peer)" :aria-description="peerTitle(peer)"
                :aria-label="'浏览 ' + peer.name + ' 的共享目录'" @click="enter(peer)">
                <span class="subject endpoint">
                  <span class="row">
                    <span class="presence"><i :class="{ online: online(peer) }" /></span>
                    <span class="clip">{{ peer.name }}</span>
                    <small v-if="!online(peer)" class="saved">已保存</small>
                  </span>
                  <small class="address">{{ online(peer) || peer.ip }}</small>
                </span>
                <Icon v-if="!target" name="chevron-right" />
              </button>
              <button v-if="target" class="primary" :disabled="!!busy" :aria-description="peerTitle(peer)"
                :title="peerTitle(peer)" @click="send(peer)">发送</button>
            </div>
            <h4 v-if="config.peers.length && nearby.length" class="item">附近设备</h4>
            <p v-if="status.discoveryError" class="warning">{{ status.discoveryError }}</p>
            <p v-else-if="!nearby.length && !manual && !config.peers.length">等待同一内网中的设备…</p>
            <div v-for="device in nearby" :key="device.id" class="row nearby">
              <span class="subject endpoint" :title="device.name">
                <span class="row"><Icon name="devices" /><span class="clip">{{ device.name }}</span></span>
                <small class="address">{{ device.ip }}</small>
              </span>
              <button class="link" :aria-label="'配对 ' + device.name + ' ' + device.ip"
                :disabled="!!pending || pairing" @click="pair(device.ip, device.id)">配对</button>
            </div>
          </section>
        </template>

        <section v-if="config.jobs.length">
          <h4>同步文件夹</h4>
          <div v-for="job in config.jobs" :key="job.id" class="item">
            <div class="row job">
              <button class="row subject" :title="jobTitle(job)" @click="emit('open-folder', job.dir)">
                <Icon name="folder" /><span class="clip">{{ baseName(job.dir) }}</span>
              </button>
              <button class="tool" title="在文件管理器中显示" @click="run('正在定位…', () => perform({ op: 'reveal', job: job.id }))"><Icon name="locate" /></button>
              <button class="tool" title="立即同步" :disabled="!config.enabled || status.reports[job.id]?.running || !!busy" @click="run('正在同步…', () => perform({ op: 'sync', id: job.id }))"><Icon name="refresh" /></button>
              <button class="tool" title="停止同步，保留本机文件" @click="remove('unsubscribe', job.id)">
                <span v-if="confirmRemove === job.id">确认</span><Icon v-else name="close" />
              </button>
            </div>
            <small :class="{ warning: status.reports[job.id]?.failed }">
              {{ job.both ? '双向' : '单向接收' }} · {{ !config.enabled ? '已暂停' : status.reports[job.id]?.running ? '同步中…' : status.reports[job.id]?.message || '等待同步' }}
            </small>
          </div>
        </section>
        <section v-if="config.inbox.length || config.enabled" @contextmenu.prevent>
          <div class="row">
            <h4 class="subject">接收文件</h4>
            <button class="tool" title="在文件管理器中显示接收目录" @click="run('正在定位…', () => perform({ op: 'reveal' }))"><Icon name="open" /></button>
          </div>
          <div v-for="receipt in config.inbox.slice(0, more ? 100 : 8)" :key="receipt.file" class="row file receipt"
            @contextmenu.prevent.stop="showReceiptMenu($event, receipt.file)"
            @keydown.shift.f10.prevent.stop="showReceiptMenu($event, receipt.file)">
            <button class="row subject" :title="receipt.file + '\n来自 ' + receipt.from" :aria-description="'来自 ' + receipt.from"
              :aria-busy="busy?.file === receipt.file" @click="openReceipt(receipt.file)">
              <span v-if="slow && busy?.file === receipt.file" class="spinner" aria-hidden="true" />
              <FileIcon v-else :name="receipt.file" />
              <span class="clip">{{ receipt.file }}</span>
            </button>
            <button class="tool locate" title="在文件管理器中显示" :aria-label="'定位 ' + receipt.file"
              @click="revealReceipt(receipt.file)"><Icon name="locate" /></button>
          </div>
          <ContextMenu ref="receiptMenu" />
          <button v-if="config.inbox.length > 8" class="link" @click="more = !more">{{ more ? '收起' : '更多记录' }}</button>
        </section>
      </template>

      <template v-else-if="folder">
        <section>
          <div class="row">
            <b class="subject path">{{ folder.name }}{{ dir ? '/' + dir : '' }}</b>
            <button class="tool" title="刷新" @click="browse(folder, dir)"><Icon name="refresh" /></button>
          </div>
          <p v-if="!entries.length">没有可浏览的文件</p>
          <div v-for="entry in entries" :key="entry.name" class="row file">
            <button class="row subject" :title="entry.folder ? entry.name : '下载并打开 ' + entry.name" :aria-busy="busy?.file === entry.name"
              @click="entry.folder ? browse(folder, joined(entry.name)) : download(entry.name, true)">
              <Icon v-if="entry.folder" name="folder" />
              <span v-else-if="slow && busy?.file === entry.name" class="spinner" aria-hidden="true" />
              <FileIcon v-else :name="entry.name" />
              <span class="clip">{{ entry.name }}</span>
            </button>
            <button v-if="!entry.folder" class="tool" :title="'下载到接收目录 · ' + Math.ceil(entry.size / 1024) + ' KB'" @click="download(entry.name, false)"><Icon name="download" /></button>
          </div>
        </section>
      </template>
      <template v-else>
        <section>
          <div class="row">
            <button class="primary subject clip" :disabled="(!activeDoc && !target) || !!busy" :title="target?.name || activeDoc?.name" @click="send(selected)">{{ target ? '发送所选文件' : '发送当前文档' }}</button>
            <button class="link" :disabled="!!busy" @click="send(selected, true)">选文件…</button>
          </div>
        </section>
        <section>
          <div class="row">
            <h4 class="subject">对方共享</h4>
            <button class="tool" title="刷新共享目录" @click="browse()"><Icon name="refresh" /></button>
          </div>
          <p v-if="roots && !roots.length && !error">对方尚未共享文件夹</p>
          <div v-for="root in roots" :key="root.id" class="item">
            <button class="row wide" :title="root.name" @click="browse(root)">
              <Icon name="folder" /><span class="clip subject">{{ root.name }}</span><Icon name="chevron-right" />
            </button>
            <small v-if="config.jobs.some(j => j.remote === root.id && j.peer === peerId)">已添加同步</small>
            <div v-else class="row wrap">
              <button class="link" @click="subscribe(root, false)">单向接收…</button>
              <button v-if="root.writable" class="link" title="所选本机目录中的文档也会上传到对方" @click="subscribe(root, true)">双向同步…</button>
            </div>
          </div>
        </section>
        <section>
          <h4>共享给对方</h4>
          <div v-for="share in shares" :key="share.id" class="row item">
            <span class="subject">
              <span class="clip" :title="readablePath(share.dir)">{{ baseName(share.dir) }}</span>
              <small>{{ share.writable ? '读写' : '只读' }}</small>
            </span>
            <button class="link" @click="remove('unshare', share.id)">{{ confirmRemove === share.id ? '确认' : '取消共享' }}</button>
          </div>
          <label class="row"><input v-model="writable" type="checkbox" />允许对方写入</label>
          <button class="row link" @click="shareFolder"><Icon name="plus" />{{ writable ? '共享读写文件夹…' : '共享只读文件夹…' }}</button>
        </section>
        <section>
          <button class="warning" @click="remove('forget', peerId)">{{ confirmRemove === peerId ? '确认解除并停止共享与同步' : '解除配对' }}</button>
        </section>
      </template>
    </template>
  </div>
</template>

<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, shallowRef, watch } from 'vue'
import Icon from '../common/Icon.vue'
import FileIcon from '../common/FileIcon.vue'
import ContextMenu from '../common/ContextMenu.vue'
import { CommandRegistry, menuCommand } from '../../features/shell/menuModel'
import { fileError, type FileController } from '../../features/files/FileController'
import type { OpenFile } from '../../features/files/contracts'
import type { EditorDocument } from '../../types'
import { readablePath } from '../../features/shell/pathDisplay'
import { textClipboard } from '../../features/shell/clipboard'
import {
  getStatus, perform, sendSource, type Device, type LanStatus, type RemoteFile,
  type SendTarget, type SharedFolder,
} from '../../features/lan/devices'

const props = defineProps<{ files: FileController; activeDoc: EditorDocument | null; target?: SendTarget }>()
const emit = defineEmits<{ (event: 'clear'): void; (event: 'open-folder', path: string): void }>()
const status = shallowRef<LanStatus>()
const config = computed(() => status.value?.config)
const addresses = computed(() => [...new Set(status.value?.addresses)])
const showAddresses = ref(false)
const visibleAddresses = computed(() => showAddresses.value ? addresses.value : addresses.value.slice(0, 1))
watch(() => addresses.value.length, count => { if (count < 2) showAddresses.value = false })
const pending = computed(() => status.value?.pending)
const seen = computed(() => new Map(status.value?.seen.map(p => [p.id, p])))
const nearby = computed(() => status.value?.seen.filter(p => !config.value?.peers.some(peer => peer.id === p.id)) || [])
const peerId = ref('')
const selected = computed(() => config.value?.peers.find(p => p.id === peerId.value))
const shares = computed(() => config.value?.shares.filter(s => s.peer === peerId.value) || [])
const roots = shallowRef<SharedFolder[]>()
const folder = shallowRef<SharedFolder>()
const dir = ref('')
const entries = shallowRef<RemoteFile[]>([])
const ip = ref('')
const ipInput = ref<HTMLInputElement>()
const copied = ref('')
const rename = ref<string>()
const manual = ref(false)
const writable = ref(false)
const pairing = ref(false)
const busy = shallowRef<{ label: string; file?: string }>()
const slow = ref(false)
const error = ref('')
const confirmRemove = ref('')
const more = ref(false)
const receiptMenu = ref<InstanceType<typeof ContextMenu>>()
let generation = 0
let timer: number | undefined
let progressTimer: number | undefined
let copiedTimer: number | undefined
let mounted = true

function baseName(path: string) {
  return path.split(/[\\/]/).pop() || path
}
function joined(name: string) {
  return dir.value ? dir.value + '/' + name : name
}
function online(peer: Device) {
  return seen.value.get(peer.id)?.ip
}
function peerTitle(peer: Device) {
  const address = online(peer)
  return `${peer.name} · ${address ? '在线' : '未发现'} · ${address || peer.ip}`
}
function jobTitle(job: LanStatus['config']['jobs'][number]) {
  const source = config.value?.peers.find(p => p.id === job.peer)?.name
  return `在工作区打开 ${readablePath(job.dir)}\n${source ? source + ' / ' : ''}${job.name}`
}

async function toggleManual() {
  manual.value = !manual.value
  await nextTick()
  if (manual.value) ipInput.value?.focus()
}

async function copyAddress(address: string) {
  try {
    await textClipboard.writeText(address)
    if (!mounted) return
    copied.value = address
    window.clearTimeout(copiedTimer)
    copiedTimer = window.setTimeout(() => { copied.value = '' }, 1500)
  } catch (e) { error.value = fileError(e) }
}

async function refresh() {
  const current = ++generation
  try {
    const next = await getStatus()
    if (mounted && current === generation) {
      status.value = next
      if (peerId.value && (!next.config.enabled || !selected.value)) home()
    }
  } catch (e) { error.value = fileError(e) }
}

onMounted(() => {
  void refresh()
  timer = window.setInterval(refresh, 1300)
})
onUnmounted(() => {
  mounted = false
  window.clearInterval(timer)
  window.clearTimeout(progressTimer)
  window.clearTimeout(copiedTimer)
})
watch(() => props.target, target => { if (target) home() })

function home() {
  peerId.value = ''
  roots.value = undefined
  entries.value = []
  folder.value = undefined
  dir.value = ''
  writable.value = false
  confirmRemove.value = ''
  error.value = ''
}

async function run(label: string, task: () => Promise<unknown>, file?: string) {
  if (busy.value) return
  busy.value = { label, file }
  progressTimer = window.setTimeout(() => { slow.value = true }, 200)
  error.value = ''
  try { await task() }
  catch (e) {
    if (file) window.dispatchEvent(new CustomEvent('editor-notice', { detail: fileError(e) }))
    else error.value = fileError(e)
  } finally {
    window.clearTimeout(progressTimer)
    slow.value = false
    busy.value = undefined
    if (mounted) await refresh()
  }
}

async function pair(address: string, id?: string) {
  if (pairing.value || pending.value) return
  pairing.value = true
  error.value = ''
  try {
    await perform({ op: 'pair', ip: address.trim(), id })
    manual.value = false
    ip.value = ''
  } catch (e) { error.value = fileError(e) }
  finally { pairing.value = false; await refresh() }
}

function remove(op: 'unshare' | 'forget' | 'unsubscribe', id: string) {
  if (confirmRemove.value !== id) {
    confirmRemove.value = id
    return
  }
  confirmRemove.value = ''
  void run('正在移除…', () => op === 'forget' ? perform({ op, peer: id }) : perform({ op, id }))
}

function enter(peer: Device) {
  if (busy.value) return
  home()
  peerId.value = peer.id
  browse()
}

function browse(root?: SharedFolder, path = '') {
  const peer = peerId.value
  void run('正在读取共享目录…', async () => {
    if (!root) {
      const result = await perform<SharedFolder[]>({ op: 'browse', peer, dir: '' })
      if (peer !== peerId.value) return
      roots.value = result
    } else {
      const result = await perform<RemoteFile[]>({ op: 'browse', peer, root: root.id, dir: path })
      if (peer !== peerId.value) return
      entries.value = result
    }
    folder.value = root
    dir.value = path
  })
}

function up() {
  if (dir.value && !error.value) browse(folder.value, dir.value.split('/').slice(0, -1).join('/'))
  else if (folder.value) {
    folder.value = undefined
    entries.value = []
    dir.value = ''
    error.value = ''
  } else home()
}

function send(peer: Device, pick = false) {
  const target = props.target || (props.activeDoc && { id: props.activeDoc.id, name: props.activeDoc.name })
  void run('正在发送…', async () => {
    const source = sendSource(props.files, pick ? undefined : target || undefined)
    const sent = await perform({ op: 'send', peer: peer.id, source })
    if (sent) {
      if (!pick && target === props.target) emit('clear')
      window.dispatchEvent(new CustomEvent('editor-notice', { detail: '已发送到 ' + peer.name }))
    }
  })
}

async function open(file: string) {
  const document = await perform<OpenFile>({ op: 'open', file })
  props.files.accept(document)
}

function openReceipt(file: string) {
  return run('正在打开…', () => open(file), file)
}

function revealReceipt(file: string) {
  return run('正在定位…', () => perform({ op: 'reveal', file }), file)
}

function saveReceipt(file: string) {
  return run('正在另存为…', async () => {
    if (await perform({ op: 'saveAs', file })) {
      window.dispatchEvent(new CustomEvent('editor-notice', { detail: '已保存副本' }))
    }
  }, file)
}

function showReceiptMenu(event: MouseEvent | KeyboardEvent, file: string) {
  const enabled = !busy.value
  const actions = [
    { id: 'receipt-open', title: '打开', enabled, run: () => openReceipt(file) },
    { id: 'receipt-save-as', title: '另存为…', enabled, run: () => saveReceipt(file) },
    { id: 'receipt-reveal', title: '在文件管理器中显示', enabled, run: () => revealReceipt(file) },
  ]
  receiptMenu.value?.open(event, actions.map(a => menuCommand(a.id)), new CommandRegistry(actions), '接收文件操作')
}

function download(name: string, show: boolean) {
  const root = folder.value?.id
  if (!root) return
  void run('正在下载…', async () => {
    const file = await perform<string>({ op: 'download', peer: peerId.value, root, path: joined(name) })
    if (show) await open(file)
  }, name)
}

function subscribe(root: SharedFolder, both: boolean) {
  void run('请选择本机同步目录…', async () => {
    const added = await perform({ op: 'subscribe', peer: peerId.value, root: root.id, both })
    if (added) home()
  })
}

function changeName() {
  if (!rename.value?.trim()) return
  const name = rename.value
  void run('正在保存…', async () => {
    await perform({ op: 'rename', name })
    rename.value = undefined
  })
}
async function toggleEnabled(enabled: boolean) {
  error.value = ''
  try { await perform({ op: 'enable', enabled }) }
  catch (e) { error.value = fileError(e) }
  await refresh()
}

async function decide(accept: boolean) {
  if (!pending.value) return
  try { await perform({ op: 'confirm', code: pending.value.code, accept }) }
  catch (e) { error.value = fileError(e) }
  await refresh()
}

function shareFolder() {
  void run('请选择共享目录…', async () => {
    const added = await perform({ op: 'share', peer: peerId.value, writable: writable.value })
    if (added) writable.value = false
  })
}
</script>

<style scoped>
.devices { color: var(--ink); font-size: var(--ui-font-size); overflow-wrap: anywhere; }
.row { display: flex; align-items: center; gap: 7px; min-width: 0; }
.subject { flex: 1; min-width: 0; text-align: left; }
.clip { display: block; max-width: 100%; white-space: nowrap; text-overflow: ellipsis; overflow: hidden; }
.wide { width: 100%; }
.wrap { flex-wrap: wrap; column-gap: 12px; row-gap: 0; }
.header, section, .selected-file { padding: 8px 14px; }
section { border-top: 1px solid var(--line); }
.header { padding-top: 3px; min-height: calc(var(--ui-row-height) + 11px); }
.local { border-top: 0; padding-top: 0; }
.address-toggle { gap: 2px; padding-left: 4px; }
.local .icon, .peer .icon, .nearby .icon { color: var(--sub); }
.local-address { min-height: 22px; padding-right: 4px; }
.local-address:hover .address, .local-address:hover .icon { color: var(--accent); }
.peer, .nearby { padding-block: 4px; }
.saved { flex: none; }
h4, p { margin: 0; }
h4, small, p, label, .link, .tool { font-size: var(--ui-small-font-size); }
small, h4, p, label { color: var(--sub); }
small { display: block; }
h4 { font-weight: 600; }
p { padding: 5px 0; }
.devices > p { margin-inline: 14px; }
button { border-radius: 5px; min-height: 26px; text-align: left; }
button:not(:disabled):hover { background: var(--hover); color: var(--bright); }
button.link { color: var(--accent); }
button.tool { color: var(--sub); display: grid; place-items: center; min-width: 24px; }
button.primary { padding: 4px 8px; color: var(--accent); background: var(--accentbg); text-align: center; font-size: var(--ui-small-font-size); }
button.primary:not(:disabled):hover { color: var(--app); background: var(--accent); }
button.switch { display: grid; align-items: center; width: 30px; min-height: 18px; border-radius: 10px; background: var(--muted); padding: 3px; }
button.switch[aria-checked=true] { background: var(--accent); justify-items: end; }
button.switch:not(:disabled):hover { outline: 1px solid var(--sub); background: var(--muted); }
button.switch[aria-checked=true]:not(:disabled):hover { background: var(--accent); }
.switch span { border-radius: 50%; width: 12px; height: 12px; background: white; }
.item { margin-top: 7px; }
.job { gap: 1px; }
.file, .peer { min-height: var(--ui-row-height); }
.peer, .receipt { margin-inline: -6px; padding-inline: 6px; border-radius: 5px; }
.peer { padding-right: 10px; }
.presence { display: grid; place-items: center; flex: none; width: var(--ui-icon-size); }
.receipt { gap: 0; }
.receipt > .subject { min-height: var(--ui-row-height); }
.receipt:hover, .receipt:focus-within { background: var(--hover); }
.receipt > .subject:not(:disabled):hover { background: transparent; }
.receipt .locate:not(:disabled):hover { background: var(--line); }
@media (hover: hover) and (pointer: fine) {
  .receipt:not(:hover):not(:focus-within) .locate { opacity: 0; }
}
.sr-only { position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap; }
.spinner {
  flex: 0 0 16px; width: 16px; height: 16px;
  border: 2px solid var(--accent); border-right-color: transparent; border-radius: 50%;
  animation: spin .75s linear infinite;
}
@keyframes spin { to { transform: rotate(360deg); } }
@media (prefers-reduced-motion: reduce) { .spinner { animation: none; } }
i { height: 7px; width: 7px; border-radius: 50%; background: var(--muted); flex: none; }
i.online { background: var(--green); }
input:not([type=checkbox]) { width: 0; flex: 1; background: var(--editor); border: 1px solid var(--line); padding: 4px; border-radius: 4px; }
input[type=checkbox] { margin: 0; accent-color: var(--accent); }
label { margin-block: 8px 4px; }
.address, code { font-family: var(--font-mono); }
code, .pair .address, .nearby .address { user-select: text; }
/* Keep room for all 15 IPv4 characters beside the send and pair actions. */
.endpoint .address, .local-address .address {
  padding-inline-start: clamp(0px, 100% - 15ch, var(--ui-icon-size) + 7px);
}
code { display: block; margin: 8px 0; color: var(--bright); font-weight: 600; }
.pair, .selected-file { background: var(--soft); }
.warning { color: var(--pink); }
.empty { text-align: center; padding: 24px 18px; }
.empty :deep(.icon) { width: 32px; height: 32px; color: var(--sub); margin-bottom: 8px; }
.back { transform: rotate(180deg); }
.path { font-size: var(--ui-small-font-size); }
</style>
