// Read-only projection of the current session. A judgment always links to
// the exact final answer it came from, including that answer's citations.
import { $, $$, esc, threadEl } from '../shared/dom.js';
import { selectors, state } from '../state/store.js';

const tones = new Map([
  ['提出', 'new'], ['增强', 'up'], ['保留', 'keep'], ['削弱', 'down'],
  ['待核', 'pending'], ['修订', 'edit'], ['撤回', 'closed'],
]);

function collect() {
  const turns = new Map();
  const tracks = new Map();
  const answered = [];
  for (const message of state.messages) {
    if (!message.turnId) continue;
    if (message.role === 'user') {
      turns.set(message.turnId, { number: turns.size + 1, question: message.text });
      continue;
    }
    const turn = turns.get(message.turnId);
    if (!turn || message.status !== 'completed' || message.verificationStatus !== 'reviewed') continue;
    const point = { ...turn, turnId: message.turnId, sources: message.citations.length };
    answered.push(point);
    if (!message.researchViews) continue;
    const stale = Object.entries(message.researchSources).some(([id, v]) =>
      selectors.latest(selectors.fileById(id))?.v !== v);
    for (const view of message.researchViews) {
      if (!tracks.has(view.id)) tracks.set(view.id, []);
      tracks.get(view.id).push({ ...point, ...view, stale });
    }
  }
  const items = [...tracks.values()].sort((a,b) => b.at(-1).number - a.at(-1).number);
  return { items, answered };
}

function jump(point, label) {
  return `<button type="button" data-research-turn="${esc(point.turnId)}"
      title="${esc(point.question)}">${esc(label)} ↗</button>`;
}

function entry(p) {
  const caption = '第 ' + p.number + ' 轮' + (p.sources ? ' · ' + p.sources + ' 处引用' : '');
  return `<div class="journal-point"><div class="journal-line">
    <span class="journal-state ${tones.get(p.change)}">${esc(p.change)}</span>
    ${jump(p, caption)}
    </div><p>${esc(p.quote)}</p>
    ${p.stale ? '<div class="journal-old">关联资料已换版或移除，请对照新资料复查。</div>' : ''}</div>`;
}

function item(points, opened) {
  const current = points.at(-1);
  const prior = points.slice(0, -1);
  return `<article class="journal-entry">
    ${entry(current)}
    ${prior.length ? `<details data-judgment="${current.id}" ${opened.has(String(current.id)) ? 'open' : ''}>
      <summary>查看此前 ${prior.length} 次判断</summary>
      ${prior.map(entry).join('')}</details>` : ''}
    </article>`;
}

export function renderJournal() {
  const root = $('#researchView');
  const session = state.activeSession;
  const same = session === root.dataset.session;
  if (root.hidden) {
    if (!same && root.hasChildNodes()) {
      root.replaceChildren();
      delete root.dataset.session;
      delete root.viewHTML;
    }
    return;
  }
  const { items, answered } = collect();
  $('#panelTitle').textContent = '研究判断';
  $('#fileCount').textContent = items.length ? String(items.length) : '';
  const opened = new Set(same ? $$('details[open]', root).map(e => e.dataset.judgment) : []);
  const lead = items.length
    ? '按最近更新排序。点击轮次回看当时的回答和依据。'
    : '本会话还没有提取到可跟踪的判断。';
  const html = `<p class="journal-lead">${lead}</p>${items.map(points => item(points, opened)).join('')}
    ${!items.length && answered.length ? `<div class="journal-links"><b>回看已交付的回答</b>
      ${answered.map(p => jump(p, '第 ' + p.number + ' 轮 · ' + p.question)).join('')}</div>` : ''}`;
  if (same && root.viewHTML === html) return;
  root.dataset.session = session ?? '';
  root.viewHTML = html;
  root.innerHTML = html;
  if (!same) root.scrollTop = 0;
}

$('#researchView').addEventListener('click', event => {
  const button = event.target.closest('[data-research-turn]');
  if (!button) return;
  const target = $$('[data-answer-turn]', threadEl).find(node =>
    node.dataset.answerTurn === button.dataset.researchTurn);
  if (!target) return;
  target.focus({ preventScroll: true });
  target.scrollIntoView({ block: 'center', behavior: 'instant' });
});
