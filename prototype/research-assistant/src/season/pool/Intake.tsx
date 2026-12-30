import { live } from '../../deskApi'
import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import type { Notice } from '../api'
import type { Issuers } from './folder'
import { kinds, type Kind } from './extract'
import { ingest, snapshot, subscribe } from './monitor'
import { eligible, latestFiling } from './report'
import { Folder } from './FolderPanel'
import { Alerts } from './Alerts'
import { Filing } from './Filing'
import './filing.css'

type Props = {
  issuer?: string
  file?: File
  boundId?: string
  companies: Issuers
  onWorkbook: (file: File, notice: Notice) => void
}
export function Intake({ issuer, file, boundId, companies, onWorkbook }: Props) {
  const { local, checking, reading, feedback, storageError, loading } = useSyncExternalStore(
    subscribe,
    snapshot,
  )
  const panel = useRef<HTMLDetailsElement>(null)
  const [showAlerts, setShowAlerts] = useState(false)
  const [name, setName] = useState(companies[0]?.name ?? '')
  const [period, setPeriod] = useState(live ? '' : '2026Q3')
  const [kind, setKind] = useState<Kind>(kinds[0])
  const [text, setText] = useState('')
  const [picked, setPicked] = useState<File[]>([])
  const input = useRef<HTMLInputElement>(null)
  // A restored listing may add a ticker to a formerly manual issuer.
  // Keep the original identity of each saved filing and its evidence.
  const [choice, setChoice] = useState<string>()
  const target = issuer?.trim()
  const candidates = target ? local.rows.filter((item) => item.name === target) : local.rows
  const currentName = target || name.trim()
  const currentPeriod = period.trim().toUpperCase()
  const samePeriod = (item: { name: string; period: string }) =>
    item.name === currentName && item.period === currentPeriod
  const saved = local.rows.filter(samePeriod)
  const pastAlerts = local.alerts.filter(samePeriod)
  const codes = [...new Set([...saved, ...pastAlerts].map((item) => item.code))]
  const known = companies.find((c) => c.name === currentName)
  const code = codes.length > 1 ? codes.find((value) => value === choice) : (codes[0] ?? known?.code ?? '')
  const company = { name: currentName, code: code ?? '' }
  const row = saved.find((r) => r.code === code)
  const alerts = pastAlerts.filter((item) => item.code === code)
  const update = target
    ? latestFiling(
        local.rows,
        target,
        companies.filter((c) => c.name === target).map((c) => c.code),
      )
    : undefined
  const current = update?.current
  useEffect(() => {
    if (!target || loading) return
    setName(current?.name ?? target)
    setPeriod(current?.period ?? '')
    setChoice(current?.code)
    if (panel.current) panel.current.open = !update?.ready
  }, [target, loading, current?.id, update?.ready?.id])
  function bindExisting(notice: Notice) {
    if (!file || notice.demo || (target && target !== notice.name)) return
    const original = new File([file], file.name, { type: file.type, lastModified: file.lastModified })
    onWorkbook(original, notice)
    if (panel.current) panel.current.open = false
  }
  async function add() {
    if (code === undefined || (target && name !== target)) return
    const files = [...picked]
    if (text.trim()) files.push(new File([text.trim()], '粘贴摘录.txt'))
    const ok = await ingest({ ...company, period: currentPeriod, demo: false }, kind, files)
    if (ok) {
      setText('')
      setPicked([])
      if (input.current) input.current.value = ''
    }
  }
  return (
    <>
      {live && target && update && (
        <div className="filing-check">
          <div className="rp-box" aria-label="按公告更新估值模型">
            <strong>{target} · 更新估值模型</strong>
            {loading ? (
              <p>正在查找项目公告…</p>
            ) : update.ready ? (
              <>
                <p>
                  最新已核对的报告期为 {update.ready.period}，共 {update.ready.packets.length} 份资料，
                  {update.ready.notice.facts.length} 项披露值。
                </p>
                {boundId === update.ready.id ? (
                  <p>已绑定 {file?.name}。请核对匹配项并提交复核，确认后才更新副本。</p>
                ) : file ? (
                  <>
                    <p>将与 {file.name} 比对。只生成同期间、同单位的唯一匹配建议，原件和实际期保持不变。</p>
                    <button
                      className="rp-primary"
                      disabled={checking || !!reading}
                      onClick={() => bindExisting(update.ready!.notice)}
                    >
                      绑定最新公告并预览
                    </button>
                  </>
                ) : (
                  <p>请在下方选择这家公司的 Excel 原件。</p>
                )}
              </>
            ) : (
              <p>{update.reason}</p>
            )}
          </div>
        </div>
      )}
      <details ref={panel} className="filing-check">
        <summary>核对单家公司公告</summary>
        {storageError && (
          <p role="alert" className="rp-negative">
            {storageError}
          </p>
        )}
        <div className="rp-box">
          {loading && <p>正在读取项目公告…</p>}
          {live && !!candidates.length && (
            <label>
              已核对的公告　
              <select
                aria-label="切换已核对公告"
                value={row?.id ?? ''}
                onChange={(event) => {
                  const existing = candidates.find((item) => item.id === event.target.value)
                  if (!existing) return
                  setName(existing.name)
                  setPeriod(existing.period)
                  setChoice(existing.code)
                }}
              >
                <option value="">选择公司和报告期</option>
                {candidates.map((item) => (
                  <option key={item.id} value={item.id}>
                    {item.name} · {item.period} {item.code}
                  </option>
                ))}
              </select>
            </label>
          )}
          <fieldset disabled={loading || checking || !!reading}>
            <div className="rp-fields">
              <label>
                公司
                <input
                  list={target ? undefined : 'rp-companies'}
                  readOnly={!!target}
                  value={target || name}
                  onChange={(e) => {
                    setChoice(undefined)
                    setName(e.target.value)
                  }}
                  placeholder="输入或选择公司"
                />
                <datalist id="rp-companies">
                  {[...new Set([...companies, ...local.rows, ...local.alerts].map((c) => c.name))].map(
                    (option) => (
                      <option key={option} value={option} />
                    ),
                  )}
                </datalist>
              </label>
              <label>
                报告期
                <input
                  value={period}
                  onChange={(e) => {
                    setChoice(undefined)
                    setPeriod(e.target.value)
                  }}
                  placeholder="2026Q3"
                />
              </label>
              {codes.length > 1 && (
                <label>
                  公告公司代码
                  <select value={code ?? 'unselected'} onChange={(e) => setChoice(e.target.value)}>
                    <option disabled value="unselected">
                      请选择
                    </option>
                    {codes.map((value) => (
                      <option key={value} value={value}>
                        {value || '手动录入（无代码）'}
                      </option>
                    ))}
                  </select>
                </label>
              )}
              <label>
                资料类型
                <select value={kind} onChange={(e) => setKind(e.target.value as Kind)}>
                  {kinds.map((k) => (
                    <option key={k}>{k}</option>
                  ))}
                </select>
              </label>
            </div>
            <textarea
              aria-label="粘贴原文"
              value={text}
              onChange={(e) => setText(e.target.value)}
              rows={2}
              placeholder={
                kind === '访谈转写'
                  ? '[08:12] 二期产能利用率 91%'
                  : '粘贴单公司、单期摘录，例如“营业收入 9 亿元，毛利率 36%”'
              }
            />
            <div className="rp-bar">
              <input
                ref={input}
                aria-label="选择本地资料"
                type="file"
                multiple
                accept=".pdf,.docx,.txt,.md,.csv,.tsv,.srt,.vtt"
                onChange={(e) => setPicked(Array.from(e.target.files ?? []))}
              />
              <button
                className="rp-primary"
                disabled={
                  code === undefined || !currentName || !currentPeriod || (!picked.length && !text.trim())
                }
                onClick={add}
              >
                导入并核对
              </button>
            </div>
          </fieldset>
          <details>
            <summary>支持哪些文件与指标？</summary>
            <small>
              每份 ≤ 10 MB。PDF 逐页提取文字，DOCX 最多 1.8 万字，另支持 TXT、MD、CSV、TSV、SRT 和
              VTT。协作导出可用飞书、钉钉或 Notion 导出的文本。访谈请提供带时间戳的转写稿。接入后在下方绑定
              Excel 底稿。
            </small>
            <small>
              原件同步保存到{live ? '本项目' : '当前浏览器'}
              的资料库。按所选公司和期间归组，请核对归属。仅匹配指标名紧跟数值、单位的摘录。支持营业收入、归母净利润、经营现金流、资本开支、资产总计、负债合计、所有者权益合计和货币资金（人民币元、万元、亿元），毛利率、高端产品收入占比、二期产能利用率和良率（%）。行业研报、底稿说明按预期处理。文本抽取可能遗漏表格、跨行内容或误判口径，请核对原件。
            </small>
          </details>
          <p role="status" className={feedback.includes('失败') ? 'rp-negative' : ''}>
            {checking ? '正在检查本地目录…' : reading || feedback}
          </p>
        </div>
        {live && file && row && eligible(row) && row.id !== boundId && (!target || row.name === target) && (
          <button
            className="rp-primary"
            disabled={checking || !!reading}
            onClick={() => bindExisting(row.notice)}
          >
            将 {row.period} 公告绑定至 {file.name}
          </button>
        )}
        {row && (!target || row.name === target) && (
          <Filing
            key={row.id}
            row={row}
            onWorkbook={(file, notice) => {
              if (panel.current) panel.current.open = false
              onWorkbook(file, notice)
            }}
          />
        )}
        <div className="rp-bar">
          <button aria-expanded={showAlerts} onClick={() => setShowAlerts(!showAlerts)}>
            预警记录
          </button>
        </div>
        {showAlerts && <Alerts key={local.threshold} alerts={alerts} limit={local.threshold} />}
        <Folder companies={company.name && code !== undefined ? [company] : []} />
      </details>
    </>
  )
}
