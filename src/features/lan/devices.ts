import type { InjectionKey } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import type { FileController } from '../files/FileController'

export type SendTarget = { name: string } & ({ id: string } | { path: string })
export const sendToDeviceKey: InjectionKey<(target: SendTarget) => void> = Symbol('sendToDevice')

export interface Device { id: string; name: string; ip: string }
export interface SharedFolder { id: string; name: string; writable: boolean }
export interface RemoteFile { name: string; folder: boolean; size: number }
export interface LanStatus {
  config: {
    enabled: boolean
    name: string
    peers: Device[]
    inbox: { file: string; from: string }[]
    shares: { id: string; peer: string; dir: string; writable: boolean }[]
    jobs: { id: string; peer: string; name: string; dir: string; both: boolean; remote: string }[]
  }
  seen: Device[]
  addresses: string[]
  pending: { name: string; ip: string; code: string; waiting: boolean } | null
  reports: Record<string, { running: boolean; failed: boolean; message: string }>
  error: string
  discoveryError: string
}

export function sendSource(files: FileController, target?: SendTarget) {
  if (!target) return { kind: 'pick' }
  if ('path' in target) return { kind: 'workspace', path: target.path }
  const doc = files.manager.metadata(target.id)
  if (!doc) throw new Error('该标签页已关闭')
  if (doc.fileToken && !doc.dirty) return { kind: 'token', token: doc.fileToken }
  // Serialize edits using the save path's encoding, BOM and mixed line endings.
  // A send must never call complete() or mark an unsaved document as saved.
  const snapshot = files.manager.saveSnapshot(target.id)
  if (!snapshot) throw new Error('请完成输入后再发送')
  return { kind: 'document', name: doc.name, text: snapshot.text.toString(), encoding: doc.encoding, bom: doc.bom }
}

type Action =
  | { op: 'enable'; enabled: boolean }
  | { op: 'rename'; name: string }
  | { op: 'pair'; ip: string; id?: string }
  | { op: 'confirm'; code: string; accept: boolean }
  | { op: 'forget'; peer: string }
  | { op: 'share'; peer: string; writable: boolean }
  | { op: 'subscribe'; peer: string; root: string; both: boolean }
  | { op: 'unsubscribe' | 'unshare' | 'sync'; id: string }
  | { op: 'send'; peer: string; source: ReturnType<typeof sendSource> }
  | { op: 'browse'; peer: string; root?: string; dir: string }
  | { op: 'download'; peer: string; root: string; path: string }
  | { op: 'open' | 'saveAs'; file: string }
  | { op: 'reveal'; file?: string; job?: string }

export const getStatus = () => invoke<LanStatus>('lan_status')
export const perform = <T = boolean | null>(action: Action) => invoke<T>('lan_action', { action })
