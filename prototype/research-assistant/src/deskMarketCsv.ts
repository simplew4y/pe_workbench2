import Papa from 'papaparse'

import { securityCode } from './securityCode.ts'
export { securityCode }
export function currencyFor(code: string) {
  return code.endsWith('.HK') ? '港元' : code.endsWith('.US') ? '美元' : '元'
}
export function parseQuotes(text: string, code: string) {
  if (!securityCode(code)) throw Error('请指定证券代码和交易所')
  const table = Papa.parse<string[]>(text.replace(/^\uFEFF/, ''), {
    skipEmptyLines: 'greedy',
    delimitersToGuess: [',', '\t', ';'],
  })
  if (table.errors.length) throw Error('无法读取表格，请检查分隔符和引号')
  const headings = table.data.shift()?.map((cell) => cell.trim().toLowerCase()) ?? []
  const column = (pattern: RegExp) => headings.findIndex((h) => pattern.test(h))
  const when = column(/^(date|trade_date|tradedate|交易日|交易日期|日期|时间)$/)
  const price = column(/^(close|close_price|收盘|收盘价|收市价|不复权收盘价)([（(].*[)）])?$/)
  const ticker = column(/^(ticker|code|symbol|ts_code|证券代码|股票代码|代码)$/)
  const currency = column(/^(币种|货币|currency)$/)
  if (when < 0 || price < 0 || !table.data.length) throw Error('需要含日期和收盘价两列的 CSV 或 TSV 表格')
  if (table.data.length > 10000) throw Error('单次最多导入 10000 条记录')
  const records = new Map<string, number>()
  const unit = currencyFor(code)
  const checkUnit = (s: string) => {
    if (!s) return
    const values =
      unit === '港元'
        ? ['HKD', '港币', '港元']
        : unit === '美元'
          ? ['USD', '美元']
          : ['元', '人民币', 'CNY', 'RMB']
    if (!values.includes(s.toUpperCase())) throw Error('币种不符，请确认收盘价使用' + unit)
  }
  checkUnit(headings[price].match(/[（(](.+)[)）]/)?.[1] ?? '')
  table.data.forEach((record, i) => {
    const line = '第 ' + (i + 2) + ' 行'
    const fields = record.map((cell) => cell.trim())
    const m = /^(\d{4})[-/.年]?(\d{1,2})[-/.月]?(\d{1,2})日?(?: 00:00:00)?$/.exec(fields[when])
    if (!m) throw Error(line + '的交易日期格式不正确')
    const date = [m[1], m[2].padStart(2, '0'), m[3].padStart(2, '0')].join('-')
    const stamp = Date.parse(date + 'T00:00:00Z')
    if (!Number.isFinite(stamp) || new Date(stamp).toISOString().slice(0, 10) !== date)
      throw Error(line + '的交易日期无效')
    const symbol = fields[ticker]
    if (ticker >= 0 && (!symbol || (securityCode(symbol) !== code && symbol !== code.split('.')[0])))
      throw Error(line + '的证券代码不符，请只导入当前标的')
    if (currency >= 0) checkUnit(fields[currency])
    const value = fields[price]
    if (!/^(?:\d+|\d{1,3}(?:,\d{3})+)(?:\.\d+)?$/.test(value)) throw Error(line + '的收盘价无效')
    const close = Number(value.replace(/,/g, ''))
    if (!(close > 0 && close <= 1e12)) throw Error(line + '的收盘价须为正数')
    if (records.has(date) && records.get(date) !== close) throw Error(line + '与同日收盘价冲突')
    records.set(date, close)
  })
  return Array.from(records).sort(([a], [b]) => a.localeCompare(b))
}
