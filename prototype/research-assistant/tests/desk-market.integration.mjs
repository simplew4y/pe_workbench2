// Run after cargo build -p pe-server and npm run build:desk. Deliberately
// separate from the browser-only prototype suite. Uses a new temporary project.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { startMarket } from './desk-market-fixture.mjs'

test('local close → chart → rule → threshold crossing → review → reload and mobile', async (t) => {
  const { page, origin, errors, name, click } = await startMarket(t)
  try {
    await click('添加跟踪')
    await page.getByLabel('阈值（元）').fill('11')
    await click('保存跟踪')
    await page.locator('.dm-rule').first().waitFor()
    const update = { name, code: '561168.SH', source: 'local.csv', rows: [['2024-01-04', 10.25]] }
    for (let step = 0; step < 2; step++) {
      const response = await fetch(origin + '/api/desk-market/import', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(update),
      })
      const result = await response.json()
      assert.equal(result.notices.length, 1)
      assert.equal(result.notices[0].meta.value, 10.25)
    }
    await page.goto(origin + '/#today/pending')
    await page.reload()
    await click('标为已读')
    await page.getByText(/已读，待复核/).waitFor()
    await click('复核行情')
    await click('确认已复核')
    await page.getByText('复核已记录').waitFor()
    await click('已处理')
    await page.reload()
    await page
      .locator('.dm-rule')
      .getByText(/已复核/)
      .waitFor()
    await click('跟踪规则')
    await click('暂停跟踪')
    await click('恢复跟踪')
    await page.setViewportSize({ width: 390, height: 820 })
    await click('编辑规则')
    await page.getByLabel('阈值（元）').fill('10')
    await click('保存跟踪')
    await page.locator('.dm-rule h3').filter({ hasText: '低于 10元' }).waitFor()
    const data = await (await fetch(origin + '/api/desk-market')).json()
    assert.equal(data.rules.length, 1)
    assert.equal(data.notices.length, 1)
    assert.equal(data.notices[0].meta.reviewed, true)
    assert.deepEqual(errors, [])
  } catch (err) {
    console.error(errors, (await page.locator('body').innerText()).slice(0, 1300))
    throw err
  }
})
