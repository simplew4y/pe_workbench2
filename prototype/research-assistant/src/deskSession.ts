import { useEffect, useRef, type Dispatch, type SetStateAction } from 'react'
import { live, deskRequest, apiUrl } from './deskApi'
import { loadDesk, attachmentSources } from './deskStore'
import type { State, Finding, DeskRun, Project, Evidence } from './types'
import { defaults, newProject } from './examples'
import { refsFor } from './organize'
import { jobConflict } from './core'
import { findExcerpt } from './workspace'

type Model = { id: string; name: string; configured?: boolean; local?: boolean; thinkingLevels: string[] }
type Health = { modelId: string; models: Model[]; backend: string }
type Source = {
  materialId?: string
  filename?: string
  locator?: string
  url?: string
  version?: number
  page?: number
  excerpt?: string
}
type Answer = {
  turnId: string
  role: string
  status: string
  text: string
  reason?: string
  verifying?: boolean
  tools?: { name: string }[]
  citations?: Source[]
  readingNotes?: Source[]
  report?: { path?: string; draft?: boolean }
}
type Snapshot = { messages: Answer[] }
type Session = { id: string }
type Receipt = { turnId: string }
let initial: State
export let health: Health
export let projectOptions: { id: string; name: string }[] = []
export async function bootstrapDesk() {
  const [saved, h, projects] = await Promise.all([
    loadDesk(),
    deskRequest<Health>('/api/health'),
    deskRequest<typeof projectOptions>('/api/projects'),
  ])
  if (h.backend !== 'rust-pe-server') throw Error('当前地址没有对应的 Rust 工作台。')
  health = h
  projectOptions = projects
  const empty = newProject('综合研究', '', [], defaults, '__desk__')
  initial = saved ?? {
    schema: 1,
    settings: { ...defaults },
    projects: [{ ...empty, subjects: [], automatic: true }],
    entries: [],
  }
  if (!initial.projects.length) throw Error('工作区缺少研究记录，原数据保持不变。')
}
export function initialDesk() {
  return initial
}
export const modelForDesk = (state: State) =>
  health.models.find((m) => m.id === (state.settings.model || health.modelId))
type Update = (patch: Partial<DeskRun>, text?: string) => void
type Input = { run: DeskRun; owner?: Project; text: string; docs: Evidence[]; job: boolean }
const finished = (r: DeskRun) => r.phase !== 'queue' && r.phase !== 'pending'

function localExtract(docs: Evidence[], question: string, patch: Update) {
  const excerpts = docs
    .filter((d) => d.text.trim())
    .slice(0, 5)
    .map((d) => ({ doc: d, text: findExcerpt(d, question) }))
  const text = excerpts.map(({ doc, text }) => '《' + doc.name + '》\n' + text).join('\n\n')
  const note =
    '未配置模型。' +
    (text
      ? '以下是本机检索的原文片段，尚未分析或审校。'
      : '可以先上传资料、查看原件、编辑工作稿或使用 Excel。')
  patch(
    {
      phase: 'failed',
      note,
      sources: excerpts.map(({ doc }) => ({
        ref: doc.ref,
        name: doc.name,
        locator: doc.location,
        readOnly: true,
      })),
    },
    text || note,
  )
}
function watch(session: string, turn: string, update: Update, signal: AbortSignal): Promise<Answer> {
  return new Promise((resolve, reject) => {
    let stopped = false,
      polling = false
    const path = '/api/sessions/' + encodeURIComponent(session)
    const events = new EventSource(apiUrl(path + '/events'))
    const timer = setInterval(check, 4000)
    function close() {
      stopped = true
      events.close()
      clearInterval(timer)
      signal.removeEventListener('abort', cancel)
    }
    function cancel() {
      close()
      reject(new DOMException('已停止', 'AbortError'))
    }
    function accept(a?: Answer) {
      if (stopped || a?.turnId !== turn || a.role !== 'assistant') return
      if (a.status === 'pending') {
        const tool = a.tools?.at(-1)?.name
        update({ note: a.verifying ? '正在审校' : tool ? '正在核对 · ' + tool : '正在研究' })
        return
      }
      close()
      resolve(a)
    }
    async function check() {
      if (stopped || polling) return
      polling = true
      try {
        const snapshot = await deskRequest<Snapshot>(path + '/state', undefined, signal)
        accept(snapshot.messages.find((m) => m.turnId === turn && m.role === 'assistant'))
      } catch {
        if (!stopped) update({ note: '暂时断开，正在恢复进度…' })
      } finally {
        polling = false
      }
    }
    signal.addEventListener('abort', cancel, { once: true })
    events.onmessage = ({ data }) => {
      const msg = JSON.parse(data)
      if (msg.type === 'snapshot' || (msg.turnId === turn && msg.type === 'turn.delivered')) void check()
      else if (msg.turnId === turn && msg.type === 'turn.retrying')
        update({ note: '服务暂时不可用，正在重试' })
      else if (msg.turnId === turn && msg.type.startsWith('tool.')) void check()
    }
    void check()
  })
}
async function execute(state: State, input: Input, update: Update, signal: AbortSignal) {
  const { run, owner, text, docs, job } = input
  let session = run.session,
    turn = run.turn
  const model = run.model ? health.models.find((m) => m.id === run.model) : modelForDesk(state)
  if (!turn && !model) throw Error('所选模型不可用，请检查「偏好与记忆」。')
  if (!turn && model?.configured === false) return localExtract(docs, text, update)
  if (!turn && docs.length !== run.refs.length) throw Error('委托时的资料已变化，请重新选择。')
  if (!turn && job && owner && jobConflict(owner) === 'sources') throw Error('原件已变化，请重新核对后委托。')
  let mapping = run.attachments
  if (!turn && !run.request) {
    mapping = mapping ?? (await attachmentSources(docs))
    signal.throwIfAborted()
    if (!session && !job && !run.edit) {
      const prior = (state.entries ?? [])
        .slice()
        .reverse()
        .find(
          (e) =>
            e.run?.key !== run.key &&
            e.owner === owner?.id &&
            e.run?.session &&
            !e.run.edit &&
            e.run.model === model?.id &&
            finished(e.run),
        )
      // Once a source has been deselected or replaced, an earlier session's
      // evidence must not silently re-enter the current answer from history.
      if (prior?.run?.refs.every((ref) => run.refs.includes(ref))) session = prior.run.session
    }
    if (!session) {
      const created = await deskRequest<Session>(
        '/api/sessions',
        {
          title: owner?.name || '综合研究',
          model: model!.id,
          thinkingLevel: state.settings.thinking || 'high',
        },
        signal,
      )
      session = created.id
    }
    const settings = state.settings
    const context = [
      owner?.subjects?.length ? '当前标的 ' + owner.subjects.join('、') : '',
      settings.focus && '研究偏好 ' + settings.focus,
      settings.preference && '写作偏好 ' + settings.preference,
      run.scope && '当前查看内容（仅供定位，不作为披露事实）\n' + run.scope,
    ]
      .filter(Boolean)
      .join('\n')
    const request = {
      requestId: run.key,
      text: context + '\n\n用户本次问题\n' + text,
      attachments: mapping.map((item) => item.path),
      inheritAttachments: false,
      thinkingMode: settings.thinking ?? 'high',
      ...(mapping.length && mapping.every((item) => item.sha256)
        ? { attachmentDigests: mapping.map((item) => item.sha256!) }
        : {}),
      online: settings.online ?? false,
    }
    // Persist the complete identity and request before dispatch. If the browser
    // closes between the POST and its receipt, resume with exactly the same key.
    update({ session, model: model!.id, attachments: mapping, request, note: '正在提交研究问题' })
    return 'prepared'
  }
  if (!session) throw Error('找不到原会话，请查看历史记录。')
  if (!turn) {
    signal.throwIfAborted()
    const accepted = await deskRequest<Receipt>(
      '/api/sessions/' + encodeURIComponent(session) + '/messages',
      run.request,
    )
    turn = accepted.turnId
    if (signal.aborted) {
      await abort(session, turn)
      return
    }
    update({ phase: 'pending', turn, request: undefined, note: '正在研究' })
  }
  const answer = await watch(session, turn, update, signal)
  const sources: NonNullable<DeskRun['sources']> = []
  for (const row of [...(answer.citations ?? []), ...(answer.readingNotes ?? [])]) {
    const filename = row.materialId || row.filename || ''
    const ref = mapping?.find((d) => d.path === 'uploads/' + filename)?.ref
    const doc = docs.find((d) => d.ref === ref)
    const url = /^https?:\/\//i.test(row.url ?? '') ? row.url : undefined
    if (!ref && !url) continue
    const locator = row.page ? 'p.' + row.page : row.locator || ''
    const seen = sources.find((s) => s.ref === ref && s.url === url && s.locator === locator)
    if (seen) {
      seen.excerpt ??= row.excerpt
      continue
    }
    sources.push({
      name: doc?.name || filename || url!,
      ref,
      locator,
      version: row.version,
      url,
      readOnly: answer.readingNotes?.includes(row),
      excerpt: row.excerpt,
    })
  }
  const phase =
    answer.status === 'completed' && answer.text
      ? 'completed'
      : answer.status === 'cancelled'
        ? 'stopped'
        : answer.text
          ? 'partial'
          : 'failed'
  const note =
    phase === 'completed' ? '已完成核验' : answer.reason || (phase === 'stopped' ? '已停止' : '未通过核验')
  update(
    { phase, note, sources, report: answer.report?.draft ? undefined : answer.report?.path },
    answer.text || note,
  )
}
const abort = (session: string, turn: string) =>
  deskRequest(
    '/api/sessions/' + encodeURIComponent(session) + '/abort?turnId=' + encodeURIComponent(turn),
    {},
  )
function updateFinding(f: Finding, run: DeskRun, answer?: string): Finding {
  const used = [...new Set(run.sources?.flatMap((s) => (s.ref && !s.readOnly ? [s.ref] : [])) ?? [])]
  return { ...f, run, used, answer: answer || run.note || f.answer }
}
function replace(state: State, key: string, patch: Partial<DeskRun>, text?: string) {
  const entry = state.entries?.find((e) => e.run?.key === key)
  const owner = state.projects.find((p) => p.job?.run?.key === key)
  const prev = entry?.run ?? owner?.job?.run
  if (!prev || finished(prev) || Object.entries(patch).every(([k, v]) => prev[k as keyof DeskRun] === v))
    return state
  const run = { ...prev, ...patch }
  if (entry) {
    const item = updateFinding(entry, run, text)
    return { ...state, entries: state.entries?.map((e) => (e === entry ? item : e)) }
  }
  if (!owner?.job || owner.job.status !== 'running') return state
  const done = run.phase === 'completed'
  const job = { ...owner.job, run }
  if (finished(run)) {
    job.status = done ? 'done' : 'paused'
    job.log = [...job.log, run.note ?? '']
    if (done)
      job.result = {
        body: text!,
        sources: (job.binding?.sources ?? []).filter((i) =>
          run.sources?.some((s) => !s.readOnly && s.ref === owner.docs[i]?.ref),
        ),
      }
  }
  return { ...state, projects: state.projects.map((p) => (p === owner ? { ...p, job, unread: done } : p)) }
}
export function useDeskResearch(state: State, set: Dispatch<SetStateAction<State>>, stored: State) {
  const runners = useRef(new Map<string, { signal: AbortController; run: DeskRun }>())
  useEffect(() => {
    if (!live) return
    const jobs: Input[] = []
    const queued = new Set<string>()
    for (const f of state.entries ?? []) {
      if (!f.run || finished(f.run) || queued.has(f.owner!)) continue
      queued.add(f.owner!)
      jobs.push({
        run: f.run,
        text: f.question || '请核对附件，归纳关键变化并给出原件位置。',
        owner: state.projects.find((p) => p.id === f.owner),
        docs: refsFor(state, f.run.refs),
        job: false,
      })
    }
    for (const p of state.projects) {
      const j = p.job
      if (!j?.run || j.status !== 'running' || finished(j.run)) continue
      jobs.push({
        run: {
          ...j.run,
          scope: [j.binding?.scope, j.binding?.summary, j.binding?.draft.body, j.decided]
            .filter(Boolean)
            .join('\n')
            .slice(0, 12000),
        },
        text: j.title,
        owner: p,
        docs: refsFor(state, j.run.refs),
        job: true,
      })
    }
    const running = runners.current
    for (const [id, current] of running)
      if (!jobs.some((j) => j.run.key === id)) {
        running.delete(id)
        current.signal.abort()
        if (current.run.turn && current.run.session && !finished(current.run))
          void abort(current.run.session, current.run.turn).catch(() => {})
      }
    if (state !== stored) return
    for (const input of jobs) {
      const key = input.run.key
      if (running.has(key)) continue
      const controller = new AbortController()
      const current = { signal: controller, run: input.run }
      running.set(key, current)
      const update: Update = (patch, text) => {
        if (controller.signal.aborted) return
        current.run = { ...current.run, ...patch }
        set((prev) => replace(prev, key, patch, text))
      }
      void execute(state, input, update, controller.signal)
        .then((result) => {
          if (result === 'prepared' && running.get(key) === current) running.delete(key)
        })
        .catch((e) => {
          if (!controller.signal.aborted) update({ phase: 'failed', note: e.message }, e.message)
        })
    }
  }, [state, set, stored])
  function stopRun(id: string) {
    set((old) => replace(old, id, { phase: 'stopped', note: '已停止' }, '已停止本轮研究。'))
  }
  function retryRun(id: string) {
    set((old) => ({
      ...old,
      entries: old.entries?.map((f) =>
        f.run?.key === id
          ? {
              ...f,
              answer: '正在重新准备材料…',
              used: [],
              run:
                f.run.request && f.run.phase === 'failed'
                  ? { ...f.run, phase: 'queue', note: undefined }
                  : {
                      key: crypto.randomUUID(),
                      refs: f.run.refs,
                      edit: f.run.edit,
                      scope: f.run.scope,
                      phase: 'queue',
                    },
            }
          : f,
      ),
    }))
  }
  return { stopRun, retryRun }
}
