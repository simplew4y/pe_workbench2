import { frameworkForTurn } from './snapshot.mjs';

export const DEEP_RESEARCH_SECTIONS = ['证据与口径', '模型推导', '证据缺口'];

export function resolveDeepResearchTarget(entry, timeline, { turnId, reviewId }) {
  const record = timeline.find(item => item.kind === 'delivery' && item.record.turnId === turnId)?.record;
  if (!record || !['completed', 'partial'].includes(record.status)) return null;
  const baseline = Object.hasOwn(record, 'analysisState')
    ? record
    : frameworkForTurn(entry.session, entry.ctx, turnId);
  const framework = baseline?.analysisState;
  const review = framework?.presentation?.review_items?.find(item => item.id === reviewId);
  if (!review) return null;
  return {
    turnId,
    frameworkId: framework.framework_id,
    revision: framework.revision,
    statePath: baseline.analysisStatePath,
    subject: framework.subject,
    verdict: framework.presentation.verdict,
    review,
  };
}

export function deepResearchGuidance(target, asOf, { synthesis = true } = {}) {
  return [
    '本轮启用深度研究。目标是更准确、具体、可复核地回答原问题。是否改变原判断取决于证据。聚焦对答案有实质影响的主张和细节。',
    target && '以下是本会话已交付的框架快照与复核项，仅作比较基线。框架中的判断和假设仍需核验。' + JSON.stringify(target),
    '先查项目事实、附件与模型公式链。有明确缺口时补查公开出处，检索参数仅使用公开标的、指标和期间，避免发送内部纪要、参数及项目内容。',
    '逐条把关键主张绑定到直接支持它的原文、页码、表格、链接或单元格。读到摘要就按摘要引用。指出来源具体支持哪一部分，区分事实、推断、待验证假设和反证。相关材料或同源转引不能增加证明力度。',
    `遵循用户明确指定的信息截止日，否则以 ${target?.subject?.data_cutoff || asOf} 为截止日。核对来源发布日期、主体和业务范围、合并或分部、期间、单位与币种，并区分实际、指引和预测。口径不清时写出具体歧义及对比较的影响，不自行补齐。`,
    '涉及模型时，用 workbook_trace 追到硬编码输入、公式和输出。交付能复算的短链：坐标和基准值、情景输入、固定条件、输出及差值。需比较全模型数值时用 model_whatif 在副本重算并引用回执。未成功重算时保留可验证的公式方向，影响标为未量化。构造的情景单独标明，禁止将其当作披露或预测。',
    '说明关键缺口具体卡住哪句判断。区分未检索、未找到、无法读取、来源未披露和来源明确反驳。只列本轮实际查过的材料、实际执行的工具及实际看到的结果。直接证据与关键输出闭合后即收束，只有出现新的相关缺口、冲突或失败才继续查；复用已经取得的同版本读数和重算回执。',
    synthesis
      ? '先直接回答原问题。随后用「证据与口径」「模型推导」「证据缺口」交付核对结果，每条给出必要实质内容。模型推导只覆盖本题涉及的模型或量化关系；无法复算时说明卡在哪。原判断可以维持、修订或待核。优先交付可回查的关键细节，省去重复数字和外围分析。'
      : '单次查询能解决的直接作答，写明所需口径和出处。',
    '交付审阅建议。不要写文件、发布框架、修改模型、提交审批或创建跟踪任务。',
  ].filter(Boolean).join('\n');
}

const writeTools = new Set([
  'write', 'edit', 'bash', 'framework_commit', 'review_research',
  'update_model', 'create_tracking', 'ledger_record', 'fact_bind', 'fact_correct', 'fact_calculate', 'fact_maintenance',
]);

export function blockDeepResearchWrite(name) {
  return writeTools.has(name) ? { block: true, reason: '深度研究本轮交付查证建议。' } : undefined;
}
