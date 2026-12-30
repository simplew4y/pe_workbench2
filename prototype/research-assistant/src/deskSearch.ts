import { useEffect, useState } from 'react'
import { live } from './deskApi'
import { projectOriginal } from './deskStore'
import { catalog } from './filing'
import { pdfPages } from './readFiles'
import { matchText, type SearchHit } from './searchHit'
import type { State } from './types'

async function searchPdf(file: File, needle: string, signal: AbortSignal) {
  let readable = false
  const betweenHan = /(?<=\p{Script=Han})\s+(?=\p{Script=Han})/gu
  const compact = needle.replace(betweenHan, '')
  // PDF text runs often add spaces between individual CJK characters.
  for await (const page of pdfPages(new Uint8Array(await file.arrayBuffer()))) {
    signal.throwIfAborted()
    if (!page.text) continue
    readable = true
    const label = '第 ' + page.number + ' 页'
    const hit =
      matchText(page.text, needle, label, page.number) ??
      matchText(page.text.replace(betweenHan, ''), compact, label, page.number)
    if (hit) return hit
  }
  if (!readable) throw Error('原件没有可搜索的文字层')
}

// One worker per query, one file in flight. Never post a whole workbook back to React.
function reader(needle: string, signal: AbortSignal) {
  let worker: Worker | undefined
  function close() {
    worker?.terminate()
    worker = undefined
  }
  function search(file: File) {
    if (/\.pdf$/i.test(file.name)) return searchPdf(file, needle, signal)
    let stop: () => void
    return new Promise<SearchHit | undefined>((resolve, reject) => {
      stop = () => reject(signal.reason)
      signal.addEventListener('abort', stop, { once: true })
      worker ??= new Worker(new URL('./deskSearch.worker.ts', import.meta.url), { type: 'module' })
      worker.onmessage = ({ data }) => (data.failed ? reject(Error('原件无法解析')) : resolve(data.hit))
      worker.onerror = (error) => {
        close()
        reject(error)
      }
      worker.postMessage({ file, needle })
    }).finally(() => signal.removeEventListener('abort', stop))
  }
  return { search, close }
}

export function describeHit(hit: SearchHit | undefined, fallback: string) {
  return hit ? hit.label + ' · ' + hit.excerpt : fallback
}

type Result = { key: string; hits: Map<string, SearchHit>; failed: string[]; done: number }
export function useOriginalSearch(state: State, query: string, filter = '全部') {
  const needle = query.trim().toLowerCase()
  const docs = live && needle ? catalog(state) : []
  const archived = filter === '仅存档' ? new Set(state.loose?.map((d) => d.ref)) : undefined
  const files = docs.flatMap(({ original, ref, local }) =>
    original &&
    ref &&
    (filter !== '我上传的' || local) &&
    (!archived || archived.has(ref)) &&
    /\.(pdf|docx|xlsx|xlsm|csv|tsv|md|txt|srt|vtt|json)$/i.test(original.name)
      ? [{ ref, original }]
      : [],
  )
  // Unrelated workspace edits must not restart a scan. Rendering against the
  // current key also hides stale hits before effect cleanup runs.
  const key = files.length ? JSON.stringify([needle, files]) : ''
  const [result, setResult] = useState<Result>()
  useEffect(() => {
    if (!key) {
      setResult(undefined)
      return
    }
    const controller = new AbortController()
    const { signal } = controller
    const { search, close } = reader(needle, signal)
    const timer = setTimeout(async () => {
      const hits = new Map<string, SearchHit>()
      const failed: string[] = []
      let done = 0
      for (const { ref, original } of files) {
        try {
          const file = await projectOriginal(original, signal)
          if (signal.aborted) return
          if (!file) throw Error('缺少原件')
          const hit = await search(file)
          if (hit) hits.set(ref, hit)
        } catch {
          failed.push(original.name)
        }
        if (signal.aborted) return
        setResult({ key, hits: new Map(hits), failed: [...failed], done: ++done })
      }
      close()
    }, 280)
    return () => {
      clearTimeout(timer)
      controller.abort()
      close()
    }
  }, [key])
  const current = result?.key === key ? result : undefined
  const done = current?.done ?? 0
  const pending = done < files.length
  const failed = current?.failed ?? []
  const status = [
    pending ? '正在搜索本机原件 ' + done + '/' + files.length : '',
    failed.length ? failed.length + ' 份原件无法读取或没有可提取的文字，请打开核对' : '',
  ]
    .filter(Boolean)
    .join(' · ')
  return { hits: current?.hits, pending, status, failed }
}
