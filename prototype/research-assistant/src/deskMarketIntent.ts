// Read only the current project's imported observations. Never consult the
// prototype quotes, the research model or the network from a quote request.
import { isQuestion, isNegative, unquoted } from './intent.ts'
import type { MarketRule, MarketSeries } from './deskMarket.ts'
import { securityCode } from './deskMarketCsv.ts'

type Firm = { name: string; code?: string }
type Lookup = {
  firms: Firm[]
  context?: string
  selected?: string
  series: MarketSeries[]
  rules: MarketRule[]
  error?: string
  now?: number
}
type Outcome = {
  message: string
  scope?: string
  change?: { id: string; action: 'pause' | 'resume' }
}
const quotes = /收盘|股价|股市行情|行情|涨跌|涨幅|跌幅|现价|最新价|市价|多少钱一股|涨了多少|跌了多少/
const tracking = /跟踪|提醒|预警|盯盘|监控|追踪|监测/
const disable = /关闭|暂停|停用|停止|停掉/
const enable = /开启|启用|恢复|继续|重新开始|重启/
const pointDate = /(?<!\d)(?:(\d{4})[年./-])?(\d{1,2})[月./-](\d{1,2})[日号]?(?!\d)/
const rulePattern = /(低于|高于|跌破|超过|突破|小于|大于)\s*([+-]?\d+(?:\.\d+)?)\s*(美元|港元|元|%|％)?/
const periodPattern = /(?:近|过去)\s*(\d+)\s*个?(?:交易)?[日天]/
const tickers =
  /(?:\d{4,6}\.(?:HK|SH|SZ|BJ)|(?:HK|SH|SZ|BJ)\d{4,6}|[A-Z]{1,10}\.US|(?<![\d.])\d{6}(?![\d年月日.元]))/gi

function parsedDay(text: string, today: string, selected?: string) {
  const date = text.match(pointDate)
  if (date)
    return [date[1] ?? today.slice(0, 4), date[2].padStart(2, '0'), date[3].padStart(2, '0')].join('-')
  if (/这天|那天|当天|这一天|选中/.test(text)) return selected?.match(/\d{4}-\d{2}-\d{2}/)?.[0]
  if (/今天|今日/.test(text)) return today
  if (/昨天|昨日|前天/.test(text))
    return new Date(Date.parse(today) - (/前天/.test(text) ? 2 : 1) * 86400000).toISOString().slice(0, 10)
}

// A command containing an unresolved name must never mutate the currently
// viewed company by accident. Strip only recognised command vocabulary.
function remainder(text: string) {
  return text.replace(
    /请问|麻烦|帮忙|帮我|我想要|我想|我|想要|替我|给我|帮|请|查一下|查查|查询|查|看看|查看|看下|看|告诉|说下|列出|显示|对比|比较|与|和|分别|以及|最新|最近|目前|当前|之前|历史|本地|已导入|现在|实时|今天|今日|昨日|昨天|前天|上一个交易日|上一交易日|选中|这天|那天|这一天|当天|这个|这家|这只|这条|该|这|它|标的|公司|股票|证券|价格|的|是|多少|钱|怎么样|怎样|情况|什么|状态|有没有|哪些|有几|是否|有|了吗|了|呢|吗|先|吧|一下|下|把|将|开启|启用|暂停|停用|关闭|停掉|停止|恢复|继续|重启|重新开始|跟踪|提醒|预警|盯盘|监控|追踪|监测|规则|条件|收盘价|收盘|股价|股市行情|行情|涨跌幅|涨跌|涨幅|跌幅|现价|最新价|市价|日线|走势|一股|涨|跌|低于|高于|跌破|超过|突破|小于|大于|每天|每周|每月|第|条|个|元|美元|港元|[\s，。？?！!、,：:「」“”‘’]/g,
    '',
  )
}

function targetNames(text: string, firms: Firm[]) {
  let rest = text
  const matches = new Set<Firm>()
  for (const c of [...firms].sort((a, b) => b.name.length - a.name.length)) {
    if (c.name && rest.includes(c.name)) {
      matches.add(c)
      rest = rest.replaceAll(c.name, '')
    }
  }
  let unknown = ''
  rest = rest.replace(tickers, (raw) => {
    const hit = firms.filter(
      (c) =>
        c.code &&
        ((securityCode(c.code) === securityCode(raw) && !!securityCode(raw)) || c.code.split('.')[0] === raw),
    )
    if (hit.length !== 1) unknown = raw
    else matches.add(hit[0])
    return ''
  })
  return { matches: [...matches], rest, unknown }
}
function snapshot(text: string, c: Firm, context: Lookup, today: string) {
  const series = context.series.find((s) => s.name === c.name && (!c.code || s.code === securityCode(c.code)))
  if (!series?.history.length) return c.name + ' 尚无匹配的已导入收盘行情。可在公司概览选择行情表。'
  const label = c.name + '（' + series.code + '）'
  const day = parsedDay(text, today, context.selected)
  const history = series.history
  if (!day && /这天|那天|当天|这一天|选中/.test(text)) return label + ' 尚未指定日期，请说明要查哪一天。'
  const index = day ? history.findIndex((row) => row[0] === day) : history.length - 1
  if (index < 0)
    return (
      label + ' 没有 ' + day + ' 的收盘记录。已导入数据截至 ' + history.at(-1)![0] + '，未用其他日期代替。'
    )
  if (/上一个?交易日/.test(text)) return label + ' 本机不含交易日历，无法确认上一交易日。请指定日期查询。'
  const [date, price, source] = history[index]
  const previous = history[index - 1]
  const move = previous
    ? '相较 ' +
      previous[0] +
      ' 的 ' +
      previous[1] +
      ' ' +
      series.currency +
      '，变动 ' +
      ((price / previous[1] - 1) * 100).toFixed(2) +
      '%。'
    : '缺少上一条收盘记录，无法计算涨跌幅。'
  const scope = date < today ? '历史收盘记录，不能当作当前价格。' : '仅为收盘记录，不提供盘中报价。'
  const requested = text.match(periodPattern)
  const count = requested ? Number(requested[1]) : /走势/.test(text) ? 5 : 0
  let window = ''
  if (count > 1) {
    const from = history[index - count + 1]
    window = from
      ? '近 ' +
        count +
        ' 条记录从 ' +
        from[0] +
        ' 的 ' +
        from[1] +
        ' ' +
        series.currency +
        ' 变动 ' +
        ((price / from[1] - 1) * 100).toFixed(2) +
        '%。'
      : '截至该日不足 ' + count + ' 条收盘记录。'
  }
  return (
    label +
    ' ' +
    date +
    ' 收盘价 ' +
    price +
    ' ' +
    series.currency +
    '。' +
    move +
    window +
    '来源为 ' +
    source +
    '。' +
    scope +
    (series.error ? '上次自动更新失败，当前保留已有数据。' : '')
  )
}
function control(text: string, rest: string, c: Firm, context: Lookup, now: number): Outcome {
  const scope = c.name
  const metric = /涨跌幅|涨幅|跌幅/.test(text) ? '涨跌幅' : /收盘|股价|现价/.test(text) ? '收盘价' : undefined
  const condition = text.match(rulePattern)
  const series = context.series.find((s) => s.name === scope)
  if (c.code && series?.code !== securityCode(c.code))
    return { scope, message: scope + ' 没有与当前证券代码匹配的行情。未修改规则。' }
  const frequency = text.match(/每天|每周|每月/)?.[0]
  const matched = context.rules.filter(
    (r) =>
      r.name === scope &&
      (!frequency || r.frequency === frequency) &&
      (!metric || r.metric === metric) &&
      (!condition ||
        (r.direction === (/低于|跌破|小于/.test(condition[1]) ? 'lt' : 'gt') &&
          r.threshold === Number(condition[2]) &&
          (!condition[3] ||
            condition[3].replace('％', '%') === (r.metric === '涨跌幅' ? '%' : series?.currency)))),
  )
  const readOnly =
    isNegative(text) ||
    isQuestion(text) ||
    disable.test(text) === enable.test(text) ||
    !!remainder(rest.replace(rulePattern, '')) ||
    /删除|取消|定时|自动更新|自动刷新|订阅|开户|建议|能否|状态|查询|查看|哪些|已暂停|已停止/.test(text)
  const status = (r: MarketRule) =>
    r.metric +
    (r.direction === 'gt' ? '高于' : '低于') +
    r.threshold +
    (r.metric === '涨跌幅' ? '%' : (series?.currency ?? '')) +
    '（' +
    r.frequency +
    '，' +
    (Date.parse(r.expires) <= now ? '已到期' : r.enabled ? '跟踪中' : '已暂停') +
    '）'
  if (!matched.length) return { scope, message: scope + ' 没有符合条件的行情规则。可在通知中心添加跟踪。' }
  if (readOnly || matched.length !== 1)
    return {
      scope,
      message:
        scope +
        ' 的行情规则为 ' +
        matched.map(status).join('、') +
        '。未修改。' +
        (matched.length > 1 ? '请在通知中心选择具体规则，或指定指标和阈值。' : ''),
    }
  const rule = matched[0]
  if (Date.parse(rule.expires) <= now) return { scope, message: '此规则已到期，请编辑后重新启用。' }
  const resume = enable.test(text)
  if (rule.enabled === resume)
    return { scope, message: scope + ' 的规则当前为 ' + status(rule) + '，无需重复操作。' }
  const action = resume ? 'resume' : 'pause'
  return {
    scope,
    change: { action, id: rule.id },
    message:
      '已' +
      (resume ? '恢复' : '暂停') +
      scope +
      '的' +
      rule.metric +
      '跟踪。' +
      (resume ? '根据本机已有收盘记录核对。' : '') +
      '行情自动更新设置保持不变。',
  }
}

export function marketIntent(text: string, context: Lookup): Outcome | undefined {
  const instruction = unquoted(text)
  if (
    /归档|改写|写进|写入|修改|替换|导出|生成|研报|研究报告|草稿|晨会稿|打开工作稿|整理成|添加标的|资料库|个人备注|选中段落/.test(
      instruction,
    )
  )
    return
  const watching = tracking.test(instruction)
  const status =
    watching &&
    (/查询|有几|状态|哪些|列出|有没有|是否|跟踪中|已暂停|取消|删除/.test(instruction) ||
      disable.test(instruction) ||
      (enable.test(instruction) &&
        (!rulePattern.test(instruction) || /恢复|继续|重启|重新开始/.test(instruction))))
  if ((watching && !status) || (!watching && !quotes.test(instruction))) return
  if (/打开|进入|切换|跳转/.test(instruction) && !status) return
  const { matches, unknown, rest } = targetNames(text, context.firms)
  if (unknown) return { message: '无法在当前项目唯一匹配证券代码 ' + unknown + '，请先核对已导入的行情。' }
  const now = context.now ?? Date.now()
  const today = new Date(now + 8 * 3600000).toISOString().slice(0, 10)
  if (context.error) return { message: '当前项目的行情暂时无法读取。请重新加载后核对，未修改跟踪规则。' }
  if (matches.length === 0) {
    const implied =
      context.firms.find((c) => c.name === context.context) ??
      (context.firms.length === 1 ? context.firms[0] : undefined)
    const remaining = remainder(
      rest.replace(rulePattern, '').replace(pointDate, '').replace(periodPattern, ''),
    )
    if (!implied || remaining)
      return { message: '请指定已导入行情的公司名称或完整证券代码。未使用其他标的的数据。' }
    matches.push(implied)
  }
  if (status) {
    if (matches.length !== 1) return { message: '请指定一家公司的跟踪规则。未修改任何规则。' }
    return control(text, rest, matches[0], context, now)
  }
  return {
    message: matches.map((c) => snapshot(text, c, context, today)).join('\n'),
    scope: matches.map((c) => c.name).join('、'),
  }
}
