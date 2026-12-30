// Uses only a disposable project and a loopback endpoint held open during the concurrency checks.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { spawn } from 'node:child_process'
import { createServer } from 'node:http'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { chromium } from 'playwright'

test('plan changes require current consent, preserve history and cannot interrupt an active run', async (t) => {
  const temp = await mkdtemp(join(tmpdir(), 'pe-plan-test-'))
  const reply = Promise.withResolvers()
  let calls = 0
  const endpoint = createServer(async (_req, res) => {
    calls++
    await reply.promise
    res.writeHead(400, { 'Content-Type': 'application/json' })
    res.end(JSON.stringify({ error: { message: 'offline test' } }))
  })
  endpoint.listen(0, '127.0.0.1')
  await once(endpoint, 'listening')
  const child = spawn(
    process.env.PE_TEST_SERVER || resolve('../../target/debug/pe-server'),
    [
      '--port',
      '0',
      '--host',
      '127.0.0.1',
      '--data-dir',
      temp,
      '--web-dir',
      resolve(process.env.PE_TEST_WEB || 'dist/desk'),
      '--enable-web',
      '0',
      '--endpoint',
      'http://127.0.0.1:' + endpoint.address().port + '/chat/completions',
    ],
    { env: { PATH: process.env.PATH }, stdio: ['ignore', 'pipe', 'inherit'] },
  )
  let browser
  t.after(async () => {
    reply.resolve()
    await browser?.close()
    if (child.exitCode === null && child.signalCode === null) {
      const exited = once(child, 'exit')
      child.kill('SIGINT')
      await exited
    }
    endpoint.close()
    await rm(temp, { recursive: true, force: true })
  })
  const [header] = await once(child.stdout, 'data', { signal: AbortSignal.timeout(15000) })
  const origin = header.toString().match(/http:\/\/127\.0\.0\.1:\d+/)?.[0]
  assert.ok(origin)
  browser = await chromium.launch({ channel: process.env.BROWSER_CHANNEL || 'chrome' })
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, reducedMotion: 'reduce' })
  page.setDefaultTimeout(7500)
  const errors = []
  page.on('pageerror', (e) => errors.push(e.message))
  const api = page.request
  const get = async (path) => (await api.get(origin + '/api/' + path)).json()
  const button = (name) => page.getByRole('button', { name, exact: true })
  const click = (name) => button(name).click()
  const field = (name) => page.getByLabel(name)
  for (const name of ['项目说明.txt', '公告资料.txt']) {
    const r = await api.post(origin + '/api/upload', {
      headers: { 'Content-Type': 'application/octet-stream', 'X-File-Name': encodeURIComponent(name) },
      data: Buffer.from(name + '，用于测试计划中的资料选择。'),
    })
    assert.ok(r.ok(), await r.text())
  }
  await page.goto(origin + '/#today/rules')
  await click('新建研究计划')
  await field('计划名称').fill('资料对照')
  await field('跟踪类型').selectOption('filing')
  await field('跟踪问题').fill('核对项目公告')
  await field('检查周期').selectOption('10080')
  await page.getByText('选择项目资料（可选）').click()
  await field(/项目说明\.txt/).check()
  await click('保存计划')
  await page.getByText('资料对照 · 已暂停').waitFor()
  const [initial] = await get('plans')
  const post = async (action, data, code) => {
    const r = await api.post(origin + '/api/plans/' + initial.id + '/' + action, { data })
    assert.equal(r.status(), code, await r.text())
  }
  await post('delete', { revision: initial.revision }, 400)
  await click('启用计划')
  await click('确认启用定时研究')
  await page.getByText('资料对照 · 已启用').waitFor()
  const [enabled] = await get('plans')
  assert.ok(enabled.nextRunAt)
  await post('delete', { revision: initial.revision, confirm: true }, 409)
  await click('编辑计划')
  assert.equal(await field('跟踪类型').inputValue(), 'filing')
  assert.equal(await field('跟踪问题').inputValue(), '核对项目公告')
  assert.equal(await field('检查周期').inputValue(), '10080')
  await field('计划名称').fill('工期变化')
  await field('跟踪问题').fill('工期有没有调整？')
  await field('跟踪类型').selectOption('research')
  await field('检查周期').selectOption('daily')
  await field('北京时间').fill('14:25')
  await page.getByText('选择项目资料（可选）').click()
  assert.ok(await field(/项目说明\.txt/).isChecked())
  await field(/项目说明\.txt/).uncheck()
  await field(/公告资料\.txt/).check()
  await click('保存并暂停计划')
  await page.getByText('工期变化 · 已暂停').waitFor()
  const [modified] = await get('plans')
  assert.equal(modified.enabled, false)
  assert.equal(modified.nextRunAt, null)
  assert.equal(modified.id, initial.id)
  assert.equal(modified.sessionId, initial.sessionId)
  assert.equal(modified.dailyTime, '14:25')
  assert.equal(modified.prompt, '工期有没有调整？')
  assert.deepEqual(modified.inputIds, ['公告资料.txt'])
  await post('edit', { ...initial, revision: enabled.revision }, 409)
  await post('toggle', { revision: enabled.revision, enabled: true }, 409)
  await post('run', { revision: enabled.revision }, 409)
  assert.equal(calls, 0)

  await click('立即运行')
  await click('确认运行一次')
  await page.getByText('工期变化 · 正在运行').waitFor()
  assert.ok(await button('编辑计划').isDisabled())
  assert.ok(await button('删除计划').isDisabled())
  const [active] = await get('plans')
  await post('edit', { ...modified, revision: active.revision }, 409)
  await post('delete', { revision: active.revision, confirm: true }, 409)
  reply.resolve()
  await page.getByText('执行记录 · 1').waitFor()
  assert.ok(calls > 0)
  const [complete] = await get('plans')
  await click('编辑计划')
  await field('计划名称').fill('工期复核')
  await click('保存修改')
  await page.getByText('工期复核 · 已暂停').waitFor()
  const [edited] = await get('plans')
  assert.deepEqual(edited.history, complete.history)
  assert.deepEqual(edited.inputIds, modified.inputIds)
  await page.reload()
  // A second client changes a plan while a draft is open. Keep unsaved text
  // available to copy, but never overwrite the more recent plan.
  await click('编辑计划')
  await field('计划名称').fill('本窗口草稿')
  await post('edit', { ...edited, title: '其他窗口的修改' }, 200)
  await page.getByText(/请先复制未保存的修改/).waitFor()
  assert.equal(await field('计划名称').inputValue(), '本窗口草稿')
  assert.ok(await button('保存修改').isDisabled())
  await click('取消')
  await click('启用计划')
  await click('确认启用定时研究')
  await page.getByText('其他窗口的修改 · 已启用').waitFor()
  await click('删除计划')
  await click('取消')
  assert.ok((await get('plans'))[0].enabled)
  await click('删除计划')
  await click('确认删除计划')
  await button('编辑计划').waitFor({ state: 'hidden' })
  await page.reload()
  await button('新建研究计划').waitFor()
  assert.deepEqual(await get('plans'), [])
  await post('run', {}, 404)
  await post('toggle', { enabled: true }, 404)
  assert.ok((await get('sessions')).some((s) => s.id === initial.sessionId))
  assert.ok((await get('notifications')).some((n) => n.meta.planId === initial.id))
  assert.equal((await get('desk-store/originals')).length, 2)
  assert.deepEqual(errors, [])
})
