import { test } from 'node:test'
import assert from 'node:assert/strict'
import { latestFiling } from '../src/season/pool/report.ts'

function row(period, extras = {}) {
  return {
    period,
    name: '新兴材料',
    code: 'TEST.A',
    demo: false,
    triggered: true,
    conflicts: [],
    notice: { facts: [{ label: '毛利率' }] },
    ...extras,
  }
}
test('prefer the current period, never substitute stale, demo or ambiguous filings', () => {
  const issuer = '新兴材料'
  const older = row('2025'),
    newer = row('2026H1')
  const valid = [older, row('2027', { demo: true }), newer, row('2027', { name: '别家' })]
  assert.equal(latestFiling(valid, issuer).ready, newer)
  for (const item of [
    row('2026Q2'),
    row('2026Q3', { conflicts: ['货币资金'] }),
    row('2026Q3', { triggered: false }),
    row('2026Q3', { error: '资产负债未配平' }),
    row('2025Q3', { code: 'OTHER.B' }),
    row('年末'),
  ])
    assert.equal(latestFiling([...valid, item], issuer).ready, undefined)
  assert.equal(latestFiling(valid, issuer, ['OTHER.B']).ready, undefined)
  assert.equal(latestFiling([row('2027', { demo: true })], issuer).ready, undefined)
})
