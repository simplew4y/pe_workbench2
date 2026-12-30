import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'vite'

async function desk(t) {
  const previous = { fetch: globalThis.fetch, location: globalThis.location }
  globalThis.location = new URL('http://127.0.0.1:4210/?project=示例甲')
  const vite = await createServer({
    configFile: false,
    mode: 'desk',
    server: { middlewareMode: true, hmr: false, watch: null },
    optimizeDeps: { noDiscovery: true },
  })
  t.after(async () => {
    Object.assign(globalThis, previous)
    await vite.close()
  })
  return {
    ...(await vite.ssrLoadModule('/src/deskStore.ts')),
    ...(await vite.ssrLoadModule('/src/viewer/originals.ts')),
  }
}

const state = (n) => ({ schema: 1, projects: [{ notes: ['私密备注'], editedAt: n }], settings: {} })

test('coalesces rapid changes and stops on cross-window conflicts, without switching to demo data', async (t) => {
  const ui = await desk(t)
  assert.equal(ui.workspaceKey('pool'), 'desk.' + encodeURIComponent('示例甲') + '.pool')
  const calls = []
  globalThis.fetch = async (path, init) => {
    const url = new URL(path, location.origin)
    assert.equal(url.searchParams.get('project'), '示例甲')
    assert.equal(url.pathname, '/api/desk-store')
    if (init.method !== 'PUT') return Response.json({ revision: 0, state: null })
    calls.push(JSON.parse(init.body))
    return calls.length === 1
      ? Response.json({ revision: 1 })
      : Response.json({ error: 'conflict' }, { status: 409 })
  }
  assert.equal(await ui.loadDesk(), null)
  await Promise.all([ui.saveDesk(state(1)), ui.saveDesk(state(2))])
  assert.deepEqual(calls, [{ state: state(2), revision: 0 }])
  await assert.rejects(ui.saveDesk(state(3)), /其他窗口/)
  await assert.rejects(ui.saveDesk(state(4)), /其他窗口/)
  assert.equal(calls.length, 2)
  assert.equal(calls[1].revision, 1)
  globalThis.fetch = async () => {
    throw Error('断连')
  }
  await assert.rejects(ui.loadDesk(), /断连/)
})

test('originals use exact versions, verify bytes, and never attach a missing file or personal notes', async (t) => {
  const ui = await desk(t)
  const first = new File(['旧资料'], '文件.txt')
  const doc = await ui.prepareUpload(first)
  const id = doc.original.id
  const row = { materialId: '文件.txt', version: 1, size: first.size, current: false, id }
  const uploads = []
  let response = first
  globalThis.fetch = async (path, init) => {
    const url = new URL(path, location.origin)
    assert.equal(url.searchParams.get('project'), '示例甲')
    if (url.pathname === '/api/desk-store/originals') return Response.json([row])
    if (url.pathname === '/api/upload') {
      const file = init.body
      assert.equal(init.headers['X-Desk-Original'], await ui.fileDigest(file))
      uploads.push(await file.text())
      return Response.json({
        versions: [{ sha256: init.headers['X-Desk-Original'] }],
        size: file.size,
        relPath: 'uploads/copy-' + uploads.length + '.txt',
      })
    }
    assert.equal(decodeURIComponent(url.pathname), '/api/materials/文件.txt/versions/1/file')
    return new Response(response)
  }
  assert.equal((await ui.projectMaterials())[0].original.id, id)
  assert.equal(await (await ui.readOriginal(doc)).text(), '旧资料')
  const pasted = { local: true, location: '粘贴的原文', ref: 'text', text: '用户粘贴' }
  const sources = await ui.attachmentSources([doc, pasted])
  assert.deepEqual(sources, [
    { path: 'uploads/copy-1.txt', ref: doc.ref, sha256: id },
    { path: 'uploads/copy-2.txt', ref: 'text', sha256: await ui.fileDigest(new Blob([pasted.text])) },
  ])
  assert.deepEqual(uploads, ['旧资料', '用户粘贴'])
  await assert.rejects(ui.attachmentPaths([{ ...doc, original: { ...doc.original, id: 'other' } }]), /找不到/)
  await assert.rejects(ui.attachmentPaths([{ ...pasted, location: '个人备注' }]), /找不到/)
  response = new File(['新资料'], first.name)
  await assert.rejects(ui.readOriginal(doc), /校验失败/)
})

test('subtitle citations keep the source ref but pin the actual transformed text bytes', async (t) => {
  const ui = await desk(t)
  const file = new File(['WEBVTT\n\n00:00.000 --> 00:01.500\n原文'], '会议.vtt')
  const doc = await ui.prepareUpload(file)
  const id = doc.original.id
  let textDigest
  globalThis.fetch = async (path, init) => {
    const url = new URL(path, location.origin)
    if (url.pathname === '/api/desk-store/originals')
      return Response.json([{ materialId: file.name, current: true, size: file.size, version: 1, id }])
    if (url.pathname === '/api/upload') {
      textDigest = await ui.fileDigest(init.body)
      assert.match(await init.body.text(), /^字幕文本 · 会议.vtt\nWEBVTT/)
      return Response.json({
        versions: [{ sha256: textDigest }],
        size: init.body.size,
        relPath: 'uploads/excerpt.txt',
      })
    }
    return new Response(file)
  }
  const [source] = await ui.attachmentSources([doc])
  assert.notEqual(textDigest, id)
  assert.deepEqual(source, { path: 'uploads/excerpt.txt', ref: doc.ref, sha256: textDigest })
})

test('questions about recordings never start transcription or use a different version', async (t) => {
  const ui = await desk(t)
  const file = new File(['video bytes'], '调研纪要.webm')
  const doc = await ui.prepareUpload(file)
  const row = { materialId: file.name, version: 2, current: false, size: file.size, id: doc.original.id }
  let result = { ...row, status: 'idle', content: '' }
  globalThis.fetch = async (path, init) => {
    assert.equal(init?.method ?? 'GET', 'GET')
    const url = new URL(path, location.origin)
    assert.equal(url.searchParams.get('project'), '示例甲')
    if (url.pathname === '/api/desk-store/originals') return Response.json([row])
    assert.equal(decodeURIComponent(url.pathname), '/api/materials/调研纪要.webm/versions/2/asr')
    return Response.json(result)
  }
  for (const status of ['queued', 'idle', 'running', 'failed', 'ready']) {
    result.status = status
    await assert.rejects(ui.attachmentSources([doc]), /还没有可用的转写稿/)
  }
  result = { ...result, status: 'ready', content: '其他内容', version: 3 }
  await assert.rejects(ui.attachmentSources([doc]), /转写版本与原件不符/)
})
