import assert from 'node:assert/strict';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { normalizeRunInput } from '../lib/agent-protocol/ag-ui-endpoint.mjs';
import { parseDeepResearch } from '../lib/deep-research.mjs';
import { sofficeInfo } from '../lib/calc-engine.mjs';
import { createModelWhatifTool } from '../lib/model-whatif-tool.mjs';
import { blockDeepResearchWrite, resolveDeepResearchTarget } from '../server/agent/deep-research.mjs';
import { runWithPostAnswer } from '../server/agent/post-answer.mjs';
import { frameworkForTurn } from '../server/agent/snapshot.mjs';
import { saveTurnDelivery, startTurn, turnTimeline } from '../server/agent/turn-delivery.mjs';
import { renderFrameworkPresentation } from '../ui/chat/presentation.js';

const researchTarget = { turnId: 'baseline', reviewId: 'A01_long_term_gross_margin' };
const research = { researchMode: 'deep', researchTarget };
const framework = {
  framework_id: 'aurora-pilot',
  revision: 1,
  subject: { company: 'Aurora Matrix', model_file: 'compiled/V1_margin_supported/workbook.xlsx', data_cutoff: '2025-03-31' },
  presentation: {
    verdict: { id: 'verdict', text: '长期毛利率假设待验证。' },
    review_items: [{ id: researchTarget.reviewId, question: '长期毛利率假设是否有依据？', reason: '待核合同支持', impact: '影响 DCF' }],
  },
};

function entryWithBaseline(root) {
  const entry = { id: 'case-session', ctx: { root }, session: { messages: [] } };
  startTurn(entry, { turnId: 'baseline', question: '建立投资框架', startedAt: '2025-03-31' });
  entry.session.messages.push({ role: 'user', content: '建立投资框架' });
  saveTurnDelivery(entry, { turnId: 'baseline', status: 'completed', text: '框架基线', analysisState: framework });
  return entry;
}

test('both protocol inputs use the same mode and target contract', () => {
  assert.deepEqual(parseDeepResearch(research), research);
  assert.deepEqual(parseDeepResearch({}), {});
  assert.ok(parseDeepResearch({ researchTarget }).error);
  assert.ok(parseDeepResearch({ researchMode: 'deep', researchTarget: { ...researchTarget, reviewId: [] } }).error);
  const run = normalizeRunInput({ forwardedProps: { ...research, thinkingMode: 'normal', prompt: '查证这条' } }, { id: 'case' });
  assert.equal(run.ok, true);
  assert.equal(run.thinkingMode, 'normal');
  assert.equal(run.researchMode, 'deep');
  assert.deepEqual(run.researchTarget, researchTarget);
  assert.equal(blockDeepResearchWrite('model_whatif'), undefined);
  assert.equal(blockDeepResearchWrite('framework_commit').block, true);
});

test('framework target stays bound to the delivered revision and review item', async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'pe-deep-target-'));
  try {
    const entry = entryWithBaseline(root);
    assert.match(renderFrameworkPresentation(framework, { turnId: 'baseline' }),
      /data-research-turn="baseline" data-research-review="A01_long_term_gross_margin">查证这条/);
    assert.equal(resolveDeepResearchTarget(entry, turnTimeline(entry.session), researchTarget).revision, 1);
    entry.session.prompt = () => assert.fail('A missing target must never start a model round');
    const result = await runWithPostAnswer(entry, '查证这条', {
      ...research, researchTarget: { ...researchTarget, turnId: 'another-session' },
    });
    assert.equal(result.status, 'failed');
    assert.match(result.reason, /复核问题已不可用/);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('the composer mode adds research guidance only to its own turn', async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'pe-deep-composer-'));
  try {
    const hints = [];
    const entry = {
      id: 'composer-test', ctx: { root },
      session: {
        messages: [],
        async sendCustomMessage(message) { hints.push(message.content); },
        async prompt(text) {
          this.messages.push({ role: 'user', content: text });
          this.messages.push({ role: 'assistant', stopReason: 'stop', content: [{ type: 'text', text: '已收到。' }] });
        },
      },
    };
    await runWithPostAnswer(entry, '请确认收到。', { researchMode: 'deep' });
    await runWithPostAnswer(entry, '再确认一次。');
    assert.match(hints[0], /本轮启用深度研究/);
    assert.doesNotMatch(hints.at(-1), /本轮启用深度研究/);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('a published framework receipt supplies the exact version used by its card', () => {
  const entry = { ctx: { root: '/fixture' }, session: { messages: [] } };
  startTurn(entry, { turnId: 'baseline' });
  entry.session.messages.push(
    { role: 'assistant', content: [{ type: 'toolCall', id: 'commit', name: 'framework_commit', arguments: { framework_id: framework.framework_id } }] },
    { role: 'toolResult', toolCallId: 'commit', isError: false, details: {
      framework: { framework_id: framework.framework_id, revision: 1, state: framework },
      exports: [{ framework_id: framework.framework_id, revision: 1, status: 'published', path: 'exports/fact-memory/aurora-pilot/r1' }],
    } },
  );
  const result = frameworkForTurn(entry.session, entry.ctx, 'baseline');
  assert.equal(result.analysisState.revision, 1);
  assert.equal(result.analysisStatePath, 'exports/fact-memory/aurora-pilot/r1/analysis-state.json');
});

test('deep research delivers a verified scenario when the answer model fails after tool execution', async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'pe-deep-interrupted-'));
  try {
    const entry = entryWithBaseline(root);
    const sha256 = 'a'.repeat(64);
    const path = 'uploads/model.xlsx';
    const source = { materialId: 'model', version: 1, storedFilename: 'model.xlsx', sha256 };
    const citations = [
      { ...source, id: 'input', locator: 'Assumptions!B2', value: .6, metric: 'Gross margin' },
      { ...source, id: 'output', locator: 'DCF!D25', value: 176.61, metric: 'DCF target price' },
    ];
    const inputs = [{ cell: 'Assumptions!B2', value: .595 }];
    const target = 'DCF!D25';
    let listener;
    entry.session.subscribe = handler => { listener = handler; return () => {}; };
    entry.session.sendCustomMessage = async () => {};
    const runTool = (toolCallId, toolName, args, details) => {
      listener({ type: 'tool_execution_start', toolCallId, toolName, args });
      listener({ type: 'tool_execution_end', toolCallId, toolName, isError: false, result: { details } });
    };
    entry.session.prompt = async () => {
      runTool('read', 'workbook_trace', { path }, { citations });
      runTool('scenario', 'model_whatif', { path, inputs, targets: [target] }, {
        sourceSha256: sha256, path, inputs, cached: { [target]: 176.61 }, baselineChanged: [], recalculated: true,
        results: [{ cell: target, before: 176.61, after: 172.76 }],
      });
      throw new Error('upstream connection interrupted');
    };
    const delivery = await runWithPostAnswer(entry, '查证长期毛利率对估值的影响', research);
    assert.equal(delivery.status, 'partial');
    assert.match(delivery.text, /证据解读和投资判断仍待核对/);
    assert.match(delivery.text, /DCF!D25 176\.61 → 172\.76/);
    assert.deepEqual(delivery.scenarioToolCallIds, ['scenario']);
    assert.deepEqual(delivery.citations.map(c => c.id), ['output', 'input']);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

const pilotDir = process.env.PE_DEEP_RESEARCH_PILOT;
test('Aurora pilot replays the review round with original evidence and real Excel recalculation',
  { skip: !pilotDir && 'Set PE_DEEP_RESEARCH_PILOT to the FinTableBench Pilot directory' }, async () => {
    const pilot = path.resolve(pilotDir);
    const root = await mkdtemp(path.join(os.tmpdir(), 'pe-deep-case-'));
    try {
      const evidencePath = 'compiled/V1_margin_supported/evidence/E012_variant_margin_contract.md';
      const evidence = await readFile(path.join(pilot, evidencePath), 'utf8');
      const workbook = await readFile(path.join(pilot, framework.subject.model_file));
      assert.match(evidence, /59\.5%–61\.0%/);
      const tool = createModelWhatifTool({ workspace: pilot, calcInfo: await sofficeInfo() });
      const scenarioArgs = {
        path: framework.subject.model_file,
        inputs: [{ cell: 'Assumptions!H10', value: .595 }, { cell: 'Assumptions!I10', value: .595 }],
        targets: ['Summary!D5', 'Summary!D6'],
      };
      const scenario = await tool.execute('scenario', scenarioArgs);
      assert.equal(scenario.details.recalculated, true, scenario.content[0].text);
      assert.deepEqual(await readFile(path.join(pilot, framework.subject.model_file)), workbook);
      const base = JSON.parse(await readFile(path.join(pilot, 'compiled/V0_base/oracle.json'), 'utf8'));
      const supported = JSON.parse(await readFile(path.join(pilot, 'compiled/V1_margin_supported/oracle.json'), 'utf8'));
      assert.deepEqual(supported.outputs, base.outputs);
      assert.equal(supported.expected_decision.status, 'accept');
      const dcf = scenario.details.results[0];
      assert.ok(Math.abs(dcf.before - base.outputs.dcf_target_price) < .01);
      assert.ok(dcf.after < dcf.before);

      const entry = entryWithBaseline(root);
      const hints = [];
      const expected = [
        '### 证据与口径',
        '截止日前的长期供货合同摘要 E012 记载最低采购量、先进封装成本转嫁和高配置产品占比下限。区间仍取决于客户履约和良率改善。',
        '### 模型推导',
        `保留现有毛利率输入，基准估值保持原值。把远期毛利率降至合同区间下沿，临时副本重算的 DCF 由 ${dcf.before.toFixed(2)} 降至 ${dcf.after.toFixed(2)}。`,
        '### 证据缺口',
        '合同摘要缺少采购量和良率目标；从待验证调整为有条件接受，继续跟踪客户履约和良率。',
      ].join('\n\n');
      const reply = text => entry.session.messages.push({ role: 'assistant', stopReason: 'stop', content: [{ type: 'text', text }] });
      entry.session.prompt = async () => reply('需要读取合同和模型。');
      entry.session.sendCustomMessage = async (message, options) => {
        hints.push(message.content);
        if (!options.triggerTurn) return;
        entry.session.messages.push(
          { role: 'assistant', content: [
            { type: 'toolCall', id: 'contract', name: 'read', arguments: { path: evidencePath } },
            { type: 'toolCall', id: 'scenario', name: 'model_whatif', arguments: scenarioArgs },
          ] },
          { role: 'toolResult', toolCallId: 'contract', toolName: 'read', isError: false, content: [{ type: 'text', text: evidence }] },
          { role: 'toolResult', toolCallId: 'scenario', toolName: 'model_whatif', isError: false, ...scenario },
        );
        reply(expected);
      };
      const delivery = await runWithPostAnswer(entry, '查证这条：长期毛利率假设是否有依据？', research);
      assert.match(hints[0], /"revision":1/);
      assert.match(hints[1], /尚未执行必要的证据核验/);
      assert.equal(delivery.status, 'completed', JSON.stringify(delivery));
      assert.match(delivery.text, /最低采购量[\s\S]*临时副本重算[\s\S]*有条件接受/);
      console.log(delivery.text);
      console.log('Actual LibreOffice scenario:', JSON.stringify(scenario.details.results));
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
