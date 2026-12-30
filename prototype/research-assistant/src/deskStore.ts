import { apiUrl, deskRequest, live } from './deskApi.ts'
import { readFile } from './readFiles.ts'
import type { Evidence, Original, State } from './types.ts'

// Only this endpoint receives the full private State (including notes).
// Chat takes paths resolved from its selected evidence, never a desk snapshot.
let revision: number | undefined
let conflict: Error | undefined
type Snapshot = { revision: number; state: State | null }

export async function loadDesk(): Promise<State | null> {
  if (!live) return null
  if (writing) throw Error('工作区正在保存，请稍后再载入。')
  const saved = await deskRequest<Snapshot>('/api/desk-store')
  if (
    !Number.isSafeInteger(saved.revision) ||
    saved.revision < 0 ||
    (saved.revision === 0
      ? saved.state !== null
      : saved.state?.schema !== 1 ||
        !Array.isArray(saved.state.projects) ||
        !saved.state.settings ||
        saved.state.personal)
  )
    throw Error('工作区数据格式不兼容，未载入或覆盖原记录。')
  revision = saved.revision
  conflict = undefined
  return saved.state
}

async function checked(response: Response) {
  if (!response.ok) {
    const reason = await response.json().catch(() => null)
    throw Error(reason?.error || '工作台请求失败（' + response.status + '）')
  }
  return response
}

async function persist(state: State) {
  const response = await fetch(apiUrl('/api/desk-store'), {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ revision, state }),
  })
  if (response.status === 409) {
    conflict = Error('其他窗口已更新工作区。请先复制未保存的改动，刷新后再编辑。')
    throw conflict
  }
  const saved: Snapshot = await (await checked(response)).json()
  if (revision === undefined || saved.revision !== revision + 1)
    throw Error('未能确认工作区的保存版本，请刷新核对。')
  revision = saved.revision
}

// One in-flight write and at most one queued snapshot. React emits immutable
// snapshots, so the latest pending state includes the earlier changes.
type Pending = { state: State; resolve: () => void; reject: (e: unknown) => void; done: Promise<void> }
let pending: Pending | undefined
let writing = false
async function drain() {
  while (pending) {
    const next = pending
    pending = undefined
    try {
      if (conflict) throw conflict
      await persist(next.state)
      next.resolve()
    } catch (e) {
      next.reject(e)
    }
  }
  writing = false
}

export function saveDesk(state: State): Promise<void> {
  if (!live) return Promise.resolve()
  if (conflict) return Promise.reject(conflict)
  if (revision === undefined) return Promise.reject(Error('工作区尚未成功载入，无法保存。'))
  if (pending) {
    pending.state = state
    return pending.done
  }
  let resolve!: () => void
  let reject!: (reason: unknown) => void
  const done = new Promise<void>((ok, fail) => {
    resolve = ok
    reject = fail
  })
  pending = { state, resolve, reject, done }
  if (!writing) {
    writing = true
    queueMicrotask(drain)
  }
  return done
}

type Material = { id: string; size: number; current: boolean; materialId: string; version: number }
const digestPattern = /^[a-f0-9]{64}$/
const extension = (name: string) => name.split('.').pop()!.toLowerCase()

// The service returns heads first. Restoring an old version can result in
// multiple entries for the same bytes, which need only one evidence record.
async function index(id?: string, signal?: AbortSignal) {
  const rows = await deskRequest<Material[]>(
    '/api/desk-store/originals' + (id ? '?sha256=' + encodeURIComponent(id) : ''),
    undefined,
    signal,
  )
  const found = new Map<string, Material>()
  for (const row of rows) if (!found.has(row.id)) found.set(row.id, row)
  return found
}

export async function projectMaterials(): Promise<Evidence[]> {
  const docs: Evidence[] = []
  for (const row of (await index()).values()) {
    const name = row.materialId
    docs.push({
      name,
      filename: name,
      ref: 'file-' + row.id,
      original: { id: row.id, name, size: row.size },
      local: true,
      type: 'local',
      text: '',
      location: '项目原件 · ' + (row.current ? '当前版本' : '历史版本') + ' v' + row.version,
      takeaway: '来自本项目资料库，点击查看对应版本的原件。',
    })
  }
  return docs
}

export async function fileDigest(file: Blob) {
  const bytes = await crypto.subtle.digest('SHA-256', await file.arrayBuffer())
  return Array.from(new Uint8Array(bytes), (b) => b.toString(16).padStart(2, '0')).join('')
}

export async function uploadOriginal(id: string, file: File, signal?: AbortSignal): Promise<string> {
  const name = file.name.replace(/[\\/:\p{Cc}]/gu, '_').replace(/^\.+/, '_')
  const response = await checked(
    await fetch(apiUrl('/api/upload'), {
      method: 'POST',
      signal,
      body: file,
      headers: {
        'Content-Type': 'application/octet-stream',
        'X-File-Name': encodeURIComponent(name),
        'X-Desk-Original': id,
      },
    }),
  )
  const record = await response.json()
  if (record.versions?.[0]?.sha256 !== id || record.size !== file.size || !record.relPath)
    throw Error(file.name + ' 的已保存版本与原件不符。')
  return record.relPath as string
}

async function fetchVersion(row: Material, name: string, signal?: AbortSignal) {
  const path = '/api/materials/' + encodeURIComponent(row.materialId) + '/versions/' + row.version + '/file'
  const response = await checked(await fetch(apiUrl(path), { signal, cache: 'no-store' }))
  const blob = await response.blob()
  if (blob.size !== row.size || (await fileDigest(blob)) !== row.id)
    throw Error(name + ' 的原件校验失败，请重新核对文件版本。')
  return new File([blob], name, { type: blob.type })
}

export async function projectOriginal(file: Original, signal?: AbortSignal) {
  if (!digestPattern.test(file.id)) return
  const row = (await index(file.id, signal)).get(file.id)
  if (row) return fetchVersion(row, file.name, signal)
}

export function isRecording(name: string) {
  return ['mp3', 'wav', 'm4a', 'ogg', 'flac', 'mp4', 'webm'].includes(extension(name))
}

export type Transcript = {
  materialId: string
  version: number
  status: 'idle' | 'queued' | 'running' | 'ready' | 'failed' | 'disabled'
  content: string
  srt: string
  error: string
  segments: { start: number; end: number; text: string }[]
}

function verifyTranscript(row: Pick<Material, 'materialId' | 'version'>, result: Transcript) {
  if (result.materialId !== row.materialId || result.version !== row.version)
    throw Error('转写版本与原件不符，请重新打开原件。')
  return result
}

// Read only. Opening an original or asking about it must never initiate ASR.
async function readTranscript(row: Material, signal?: AbortSignal): Promise<Transcript> {
  const { materialId, version } = row
  const path = '/api/materials/' + encodeURIComponent(materialId) + '/versions/' + version + '/asr'
  const response = await fetch(apiUrl(path), { signal, cache: 'no-store' })
  if (response.status === 404) {
    const error = await response.json().catch(() => null)
    if (error?.code === 'disabled')
      return { materialId, version, status: 'disabled', content: '', segments: [], srt: '', error: '' }
    throw Error(error?.error || '找不到对应版本的原件。')
  }
  return verifyTranscript(row, await (await checked(response)).json())
}

export async function recordingTranscript(id: string, signal: AbortSignal) {
  const row = (await index(id, signal)).get(id)
  if (!row || !isRecording(row.materialId)) throw Error('找不到可转写的项目原件，请核对文件版本和格式。')
  return readTranscript(row, signal)
}

export async function startTranscript(current: Transcript) {
  const path = '/api/materials/' + encodeURIComponent(current.materialId) + '/asr'
  const result = await deskRequest<{ asr: Transcript }>(path, { version: current.version })
  return verifyTranscript(current, result.asr)
}

async function textAttachment(name: string, text: string) {
  const file = new File([text], name + '.txt', { type: 'text/plain' })
  const sha256 = await fileDigest(file)
  return { path: await uploadOriginal(sha256, file), sha256 }
}

type AttachmentSource = { path: string; ref: string; sha256: string }

export async function attachmentSources(docs: Evidence[]): Promise<AttachmentSource[]> {
  if (!docs.length) return []
  const catalog = await index()
  const sources: AttachmentSource[] = []
  for (const doc of docs) {
    if (!doc.original && doc.local && doc.location === '粘贴的原文' && doc.text.trim()) {
      const source = await textAttachment('粘贴原文', doc.text)
      sources.push({ ...source, ref: doc.ref ?? 'file-' + source.sha256 })
      continue
    }
    const id = doc.original?.id ?? doc.ref?.match(/^(?:file|workbook)-([a-f0-9]{64})$/)?.[1]
    const row = id && catalog.get(id)
    if (!row) throw Error('找不到「' + doc.name + '」的项目原件，请补充同一版本后再提问。')
    const name = doc.original?.name ?? row.materialId
    const ref = doc.ref ?? 'file-' + row.id
    const ext = extension(name)
    if (isRecording(name)) {
      const transcript = await readTranscript(row)
      if (transcript.status !== 'ready' || !transcript.content.trim())
        throw Error('「' + name + '」还没有可用的转写稿，请打开原件查看转写状态或提供文字稿。')
      const source = await textAttachment('转写-' + row.id.slice(0, 12),
        '机器转写（请核对原件） · ' + name + ' · v' + row.version + '\n' + transcript.content)
      sources.push({ ...source, ref })
      continue
    }
    if (['docx', 'vtt', 'srt'].includes(ext)) {
      const file = await fetchVersion(row, name)
      const text = ext === 'docx' ? (await readFile(file)).text : await file.text()
      const kind = ext === 'docx' ? 'Word 正文摘录，非原件全文' : '字幕文本'
      const source = await textAttachment('摘录-' + row.id.slice(0, 12), kind + ' · ' + name + '\n' + text)
      sources.push({ ...source, ref })
      continue
    }
    if (!['pdf', 'xlsx', 'xlsm', 'csv', 'tsv', 'md', 'txt', 'json'].includes(ext))
      throw Error('「' + name + '」可保存和查看，请先提供可读取的文字或转写稿再提问。')
    // Sessions bind the material head. If the original is a historical version,
    // attach a verified independent copy without restoring over the current file.
    const path =
      row.current && extension(row.materialId) === ext
        ? 'uploads/' + row.materialId
        : await uploadOriginal(row.id, await fetchVersion(row, name))
    sources.push({ path, ref, sha256: row.id })
  }
  return sources
}

export async function attachmentPaths(docs: Evidence[]): Promise<string[]> {
  return [...new Set((await attachmentSources(docs)).map((source) => source.path))]
}
