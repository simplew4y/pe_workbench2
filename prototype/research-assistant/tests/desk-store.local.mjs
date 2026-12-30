// Run after npm run build:desk and cargo build -p pe-server. All files, databases,
// browser profiles, and network requests stay inside this isolated test.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { createServer } from 'node:http'
import { Document, Packer, Paragraph } from 'docx'
import Excel from 'exceljs'
import { readFile } from 'node:fs/promises'
import { start, clicks, rows, save, upload, uploadFromUI, download } from './desk-fixture.mjs'

test('existing and fresh desktop originals, duplicate names, download, project isolation and stale tab', async (t) => {
  const { base, desktop, errors } = await start(t)
  const { page, library } = await desktop()
  const api = page.request
  const click = clicks(page)
  assert.doesNotMatch(await page.locator('body').innerText(), /长鑫科技|腾讯控股/)
  const name = '访谈记录.txt'
  const old = Buffer.from('北部仓库新增两条码头线。旧版本 8710')
  const recent = Buffer.from('码头线调整为三条。新版本 1591')
  const unrelated = Buffer.from('门店渠道本周补充直销点 9032')
  await upload(api, base, name, old)
  await upload(api, base, name, recent)
  const initial = save(page)
  await click('同步项目资料')
  assert.equal((await initial).status(), 200)
  await rows(page, name).nth(1).waitFor()
  assert.equal(await rows(page, name).count(), 2)
  await uploadFromUI(page, name, unrelated)
  await library()
  await rows(page, name).nth(2).waitFor()
  const blobs = []
  for (let i = 0; i < 3; i++) {
    await rows(page, name).nth(i).click()
    const body = await page.locator('.original-viewport pre').innerText()
    assert.deepEqual(await download(page), Buffer.from(body))
    blobs.push(body)
    await library()
  }
  assert.deepEqual(blobs.sort(), [old, recent, unrelated].map((b) => b.toString()).sort())
  assert.equal(
    await page.evaluate(async () =>
      (await indexedDB.databases()).some((d) => d.name === 'research-originals-v1'),
    ),
    false,
  )
  const reopened = await desktop()
  assert.equal(await rows(reopened.page, name).count(), 3)
  const project = await (await api.post(base + '/api/projects', { data: { name: '独立工作区' } })).json()
  assert.ok(project.id)
  const other = await desktop(project.id)
  assert.equal(await rows(other.page, name).count(), 0)
  await upload(api, base, '另一个研究.txt', Buffer.from('标记 1181'))
  const first = save(page)
  await click('同步项目资料')
  assert.equal((await first).status(), 200)
  const stale = save(reopened.page)
  await clicks(reopened.page)('同步项目资料')
  assert.equal((await stale).status(), 409)
  await reopened.page.getByText(/其他窗口已更新工作区/).waitFor()
  assert.deepEqual(errors, [])
})

test('desktop viewers open Word, Excel, CSV and PDF from the Rust project and download exact bytes', async (t) => {
  const { base, desktop, errors } = await start(t)
  const { page, library } = await desktop()
  const word = await Packer.toBuffer(
    new Document({ sections: [{ children: [new Paragraph('访谈核对样本 6104')] }] }),
  )
  const excel = new Excel.Workbook()
  excel.addWorksheet('新建仓').addRow(['运营工时', 418])
  const xlsx = Buffer.from(await excel.xlsx.writeBuffer())
  const blank = await page.context().newPage()
  await blank.setContent('<h1>Operations 2317</h1>')
  const pdf = await blank.pdf()
  await blank.close()
  const attachments = [
    [
      '报价.csv',
      Buffer.from('编号,数量\n11,859\n'),
      () => page.locator('[data-cell=B2]').filter({ hasText: '859' }).waitFor(),
    ],
    ['访谈.docx', word, () => page.frameLocator('.viewer-word').getByText('访谈核对样本 6104').waitFor()],
    ['调研.pdf', pdf, () => page.locator('.pdfViewer').getByText('Operations 2317').first().waitFor()],
    ['工时.xlsx', xlsx, () => page.locator('.sheet-tabs button').filter({ hasText: '新建仓' }).waitFor()],
  ]
  for (const [name, bytes] of attachments) await upload(page.request, base, name, bytes)
  const saved = save(page)
  await clicks(page)('同步项目资料')
  assert.equal((await saved).status(), 200)
  for (const [name, bytes, check] of attachments) {
    await rows(page, name).first().click()
    await check()
    assert.deepEqual(await download(page), bytes)
    await library()
  }
  assert.deepEqual(errors, [])
})

test('notification center never runs a saved plan until confirmed and distinguishes read from handled', async (t) => {
  let calls = 0
  const fake = createServer((_req, res) => {
    calls++
    res.writeHead(400, { 'Content-Type': 'application/json' })
    res.end(JSON.stringify({ error: { message: 'synthetic provider failure' } }))
  })
  fake.listen(0, '127.0.0.1')
  await once(fake, 'listening')
  t.after(() => fake.close())
  const { base, desktop, errors } = await start(
    t,
    'http://127.0.0.1:' + fake.address().port + '/chat/completions',
  )
  const { page } = await desktop()
  const api = page.request
  const click = clicks(page)
  const get = async (path) => (await api.get(base + '/api/' + path)).json()
  await upload(api, base, '证据.txt', Buffer.from('原文披露，协议范围试验'))
  await page.goto(base + '/#today/rules')
  await click('新建研究计划')
  await page.getByLabel('计划名称').fill('试验项目动态')
  await page.getByLabel('跟踪类型').selectOption('filing')
  await page.getByLabel('跟踪问题').fill('比较原件，查阅披露日期和新公告')
  await page.getByLabel('检查周期').selectOption('10080')
  await page.getByText('选择项目资料（可选）').click()
  await page.getByLabel(/证据\.txt/).check()
  await click('保存计划')
  await page.getByText('试验项目动态 · 已暂停').waitFor()
  const [plan] = await get('plans')
  assert.deepEqual(plan.inputIds, ['证据.txt'])
  assert.equal(plan.intervalMs, 604800000)
  assert.equal(plan.enabled, false)
  assert.match(plan.prompt, /公告跟踪/)
  assert.equal(calls, 0)
  await click('启用计划')
  await page.getByText(/可能产生模型及检索费用/).waitFor()
  assert.equal((await get('plans'))[0].enabled, false)
  await click('确认启用定时研究')
  await page.getByText('试验项目动态 · 已启用').waitFor()
  assert.ok((await get('plans'))[0].nextRunAt)
  await click('暂停计划')
  await page.getByText('试验项目动态 · 已暂停').waitFor()
  assert.equal((await get('plans'))[0].nextRunAt, null)
  await click('立即运行')
  assert.equal(calls, 0)
  await click('确认运行一次')
  await page.getByText(/执行记录 · 1/).waitFor()
  assert.ok(calls > 0)
  await page
    .getByRole('button', { name: /最新动态/ })
    .first()
    .click()
  await click('标为已读')
  await page.getByText(/已读，待处理/).waitFor()
  const [read] = await get('notifications')
  assert.equal(read.read, true)
  assert.equal(read.meta.resolvedAt, undefined)
  await click('标为已处理')
  await page.getByRole('button', { name: '标为已处理' }).waitFor({ state: 'hidden' })
  assert.ok((await get('notifications'))[0].meta.resolvedAt)
  await page.goto(base + '/#today/done')
  await page.reload()
  await page
    .getByText(/试验项目动态/)
    .first()
    .waitFor()
  assert.deepEqual(errors, [])
})

test('a new daily plan stays paused when the server has no configured model', async (t) => {
  const { base, desktop, errors } = await start(t)
  const { page } = await desktop()
  const click = clicks(page)
  await page.goto(base + '/#today/rules')
  await click('新建研究计划')
  await page.getByLabel('计划名称').fill('定期核对')
  await page.getByLabel('跟踪问题').fill('复核试点项目进度')
  await page.getByLabel('北京时间').fill('13:31')
  await click('保存计划')
  await page.getByText(/此计划的模型尚未配置/).waitFor()
  for (const name of ['启用计划', '立即运行'])
    assert.ok(await page.getByRole('button', { name, exact: true }).isDisabled())
  const [p] = await (await page.request.get(base + '/api/plans')).json()
  assert.equal(p.dailyTime, '13:31')
  assert.equal(p.enabled, false)
  assert.equal(p.running, false)
  assert.equal(p.nextRunAt, null)
  assert.deepEqual(errors, [])
})

function recording(level) {
  const wav = Buffer.alloc(8044, level)
  wav.write('RIFF')
  wav.writeUInt32LE(wav.length - 8, 4)
  wav.write('WAVEfmt ', 8)
  wav.writeUInt32LE(16, 16)
  wav.writeUInt16LE(1, 20)
  wav.writeUInt16LE(1, 22)
  wav.writeUInt32LE(8000, 24)
  wav.writeUInt32LE(8000, 28)
  wav.writeUInt16LE(1, 32)
  wav.writeUInt16LE(8, 34)
  wav.write('data', 36)
  wav.writeUInt32LE(wav.length - 44, 40)
  return wav
}

test('recording with no ASR configuration remains playable without a submit action', async (t) => {
  const { desktop, errors } = await start(t)
  const { page } = await desktop()
  const name = '访谈试音.wav'
  await uploadFromUI(page, name, recording(128))
  await rows(page, name).click()
  await page.getByText(/转写服务未启用/).waitFor()
  assert.equal(await page.locator('.desk-recording audio').count(), 1)
  assert.equal(await page.getByRole('button', { name: '开始转写' }).count(), 0)
  assert.deepEqual(errors, [])
})

test('recording ASR requires explicit consent, pins the chosen version and sends only text to chat', async (t) => {
  const requests = []
  const content = '访谈中提到新增加三条产线。'
  const fake = createServer(async (req, res) => {
    const chunks = []
    for await (const chunk of req) chunks.push(chunk)
    if (req.url === '/audio/transcriptions') {
      requests.push(Buffer.concat(chunks))
      res.writeHead(200, { 'Content-Type': 'application/json' })
      return res.end(JSON.stringify({ text: content, segments: [{ start: 0, end: 1, text: content }] }))
    }
    res.writeHead(400, { 'Content-Type': 'application/json' })
    res.end(JSON.stringify({ error: { message: 'synthetic provider failure' } }))
  })
  fake.listen(0, '127.0.0.1')
  await once(fake, 'listening')
  t.after(() => fake.close())
  const loopback = 'http://127.0.0.1:' + fake.address().port
  const { base, desktop, errors } = await start(t, loopback + '/chat/completions', loopback)
  const { page, library } = await desktop()
  const api = page.request
  const click = clicks(page)
  const name = '访谈留档.wav'
  const older = recording(128)
  const newer = recording(130)
  await upload(api, base, name, older)
  await upload(api, base, name, newer)
  const sync = save(page)
  await click('同步项目资料')
  await sync
  const historical = rows(page, name).filter({ hasText: '历史版本 v1' })
  await historical.click()
  await click('开始转写')
  await page.getByText(/外部联网和费用/).waitFor()
  await click('取消转写')
  assert.equal(requests.length, 0)
  await click('开始转写')
  await click('确认发送并转写')
  await page.locator('.desk-recording pre').waitFor()
  assert.equal(await page.locator('.desk-recording pre').innerText(), content)
  assert.equal(requests.length, 1)
  assert.ok(requests[0].includes(older))
  assert.equal(requests[0].includes(newer), false)
  await click('按时间查看')
  await click('0:00')
  const subtitle = page.waitForEvent('download')
  await page.getByRole('link', { name: '下载字幕' }).click()
  assert.match(await readFile(await (await subtitle).path(), 'utf8'), /00:00:01,000/)
  await library()
  await rows(page, name).filter({ hasText: '当前版本 v2' }).click()
  await page.getByRole('button', { name: '开始转写' }).waitFor()
  await library()
  await historical.click()
  await click('用转写稿提问')
  await page.getByLabel('交代工作或提问').fill('访谈中新增了几条产线？')
  const report = page.waitForRequest(
    (r) => r.method() === 'POST' && new URL(r.url()).pathname.endsWith('/messages'),
  )
  await click('发送')
  const { attachments, attachmentDigests } = (await report).postDataJSON()
  assert.equal(attachments.length, 1)
  assert.match(attachments[0], /^uploads\/转写-.*\.txt$/)
  const id = encodeURIComponent(attachments[0].slice('uploads/'.length))
  const text = await (await api.get(base + '/api/materials/' + id + '/versions/1/file')).text()
  assert.equal(text, '机器转写（请核对原件） · ' + name + ' · v1\n' + content)
  const bytes = new TextEncoder().encode(text)
  assert.deepEqual(attachmentDigests, [
    Buffer.from(await crypto.subtle.digest('SHA-256', bytes)).toString('hex'),
  ])
  assert.equal(requests.length, 1)
  assert.deepEqual(errors, [])
})
