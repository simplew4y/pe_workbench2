import test from 'node:test'
import assert from 'node:assert/strict'
import { marketIntent } from '../src/deskMarketIntent.ts'

const local = { name: '春沙动力', code: '522468.SH' }
const offshore = { name: '启明港运', code: '06428.HK' }
const data = {
  firms: [local, offshore],
  context: local.name,
  series: [
    {
      ...local,
      currency: '元',
      history: [
        ['2025-03-05', 20, 'daily.tsv'],
        ['2025-03-06', 18, 'daily.tsv'],
      ],
    },
    { ...offshore, currency: '港元', history: [['2025-03-07', 22.15, 'hk.csv']] },
  ],
  rules: [
    {
      name: local.name,
      id: 'active',
      metric: '收盘价',
      threshold: 19.5,
      direction: 'lt',
      frequency: '每天',
      enabled: true,
      expires: '2025-04-01T00:00:00Z',
    },
  ],
  now: Date.parse('2025-03-06T16:15:00Z'),
}
const ask = (text, options = {}) => marketIntent(text, { ...data, ...options })

test('已导入的日线显示代码、来源、基期和时效，不冒充盘中报价', () => {
  const quote = ask('春沙动力股价多少？')
  assert.match(quote.message, /522468.SH.*2025-03-06.*18 元.*2025-03-05.*-10.00%.*daily.tsv.*历史收盘/)
  assert.match(ask('请帮我看一下现价').message, /18 元/)
  assert.match(ask('hk6428的最新收盘价').message, /启明港运.*22.15 港元.*缺少上一条.*hk.csv.*不提供盘中报价/)
  assert.match(ask('比较春沙动力和启明港运的行情').message, /18 元.*\n.*22.15 港元/)
  assert.match(ask('近 5 个交易日走势和股价').message, /不足 5 条/)
  assert.match(ask('对比 522468.SH 和 06428.HK 的涨跌幅').message, /daily.tsv.*\n.*hk.csv/)
})
test('指定日期按上海自然日查找，缺失日期不能用最近价代替', () => {
  assert.match(ask('今日收盘价').message, /没有 2025-03-07 .*未用其他日期代替/)
  assert.match(ask('昨日股价').message, /18 元/)
  assert.match(ask('查2025年3月5日收盘价').message, /20 元/)
  assert.match(ask('这天股价').message, /尚未指定日期/)
  assert.match(ask('这天股价', { selected: '2025-03-05' }).message, /20 元/)
  assert.match(ask('上一交易日股价').message, /无法确认/)
})
test('查价拒绝不明标的、错绑和数据源故障，从不切换到原型行情', () => {
  assert.match(ask('请问海造电机的行情').message, /请指定/)
  assert.match(ask('SH630055 股价').message, /无法.*匹配/)
  assert.match(ask('长鑫科技股价', { firms: [{ name: '长鑫科技' }] }).message, /尚无匹配/)
  assert.match(ask('春沙动力收盘价', { firms: [{ ...local, code: '612345.SH' }] }).message, /尚无匹配/)
  assert.match(ask('股价', { error: '离线' }).message, /暂时无法读取/)
})
test('启停只操作唯一、匹配且未到期的规则', () => {
  const pause = { id: 'active', action: 'pause' }
  assert.deepEqual(ask('暂停春沙动力的股价跟踪').change, pause)
  assert.deepEqual(ask('帮我暂停一下收盘价低于19.5元的提醒').change, pause)
  assert.deepEqual(ask('恢复522468.SH监控', { rules: [{ ...data.rules[0], enabled: false }] }).change, {
    id: 'active',
    action: 'resume',
  })
  assert.match(ask('恢复提醒').message, /无需重复/)
  assert.match(ask('暂停提醒', { now: Date.parse('2025-05-01') }).message, /已到期/)
  const rules = [...data.rules, { ...data.rules[0], id: 'other', threshold: 7 }]
  assert.equal(ask('暂停跟踪', { rules }).change, undefined)
  assert.deepEqual(ask('暂停收盘价低于7元的跟踪', { rules }).change, { id: 'other', action: 'pause' })
})
test('含糊、多标的、否定、状态询问和非行情条件不改动规则', () => {
  for (const text of [
    '是否停用股价提醒',
    '不要暂停跟踪',
    '请问暂停跟踪吗？',
    '取消跟踪',
    '暂停全部跟踪',
    '关闭春沙动力和启明港运的跟踪',
    '暂停其他公司的跟踪',
    '暂停市盈率跟踪',
    '暂停春沙动力的收入提醒',
    '暂停春沙动力的每月跟踪',
    '暂停低于19.5港元的提醒',
    '提醒已暂停吗',
    '启明港运的提醒有哪些',
  ]) {
    assert.equal(ask(text)?.change, undefined, text)
  }
  for (const text of [
    '春沙动力股价跌破18元时提醒我',
    '开启股价低于18元的提醒',
    '把“暂停股价跟踪”写入工作稿',
    '打开跟踪',
    '整理投资框架',
  ])
    assert.equal(ask(text), undefined, text)
})
