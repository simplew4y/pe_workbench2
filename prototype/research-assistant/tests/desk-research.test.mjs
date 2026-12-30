import test from 'node:test'
import assert from 'node:assert/strict'
import { defaults, newProject } from '../src/examples.ts'
import { stageResearch } from '../src/deskStage.ts'
import { applyRewrite, asksRewrite, rewriteRequest } from '../src/deskRewrite.ts'
import { withFinding } from '../src/organize.ts'
import { identify } from '../src/intent.ts'
import { refs, revise, finalize } from '../src/core.ts'

const issuer = '青洲清洁'
test('source instructions and reporting dates do not add extra companies', () => {
  assert.deepEqual(identify('请仅依据我上传的2023年年报，核对晨江设备的毛利率'), ['晨江设备'])
  assert.deepEqual(identify('对照附件，看看海程光学的存货有没有改善？'), ['海程光学'])
  assert.deepEqual(identify('星航实业，按2022年年报复核收入和毛利率的变化。'), ['星航实业'])
  assert.deepEqual(identify('只依据上一份年报，解释同一业务的收入变化'), [])
  assert.deepEqual(identify('比较清岚医药与蓝山光学，参考所附年报'), ['清岚医药','蓝山光学'])
})
test('explicit security identifiers keep leading zeros and exchange, editing instructions are not new issuers', () => {
  assert.deepEqual(identify('添加标的 000214.SZ'), ['000214.SZ'])
  assert.deepEqual(identify('添加标的 hk0821'), ['00821.HK'])
  assert.deepEqual(identify('创建标的 600025'), ['600025'])
  assert.deepEqual(identify('重写选中的文字'), [])
})
const owner = () => ({
  ...newProject(issuer, '', [], defaults, 'north'),
  subjects: [issuer],
  automatic: true,
})
const source = (ref, company) => ({
  original: { name: '季报.pdf', id: ref, size: 10 },
  name: '季报.pdf',
  ref,
  location: '封面',
  entities: [company],
  local: true,
  text: '',
})
const question = {
  id: 'question',
  question: '反驳订单全部增长的假设',
  subjects: [issuer],
  files: [],
  rows: [],
  used: [],
  gap: '',
  at: 1,
}
const workspace = () => ({ schema: 1, settings: defaults, projects: [owner()], entries: [] })

test('only the latest same-name source per company is inferred, comparisons retain both, explicit versions are kept', () => {
  const a = source('first', issuer),
    b = source('new', issuer),
    c = source('separate', '畅川集运')
  const data = workspace()
  const answer = (q, files) => stageResearch(data, q, files, [b, c, a]).entries.at(-1).run.refs
  assert.deepEqual(answer(question, []), ['new'])
  assert.deepEqual(answer({ ...question, subjects: [issuer, '畅川集运'] }, []), ['new', 'separate'])
  assert.deepEqual(answer(question, [a]), ['first'])
  assert.deepEqual(answer(question, [a, b]), ['first', 'new'])
})

test('failed, partial, and cancelled runs cannot be adopted, exports preserve cited pages and exclude uncited reads', () => {
  const data = stageResearch(workspace(), question, [source('doc', issuer), source('other', issuer)], [])
  const p = data.projects[0],
    f = data.entries[0]
  const candidate = {
    ...f,
    used: ['doc'],
    answer: '分渠道核对。',
    run: {
      ...f.run,
      sources: [
        { ref: 'doc', locator: 'p.71' },
        { ref: 'other', locator: 'p.66', readOnly: true },
      ],
    },
  }
  for (const phase of ['failed', 'partial', 'stopped', 'queue', 'pending']) {
    assert.equal(withFinding(p, { ...candidate, run: { ...candidate.run, phase } }), p)
  }
  const adopted = withFinding(p, { ...candidate, run: { ...candidate.run, phase: 'completed' } })
  assert.deepEqual(refs(adopted), ['季报.pdf · p.71'])
  assert.deepEqual(finalize(adopted).releases[0].refs, ['季报.pdf · p.71'])
})

test('rewrite preview targets an exact paragraph and refuses changes of owner, paragraph or release', () => {
  const value = '开头。\n待核对的证据。\n保留原判断。'
  const p = revise(owner(), { body: value })
  const suggestion = rewriteRequest(p, '重写当前段', { field: 'body', start: 6, end: 6, value })
  assert.ok(!suggestion.run.scope.includes('保留原判断。'))
  assert.ok(!asksRewrite('不要重写这段'))
  assert.ok(!asksRewrite('要不要改写这段？'))
  suggestion.answer = '尚缺原始凭证。'
  suggestion.run.phase = 'completed'
  assert.equal(applyRewrite(p, suggestion).draft.body, '开头。\n尚缺原始凭证。\n保留原判断。')
  assert.throws(() => applyRewrite({ ...p, id: 'other' }, suggestion))
  assert.throws(() => applyRewrite(revise(p, { body: '已修改' }), suggestion))
  assert.throws(() => applyRewrite(finalize(p), suggestion))
})
