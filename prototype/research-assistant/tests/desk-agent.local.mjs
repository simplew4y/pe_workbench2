// Requires build:desk and cargo build -p pe-server. No configured credentials or private documents.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtemp, rm, readFile } from 'node:fs/promises'
import { createHash } from 'node:crypto'
import { unzipSync, strFromU8 } from 'fflate'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
import { chromium } from 'playwright'

test('isolated Rust desk · queued answer, reload, immutable request, draft, attachments, stop and independent job', async (t) => {
  const dir = await mkdtemp(join(tmpdir(), 'desk-agent-'))
  t.after(() => rm(dir, { recursive: true, force: true }))
  const calls = [],
    errors = []
  let answer = '请核对客户验收与回款凭证。',
    delay = 650
  const mock = createServer(async (req, res) => {
    let text = ''
    req.setEncoding('utf8')
    for await (const data of req) text += data
    const input = JSON.parse(text)
    calls.push(input)
    const reviewing = !input.tools?.length
    const reply = reviewing ? '{"pass":true,"issues":[]}' : answer
    await new Promise((ok) => setTimeout(ok, reviewing ? 70 : delay))
    if (res.destroyed) return
    res.writeHead(200, { 'Content-Type': 'text/event-stream' })
    for (const [delta, finish_reason] of [
      [{ content: reply }, null],
      [{}, 'stop'],
    ]) {
      res.write('data: ' + JSON.stringify({ choices: [{ index: 0, delta, finish_reason }] }) + '\n\n')
    }
    res.end('data: [DONE]\n\n')
  }).listen(0, '127.0.0.1')
  t.after(() => {
    mock.closeAllConnections()
    mock.close()
  })
  await once(mock, 'listening')
  const server = spawn(
    process.env.PE_TEST_SERVER || '../../target/debug/pe-server',
    [
      '--web-dir',
      process.env.PE_TEST_WEB || 'dist/desk',
      '--data-dir',
      dir,
      '--port',
      '0',
      '--endpoint',
      'http://127.0.0.1:' + mock.address().port + '/chat/completions',
    ],
    {
      env: { HOME: process.env.HOME, PATH: process.env.PATH, PE_ENABLE_WEB: '0' },
      stdio: ['ignore', 'pipe', 'inherit'],
    },
  )
  t.after(async () => {
    if (server.exitCode === null) {
      server.kill('SIGINT')
      await once(server, 'exit')
    }
  })
  const origin = (await once(server.stdout, 'data'))[0].toString().trim().split(' ').at(-1)
  const browser = await chromium.launch({ channel: 'chrome' })
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 1450, height: 924 } })
  page.setDefaultTimeout(7000)
  page.on('pageerror', (e) => errors.push(e.message))
  const msg = page.locator('.composer textarea').first()
  const ask = async (text) => {
    await msg.fill(text)
    await msg.press('Enter')
  }
  const saved = async () => (await (await fetch(origin + '/api/desk-store')).json()).state
  async function until(fn) {
    for (let i = 0; i < 120; i++) {
      const data = await saved()
      if (data && fn(data)) return data
      await new Promise((ok) => setTimeout(ok, 50))
    }
    throw Error('workspace did not reach expected state')
  }
  try {
    await page.goto(origin + '/#dashboard')
    await ask('添加标的 远青设备')
    await page.getByText('已添加研究标的', { exact: false }).last().waitFor()
    const accepted = page.waitForRequest((r) => r.url().includes('/messages?'))
    await ask('远青设备的账期应该怎么核对？')
    const request = await accepted
    const first = await until((s) => s.entries.at(-1).run?.turn)
    const run = first.entries.at(-1).run
    assert.ok(run.turn)
    assert.equal(request.postDataJSON().inheritAttachments, false)
    const replay = await fetch(request.url(), {
      method: 'POST',
      body: request.postData(),
      headers: { 'Content-Type': 'application/json' },
    })
    assert.equal((await replay.json()).turnId, run.turn)
    const changed = await fetch(request.url(), {
      method: 'POST',
      body: JSON.stringify({ ...request.postDataJSON(), text: '另一条问题' }),
      headers: { 'Content-Type': 'application/json' },
    })
    assert.equal(changed.status, 409)
    await page.reload()
    await page.locator('.desk-delivery').getByText('已核验', { exact: false }).last().waitFor()
    await until((s) => s.entries.at(-1).run.phase === 'completed')
    assert.equal(calls.filter((x) => x.tools?.length).length, 1)
    await page.locator('.exchange-actions').getByText('写入晨会稿', { exact: true }).last().click()
    const draft = page.locator('.field-body textarea')
    assert.equal(await draft.inputValue(), answer)
    await draft.fill('手动编辑，保留已核对原文。')
    await until((s) => s.projects[0].draft.body === '手动编辑，保留已核对原文。')
    await page.reload()
    assert.equal(await draft.inputValue(), '手动编辑，保留已核对原文。')
    const secret = '仅本人留存的电话便签'
    await ask('个人备注：' + secret)
    await page.locator('dialog').getByRole('button', { name: '保存', exact: true }).click()
    await until((s) => s.projects[0].notes.some((line) => line.includes(secret)))
    await ask('打开工作稿')
    await draft.waitFor()
    const download = page.waitForEvent('download')
    await ask('导出 Word')
    const xml = strFromU8(unzipSync(await readFile(await (await download).path()))['word/document.xml'])
    assert.match(xml, /手动编辑，保留已核对原文/)
    assert.match(xml, /草稿 · 使用前请核对资料和假设/)
    assert.doesNotMatch(xml, /原型演示/)
    assert.ok(!xml.includes(secret))
    const before = '手动编辑，保留已核对原文。'
    answer = '已手工校订'
    delay = 160
    await draft.focus()
    await draft.evaluate((el) => {
      el.setSelectionRange(0, 4)
      el.dispatchEvent(new Event('select', { bubbles: true }))
    })
    await ask('改写选中的文字')
    const adopt = page.getByRole('button', { name: '采用改写', exact: true }).last()
    await adopt.waitFor()
    assert.equal(await draft.inputValue(), before)
    await adopt.click()
    assert.equal(await draft.inputValue(), answer + before.slice(4))
    await ask('撤回刚才的修改')
    assert.equal(await draft.inputValue(), before)
    await draft.fill('我的改动不能被过期建议覆盖')
    await adopt.click()
    assert.equal(await draft.inputValue(), '我的改动不能被过期建议覆盖')
    answer = '需要取得每批次验收记录。'
    delay = 650
    await ask('后台整理这家公司的材料')
    await until((s) => s.projects[0].job?.run?.turn)
    await draft.fill('后台任务不覆盖我的修改')
    await until((s) => s.projects[0].job?.status === 'done')
    assert.equal(await draft.inputValue(), '后台任务不覆盖我的修改')
    assert.notEqual((await saved()).projects[0].job.run.session, run.session)
    delay = 4000
    answer = '取消后不显示这段内容。'
    await ask('远青设备的信用政策怎么样？')
    const current = (await until((s) => s.entries.at(-1).run?.phase === 'pending')).entries.at(-1).run
    const abortOther = await fetch(
      origin + '/api/sessions/' + current.session + '/abort?turnId=' + encodeURIComponent(run.turn),
      { method: 'POST' },
    )
    assert.equal(abortOther.status, 409)
    await page.getByRole('button', { name: '停止研究', exact: true }).last().click()
    await until((s) => s.entries.at(-1).run.phase === 'stopped')
    const snapshot = async () =>
      await (await fetch(origin + '/api/sessions/' + current.session + '/state')).json()
    for (let i = 0; i < 50 && (await snapshot()).streaming; i++) await new Promise((r) => setTimeout(r, 50))
    assert.equal((await snapshot()).messages.at(-1).status, 'cancelled')
    assert.doesNotMatch(await page.locator('body').innerText(), /取消后不显示这段内容/)
    delay = 150
    answer = '需要对照出货单与签收记录。'
    await page.goto(origin + '/#files')
    await page.getByRole('button', { name: '粘贴原文', exact: true }).first().click()
    const bytes = Buffer.from('远青设备的渠道供货改为按批验收。')
    const file = '远青设备访谈.txt'
    await page
      .locator('.intake input[type=file]')
      .setInputFiles({ name: file, mimeType: 'text/plain', buffer: bytes })
    await page.locator('.intake textarea').last().fill('远青设备如何核对发货和验收？')
    const attachment = page.waitForRequest((r) => r.url().includes('/messages?'))
    await page.getByRole('button', { name: '交给助理', exact: true }).click()
    const submitted = (await attachment).postDataJSON()
    assert.deepEqual(submitted.attachments, ['uploads/' + file])
    assert.deepEqual(submitted.attachmentDigests, [createHash('sha256').update(bytes).digest('hex')])
    const attached = await until(
      (s) => s.entries.at(-1).run?.attachments?.length && s.entries.at(-1).run.turn,
    )
    const tracked = attached.entries.at(-1).run
    const state = await (await fetch(origin + '/api/sessions/' + tracked.session + '/state')).json()
    assert.equal(
      state.messages.find((row) => row.role === 'user' && row.turnId === tracked.turn).attachments[0].id,
      file,
    )
    await until((s) => s.entries.at(-1).run?.phase !== 'pending')
    await ask('添加标的 北领制药')
    await until((s) => s.projects.some((p) => p.name === '北领制药'))
    const next = page.waitForRequest((r) => r.url().includes('/messages?'))
    await ask('北领制药是否新增了研发项目，成本如何确认？')
    assert.deepEqual((await next).postDataJSON().attachments, [])
    await until((s) => s.entries.at(-1).run?.phase === 'completed')
    assert.ok(!JSON.stringify(calls).includes(secret))
    assert.deepEqual(errors, [])
  } catch (e) {
    console.error(
      errors,
      (await page.locator('body').innerText()).slice(-900),
      calls.map((c) => [!!c.tools, c.messages[0].content.slice(0, 18)]),
    )
    throw e
  }
})
