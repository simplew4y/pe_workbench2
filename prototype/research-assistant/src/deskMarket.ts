import { useCallback, useEffect, useRef, useState } from 'react'
import { deskRequest, live } from './deskApi'
import type { Company, companyLists } from './board'
import { closingQuote } from './market'
import type { CompanySort } from './types'
import { securityCode } from './deskMarketCsv'

export type MarketSeries = {
  name: string
  code: string
  currency: string
  history: [string, number, string][]
  updated: string
  next: string | null
  error: string | null
}
export type MarketRule = {
  id: string
  name: string
  direction: 'gt' | 'lt'
  threshold: number
  metric: '收盘价' | '涨跌幅'
  frequency: '每天' | '每周' | '每月'
  enabled: boolean
  checked: string | null
  weeks: number
  expires: string
}
export type MarketNotice = {
  id: string
  title: string
  body: string
  read: boolean
  createdAt: string
  meta: {
    company: string
    code: string
    date: string
    ruleId: string
    // Before optional progress updates all stored notices were threshold alerts.
    triggered?: boolean
    reviewed: boolean
    price: number
    previous?: number
    source: string
    reviewedAt?: string
  }
}
type MarketData = { series: MarketSeries[]; rules: MarketRule[]; notices: MarketNotice[]; online: boolean }
const blank: MarketData = { series: [], rules: [], notices: [], online: false }

export function useDeskMarket() {
  const [data, setData] = useState<MarketData>(blank)
  const [error, setError] = useState('')
  const [busy, setBusy] = useState(false)
  const saving = useRef(false)
  const generation = useRef(0)
  const refresh = useCallback(async () => {
    if (!live || saving.current) return
    const id = ++generation.current
    try {
      const next = await deskRequest<MarketData>('/api/desk-market')
      if (id === generation.current) {
        setData(next)
        setError('')
      }
    } catch (e) {
      if (id === generation.current) setError(e instanceof Error ? e.message : '暂时无法读取行情')
    }
  }, [])
  const save = useCallback(
    async (action: 'quote' | 'import' | 'rule' | 'status' | 'read' | 'review' | 'schedule', args: object) => {
      if (!live || saving.current) throw Error('操作进行中，请稍后再试')
      saving.current = true
      generation.current++
      setBusy(true)
      try {
        const next = await deskRequest<MarketData>('/api/desk-market/' + action, args)
        setData(next)
        setError('')
        return next
      } finally {
        saving.current = false
        setBusy(false)
      }
    },
    [],
  )
  useEffect(() => {
    if (!live) return
    const reload = () => {
      if (!document.hidden) void refresh()
    }
    void refresh()
    const timer = window.setInterval(reload, 30000)
    document.addEventListener('visibilitychange', reload)
    return () => {
      clearInterval(timer)
      document.removeEventListener('visibilitychange', reload)
      generation.current++
    }
  }, [refresh])
  const pending = data.notices
    .filter((n) => !n.meta.reviewed)
    .sort((a, b) => Number(a.meta.triggered === false) - Number(b.meta.triggered === false))
  const done = data.notices.filter((n) => n.meta.reviewed)
  return { data, pending, done, error, busy, refresh, save }
}

export function withDeskMarket(
  lists: ReturnType<typeof companyLists>,
  sort: CompanySort | undefined,
  data: MarketData,
) {
  if (!live) return lists
  const mapped = new Map<string, Company>()
  function update(c: Company) {
    const cached = mapped.get(c.name)
    if (cached) return cached
    const series = data.series.find((s) => s.name === c.name)
    const bound = securityCode(c.code ?? '')
    const usable = series?.history.length && (!bound || series.code === bound) ? series : undefined
    const quote = usable
      ? closingQuote(
          usable.history.map(([date, price]) => [date, price]),
          usable.currency,
          usable.history.at(-1)![2],
          usable.history.map((p) => p[2]),
        )
      : undefined
    const next = { ...c, code: usable?.code ?? c.code, quote }
    mapped.set(c.name, next)
    return next
  }
  const ordered = (firms: Company[]) => {
    const rows = firms.map(update)
    if (sort === 'gainers' || sort === 'decliners')
      rows.sort((a, b) => {
        const x = a.quote?.history.length && a.quote.history.length > 1 ? a.quote : undefined
        const y = b.quote?.history.length && b.quote.history.length > 1 ? b.quote : undefined
        if (!x || !y) return Number(!!y) - Number(!!x)
        return (x.delta / x.previous - y.delta / y.previous) * (sort === 'gainers' ? -1 : 1)
      })
    return rows
  }
  return {
    firms: lists.firms.map(update),
    recentFirms: lists.recentFirms.map(update),
    listedFirms: ordered(lists.listedFirms),
    removedFirms: ordered(lists.removedFirms),
  }
}
