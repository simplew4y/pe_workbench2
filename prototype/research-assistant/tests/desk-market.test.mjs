import { test } from 'node:test'
import assert from 'node:assert/strict'
import { securityCode, parseQuotes } from '../src/deskMarketCsv.ts'
import { closingQuote } from '../src/market.ts'

test('market imports preserve tickers, currency, leading zeroes, quoted prices and date order', () => {
  assert.equal(securityCode('hk0712'), '00712.HK')
  assert.equal(securityCode('SZ000001'), '000001.SZ')
  assert.equal(securityCode('600000.sh'), '600000.SH')
  assert.equal(securityCode('abcd.us'), 'ABCD.US')
  assert.equal(securityCode('BJN/A'), '')
  assert.equal(securityCode('https://example.com'), '')
  const rows = parseQuotes(
    '\uFEFF交易日期,证券代码,收盘价（港元）\n20240229,0712.HK,"1,132.4"\n2024/02/18,00712,2.99',
    '00712.HK',
  )
  assert.deepEqual(rows, [
    ['2024-02-18', 2.99],
    ['2024-02-29', 1132.4],
  ])
  const point = parseQuotes('date\tclose\n2024年1月2日\t2.99', '00712.HK')
  assert.equal(closingQuote(point, '港元', 'table').dayMove, '无前值')
})
test('invalid observations, mixed tickers, dates or units are rejected as a whole', () => {
  for (const text of [
    'date,close\n20240231,1',
    'date,close\n20240229,-1',
    'date,close\n20240229,5\n20240229,4',
    'date,close,code\n20240229,34,601000.SH',
    'date,close,currency\n20240229,13,HKD',
    'date,adjusted close\n20240229,34',
  ]) {
    assert.throws(() => parseQuotes(text, '600000.SH'))
  }
})
