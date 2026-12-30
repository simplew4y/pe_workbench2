import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { chromium } from 'playwright'
import { newProject, defaults } from '../src/examples.ts'

export async function startMarket(t) {
  const temp = await mkdtemp(join(tmpdir(), 'market-desk-'))
  const child = spawn(
    process.env.PE_TEST_SERVER || resolve('../../target/debug/pe-server'),
    [
      '--port',
      '0',
      '--web_dir',
      resolve(process.env.PE_TEST_WEB || 'dist/desk'),
      '--data_dir',
      temp,
      '--enable_web',
      '0',
    ],
    { env: { PATH: process.env.PATH }, stdio: ['ignore', 'pipe', 'inherit'] },
  )
  let browser
  t.after(async () => {
    await browser?.close()
    if (child.exitCode === null && child.signalCode === null) {
      child.kill('SIGINT')
      await once(child, 'exit')
    }
    await rm(temp, { recursive: true, force: true })
  })
  const [header] = await Promise.race([
    once(child.stdout, 'data'),
    once(child, 'exit').then(() => {
      throw Error('工作台未能启动')
    }),
  ])
  const origin = header.toString().match(/http:\/\/127\.0\.0\.1:\d+/)?.[0]
  assert.ok(origin)
  const name = '测试制造'
  const state = {
    schema: 1,
    settings: defaults,
    projects: [newProject(name, '校验收盘行情', [], defaults, 'market-test')],
    entries: [],
  }
  const seed = await fetch(origin + '/api/desk-store', {
    method: 'PUT',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ state, revision: 0 }),
  })
  assert.equal(seed.status, 200)
  browser = await chromium.launch({ channel: process.env.BROWSER_CHANNEL || 'chrome' })
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, reducedMotion: 'reduce' })
  page.setDefaultTimeout(5500)
  const errors = []
  page.on('pageerror', (e) => errors.push(e.message))
  const click = (name) => page.getByRole('button', { name, exact: true }).first().click()
  async function importCsv(rows) {
    const details = page.locator('details.dm-source').first()
    if (!(await details.evaluate((x) => x.open))) await details.locator('summary').first().click()
    await details.locator('.dm-upload input').setInputFiles({
      name: 'prices.csv',
      mimeType: 'text/csv',
      buffer: Buffer.from('日期,收盘价\n' + rows),
    })
    const result = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/desk-market/import')
    await click('确认导入')
    const response = await result
    assert.equal(response.status(), 200)
    await details.getByRole('button', { name: '确认导入' }).waitFor({ state: 'hidden' })
    return response.json()
  }
  await page.goto(origin + '/#dashboard')
  await page.locator('.watch-name').first().click()
  await page.getByLabel('证券代码', { exact: true }).fill('561168.SH')
  await importCsv('2024-01-02,10\n2024-01-03,12')
  await page.getByLabel('逐日查看收盘价').waitFor()
  assert.match(await page.locator('.stock-price').innerText(), /12.00/)
  return { page, origin, errors, name, click, importCsv }
}
