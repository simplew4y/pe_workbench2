// Real Chrome permission and service-worker notifications. Only the model endpoint is local and scripted.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { createServer } from 'node:http'
import { start, clicks } from './desk-fixture.mjs'

async function received(page, text) {
  const end = Date.now() + 7000
  let items
  do {
    items = await page.evaluate(async () => {
      const sw = await navigator.serviceWorker.getRegistration('/desk-notifications/')
      return (
        sw &&
        (await sw.getNotifications()).map((n) => ({
          tag: n.tag,
          body: n.body,
          project: n.data.project,
          title: n.title,
        }))
      )
    })
    const result = items?.find((n) => n.body.includes(text))
    if (result) return result
    await new Promise((resolve) => setTimeout(resolve, 75))
  } while (Date.now() < end)
  assert.fail('Missing ' + text + ' from ' + JSON.stringify(items))
}

test('desktop permission, test notification, rule and plan delivery, no history replay', async (t) => {
  const example = '材料显示新增了一处配送点。'
  const model = createServer(async (req, res) => {
    let data = ''
    for await (const buf of req) data += buf
    const content = JSON.parse(data).tools?.length ? example : '{"pass":true,"issues":[]}'
    res.writeHead(200, { 'Content-Type': 'text/event-stream' })
    for (const item of [
      { delta: { content }, finish_reason: null },
      { delta: {}, finish_reason: 'stop' },
    ]) {
      res.write('data: ' + JSON.stringify({ choices: [item] }) + '\n\n')
    }
    res.end('data: [DONE]\n\n')
  }).listen(0, '127.0.0.1')
  await once(model, 'listening')
  t.after(() => model.close())
  const { base, desktop, errors } = await start(
    t,
    'http://127.0.0.1:' + model.address().port + '/chat/completions',
  )
  const { page } = await desktop()
  const context = page.context()
  const click = clicks(page)
  const post = async (path, data) => {
    const res = await page.request.post(base + '/api/desk-market/' + path, { data })
    assert.ok(res.ok(), await res.text())
    return res.json()
  }
  const stock = { name: '临时储运', code: '561168.SH' }
  const quote = (day, price) => post('import', { ...stock, source: 'test.csv', rows: [[day, price]] })
  await context.grantPermissions([], { origin: base })
  await page.goto(base + '/#memory')
  await page.getByText(/浏览器已阻止通知/).waitFor()
  await context.grantPermissions(['notifications'], { origin: base })
  await page.reload()
  await page.goto(base + '/#memory')
  await click('关闭桌面通知')
  await page.reload()
  await click('开启桌面通知')
  await click('发送测试通知')
  const message = await received(page, '测试成功')
  assert.equal(message.project, 'default')
  assert.equal(message.title, '投研工作台')
  // Dispatch the click against a real browser notification in the active worker.
  const sw = context.serviceWorkers().find((w) => w.url().endsWith('/desk-notifications.js'))
  assert.ok(sw)
  await sw.evaluate(async () => {
    const [notification] = await self.registration.getNotifications()
    self.dispatchEvent(new NotificationEvent('notificationclick', { notification }))
  })
  await page.waitForURL('**/#today/pending')
  await quote('2025-02-03', 30)
  await post('rule', {
    ...stock,
    metric: '收盘价',
    threshold: 22,
    direction: 'lt',
    frequency: '每天',
    weeks: 4,
  })
  await page.goto(base + '/#today/rules')
  await click('新建研究计划')
  await page.getByLabel('计划名称').fill('内部计划标题')
  await page.getByLabel('跟踪问题').fill('材料显示新增了一处配送点，请转述。')
  await page.getByLabel('北京时间').fill('12:38')
  await click('保存计划')
  await page.getByText(/内部计划标题 · 已暂停/).waitFor()
  await click('立即运行')
  await click('确认运行一次')
  const result = await received(page, '研究计划')
  assert.ok(result.body.includes('已完成'), result.body)
  assert.doesNotMatch(result.body, /内部计划标题|配送点/)
  await page.getByText(/执行记录 · 1/).waitFor()
  const other = await context.newPage()
  await other.goto(base + '/#today/pending')
  await other.getByText('内部计划标题', { exact: true }).first().waitFor()
  const market = await quote('2025-02-04', 21)
  const alert = await received(page, '达到跟踪条件')
  assert.ok(alert.tag.endsWith(market.notices[0].id))
  assert.doesNotMatch(alert.body, /临时储运|21/)
  await other
    .getByText(/临时储运 · 收盘价提醒/)
    .first()
    .waitFor({ timeout: 4000 })
  assert.equal(await dismiss(page), 2)
  await other.close()
  await page.goto(base + '/#memory')
  await click('关闭桌面通知')
  await quote('2025-02-05', 19)
  await page.goto(base + '/#today/pending')
  await page
    .getByText(/临时储运 · 收盘价提醒/)
    .nth(1)
    .waitFor()
  await page.goto(base + '/#memory')
  await click('开启桌面通知')
  await page.reload()
  await page.getByRole('button', { name: '发送测试通知' }).waitFor()
  await post('read', { id: market.notices[0].id })
  await page.goto(base + '/#today/pending')
  await page
    .getByText(/临时储运 · 收盘价提醒/)
    .nth(1)
    .waitFor()
  assert.equal(await dismiss(page), 0)
  assert.deepEqual(errors, [])
})

async function dismiss(page) {
  return page.evaluate(async () => {
    const sw = await navigator.serviceWorker.getRegistration('/desk-notifications/')
    const list = await sw.getNotifications()
    list.forEach((n) => n.close())
    return list.length
  })
}
