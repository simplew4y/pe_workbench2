// Run after npm run build:desk and cargo build -p pe-server. All files, databases,
// browser profiles, and network requests stay inside this isolated test.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { access, mkdtemp, readFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { chromium } from 'playwright'

async function start(t, endpoint, asr) {
  const web = process.env.PE_TEST_WEB || resolve('dist/desk')
  await access(join(web, 'index.html'))
  const dir = await mkdtemp(join(tmpdir(), 'pe-desk-store-'))
  const bin = process.env.PE_TEST_SERVER || resolve('../../target/debug/pe-server')
  const child = spawn(
    bin,
    [
      '--port',
      '0',
      '--host',
      '127.0.0.1',
      '--data-dir',
      dir,
      '--web-dir',
      web,
      '--enable-web',
      '0',
      ...(endpoint ? ['--endpoint', endpoint] : []),
      ...(asr ? ['--asr-enabled', '1', '--asr-api-base', asr] : []),
    ],
    { env: { PATH: process.env.PATH, HOME: process.env.HOME }, stdio: ['ignore', 'pipe', 'inherit'] },
  )
  t.after(async () => {
    if (child.exitCode === null) {
      const closed = once(child, 'exit')
      child.kill('SIGINT')
      await closed
    }
    await rm(dir, { recursive: true, force: true })
  })
  const [message] = await once(child.stdout, 'data', { signal: AbortSignal.timeout(15000) })
  const base = message.toString().trim().split(' ').at(-1)
  assert.match(base, /^http:\/\/127\.0\.0\.1:\d+$/)
  const browser = await chromium.launch({ channel: process.env.BROWSER_CHANNEL || 'chrome' })
  t.after(() => browser.close())
  const errors = []
  async function desktop(project = 'default') {
    const context = await browser.newContext({
      viewport: { width: 1440, height: 900 },
      reducedMotion: 'reduce',
    })
    const page = await context.newPage()
    page.setDefaultTimeout(9500)
    page.on('pageerror', (e) => errors.push(e.message))
    await page.route('**/*', (route) => {
      const url = new URL(route.request().url())
      if (url.origin === base || ['blob:', 'data:'].includes(url.protocol)) return route.continue()
      errors.push('unexpected request: ' + url.origin)
      return route.abort()
    })
    const files = base + '/?project=' + project + '#files'
    const library = async () => {
      await page.goto(files)
      await page.getByRole('button', { name: '同步项目资料' }).waitFor()
    }
    await library()
    return { page, library }
  }
  return { base, desktop, errors }
}

const clicks = (page) => (name) => page.getByRole('button', { name, exact: true }).first().click()
const rows = (page, name) => page.locator('.source-row .list-row').filter({ hasText: name })
const save = (page) =>
  page.waitForResponse(
    (r) => r.request().method() === 'PUT' && new URL(r.url()).pathname === '/api/desk-store',
  )
async function upload(api, base, name, body) {
  const response = await api.post(base + '/api/upload', {
    headers: { 'Content-Type': 'application/octet-stream', 'X-File-Name': encodeURIComponent(name) },
    data: body,
  })
  assert.equal(response.ok(), true, await response.text())
}
async function uploadFromUI(page, name, body) {
  const clicked = clicks(page)
  await clicked('粘贴原文')
  await page.locator('.intake input[type=file]').setInputFiles({ name, mimeType: 'text/plain', buffer: body })
  const saved = save(page)
  await clicked('只存资料')
  assert.equal((await saved).ok(), true)
  await page.locator('.modal-attach').waitFor({ state: 'hidden' })
}
async function download(page) {
  const ready = page.waitForEvent('download')
  await clicks(page)('下载原件')
  return readFile(await (await ready).path())
}

export { start, clicks, rows, save, upload, uploadFromUI, download }
