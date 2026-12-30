import { apiUrl, deskRequest, projectId } from './deskApi'
import { health, projectOptions } from './deskSession'
import { useState } from 'react'
import type { Finding, Settings } from './types'
import { refsFor } from './organize'
import { useDesk } from './useDesk'

export function DeskDelivery({ item }: { item: Finding }) {
  const { state, seeSource, stopRun, retryRun, adoptRewrite, focus, open } = useDesk()
  const owner = state.projects.find((p) => p.id === item.owner)
  const r = item.run!
  const running = r.phase === 'pending' || r.phase === 'queue'
  const note = r.phase !== 'completed' && !running && r.note !== item.answer
  return (
    <div className="desk-delivery">
      {note && <p className="finding-note">{r.note}</p>}
      {r.sources?.map((s, i) => {
        const doc = s.ref && refsFor(state, [s.ref])[0]
        if (s.url)
          return (
            <a key={i} href={s.url} rel="noreferrer" target="_blank">
              {s.readOnly ? '查阅 · ' : ''}
              {s.name} {s.locator} ↗
            </a>
          )
        if (!doc) return null
        const page = s.locator.match(/^p\.(\d+)$/)
        return (
          <button
            key={i}
            title={s.excerpt}
            className="text-link"
            onClick={() => seeSource(doc, s.excerpt, page ? Number(page[1]) : s.locator)}
          >
            {s.readOnly ? '查阅 · ' : ''}
            {doc.name} {s.locator} {s.version ? '· v' + s.version : ''} ↗
          </button>
        )
      })}
      {r.report && (
        <a href={apiUrl('/api/file?path=' + encodeURIComponent(r.report))} download>
          下载核验报告
        </a>
      )}
      <div className="inline-links">
        {r.model && (
          <small>
            {r.model}
            {r.phase === 'completed' ? ' · 已核验' : ''}
          </small>
        )}
        {r.edit &&
          r.phase === 'completed' &&
          owner &&
          (focus.draft === owner && !focus.doc ? (
            <button className="text-link" onClick={() => adoptRewrite(item)}>
              采用改写
            </button>
          ) : (
            <button className="text-link" onClick={() => open(owner, 'draft')}>
              回到工作稿核对
            </button>
          ))}
        {running ? (
          <button className="text-link" onClick={() => stopRun(r.key)}>
            停止研究
          </button>
        ) : (
          r.phase !== 'completed' && (
            <button className="text-link" onClick={() => retryRun(r.key)}>
              重新研究
            </button>
          )
        )}
      </div>
    </div>
  )
}

export function DeskSettings({
  settings: v,
  patch,
}: {
  settings: Settings
  patch: (changes: Partial<Settings>) => void
}) {
  const model = health.models.find((m) => m.id === (v.model || health.modelId))
  return (
    <>
      <label>
        研究模型
        <select value={model?.id ?? ''} onChange={(e) => patch({ model: e.target.value, thinking: 'high' })}>
          {!model && <option value="">请选择可用模型</option>}
          {health.models.map((m) => (
            <option key={m.id} value={m.id}>
              {m.name}
              {m.configured === false ? '（未配置）' : m.local ? ' · 本机' : ' · 远程'}
            </option>
          ))}
        </select>
      </label>
      <label>
        思考档位
        <select value={v.thinking || 'high'} onChange={(e) => patch({ thinking: e.target.value })}>
          {model?.thinkingLevels.map((level) => (
            <option key={level} value={level}>
              {{ off: '普通', low: '低', high: '深度思考' }[level]}
            </option>
          ))}
        </select>
      </label>
      <label className="check-label">
        <input
          type="checkbox"
          checked={v.online ?? false}
          onChange={(e) => patch({ online: e.target.checked })}
        />
        允许研究时检索公开资料
      </label>
      <p className="small">
        {model?.configured === false
          ? '尚未配置模型。当前可检索原文、编辑文稿和处理表格。请在服务端设置模型连接。'
          : '提问时，问题、上下文和相关材料会由所选模型处理。关闭联网检索仅影响公开资料查询。'}
      </p>
    </>
  )
}

export function DeskProjects() {
  const [name, setName] = useState('')
  const [busy, setBusy] = useState(false)
  const { notify } = useDesk()
  function switchProject(id: string) {
    location.assign('/?project=' + encodeURIComponent(id) + '#dashboard')
  }
  return (
    <div className="memory-project">
      <label>
        本机项目
        <select aria-label="本机项目" value={projectId} onChange={(e) => switchProject(e.target.value)}>
          {projectOptions.map((p) => (
            <option key={p.id} value={p.id}>
              {p.name}
            </option>
          ))}
        </select>
      </label>
      <form
        onSubmit={async (e) => {
          e.preventDefault()
          if (busy || !name.trim()) return
          setBusy(true)
          try {
            const p = await deskRequest<{ id: string }>('/api/projects', { name: name.trim() })
            switchProject(p.id)
          } catch (e) {
            notify((e as Error).message)
            setBusy(false)
          }
        }}
      >
        <input
          placeholder="新项目名称"
          value={name}
          onChange={(e) => setName(e.target.value)}
          maxLength={100}
        />
        <button disabled={busy || !name.trim()} className="text-link" type="submit">
          创建独立项目
        </button>
      </form>
    </div>
  )
}
