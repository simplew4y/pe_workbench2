// Real Chrome and Rust. Calls use a fresh local project without credentials.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { Document, Packer, Paragraph, TextRun } from 'docx'
import Excel from 'exceljs'
import { start, clicks, rows, save, upload, uploadFromUI } from './desk-fixture.mjs'

test('library and global original search find text beyond excerpts, pin page and cells, and do not edit research', async (t) => {
  const { base, desktop, errors } = await start(t)
  const { page } = await desktop()
  const click = clicks(page)
  const api = page.request
  const saved = async () => (await (await api.get(base + '/api/desk-store')).json()).state
  const field = page.getByLabel('搜索资料库')
  const messages = []
  page.on('request', (r) => {
    if (r.url().includes('/messages')) messages.push(r.url())
  })
  const blank = await page.context().newPage()
  await blank.setContent(
    Array.from(
      { length: 13 },
      (_, i) =>
        '<div style="break-before:page">' + (i === 12 ? 'LastFolio736' : 'Operations ' + i) + '</div>',
    ).join(''),
  )
  const pdf = await blank.pdf()
  await blank.close()
  await uploadFromUI(page, '附注.pdf', pdf)
  await uploadFromUI(page, '附表.txt', Buffer.from('占位'.repeat(9900) + '\n压缩机销售结余'))
  const word = await Packer.toBuffer(
    new Document({
      sections: [
        {
          children: [
            new Paragraph('准备阶段'),
            new Paragraph({
              children: [new TextRun('试产'), new TextRun({ text: '提前交付', bold: true })],
            }),
          ],
        },
      ],
    }),
  )
  const book = new Excel.Workbook()
  book.addWorksheet('成本').addRow(['材料'])
  book.addWorksheet('进度').getCell('C143').value = '季度排产完成'
  await upload(api, base, '附件.docx', word)
  await upload(api, base, '计划.xlsx', Buffer.from(await book.xlsx.writeBuffer()))
  await upload(api, base, '原件.csv', Buffer.from('说明,批号\n"第一,批",清单标记\n'))
  await upload(api, base, '现场记录.txt', Buffer.from('早期分销业务'))
  await upload(api, base, '现场记录.txt', Buffer.from('近期直销业务'))
  const synced = save(page)
  await click('同步项目资料')
  await synced
  await rows(page, '现场记录.txt').nth(1).waitFor()
  const before = await saved()
  assert.doesNotMatch(
    JSON.stringify(before),
    /LastFolio736|压缩机销售结余|试产提前交付|季度排产完成|清单标记|早期分销业务/,
  )
  async function find(needle, name, locator) {
    await field.fill(needle)
    const result = rows(page, name).filter({ hasText: locator })
    await result.waitFor()
    return result
  }
  await (await find('lastfolio736', '附注.pdf', '第 13 页')).click()
  await page.waitForFunction(() => document.querySelector('.pdf-number')?.value === '13')
  await click('关闭原文')
  await find('压缩机销售结余', '附表.txt', '第 2 行')
  await find('试产提前交付', '附件.docx', '第 2 段')
  await (await find('清单标记', '原件.csv', 'CSV!B2')).click()
  await page.waitForFunction(() => document.querySelector('.cell-address')?.value === 'B2')
  await click('关闭原文')
  await (await find('早期分销业务', '现场记录.txt', '第 1 行')).click()
  await page.locator('.original-viewport pre').filter({ hasText: '早期分销业务' }).waitFor()
  await click('关闭原文')
  await field.fill('')
  await click('搜索')
  const modal = page.getByLabel('搜索研究记录和资料')
  await modal.fill('季度排产完成')
  await page.locator('.modal-search .list-row').filter({ hasText: '进度!C143' }).click()
  await page.waitForFunction(() => document.querySelector('.cell-address')?.value === 'C143')
  await click('关闭原文')
  assert.deepEqual(await saved(), before)
  assert.deepEqual(messages, [])
  assert.deepEqual(errors, [])
})

test('old queries cannot replace fresh results and a missing version does not hide other matches', async (t) => {
  const { base, desktop, errors } = await start(t)
  const { page } = await desktop()
  const click = clicks(page)
  await upload(page.request, base, 'north.txt', Buffer.from('北部原始记录'))
  await upload(page.request, base, 'south.txt', Buffer.from('南方原始记录'))
  const synced = save(page)
  await click('同步项目资料')
  await synced
  const field = page.getByLabel('搜索资料库')
  const request = '**/api/materials/north.txt/versions/1/file*'
  let finish
  const hold = new Promise((resolve) => {
    finish = resolve
  })
  await page.route(
    request,
    async (route) => {
      await hold
      await route.continue()
    },
    { times: 1 },
  )
  const pending = page.waitForRequest(request)
  await field.fill('北部原始记录')
  await pending
  await field.fill('南方原始记录')
  await rows(page, 'south.txt').waitFor()
  finish()
  await page.getByText(/正在搜索本机原件/).waitFor({ state: 'hidden' })
  assert.equal(await rows(page, 'north.txt').count(), 0)
  await page.route(request, (route) => route.fulfill({ status: 404 }))
  await field.fill('原始记录')
  await page.getByText(/1 份原件无法读取/).waitFor()
  await rows(page, 'south.txt').waitFor()
  assert.equal(await rows(page, 'north.txt').count(), 0)
  assert.deepEqual(errors, [])
})
