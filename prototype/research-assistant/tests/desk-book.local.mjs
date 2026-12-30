// Run after cargo build -p pe-server. A new temporary project, Rust service and browser profile per test.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { build } from 'esbuild'
import { chromium } from 'playwright'
import Excel from 'exceljs'
import { createHash } from 'node:crypto'
import { newProject, defaults } from '../src/examples.ts'

async function inputBook() {
  const book = new Excel.Workbook()
  const business = book.addWorksheet('业务计划')
  business.addRow(['指标', '2025A', '2026E', '2027E'])
  business.addRow(['毛利率', 0.33, 0.41, 0.44])
  for (const col of ['B', 'C', 'D']) business.getCell(col + '2').numFmt = '0%'
  const summary = book.addWorksheet('估值')
  summary.addRow(['目标价', { formula: "'业务计划'!C2*10+'业务计划'!D2*10", result: 8.5 }])
  return Buffer.from(await book.xlsx.writeBuffer())
}

test('project Excel, cross-sheet target, selective approval, reopened XLSX and byte-exact rollback', async (t) => {
  const dir = await mkdtemp(join(tmpdir(), 'pe-book-'))
  t.after(() => rm(dir, { recursive: true, force: true }))
  const full = process.env.PE_TEST_WEB
  if (!full) {
    const app = await build({
      stdin: {
        loader: 'tsx',
        resolveDir: process.cwd(),
        contents: `
      import React,{useState} from 'react'
      import {createRoot} from 'react-dom/client'
      import {Workbook} from './src/season/book/Workbook'
      import {ModelReview} from './src/season/review/ModelReview'
      import {latest} from './src/season/review/history'
      function Page() {
        const [file, choose] = useState()
        const [model, select] = useState()
        const [pending, submit] = useState()
        const [confirmed, save] = useState()
        return <>
          <div hidden={!!pending}>
            <Workbook file={file} onFile={choose} onReview={submit} confirmed={confirmed}
              onModel={m=>{select(m);save({id:m.id,...latest(m)})}} />
            <button onClick={()=>submit(model)}>历史版本</button>
          </div>
          {pending && <ModelReview model={pending}
            onInputs={(inputs,version)=>save({id:model.id,inputs,version})} onDone={()=>submit(undefined)} />}
        </>
      }
      createRoot(document.getElementById('app')).render(<Page/>)
      `,
      },
      jsx: 'automatic',
      bundle: true,
      outdir: dir,
      define: { 'process.env.NODE_ENV': '"production"', 'import.meta.env': '{"MODE":"desk"}' },
    })
    assert.equal(app.errors.length, 0)
    await writeFile(
      join(dir, 'index.html'),
      '<meta charset="utf-8"><link rel="stylesheet" href="stdin.css"><main id="app"></main><script src="stdin.js"></script>',
    )
  }
  const child = spawn(
    process.env.PE_TEST_SERVER || resolve('../../target/debug/pe-server'),
    [
      '--port',
      '0',
      '--host',
      '127.0.0.1',
      '--data-dir',
      join(dir, 'project'),
      '--web-dir',
      full || dir,
      '--enable-web',
      '0',
    ],
    { env: { PATH: process.env.PATH, HOME: process.env.HOME }, stdio: ['ignore', 'pipe', 'inherit'] },
  )
  t.after(async () => {
    if (child.exitCode === null) {
      child.kill('SIGINT')
      await once(child, 'exit')
    }
  })
  const [message] = await once(child.stdout, 'data')
  const url = message.toString().trim().split(' ').at(-1)
  const browser = await chromium.launch({ channel: process.env.BROWSER_CHANNEL || 'chrome' })
  t.after(() => browser.close())
  const page = await browser.newPage()
  page.setDefaultTimeout(5000)
  const errors = []
  page.on('pageerror', (e) => errors.push(e.message))
  page.on('response', async (r) => {
    if (r.status() >= 400 && r.url().includes('/api/'))
      console.error(r.url(), r.status(), await r.text().catch(() => ''))
  })
  const original = await inputBook()
  const uploaded = await page.request.post(url + '/api/upload', {
    headers: { 'X-File-Name': 'study.xlsx', 'Content-Type': 'application/octet-stream' },
    data: original,
  })
  assert.equal(uploaded.ok(), true, await uploaded.text())
  if (full) {
    const doc = {
      name: 'study.xlsx',
      filename: 'study.xlsx',
      local: true,
      type: 'local',
      text: '来自本机',
      ref: 'test-1',
      entities: ['新兴材料'],
      original: {
        id: createHash('sha256').update(original).digest('hex'),
        name: 'study.xlsx',
        size: original.length,
      },
    }
    const owner = newProject('新兴材料', '', [doc], defaults, 'case-main')
    const other = newProject('另一家材料', '', [], defaults, 'other')
    const init = await page.request.put(url + '/api/desk-store', {
      data: {
        revision: 0,
        state: { schema: 1, settings: defaults, projects: [owner, other], entries: [] },
      },
    })
    assert.equal(init.ok(), true, await init.text())
  }
  await page.goto(url + '/#files/excel')
  const choose = page.getByLabel('切换项目工作簿')
  const button = (name) => page.getByRole('button', { name, exact: true })
  const cell = (key) => page.locator('[data-cell="业务计划!' + key + '"]')
  try {
    await choose.selectOption({ label: 'study.xlsx · 资料库原件 v1' })
    await cell('B2').click()
    await cell('D2').click({ modifiers: ['Shift'] })
    await page.getByLabel('修改选区').fill('50%')
    await button('预览修改').click()
    assert.equal(await cell('B2').innerText(), '33%')
    await page.getByText('查看跨表联动与敏感性试算').click()
    await button('计算九种情景').click()
    const matrix = page.getByRole('table', { name: '工作簿敏感性试算' })
    const outcomes = matrix.getByRole('button')
    assert.equal(await outcomes.count(), 9)
    assert.equal(await outcomes.first().innerText(), '9.8')
    assert.equal(await outcomes.last().innerText(), '10.2')
    await outcomes.last().click()
    assert.equal(await cell('C2').innerText(), '50%')
    await button('提交复核').click()
    await page.getByRole('checkbox').last().uncheck()
    await button('确认替换 1 项').click()
    await button('v1.1').waitFor()
    await button('返回模型').click()
    const download = page.waitForEvent('download')
    await button('下载工作副本').click()
    const book = new Excel.Workbook()
    await book.xlsx.load(await readFile(await (await download).path()))
    assert.equal(book.getWorksheet('业务计划').getCell('C2').value, 0.5)
    assert.equal(book.getWorksheet('业务计划').getCell('D2').value, 0.44)
    assert.equal(book.getWorksheet('估值').getCell('B1').result, 9.4)
    await page.reload()
    await choose.selectOption({ label: 'study.xlsx · 工作副本 v1.1' })
    await cell('C2').waitFor()
    assert.equal(await cell('C2').innerText(), '50%')
    await button(full ? '审批与版本' : '历史版本').click()
    await button('v1.0').click()
    await button('回滚至 v1.0').click()
    await button('确认回滚').click()
    await button('v1.2').waitFor()
    const restored = page.waitForEvent('download')
    await page.getByText('下载 v1.2').click()
    assert.deepEqual(await readFile(await (await restored).path()), original)
    if (full) {
      await button('返回模型').click()
      await page.getByText('核对单家公司公告', { exact: true }).click()
      await page.getByPlaceholder('输入或选择公司').fill('新兴材料')
      await page.getByPlaceholder('2026Q3').fill('2026')
      await page.getByLabel('粘贴原文').fill('本期毛利率 39%，营业收入 26 亿元。')
      await button('导入并核对').click()
      await page.getByLabel('绑定 Excel 底稿').waitFor({ state: 'attached' })
      await page.reload()
      await page.getByText('核对单家公司公告', { exact: true }).click()
      await page.getByLabel('切换已核对公告').selectOption({ index: 1 })
      await page.goto(url + '/#dashboard')
      const ask = page.locator('.work-side .composer textarea')
      await ask.fill('按新公告更新另一家材料的估值模型')
      await ask.press('Enter')
      await page.getByText('请补充这家公司的公告或财报，填写报告期后导入核对。').waitFor()
      assert.equal(await button('绑定最新公告并预览').count(), 0)
      assert.equal(await page.getByLabel('切换已核对公告').count(), 0)
      assert.equal(await choose.count(), 0)
      assert.equal(await page.getByText('打开四表 Excel 示例').count(), 0)
      await page.goto(url + '/#dashboard')
      await ask.fill('按新公告更新新兴材料的估值模型')
      await ask.press('Enter')
      await button('绑定最新公告并预览').click()
      await page.locator('.bk-changes').getByText('39%', { exact: true }).waitFor()
      await button('提交复核').click()
      await button('确认替换 1 项').click()
      await button('v1.1').waitFor()
      await button('返回模型').click()
      assert.equal(await cell('C2').innerText(), '39%')
    }
    assert.deepEqual(errors, [])
  } catch (e) {
    console.error(errors, (await page.locator('body').innerText()).slice(0, 2000))
    throw e
  }
})
