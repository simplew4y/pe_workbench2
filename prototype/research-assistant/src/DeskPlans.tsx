import { useCallback, useEffect, useRef, useState, type FormEvent } from 'react'
import { apiUrl, deskRequest, live } from './deskApi'
import { announce, useDeskNotifications } from './deskNotifications'
import { health } from './deskSession'
import { useDesk } from './useDesk'
import './deskTracking.css'

type Plan = {
  id: string
  revision: string
  title: string
  prompt: string
  enabled: boolean
  running: boolean
  inputIds: string[]
  sessionId: string
  schedule: string
  intervalMs: number
  dailyTime?: string
  nextRunAt?: string
  history: { at: string; ok: boolean; message?: string }[]
}
type Notice = {
  id: string
  kind: string
  title: string
  body: string
  createdAt: string
  level: string
  read: boolean
  meta: { resolvedAt?: string }
}
type Session = { id: string; model: string; thinkingLevel: string }
const levelName = (level: string) => ({ off: '普通', low: '低', high: '深度思考' })[level] || level
type FileRow = { materialId: string; current: boolean; version: number }
const failure = (e: unknown) => (e instanceof Error ? e.message : '操作未完成，请重新检查。')
const when = (time: string) => new Date(time).toLocaleString('zh-CN', { hour12: false })
const frequency = (p: Plan) =>
  p.dailyTime
    ? '每天 ' + p.dailyTime + '（北京时间）'
    : p.intervalMs % 86400000 === 0
      ? '每 ' + p.intervalMs / 86400000 + ' 天'
      : p.schedule

export function usePlans(refreshMarket: () => Promise<void>) {
  const catchUp = useDeskNotifications()
  const [data, setData] = useState<{ plans: Plan[]; notes: Notice[]; sessions: Session[] }>({
    plans: [],
    notes: [],
    sessions: [],
  })
  const [error, report] = useState('')
  const [busy, working] = useState(false)
  const version = useRef(0)
  const saving = useRef(false)
  const refresh = useCallback(async () => {
    if (!live) return
    const current = ++version.current
    try {
      const [plans, notifications] = await Promise.all([
        deskRequest<Plan[]>('/api/plans'),
        deskRequest<Notice[]>('/api/notifications?limit=1000'),
      ])
      if (current !== version.current) return
      catchUp(notifications)
      const sessions = plans.length ? await deskRequest<Session[]>('/api/sessions') : []
      if (current !== version.current) return
      setData({ plans, notes: notifications.filter((n) => n.kind !== 'desk-market'), sessions })
      report('')
    } catch (e) {
      if (current === version.current) report(failure(e))
    }
  }, [catchUp])
  useEffect(() => {
    if (!live) return
    const stream = new EventSource(apiUrl('/api/events'))
    let timer: number
    let marketChanged = false
    function schedule() {
      window.clearTimeout(timer)
      timer = window.setTimeout(() => {
        if (marketChanged) void refreshMarket()
        marketChanged = false
        void refresh()
      }, 120)
    }
    stream.onopen = () => {
      marketChanged = true
      schedule()
    }
    stream.onmessage = ({ data }) => {
      const event = JSON.parse(data)
      // Hidden tabs throttle timers. Deliver immediately, then refresh the two lists together.
      if (event.notification?.kind === 'desk-market') {
        marketChanged = true
        announce(event.notification)
      } else if (event.type === 'notification.created' && event.notification) {
        announce(event.notification)
      }
      if (/^(plan|notification)\./.test(event.type)) schedule()
    }
    void refresh()
    return () => {
      stream.close()
      window.clearTimeout(timer)
      version.current++
    }
  }, [refresh, refreshMarket])
  const submit = useCallback(
    async (path: string, body: object = {}) => {
      if (!live || saving.current) throw Error('正在执行上一项操作。')
      saving.current = true
      working(true)
      try {
        await deskRequest(path, body)
      } finally {
        await refresh()
        saving.current = false
        working(false)
      }
    },
    [refresh],
  )
  return {
    ...data,
    busy,
    error,
    submit,
    refresh,
    pending: data.notes.filter((n) => !n.meta?.resolvedAt),
    done: data.notes.filter((n) => n.meta?.resolvedAt),
    running: data.plans.filter((p) => p.running),
  }
}

const filingPrefix =
  '公告跟踪。请查阅相关公司正式披露原件，列出公告日期、出处、影响和待核事项。如无法获得原文，请明确说明。\n'
const planPath = (plan: Plan) => '/api/plans/' + encodeURIComponent(plan.id)

function PlanForm({ plan, close }: { plan?: Plan; close: () => void }) {
  const { plans, notify } = useDesk()
  const [files, setFiles] = useState<FileRow[]>()
  const [error, report] = useState('')
  const original = plan?.prompt ?? ''
  const wasFiling = original.startsWith(filingPrefix)
  const [filings, setFilings] = useState(wasFiling)
  const initialPeriod = !plan || plan.dailyTime ? 'daily' : String(plan.intervalMs / 60000)
  const [period, setPeriod] = useState(initialPeriod)
  const stale = plan && !plans.plans.some((p) => p.id === plan.id && p.revision === plan.revision)
  const model = health.models.find((m) => m.id === health.modelId)
  useEffect(() => {
    const controller = new AbortController()
    deskRequest<FileRow[]>('/api/desk-store/originals', undefined, controller.signal).then(
      (rows) =>
        setFiles(
          rows.filter(
            (f) =>
              f.current &&
              (plan?.inputIds.includes(f.materialId) ||
                /\.(pdf|xlsx|xlsm|txt|md|json|csv|tsv)$/i.test(f.materialId)),
          ),
        ),
      (e) => {
        if (!controller.signal.aborted) report(failure(e))
      },
    )
    return () => controller.abort()
  }, [plan])
  const missing = files && plan?.inputIds.filter((id) => !files.some((f) => f.materialId === id))
  async function save(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    if (stale || (plan && !files)) return
    const data = new FormData(e.currentTarget)
    const title = String(data.get('title')).trim()
    const text = String(data.get('question')).trim()
    if (!title || !text) return report('请填写计划名称和跟踪问题。')
    try {
      await plans.submit(plan ? planPath(plan) + '/edit' : '/api/plans', {
        title,
        ...(plan ? { revision: plan.revision } : { thinkingLevel: data.get('thinkingLevel') || 'high' }),
        prompt: filings ? filingPrefix + text : text,
        inputIds: data.getAll('file'),
        enabled: false,
        ...(period === 'daily'
          ? { dailyTime: data.get('time') }
          : plan && period === initialPeriod
            ? { intervalMs: plan.intervalMs }
            : { intervalMinutes: Number(period) }),
      })
      notify(
        plan ? '修改已保存。计划已暂停，重新启用后才会定时执行。' : '已保存计划。确认启用后才会定时执行。',
      )
      close()
    } catch (e) {
      report(failure(e))
    }
  }
  return (
    <form className="dm-source standard-form memory" onSubmit={save}>
      <div className="field-grid">
        <label>
          计划名称
          <input
            name="title"
            defaultValue={plan?.title}
            maxLength={100}
            required
            placeholder="公司或研究主题"
          />
        </label>
        <label>
          跟踪类型
          <select
            value={filings ? 'filing' : 'research'}
            onChange={(e) => setFilings(e.target.value === 'filing')}
          >
            <option value="research">研究问题</option>
            <option value="filing">公告跟踪</option>
          </select>
        </label>
      </div>
      <label>
        跟踪问题
        <textarea
          name="question"
          defaultValue={wasFiling ? original.slice(filingPrefix.length) : original}
          required
          rows={3}
          maxLength={6000}
          placeholder={filings ? '填写公司名称、证券代码和要核对的公告事项' : '希望每次确认哪些变化？'}
        />
      </label>
      <div className="field-grid">
        <label>
          检查周期
          <select name="frequency" value={period} onChange={(e) => setPeriod(e.target.value)}>
            <option value="daily">每天定时</option>
            <option value="60">每小时</option>
            <option value="10080">每 7 天</option>
            <option value="43200">每 30 天</option>
            {plan && !['daily', '60', '10080', '43200'].includes(initialPeriod) && (
              <option value={initialPeriod}>{frequency(plan)}</option>
            )}
          </select>
        </label>
        {period === 'daily' && (
          <label>
            北京时间
            <input name="time" type="time" required defaultValue={plan?.dailyTime || '09:00'} />
          </label>
        )}
      </div>
      {!plan && (
        <label>
          思考档位
          <select name="thinkingLevel" defaultValue="high">
            {(model?.thinkingLevels ?? ['high']).map((level) => (
              <option key={level} value={level}>
                {levelName(level)}
              </option>
            ))}
          </select>
        </label>
      )}
      {files && files.length > 0 && (
        <details className="dm-table">
          <summary>选择项目资料（可选）</summary>
          <div>
            {files.map((f) => (
              <label className="check-label" key={f.materialId}>
                <input
                  type="checkbox"
                  name="file"
                  value={f.materialId}
                  defaultChecked={plan?.inputIds.includes(f.materialId)}
                />
                {f.materialId} · v{f.version}
              </label>
            ))}
          </div>
        </details>
      )}
      {missing && missing.length > 0 && (
        <label className="check-label">
          <input type="checkbox" required />
          已绑定的资料不再可用，确认移除 {missing.join('、')}
        </label>
      )}
      <p className="small">
        {plan
          ? '保留原会话、模型和执行记录。保存后计划暂停，需重新启用才会定时执行。'
          : '保存后默认暂停。深度思考可能增加耗时和用量。'}
        每次运行读取所选资料的最新版本，定时执行需要本机服务保持运行。
      </p>
      {stale && <p role="alert">计划已更新，请先复制未保存的修改，取消后按最新内容重新编辑。</p>}
      {error && <p role="alert">{error}</p>}
      <div className="form-actions">
        <button type="button" className="plain" onClick={close}>
          取消
        </button>
        <button className="primary" disabled={plans.busy || !!stale || (!!plan && !files)}>
          {plan ? (plan.enabled ? '保存并暂停计划' : '保存修改') : '保存计划'}
        </button>
      </div>
    </form>
  )
}

type PlanAction = 'edit' | 'delete' | 'run' | 'enable'
function PlanRow({ plan }: { plan: Plan }) {
  const { plans, notify } = useDesk()
  const [pending, setPending] = useState<{ action: PlanAction; plan: Plan }>()
  const confirm = pending?.action
  const stale = pending && pending.plan.revision !== plan.revision
  const begin = (action: PlanAction) => setPending({ action, plan })
  const cancel = () => setPending(undefined)
  const session = plans.sessions.find((s) => s.id === plan.sessionId)
  const model = health.models.find((m) => m.id === session?.model)
  const ready = !!model && model.configured !== false
  async function act(action: 'pause' | 'run' | 'enable' | 'delete') {
    if (stale || ((action === 'enable' || action === 'run') && !ready)) return
    cancel()
    try {
      const path = planPath(plan)
      const revision = plan.revision
      if (action === 'delete') {
        await plans.submit(path + '/delete', { revision, confirm: true })
        return notify('已删除计划。历史对话和通知均已保留。')
      }
      if (action === 'run') await plans.submit(path + '/run', { revision })
      else await plans.submit(path + '/toggle', { revision, enabled: action === 'enable' })
      notify(action === 'run' ? '已提交本次研究' : action === 'pause' ? '已暂停后续执行' : '已启用定时研究')
    } catch (e) {
      notify(failure(e))
    }
  }
  return (
    <article className="dm-rule">
      <h3>
        {plan.title} · {plan.running ? '正在运行' : plan.enabled ? '已启用' : '已暂停'}
      </h3>
      <p style={{ whiteSpace: 'pre-wrap' }}>{plan.prompt}</p>
      <p className="small">
        {frequency(plan)} · {plan.nextRunAt ? '下次 ' + when(plan.nextRunAt) : '未安排下次运行'}
      </p>
      <p className="small">
        模型 {session?.model || '不可用'} ·{' '}
        {session?.thinkingLevel && levelName(session.thinkingLevel) + ' · '}
        {plan.inputIds.length ? '资料最新版本 ' + plan.inputIds.join('、') : '无绑定资料'}
      </p>
      {!ready && <p className="small">此计划的模型尚未配置，暂时不能执行。</p>}
      {plan.history.length > 0 && (
        <details className="dm-table">
          <summary>执行记录 · {plan.history.length}</summary>
          <div>
            {plan.history.map((r, i) => (
              <p key={i} style={{ whiteSpace: 'pre-wrap' }}>
                {when(r.at)} · {r.ok ? '已核验' : '待核对'}
                <br />
                {r.message || '未取得可核验结果。'}
              </p>
            ))}
          </div>
        </details>
      )}
      {confirm === 'edit' ? (
        <PlanForm plan={pending?.plan} close={cancel} />
      ) : confirm ? (
        <>
          {stale ? (
            <p role="alert">计划已更新，请取消并核对最新内容。</p>
          ) : confirm === 'delete' ? (
            <p className="small">
              确认删除「{plan.title}」并停止后续执行？计划将从列表移除，历史对话、通知和项目资料均会保留。
            </p>
          ) : (
            <p className="small">
              将{confirm === 'run' ? '立即执行一次' : '按上述周期执行'}，把问题和所选资料交给 {model?.id}。
              服务允许时可联网检索，可能产生模型及检索费用。
            </p>
          )}
          <div className="dm-controls">
            <button
              className={confirm === 'delete' ? 'outline' : 'primary'}
              disabled={
                !!stale ||
                plans.busy ||
                (confirm !== 'delete' && !ready) ||
                (confirm !== 'enable' && plan.running)
              }
              onClick={() => act(confirm)}
            >
              {confirm === 'delete'
                ? '确认删除计划'
                : confirm === 'run'
                  ? '确认运行一次'
                  : '确认启用定时研究'}
            </button>
            <button className="plain" onClick={cancel}>
              取消
            </button>
          </div>
        </>
      ) : (
        <div className="dm-controls">
          <button
            className="outline"
            disabled={plans.busy || (!ready && !plan.enabled)}
            onClick={() => (plan.enabled ? act('pause') : begin('enable'))}
          >
            {plan.enabled ? '暂停计划' : '启用计划'}
          </button>
          <button
            className="text-link"
            disabled={!ready || plans.busy || plan.running}
            onClick={() => begin('run')}
          >
            立即运行
          </button>
          <button className="plain" disabled={plans.busy || plan.running} onClick={() => begin('edit')}>
            编辑计划
          </button>
          <button className="plain" disabled={plans.busy || plan.running} onClick={() => begin('delete')}>
            删除计划
          </button>
          {plan.running && <small>本次运行结束后可以编辑或删除。</small>}
        </div>
      )}
    </article>
  )
}

export function DeskPlans({ tab }: { tab: string }) {
  const { plans, notify } = useDesk()
  const [adding, setAdding] = useState(false)
  const action = async (n: Notice, resolve: boolean) => {
    const id = encodeURIComponent(n.id)
    try {
      await plans.submit(
        resolve ? '/api/desk-store/notifications/' + id + '/resolve' : '/api/notifications/' + id + '/read',
      )
    } catch (e) {
      notify(failure(e))
    }
  }
  return (
    <section className="desk-market">
      {plans.error && (
        <p role="alert">
          {plans.error}{' '}
          <button className="text-link" onClick={plans.refresh}>
            重新加载
          </button>
        </p>
      )}
      {tab === 'rules' && (
        <>
          <div className="block-title">
            <h2>研究与公告跟踪</h2>
            {!adding && (
              <button className="outline" onClick={() => setAdding(true)}>
                新建研究计划
              </button>
            )}
          </div>
          {adding && <PlanForm close={() => setAdding(false)} />}
          {plans.plans.map((p) => (
            <PlanRow key={p.id} plan={p} />
          ))}
        </>
      )}
      {tab === 'running' && plans.running.map((p) => <PlanRow key={p.id} plan={p} />)}
      {(tab === 'done' || tab === 'pending') &&
        (tab === 'done' ? plans.done : plans.pending).map((n) => (
          <article key={n.id} className="dm-rule">
            <small>
              {when(n.createdAt)} · {n.meta?.resolvedAt ? '已处理' : n.read ? '已读，待处理' : '未读'}
            </small>
            <h3>
              {n.title}
              {n.level !== 'info' ? ' · 待核对' : ''}
            </h3>
            <p style={{ whiteSpace: 'pre-wrap' }}>{n.body || '未取得可核验结果。'}</p>
            {!n.meta?.resolvedAt && (
              <div className="dm-controls">
                {!n.read && (
                  <button className="outline" onClick={() => action(n, false)} disabled={plans.busy}>
                    标为已读
                  </button>
                )}
                <button className="text-link" onClick={() => action(n, true)} disabled={plans.busy}>
                  标为已处理
                </button>
              </div>
            )}
          </article>
        ))}
    </section>
  )
}
