import { useState, type FormEvent } from 'react'
import { IconBellRinging, IconChartLine, IconChevronRight, IconRefresh } from '@tabler/icons-react'
import { useDesk } from './useDesk'
import { parseQuotes, securityCode } from './deskMarketCsv'
import type { MarketRule, MarketNotice } from './deskMarket'
import type { Company } from './board'
import './deskTracking.css'

const failure = (e: unknown) => (e instanceof Error ? e.message : '操作未完成，请重试')
const when = (time: string) => new Date(time).toLocaleString('zh-CN', { hour12: false })
const detail = (m: MarketRule, currency: string) =>
  m.metric + ' ' + (m.direction === 'lt' ? '低于 ' : '高于 ') + m.threshold + (m.metric === '涨跌幅' ? '%' : currency)

export function MarketSource({ company: c, initiallyOpen = false }: { company: Company; initiallyOpen?: boolean }) {
  const { market, notify } = useDesk()
  const existing = market.data.series.find((s) => s.name === c.name)
  const known = securityCode(c.code ?? '')
  const [input, setInput] = useState(known)
  const [preview, setPreview] = useState<{ rows: [string, number][]; code: string; source: string }>()
  const [error, setError] = useState('')
  const [reading, setReading] = useState(false)
  const code = existing?.code ?? securityCode(input)
  const busy = market.busy || reading
  const online = market.data.online && !code.endsWith('.US')
  const name = c.name
  async function select(file: File) {
    setError('')
    setPreview(undefined)
    setReading(true)
    try {
      if (file.size > 4 * 1024 * 1024) throw Error('行情表请控制在 4 MB 内')
      const bytes = await file.arrayBuffer()
      let raw: string
      try {
        raw = new TextDecoder('utf-8', { fatal: true }).decode(bytes)
      } catch {
        raw = new TextDecoder('gb18030', { fatal: true }).decode(bytes)
      }
      const rows = parseQuotes(raw, code)
      setPreview({ rows, code, source: file.name })
    } catch (e) {
      setError(failure(e))
    } finally {
      setReading(false)
    }
  }
  async function update(action: 'import' | 'quote' | 'schedule') {
    try {
      setError('')
      const result = await market.save(
        action,
        action === 'import' ? { name, ...preview } : { name, code, enabled: !existing?.next },
      )
      const series = result.series.find((s) => s.name === name)!
      setPreview(undefined)
      notify(
        action === 'schedule'
          ? series.next
            ? '已开启收盘后自动更新'
            : '已关闭自动更新'
          : '已更新 ' + name + '，最新交易日 ' + series.history.at(-1)![0],
      )
    } catch (e) {
      setError(failure(e))
    }
  }
  if (known && existing && existing.code !== known)
    return (
      <p role="alert">
        当前模型代码 {known} 与已绑定的 {existing.code} 不同，暂不展示该行情。
      </p>
    )
  return (
    <details className="dm-source" open={!existing || initiallyOpen}>
      <summary>
        {existing ? '行情来源与更新 · ' + existing.code + (existing.next ? ' · 每日自动更新' : '') : '接入收盘行情'}
      </summary>
      <div className="dm-controls">
        <label>
          证券代码
          <input
            placeholder="六位代码.SH / 五位代码.HK"
            value={existing?.code ?? input}
            disabled={!!existing || !!known || busy}
            onChange={(e) => {
              setInput(e.target.value)
              setPreview(undefined)
              setError('')
            }}
          />
        </label>
        {online && (
          <button className="outline" type="button" onClick={() => update('quote')} disabled={!code || busy}>
            <IconRefresh size={15} />
            {existing ? '更新腾讯日线' : '读取腾讯日线'}
          </button>
        )}
        <label className={'outline dm-upload' + (!code || busy ? ' disabled' : '')}>
          选择行情表
          <input
            type="file"
            accept=".csv,.tsv"
            disabled={!code || busy}
            onChange={(e) => {
              const file = e.target.files?.[0]
              e.target.value = ''
              if (file) void select(file)
            }}
          />
        </label>
      </div>
      <p className="small">
        支持 SH、SZ、BJ、HK 和 US。导入单只股票的不复权 CSV 或 TSV，含日期和收盘价两列。同日记录以新导入为准，保留最近
        500 个交易日。
      </p>
      {online && <p className="small">腾讯证券仅接收证券代码，取不复权日线。北京时间 17 点前跳过当日未结算数据。</p>}
      {preview && (
        <div className="dm-controls">
          <span>
            {preview.source} · {preview.code} · {preview.rows.length} 条<br />
            {preview.rows[0][0]} 至 {preview.rows.at(-1)![0]}
          </span>
          <button className="primary" type="button" disabled={busy} onClick={() => update('import')}>
            确认导入
          </button>
          <button className="plain" type="button" disabled={busy} onClick={() => setPreview(undefined)}>
            取消
          </button>
        </div>
      )}
      {existing && (
        <>
          <div className="dm-controls">
            <small>上次更新 {when(existing.updated)}</small>
            {(online || existing.next) && (
              <button type="button" className="text-link" disabled={busy} onClick={() => update('schedule')}>
                {existing.next ? '关闭自动更新' : '开启每天 17:00 自动更新腾讯日线'}
              </button>
            )}
          </div>
          {existing.next && <small>预计下次更新 {when(existing.next)}，需要本机工作台服务保持运行。</small>}
          {existing.error && <p role="alert">上次自动更新失败，已保留之前的行情。{existing.error}</p>}
          <details className="dm-table">
            <summary>逐日核对 · {existing.history.length} 条</summary>
            <div>
              <table>
                <thead>
                  <tr>
                    <th>日期</th>
                    <th>收盘价（{existing.currency}）</th>
                    <th>来源</th>
                  </tr>
                </thead>
                <tbody>
                  {[...existing.history].reverse().map(([day, price, source]) => (
                    <tr key={day}>
                      <td>{day}</td>
                      <td>{price}</td>
                      <td>{source}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </details>
        </>
      )}
      {(error || market.error) && <p role="alert">{error || market.error}</p>}
    </details>
  )
}

export function MarketWatchForm() {
  const { market, overlay, firms, close, notify, company, p, state } = useDesk()
  const existing = market.data.rules.find((r) => r.id === overlay?.watchId)
  const initial =
    existing?.name ??
    firms.find((c) => c.owner.id === overlay?.owner)?.name ??
    company?.name ??
    firms.find((c) => c.owner.id === p.id)?.name ??
    firms[0]?.name
  const [name, select] = useState(initial)
  const source = market.data.series.find((s) => s.name === name)
  const firm = firms.find((c) => c.name === name)
  const question = overlay?.text ?? ''
  const m = question.match(
    /(低于|跌破|小于|不足|高于|超过|大于|突破|升至)\s*([+-]?\d+(?:\.\d+)?)\s*(%|％|美元|港元|元)?/,
  )
  const [metric, setMetric] = useState(existing?.metric ?? (/涨跌幅|涨幅|跌幅/.test(question) ? '涨跌幅' : '收盘价'))
  const [direction, setDirection] = useState(
    existing?.direction ?? (m && /高于|超过|大于|突破|升至/.test(m[1]) ? 'gt' : 'lt'),
  )
  const [threshold, setThreshold] = useState(existing ? String(existing.threshold) : (m?.[2] ?? ''))
  const [frequency, setFrequency] = useState<string>(existing?.frequency ?? question.match(/每[天周月]/)?.[0] ?? '每天')
  const [weeks, setWeeks] = useState(String(existing?.weeks ?? question.match(/(\d+)\s*周/)?.[1] ?? 52))
  const [error, setError] = useState('')
  const unit = metric === '涨跌幅' ? '%' : (source?.currency ?? '')
  const mismatch = m?.[3] && m[3].replace('％', '%') !== unit && threshold === m[2]
  async function submit(e: FormEvent) {
    e.preventDefault()
    if (!source || !firm || mismatch) return
    try {
      await market.save('rule', {
        id: existing?.id,
        name,
        code: source.code,
        metric,
        direction,
        frequency,
        threshold: Number(threshold),
        weeks: Number(weeks),
      })
      close()
      notify(name + ' 的跟踪规则已保存，已按最新日线核对')
    } catch (err) {
      setError(failure(err))
    }
  }
  if (!firm) return <p className="small">先通过投研助理关注公司或导入模型，再添加跟踪。</p>
  const conflict = source && securityCode(firm.code ?? '') && source.code !== securityCode(firm.code ?? '')
  return (
    <form className="standard-form" onSubmit={submit}>
      <label>
        跟踪对象
        <select
          disabled={!!existing || market.busy}
          value={name}
          onChange={(e) => {
            select(e.target.value)
            setError('')
            setThreshold('')
          }}
        >
          {firms.map((c) => (
            <option key={c.name} value={c.name}>
              {c.name} {c.code}
            </option>
          ))}
        </select>
      </label>
      <MarketSource key={name} company={firm} />
      {source && !conflict && (
        <>
          <p className="small">
            {source.history.at(-1)![0]} 收盘 {source.history.at(-1)![1]} {source.currency} · {source.history.at(-1)![2]}
          </p>
          <div className="field-grid">
            <label>
              关注指标
              <select
                value={metric}
                onChange={(e) => {
                  setMetric(e.target.value as MarketRule['metric'])
                  setThreshold('')
                }}
              >
                <option>收盘价</option>
                <option>涨跌幅</option>
              </select>
            </label>
            <label>
              提醒条件
              <select value={direction} onChange={(e) => setDirection(e.target.value as 'lt' | 'gt')}>
                <option value="lt">低于</option>
                <option value="gt">高于</option>
              </select>
            </label>
            <label>
              阈值（{unit}）
              <input
                type="number"
                step="any"
                required
                value={threshold}
                onChange={(e) => setThreshold(e.target.value)}
              />
            </label>
            <label>
              提醒频率
              <select value={frequency} onChange={(e) => setFrequency(e.target.value)}>
                <option>每天</option>
                <option>每周</option>
                <option>每月</option>
              </select>
            </label>
          </div>
          <label>
            持续周数
            <input type="number" min={1} max={104} required value={weeks} onChange={(e) => setWeeks(e.target.value)} />
          </label>
          <p className="small">
            保存后先核对最新记录。此后每次行情更新时检查，每个周期最多发一次达标提醒。
            {state.settings.quiet === false ? '未达标时，每个周期另发至多一条跟踪动态。' : ''}
            涨跌幅按相邻收盘记录计算。
            {!source.next ? '尚未开启自动更新，请手动补充行情。' : ''}
          </p>
          {mismatch && <p role="alert">请求中的单位与指标不符，请用 {unit} 重新填写。</p>}
        </>
      )}
      {error && <p role="alert">{error}</p>}
      <div className="form-actions">
        <button type="button" className="plain" onClick={close}>
          取消
        </button>
        <button
          className="primary"
          type="submit"
          disabled={!source || !!conflict || !!mismatch || market.busy || !threshold}
        >
          保存跟踪
        </button>
      </div>
    </form>
  )
}

function RuleRow({ rule: r }: { rule: MarketRule }) {
  const { market, show, notify, openCompany } = useDesk()
  const series = market.data.series.find((s) => s.name === r.name)
  const [confirm, setConfirm] = useState(false)
  const expired = Date.parse(r.expires) <= Date.now()
  async function change(action: 'pause' | 'resume' | 'remove') {
    try {
      await market.save('status', { id: r.id, action })
      notify(action === 'remove' ? '已删除规则，保留此前的通知' : action === 'pause' ? '已暂停跟踪' : '已恢复跟踪')
    } catch (e) {
      notify(failure(e))
    }
  }
  return (
    <article className="dm-rule">
      <button className="text-link" onClick={() => openCompany(r.name)}>
        {r.name} · {series?.code} <IconChevronRight size={14} />
      </button>
      <h3>
        {detail(r, series?.currency ?? '')} · {expired ? '已到期' : r.enabled ? '跟踪中' : '已暂停'}
      </h3>
      <p className="small">
        {r.frequency}最多一次达标提醒 · 至 {when(r.expires)} · 已检查至 {r.checked ?? '暂无'} ·{' '}
        {series?.next ? '自动更新' : '手动更新'}
      </p>
      <div className="dm-controls">
        <button className="outline" disabled={market.busy} onClick={() => show('watch', { watchId: r.id })}>
          编辑规则
        </button>
        {!expired && (
          <button className="outline" disabled={market.busy} onClick={() => change(r.enabled ? 'pause' : 'resume')}>
            {r.enabled ? '暂停跟踪' : '恢复跟踪'}
          </button>
        )}
        {confirm ? (
          <>
            <button className="plain" onClick={() => setConfirm(false)}>
              取消
            </button>
            <button className="text-link" disabled={market.busy} onClick={() => change('remove')}>
              确认删除规则
            </button>
          </>
        ) : (
          <button className="plain" onClick={() => setConfirm(true)}>
            删除
          </button>
        )}
      </div>
    </article>
  )
}
function NoticeRow({ notice: n }: { notice: MarketNotice }) {
  const { market, notify, openCompany } = useDesk()
  const update = n.meta.triggered === false
  const status = n.meta.reviewed
    ? update
      ? '已处理'
      : '已复核'
    : n.read
      ? update
        ? '已读，待处理'
        : '已读，待复核'
      : '未读'
  const [reviewing, setReviewing] = useState(false)
  async function mark(action: 'read' | 'review') {
    try {
      await market.save(action, { id: n.id })
      if (action === 'review') notify(update ? '跟踪动态已处理' : '复核已记录')
    } catch (e) {
      notify(failure(e))
    }
  }
  return (
    <article className="inbox-item dm-rule">
      <button className="text-link" onClick={() => openCompany(n.meta.company)}>
        {n.title} · {n.meta.code}
        <IconChevronRight size={14} />
      </button>
      <p>{n.body}</p>
      <small>
        {when(n.createdAt)} · {update ? '未达到提醒条件' : '已达到提醒条件'} · {status}
      </small>
      {(reviewing || n.meta.reviewed) && (
        <p>
          本次收盘 {n.meta.price}，上一条收盘 {n.meta.previous ?? '无'} · {n.meta.source}
        </p>
      )}
      {!n.meta.reviewed && (
        <div className="dm-controls">
          {!n.read && (
            <button className="plain" disabled={market.busy} onClick={() => mark('read')}>
              标为已读
            </button>
          )}
          {update ? (
            <button className="outline" disabled={market.busy} onClick={() => mark('review')}>
              标为已处理
            </button>
          ) : reviewing ? (
            <button className="primary" disabled={market.busy} onClick={() => mark('review')}>
              确认已复核
            </button>
          ) : (
            <button className="outline" onClick={() => setReviewing(true)}>
              复核行情
            </button>
          )}
        </div>
      )}
    </article>
  )
}

export function DeskTracking({ tab, company }: { tab: string; company?: string }) {
  const { market, show } = useDesk()
  const rules = market.data.rules.filter((r) => !company || r.name === company)
  if (tab === 'running') return null
  return (
    <section className="desk-market">
      {market.error && (
        <p role="alert">
          {market.error}{' '}
          <button className="text-link" onClick={market.refresh}>
            重新加载
          </button>
        </p>
      )}
      {tab === 'rules' ? (
        <>
          <div className="block-title">
            <h2>行情跟踪</h2>
            <button className="outline" onClick={() => show('watch')}>
              添加跟踪
            </button>
          </div>
          {!rules.length && <p className="small">可按收盘价或涨跌幅提醒。添加跟踪时可读取日线或导入行情表。</p>}
          {rules.map((r) => (
            <RuleRow key={r.id} rule={r} />
          ))}
        </>
      ) : (
        (tab === 'done' ? market.done : market.pending)
          .filter((n) => !company || n.meta.company === company)
          .map((n) => <NoticeRow key={n.id} notice={n} />)
      )}
    </section>
  )
}
export function MarketAttention() {
  const { market, go } = useDesk()
  return (
    <>
      {market.pending.slice(0, 3).map((n) => (
        <button
          className={n.meta.triggered === false ? 'notice-row' : 'notice-row signal'}
          key={n.id}
          onClick={() => go('today', 'pending')}
        >
          <i>{n.meta.triggered === false ? <IconChartLine /> : <IconBellRinging />}</i>
          <span>
            <b>{n.title}</b>
            <span>{n.body}</span>
          </span>
          <em>{n.meta.triggered === false ? '跟踪动态' : n.read ? '待复核' : '查看变化'}</em>
          <IconChevronRight size={16} />
        </button>
      ))}
    </>
  )
}
