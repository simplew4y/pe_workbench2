import {mentionedPdfCalculations,deliverPdfCalculationLinks} from './pdf-calculation-links.js';
/** Chat transcript, live run, composer and attachments/upload. */

import {
  $, $$, esc, icon, threadEl, attachmentsEl, inputEl, sendBtn, fileInput,
  HERO_URL, kindOf, extOf, AUDIO_PREVIEW, nextId, nowHM,
} from "../shared/dom.js";
import { state, selectors } from "../state/store.js";
import { api, uploadFile, withProject } from "../api/client.js";
import { toast } from "../shared/toast.js";
import { approvalsShelfHTML } from "../approvals/approvals.js";
import { renderToolPresentation } from "../tool-renderers/registry.js";
import { sanitizeMarkdown } from "../previews/previews.js";
import { chatMarkdown, displayedQuote } from "./math-text.js";
import { renderFrameworkPresentation } from "./presentation.js";
import { visibleAnswerText, linkDeclaredPages } from "./answer-presentation.js";
import { linkCitations } from "./cell-citations.js";
import { runtime } from "../runtime.js";
import { getThreadScroll } from "./thread-scroll.js";
import { hasReviewNotice, isLocallyRechecked, isRevisionChecked } from "./turn-delivery.js";

const fileById = (id) => selectors.fileById(id);
const latest = (file) => selectors.latest(file);
const refreshFileCards = () => runtime.refreshFileCards?.();
const upsertMaterial = (material) => runtime.upsertMaterial?.(material);
const syncStop = () => runtime.syncStop?.();
const createSession = () => runtime.createSession?.();
const renderPanel = () => runtime.renderPanel?.();
const renderTraceHitl = () => runtime.renderTraceHitl?.();


function fileInline(id) {
  const f = fileById(id);
  if (!f) return '';
  const k = kindOf(f.name);
  return `<button class="file-inline" data-file="${f.id}" aria-label="查看 ${esc(f.name)}">
      ${icon(k.icon, 14)}<span>${esc(f.name)}</span><span class="ver ver-inline">v${latest(f).v}</span></button>`;
}

function mdInline(text) {
  return text
    .replace(/`([^`]+)`/g, '<code>$1</code>')
    .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>')
    .replace(/\[([^\]]+)\]\(((?:https?:\/\/|\/api\/materials\/)[^)\s]+)\)/g, '<a href="$2" target="_blank" rel="noreferrer">$1</a>');
}

function mdToHtml(md = '') {
  const lines = esc(md).split('\n');
  let html = '';
  let inCode = false;
  let code = [];
  let buffer = [];
  let list = null;
  const flushP = () => { if (buffer.length) { html += `<p>${buffer.join('<br>')}</p>`; buffer = []; } };
  const closeList = () => { if (list) { html += `</${list}>`; list = null; } };

  for (const line of lines) {
    if (line.trim().startsWith('```')) {
      flushP(); closeList();
      if (inCode) {
        html += `<pre class="code-block"><code>${code.join('\n')}</code></pre>`;
        code = []; inCode = false;
      } else inCode = true;
      continue;
    }
    if (inCode) { code.push(line); continue; }
    const heading = line.match(/^(#{1,3})\s+(.*)$/);
    if (heading) {
      flushP(); closeList();
      html += `<p class="md-h md-h${heading[1].length}">${mdInline(heading[2])}</p>`;
      continue;
    }
    const bullet = line.match(/^\s*[-*]\s+(.*)$/);
    if (bullet) {
      flushP();
      if (list !== 'ul') { closeList(); list = 'ul'; html += '<ul class="md-list">'; }
      html += `<li>${mdInline(bullet[1])}</li>`;
      continue;
    }
    const ordered = line.match(/^\s*\d+[.)]\s+(.*)$/);
    if (ordered) {
      flushP();
      if (list !== 'ol') { closeList(); list = 'ol'; html += '<ol class="md-list">'; }
      html += `<li>${mdInline(ordered[1])}</li>`;
      continue;
    }
    if (!line.trim()) { flushP(); closeList(); continue; }
    closeList();
    buffer.push(mdInline(line));
  }
  flushP(); closeList();
  if (inCode) html += `<pre class="code-block"><code>${code.join('\n')}</code></pre>`;
  return html;
}

const TOOL_LABELS = {
  scenario_calc: '情景测算', calc: '复算数值', fact_query: '定位原始数据', unit_convert: '换算单位',
  model_whatif: '模型假设测算', materials: '查看附件', history_search: '检索对话',
  read: '读取文件',
  write: '写入文件',
  edit: '修改文件',
  grep: '检索资料',
  pdf_read: '读取 PDF',
  text_read: '读取文本',
  deepseek_fetch: '读取网页',
  deepseek_search: '搜索网络',
  filing_search: '查询公告目录',
  report_save: '暂存报告',
  find: '查找文件',
  ls: '查看目录',
  workbook_query: '查询模型',
  workbook_trace: '追踪公式',
  validate_state: '校验状态',
  westock_query: '查询行情',
  anysearch_search: '搜索网络',
  web_fetch: '读取网页',
  bash: '执行命令',
};

const RUNNING_LABELS = {
  scenario_calc:'正在本地复算', pdf_read:'正在查阅原页', calc:'正在复算数值',
  read: '正在读取文件',
  write: '正在撰写报告',
  edit: '正在修改报告',
  grep: '正在检索资料',
  find: '正在查找文件',
  ls: '正在查看目录',
  workbook_query: '正在读取模型',
  workbook_trace: '正在追踪公式链',
  validate_state: '正在校验状态',
  westock_query: '正在查询行情',
  anysearch_search: '正在搜索网络',
  filing_search: '正在查询公告目录',
  web_fetch: '正在读取网页',
  bash: '正在执行命令',
};

function toolLabel(name) {
  return TOOL_LABELS[name] || name;
}

function toolRunningLabel(name) {
  return RUNNING_LABELS[name] || '正在调用工具';
}

function liveStatusText() {
  if (state.live.retrying) return `模型连接中断，正在第 ${state.live.retrying} 次自动重试…`;
  if (state.live.verifying) return '正在核对数据与出处…';
  const tools = state.live.tools || [];
  const running = tools.findLast(tool => tool.status === 'running');
  if (running) return toolRunningLabel(running.name);
  return tools.length ? '正在整理分析结果…' : '正在分析…';
}

// CommonMark rejects a punctuation edge next to unspaced CJK prose. Resolve
// that pair before Marked can mistake the words between two spans for bold.
// Leave escapes, code, links, raw HTML and nested delimiters to Marked.
const cjk = /^[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/u;
function chatStrong(src, _masked, prev) {
  if (!src.startsWith('**') || prev === '*' || this.lexer.state.inRawBlock) return false;
  const match = /^\*\*(?!\s)([^*\n\\\x60<>\[\]]+?)(?<!\s)\*\*(?!\*)/u.exec(src);
  if (!match) return false;
  const [raw, text] = match;
  const next = src.slice(raw.length);
  const opens = cjk.test(prev) && /^[\p{P}\p{S}]/u.test(text);
  const closes = cjk.test(next) && /[\p{P}\p{S}]$/u.test(text);
  const label = !prev && /[：:]$/.test(text) && /^\S/.test(next);
  if (!opens && !closes && !label) return false;
  return { type: 'strong', raw, text, tokens: this.lexer.inlineTokens(text) };
}

const mdCache = new Map();
let chatParser;
function renderMarkdownHTML(text, relPath = '', highlightBudget = { remaining: 4 }) {
  const src = String(text || '');
  if (!src) return '';
  const key = `${window.marked ? 'm' : 'f'}\u0000${relPath}\u0000${src}`;
  if (window.marked) {
    try {
      // Cache parsing only: sanitization must consume this reply's current budget.
      let parsed = mdCache.get(key);
      if (parsed == null) {
        const parser = relPath || !window.marked.Marked ? window.marked
          : (chatParser ??= chatMarkdown(window.marked).use({ tokenizer: { emStrong: chatStrong } }));
        parsed = parser.parse(src, { gfm: true, breaks: false });
        if (mdCache.size > 160) mdCache.clear();
        mdCache.set(key, parsed);
      }
      return sanitizeMarkdown(parsed, { relPath }, highlightBudget);
    } catch {
      return mdToHtml(src);
    }
  }
  return mdToHtml(src);
}

function toolRowHTML(tool) {
  const needsReview=tool.status==='done' && tool.validation?.passed===false;
  const status = tool.status === 'running' ? '运行中' : tool.status === 'error' ? '失败' : needsReview ? (tool.name==='write'?'已保存 · 校验未通过':'校验未通过') : '完成';
  const glyph = tool.status === 'running' ? 'refresh' : tool.status === 'error' || needsReview ? 'x' : 'check';
  const card = renderToolPresentation(tool);
  return `<div class="tool-row ${tool.status || 'done'}${needsReview?' validation-pending':''}">
      ${icon(glyph, 12)}
      <span class="tool-name">${esc(toolLabel(tool.name))}</span>
      ${tool.detail ? `<span class="tool-detail">${esc(tool.detail)}</span>` : ''}
      <span class="tool-status">${status}</span>
    </div>${card ? `<div class="tool-card-slot">${card}</div>` : ''}`;
}

function toolGroupHTML(tools = [], { live = false, processText = '', highlightBudget = { remaining: 4 }, incomplete = false, settled = false, open = false, duration = '' } = {}) {
  if (!tools.length && !processText) {
    return duration ? `<div class="process-duration">${esc(duration)}</div>` : '';
  }
  const errors = tools.filter(tool => tool.status === 'error').length;
  const label = live ? liveStatusText() : [duration, tools.length ? `${tools.length} 个工具调用` : '处理过程'].filter(Boolean).join(' · ');
  const meta = live ? (tools.length ? `第 ${tools.length} 步` : '') : settled ? '已结束' : (incomplete ? '未完成' : (errors ? `${errors} 个失败` : tools.some(t=>t.validation?.passed===false) ? '已结束' : '已完成'));
  const status = live ? ' id="liveStatus" aria-live="polite"' : '';
  return `<details class="tool-group"${open ? ' open' : ''}>
      <summary class="tool-summary">
        ${icon('chevron-right', 12)}
        <span class="tool-summary-label"${status}>${esc(label)}</span>
        ${meta ? `<span class="tool-summary-meta">${esc(meta)}</span>` : ''}
      </summary>
      ${processText ? `<div class="process-text">${renderMarkdownHTML(processText, '', highlightBudget)}</div>` : ''}
      ${tools.length ? `<div class="tool-list">${tools.map(toolRowHTML).join('')}</div>` : ''}
    </details>`;
}

function reportPathsFor(m) {
  const paths = m.report?.path ? [m.report.path] : [];
  for (const tool of m.tools || []) {
    if (tool.name !== 'write' && tool.name !== 'edit') continue;
    if (tool.status === 'error') continue;
    const path = String(tool.detail || '').trim();
    if (!path || !/\.(md|markdown)$/i.test(path)) continue;
    if (!paths.includes(path)) paths.push(path);
  }
  return paths;
}

function reportKey(path) {
  const file = state.files.find(item => item.relPath === path);
  const version = file && latest(file) ? latest(file).v : '';
  return `${state.project.id}|${path}#${version || ''}`;
}

function reportCardHTML(path, highlightBudget = { remaining: 4 }, draft = false) {
  const name = path.split('/').pop();
  const key = reportKey(path);
  const cached = reportCache.get(key);
  const body = cached != null
    ? `<div class="md-preview report-md">${renderMarkdownHTML(cached, path, highlightBudget)}</div>`
    : `<div class="report-loading">正在加载报告…</div>`;
  return `<section class="msg-report" data-report-path="${esc(path)}">
      <div class="report-summary">
        ${icon('file-text', 13)}
        <span class="report-title">${draft ? '待核验草稿' : '完整报告'}</span>
        ${typeof state !== 'undefined' && (state.pendingMerges || []).some(a => a.path === path) ? '<span class="ap-badge warn">待并入</span>' : ''}
        <span class="report-name">${esc(name)}</span>
      </div>
      <div class="report-body" data-report-body${cached != null ? ` data-report-key="${esc(key)}"` : ''}>${body}</div>
      <button type="button" class="report-toggle" data-report-toggle aria-expanded="false">展开全文</button>
    </section>`;
}

const reportCache = new Map();
async function hydrateReports(root = threadEl) {
  const nodes = $$('[data-report-path]', root);
  for (const node of nodes) {
    const toggle = $('[data-report-toggle]', node);
    if (toggle) toggle.onclick = () => {
      const expanded = toggle.getAttribute('aria-expanded') !== 'true';
      node.classList.toggle('is-expanded', expanded);
      toggle.setAttribute('aria-expanded', String(expanded));
      toggle.textContent = expanded ? '收起' : '展开全文';
    };
    const path = node.dataset.reportPath;
    const body = $('[data-report-body]', node);
    if (!path || !body) continue;
    const key = reportKey(path);
    if (body.dataset.reportKey === key) continue;
    try {
      let text = reportCache.get(key);
      if (text == null) {
        const res = await fetch(withProject(`/api/file?path=${encodeURIComponent(path)}`));
        if (res.status === 404) throw new Error("报告文件已不存在（可能来自已清理的测试会话）");
        if (!res.ok) throw new Error(`读取失败（${res.status}）`);
        text = await res.text();
        reportCache.set(key, text);
      }
      // Count highlights already allocated anywhere in this reply, including cached reports.
      const article = node.closest?.('article.msg');
      const allocated = article ? [...article.querySelectorAll('.hl-decision, .hl-review')].filter(el => !body.contains(el)).length : 0;
      const highlightBudget = { remaining: Math.max(0, 4 - allocated) };
      body.innerHTML = `<div class="md-preview report-md">${renderMarkdownHTML(text, path, highlightBudget)}</div>`;
      body.dataset.reportKey = key;
      body.querySelectorAll('a[href]').forEach(link => {
        if (/^https?:/i.test(link.getAttribute('href') || '')) {
          link.setAttribute('target', '_blank');
          link.setAttribute('rel', 'noopener noreferrer');
        }
      });
    } catch (error) {
      body.innerHTML = `<div class="report-error">无法加载报告：${esc(error.message || String(error))}</div>`;
    }
  }
}

function sourceChip(c, label) {
  if(c.kind==='url') {
    try { const url = new URL(c.url); if(['https:','http:'].includes(url.protocol)) return `<a href="${esc(url.href)}" target="_blank" rel="noopener noreferrer">${esc(label || url.hostname)}</a>`; } catch {}
    return '';
  }
  if(!c.materialId || !['page','cell','text'].includes(c.kind)) return '';
  if(c.kind==='text' && !c.version) return '';
  return `<button type="button" data-cell-cite data-material-id="${esc(c.materialId)}" data-version="${esc(c.version ?? '')}" data-locator="${esc(c.locator)}">${esc(label || c.filename+' · '+c.locator)}</button>`;
}
function referenceBar(citations) {
  const chips=citations.map((c,i)=>sourceChip(c, '['+(i+1)+'] '+(c.kind==='url' ? c.url.split('/')[2]+(c.page ? ' · p.'+c.page : '') : c.filename+' · '+c.locator))).join('');
  return chips ? '<nav class="answer-sources" aria-label="答文来源">'+chips+'</nav>' : '';
}
function researchTrail(m) {
  const records = (m.scenarios || []).map((s,i)=>{
    const name = {dcf:'现金流折现',margin:'量价与毛利',capacity:'产能与良率',portfolio:'组合风险'}[s.inputs?.kind];
    if (!name) return '';
    return `<button type="button" data-scenario-turn="${esc(m.turnId)}" data-scenario-index="${i}" aria-haspopup="dialog">${esc(name)} · 查看假设与公式 ↗</button>`;
  }).join('');
  const panels = records ? '<div class="answer-models"><span>本地复算 · 请核对输入</span>'+records+'</div>' : '';
  const leads = (m.unreadFilings || []).map(l=>{
    try {
      const u = new URL(l.url);
      if (u.protocol !== 'https:' || u.username || u.password || u.port) return '';
      const link = sourceChip(l, [l.issuer, l.year, u.hostname].join(' · ')+' ↗');
      return link ? '<li>'+link+'</li>' : '';
    } catch { return ''; }
  }).join('');
  const pending = leads ? '<details class="research-sources filing-leads"><summary>待核对的年报链接</summary><p>系统未读到以下网址的原文。这些搜索线索未计入引用，请打开后核对公司、年份与报告类型。</p><ul>'+leads+'</ul></details>' : '';
  const notes = m.readingNotes || [];
  if (!notes.length) return panels+pending;
  const list = notes.map(n=>{
    const title = [n.filename,n.version?'v'+n.version:'',n.locator].filter(Boolean).join(' · ');
    return '<li>'+(sourceChip(n,title) || '<b>'+esc(title)+'</b>')+'<span>'+esc(n.excerpt)+'</span></li>';
  }).join('');
  return panels+pending+'<details class="research-sources"><summary>本轮查阅 · '+notes.length+' 条原文节选</summary><p>以下为本轮读取的部分原文，可打开原件核对。</p><ul>'+list+'</ul></details>';
}

function inlineReferences(html, citations) {
  const box=document.createElement('div');box.innerHTML=html;
  for(const b of box.querySelectorAll('[data-cell-cite]')){
    const i=citations.findIndex(c=>c.kind==='cell' && c.materialId===b.dataset.materialId && c.locator===b.dataset.locator);
    if(i>=0)b.textContent='['+(i+1)+']';
  }
  for(const a of box.querySelectorAll('a[href]')){
    const i=citations.findIndex(c=>c.kind==='url' && (c.sourceUrl || c.url)===a.getAttribute('href'));
    if(i>=0){a.target='_blank';a.rel='noopener noreferrer';const mark=document.createElement('sup');mark.textContent='['+(i+1)+']';a.append(mark);}
  }
  const walker=document.createTreeWalker(box,NodeFilter.SHOW_TEXT);const nodes=[];
  while(walker.nextNode())nodes.push(walker.currentNode);
  for(const node of nodes){
    if(node.parentElement?.closest('a,button,code,pre'))continue;
    const matches=[...node.data.matchAll(/(?:物理页\s*|(?<![a-z0-9])p\.\s*)(\d+)(?:\s*页)?|第\s*(\d+)\s*页/gi)];if(!matches.length)continue;
    let end=0;const frag=document.createDocumentFragment();
    for(const match of matches){const found=citations.filter(c=>c.kind==='page' && c.page===Number(match[1] || match[2]));if(found.length!==1)continue;
      const c=found[0];frag.append(node.data.slice(end,match.index),match[0]);
      const tmp=document.createElement('template');tmp.innerHTML=sourceChip(c,'['+(citations.indexOf(c)+1)+']');const sup=document.createElement('sup');sup.append(tmp.content);frag.append(sup);end=match.index+match[0].length;}
    if(end){frag.append(node.data.slice(end));node.replaceWith(frag);}
  }return box.innerHTML;
}
function reviewNoticeHTML({ title, items }) {
  const list = items.map(({quotes, detail, explanation}) => {
    const quote = quotes[0];
    const subject = quote && !detail.includes(quote) ? `<b>“${esc(quote)}”</b> ` : '';
    const more = explanation ? `<details><summary>查看核对依据</summary>${esc(explanation)}</details>` : '';
    return `<li>${subject}${esc(detail)}${more}</li>`;
  }).join('');
  return `<aside class="answer-caution" role="note">
    <strong>${icon('info', 15)}${esc(title)}</strong><ul>${list}</ul></aside>`;
}

function qualifiedBody(html, items, citations, source) {
  // Keep only links independently verified against an original document.
  const verified = new Set(citations.filter(c=>c.kind==='url').map(c=>c.sourceUrl || c.url));
  const template = document.createElement('template');
  template.innerHTML = html;
  const root = template.content;
  for (const link of root.querySelectorAll('a')) {
    if (!verified.has(link.getAttribute('href'))) link.replaceWith(...link.childNodes);
  }
  for (const img of root.querySelectorAll('img')) img.replaceWith(img.alt);
  const text = root.textContent;
  for (const original of new Set(items.flatMap(item => item.quotes))) {
    if (!original) continue;
    const quote = source.includes(original) && !text.includes(original) ? displayedQuote(original) : original;
    const start = text.indexOf(quote);
    const end = start + quote.length;
    // Keep ambiguous quotes in the notice. Never pick an arbitrary occurrence
    // or a few digits inside a different number.
    if (start < 0 || start !== text.lastIndexOf(quote)) continue;
    if ((/\d/.test(text[start-1]) && /^\d/.test(quote)) || (/\d/.test(text[end]) && /\d$/.test(quote))) continue;
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    let pos = 0;
    const parts = [];
    while (pos < end && walker.nextNode()) {
      const node = walker.currentNode;
      const next = pos + node.length;
      if (next > start && !node.parentElement?.closest('mark')) {
        parts.push([node, Math.max(start - pos, 0), Math.min(end, next) - pos]);
      }
      pos = next;
    }
    for (const [node, from, to] of parts) {
      const mark = document.createElement('mark');
      mark.className = 'answer-disputed';
      mark.textContent = node.data.slice(from, to);
      node.replaceWith(node.data.slice(0,from), mark, node.data.slice(to));
    }
  }
  return template.innerHTML;
}

function questionFiles(m) {
  if (!Array.isArray(m.attachments) || !m.attachments.length) return '';
  const label = {history:'历史读取', inherited:'追问沿用'}[m.attachmentSource] || '引用资料';
  const files = m.attachments.map(f => {
    const version = Number(f.version);
    const name = String(f.name || f.id);
    return `<button class="question-file" type="button" data-question-file="${esc(f.id)}"
      data-version="${version}" title="${esc(name)}">${icon(kindOf(name).icon,14)}<span>${esc(name)}</span>
      ${version > 0 ? '<small>v'+version+'</small>' : ''}</button>`;
  }).join('');
  const latestQuestion = state.messages.findLast(q => q.role === 'user') === m;
  const toggle = latestQuestion && state.agentTransport === 'legacy' && state.sessionAttachments?.length
    ? `<button type="button" class="follow-up-files" data-follow-files aria-pressed="${state.followUpFiles !== false}" title="仅影响未另选资料的下一次提问">${state.followUpFiles !== false ? '追问沿用最新版本 · 关闭' : '追问不沿用 · 开启'}</button>` : '';
  return `<div class="question-files"><span>${label}</span>${files}${toggle}</div>`;
}

function fileDeliveryStatus(m) {
  if (m.reportMissing && !m.report?.path) {
    return '<p class="answer-note" role="status">本轮未生成可下载的报告文件。</p>';
  }
  if (m.workbookCopy?.applied && m.workbookCopy.path) {
    return `<div class="question-files"><span>已核验副本</span><a class="question-file" download href="${esc(withProject('/api/file?path='+encodeURIComponent(m.workbookCopy.path)))}">${icon('download',14)}<span>${esc(m.workbookCopy.target)}</span></a></div>`;
  }
  return m.workbookCopyMissing
    ? '<p class="answer-note" role="status">本轮已批准副本操作，但没有成功交付的回执。</p>'
    : '';
}

function messageHTML(m, { openGroups } = {}) {
  const highlightBudget = { remaining: 4 };
  const isUser = m.role === 'user';
  const delivered = !isUser && Boolean(m.turnId);
  if (delivered && (m.status === 'pending' || m.verificationStatus === 'async_pending')) return '';
  const fileStatus = delivered ? fileDeliveryStatus(m) : '';
  const complete = m.status === 'completed' && (!m.verificationStatus || m.verificationStatus === 'reviewed');
  const local = delivered && isLocallyRechecked(m);
  const targeted = delivered && isRevisionChecked(m);
  const warned = delivered && hasReviewNotice(m);
  const qualified = local || targeted || warned;
  const unreadable = delivered && m.readingGaps?.length &&
    !m.reviewNotice?.items?.some(item => item.detail?.includes('未能提取文字'))
    ? '<p class="answer-note" role="note">'+esc(m.readingGaps.join('、'))+'未能提取文字，无法据此判断是否披露。</p>' : '';
  if (delivered && !complete && !qualified) {
    const reason = m.status === 'cancelled' ? '已停止分析。'
      : (!m.text && m.reason ? m.reason : '本次分析未完成，请重试。');
    return `<article class="msg assistant"><span class="msg-avatar">${icon('spark', 15)}</span>
      <div><div class="msg-head"><span class="msg-name">Workbench</span></div>
      <p class="answer-note" role="status">${esc(reason)}</p>
      ${fileStatus}${unreadable}${!m.text ? researchTrail({readingNotes:m.readingNotes}) : ''}</div></article>`;
  }
  const question = delivered && state.messages?.findLast(q => q.role === 'user' && q.turnId === m.turnId)?.text;
  let answerText = qualified ? m.text : visibleAnswerText(m, question);
  if (delivered && complete && m.citations?.some(c=>c.role==='pdf_number')) {
    answerText = deliverPdfCalculationLinks(answerText,mentionedPdfCalculations(answerText,m.citations),state.project?.id);
  }
  let body = isUser
    ? esc(m.text).split(/\n{2,}/).map(p => `<p>${p.replace(/\n/g, '<br>')}</p>`).join('')
    : renderMarkdownHTML(answerText, '', highlightBudget);
  const citations = m.citations ?? (qualified ? [] : (m.tools || []).flatMap(tool => Array.isArray(tool.citations) ? tool.citations : []));
  if (qualified) body = qualifiedBody(body, warned ? m.reviewNotice.items : [], citations, answerText);
  if (!isUser && complete) body = linkDeclaredPages(body);
  // The vm-based renderer test intentionally omits the module binding.
  if (typeof linkCitations === 'function' && citations.length && (delivered || !m.failure)) body = linkCitations(body, citations, { compact: !isUser });
  if (!isUser && m.failure?.detail) body = `<p class="msg-failure">${esc(m.failure.detail)}</p>`;
  const showFramework = !isUser && (!delivered || complete);
  const framework = showFramework ? renderFrameworkPresentation(m.analysisState, {
    highlightBudget, turnStartedAt: m.turnStartedAt, asOf: m.finishedAt,
    pendingMerge: delivered ? m.analysisStatePendingMerge === true
      : typeof state !== 'undefined' && (state.pendingMerges || []).some(item => item.path === m.analysisStatePath),
  }) : '';
  const groupKey = processGroupKey(m);
  const group = isUser || delivered ? '' : toolGroupHTML(m.tools || [], {
    processText:m.processText || '', open:openGroups?.has(groupKey), duration:turnDuration(m), highlightBudget,
    incomplete:Boolean(m.failure),
  });
  const listed = delivered && m.listedLinks?.length
    ? '<p class="answer-note listed-links" role="note">原件列有以下链接，未读取目标网页。'+m.listedLinks.map(url=>sourceChip({kind:'url',url})).join('、')+'</p>' : '';
  const sources = delivered ? referenceBar(citations) : '';
  if (sources) body = inlineReferences(body,citations);
  const draft = warned && m.report?.draft === true && m.report.path;
  const reports = draft ? reportCardHTML(draft, highlightBudget, true)
    : isUser || qualified ? '' : reportPathsFor(m).map(path => reportCardHTML(path, highlightBudget)).join('');
  const turnAttr = delivered ? ' data-answer-turn="' + esc(m.turnId) + '" tabindex="-1"' : '';
  return `<article${turnAttr} class="msg ${isUser ? 'user' : 'assistant'}"${group && groupKey ? ` data-process-key="${esc(groupKey)}"` : ''}>
      <span class="msg-avatar">${isUser ? '林' : icon('spark', 15)}</span>
      <div>
        <div class="msg-head"><span class="msg-name">${isUser ? '林默' : 'Workbench'}</span><span class="msg-time">${esc(m.time || '')}</span></div>
        ${group}
        ${local ? '<small class="answer-local" role="note" title="只做了本地核对，未对改后正文再次独立审校。">'+esc(m.reason)+'</small>' : ''}
        ${targeted ? '<small class="answer-local" role="note" title="AI 只复核了原审校意见，未重新审校整篇回答。">'+esc(m.reason)+'</small>' : ''}
        ${warned ? reviewNoticeHTML(m.reviewNotice) : ''}
        <div class="msg-body${isUser ? '' : ' md-preview'}">${body}</div>
        ${isUser ? questionFiles(m) : ''}
        ${unreadable}
        ${listed}
        ${sources}
        ${delivered ? researchTrail(qualified ? {readingNotes:m.readingNotes} : m) : ''}
        ${framework}
        ${reports}
        ${fileStatus}
      </div>
    </article>`;
}

function turnDuration(message) {
  if (!message.turnStartedAt || !message.finishedAt) return '';
  const ms = new Date(message.finishedAt).getTime() - new Date(message.turnStartedAt).getTime();
  if (!Number.isFinite(ms) || ms < 0) return '';
  const seconds = Math.floor(ms / 1000);
  const minutes = Math.floor(seconds / 60);
  return `用时 ${minutes ? minutes + ' 分 ' : ''}${seconds % 60} 秒`;
}

function processGroupKey(message) {
  if (message.turnId) return 'turn:' + message.turnId;
  const id = message.tools?.find(tool => tool.id)?.id;
  return id ? 'call:' + id : '';
}

let renderScheduled = false;
let scheduledScroll = false;
let liveArticle = null;
let threadScroll = null;
let retainedLive = null;
function scheduleThread(scroll = 'follow') {
  // A later request in the same frame must not lose its scroll intent.
  if (scroll === true || scheduledScroll !== true && scroll === 'follow') scheduledScroll = scroll;
  if (renderScheduled) return;
  renderScheduled = true;
  requestAnimationFrame(() => {
    const intent = scheduledScroll;
    renderScheduled = false;
    scheduledScroll = false;
    renderThread(intent);
  });
}

function liveMessageHTML() {
  return `<article class="msg assistant" id="liveMsg" data-process-key="${esc(processGroupKey(state.live))}">
    <span class="msg-avatar">${icon('spark', 15)}</span>
    <div><div class="msg-head"><span class="msg-name">Workbench</span></div>
      <div class="live-status"><span class="live-dot"></span><span id="liveStatus" role="status">${esc(liveStatusText())}</span></div>
    </div>
  </article>`;
}

function updateLiveMessage() {
  if (!liveArticle) return;
  liveArticle.dataset.processKey = processGroupKey(state.live);
  const label = liveArticle.querySelector('#liveStatus');
  const text = liveStatusText();
  if (label && label.textContent !== text) label.textContent = text;
}

function pendingMergesBadgeHTML() {
  return (state.pendingMerges || []).length ? '<div class="tc-note"><span class="ap-badge warn">有待并入的更正</span></div>' : '';
}

let renderedSession;
function currentOpenGroups() {
  const openGroups = new Set();
  if (renderedSession === state.activeSession) {
    for (const group of threadEl.querySelectorAll('[data-process-key]:not(#liveMsg) .tool-group[open]')) {
      openGroups.add(group.closest('[data-process-key]').dataset.processKey);
    }
  }
  renderedSession = state.activeSession;
  return openGroups;
}

function renderThread(scroll = false) {
  threadScroll ||= getThreadScroll(threadEl);
  const restoreScroll = threadScroll.capture(scroll);
  const messages = state.messages;
  if (state.panelTab === 'research') renderPanel();
  const showLive = state.streaming || retainedLive === state.live;
  if (!messages.length && !showLive) {
    const shelf = pendingMergesBadgeHTML() + approvalsShelfHTML();
    threadEl.innerHTML = shelf
      ? `<div class="thread-inner">${shelf}</div>`
      : `<div class="thread-empty">
        <div><div class="empty-mark">${icon('spark', 17)}</div><p class="empty-title">还没有消息</p></div>
      </div>`;
    liveArticle = null;
    threadScroll.reset();
    renderTraceHitl();
    void hydrateReports(threadEl);
    return;
  }
  if (showLive) {
    if (!liveArticle || !threadEl.contains(liveArticle)) {
      const sameSession = renderedSession === state.activeSession;
      const openGroups = currentOpenGroups();
      const history = pendingMergesBadgeHTML() + approvalsShelfHTML() +
        messages.map(message => messageHTML(message, { openGroups })).join('');
      const previous = threadEl.querySelector('#liveMsg');
      const key = processGroupKey(state.live);
      if (sameSession && key && previous?.dataset.processKey === key) {
        // Keep the status region attached across snapshot refreshes.
        while (previous.previousSibling) previous.previousSibling.remove();
        previous.insertAdjacentHTML('beforebegin', history);
        liveArticle = previous;
        updateLiveMessage();
      } else {
        threadEl.innerHTML = `<div class="thread-inner">${history}${liveMessageHTML()}</div>`;
        liveArticle = threadEl.querySelector('#liveMsg');
      }
      renderTraceHitl();
      void hydrateReports(threadEl);
    } else {
      updateLiveMessage();
      renderTraceHitl();
    }
    restoreScroll();
    return;
  }
  const openGroups = currentOpenGroups();
  const history = messages.map(message => messageHTML(message, { openGroups })).join('');
  const html = `<div class="thread-inner">${pendingMergesBadgeHTML()}${approvalsShelfHTML()}${history}</div>`;
  threadEl.innerHTML = html;
  liveArticle = null;
  renderTraceHitl();
  void hydrateReports(threadEl);
  restoreScroll();
}

/* ---------- right panel: inputs / outputs / plans ---------- */


export function retainLiveUntilSnapshot() {
  retainedLive = state.live;
}

export function resetLive() {
  liveArticle = null;
  retainedLive = null;
}

export function clearCaches() {
  reportCache.clear();
  mdCache.clear();
}

export {
  fileInline, mdInline, mdToHtml, toolLabel, renderMarkdownHTML, toolRowHTML,
  toolGroupHTML, messageHTML, renderThread, scheduleThread, liveMessageHTML,
  updateLiveMessage,
};
