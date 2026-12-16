/* Workbench — project / session / chat / inputs / outputs / versions / plans.
   Native ES module. Domain modules live under ui/; this file is the entry and
   compatibility surface while the remaining controllers are extracted. */

import {
  approvalCardHTML,
  renderToolPresentation,
} from './tool-renderers/registry.js';
import { projectSubtitle } from './project-groups.js';
import { projectMenuHTML, toggleProjectGroup } from './project-menu.js';
import { initScenarios } from './chat/scenarios.js';
import { api, uploadFile, withProject } from './api/client.js';
import {
  approvalsShelfHTML, decideApproval, loadApprovals, upsertApproval,
} from './approvals/approvals.js';
import { toast } from './shared/toast.js';
import { applyTurnSnapshot, receiveDelivery, startTurn, wasDelivered } from './chat/turn-delivery.js';
import {
  openFile, closeFile, openTask, closeTask, renderFileDialog, renderTaskDialog, toggleTask, runTask,
  renderPreview, sanitizeMarkdown, loadMarked, selectVersion, restoreVersion,
  deleteOpenFile, downloadOpenFile, copyPath, onPreviewClick, onPreviewScroll,
  onPreviewPointerDown, onPreviewDoubleClick, onPreviewKeyDown, onPreviewWheel,
} from './previews/previews.js';
import { runtime } from './runtime.js';
import './dashboard/panel.js';
import { initTrace, resetTraceView, loadTrace } from './trace/panel.js';
import {
  initWatch, resetWatch as resetWatchPanel, upsertWatch, pushWatchMessage, removeWatch,
} from './watch/watch.js';
import { initTraceHitl, renderTraceHitl } from './trace/hitl.js';
import { closeStreams, openAgentStream, openGlobalStream } from './events/streams.js';
import {
  renderThread, scheduleThread, retainLiveUntilSnapshot, resetLive, clearCaches, mdToHtml,
} from './chat/renderer.js';
import {
  renderAttachments, syncReferenceButton, syncComposer, autosize, addFiles, send,
} from './chat/composer.js';
import {
  renderPanel, refreshFileCards, upsertMaterial, upsertPlan, loadFoundation,
  setFilter, setFilesOpen, closeDrawers, renderNotifications, loadNotifications,
  openNotification, togglePickAll, clearPicks, referencePicked, referenceMaterials,
  togglePick,
} from './materials/materials.js';


import {
  $, $$, esc, icon, win, overlay, taskOverlay, projectOverlay, threadEl,
  fileListEl, attachmentsEl, inputEl, sendBtn, fileInput,
  KINDS, KIND_FALLBACK, kindOf, extOf, AUDIO_PREVIEW, RICH_PREVIEW, EXCEL_PREVIEW,
  MAX_XLSX_FREEZE_ROWS, MAX_XLSX_FREEZE_COLS, XLSX_ZOOM_STEPS,
  STATUS, SOURCE, nextId, nowHM, formatSize, shortTime, formatInt, isNarrow,
} from './shared/dom.js';
import {
  state, getState, update, subscribe, selectors, resetForProject,
} from './state/store.js';

const activeSession = () => selectors.activeSession();
const fileById = (id) => selectors.fileById(id);
const taskById = (id) => selectors.taskById(id);
const latest = (file) => selectors.latest(file);
const effortLabels = { off:'关闭', minimal:'最低', low:'低', medium:'中', high:'高', xhigh:'很高', max:'最高' };
const modelUpdates = new Set();

function renderModelSettings() {
  const session = activeSession();
  const model = session?.model || state.modelId;
  const level = session?.thinkingLevel || state.defaultThinkingLevel;
  const models = state.models;
  const selected = models.find(item => item.id === model);
  const levels = session?.thinkingLevels || selected?.thinkingLevels || [];
  const disabled = !session || state.streaming || modelUpdates.has(session.id) ? ' disabled' : '';
  const quickMode = $('#thinkingMode');
  quickMode.hidden = !levels.includes('off') || levels.length < 2;
  quickMode.disabled = Boolean(disabled);
  const normal = quickMode.querySelector('[value="normal"]');
  const deep = quickMode.querySelector('[value="deep"]');
  normal.checked = level === 'off';
  deep.checked = level !== 'off';
  normal.dataset.thinkingLevel = 'off';
  deep.dataset.thinkingLevel = levels.includes('high') ? 'high' : levels.at(-1);
  const name = selected?.name || model;
  $('#modelName').textContent = name;
  $('#modelEffort').textContent = effortLabels[level] || level;
  const limits = selected?.local
    ? ` · 本机 · ${selected.contextWindow / 1024}K 上下文 · 最多输出 ${selected.maxTokens / 1024}K · ${selected.maxConcurrent} 并发`
    : '';
  $('#modelBtn').title = `${name} · 推理${effortLabels[level] || level}${limits}`;
  const choice = (kind, value, label, selected, note = '') =>
    `<button type="button" class="menu-item${selected ? ' is-on' : ''}" role="menuitemradio" aria-checked="${selected}" data-${kind}="${esc(value)}"${disabled}>${esc(label)}${note ? `<span class="menu-note">${esc(note)}</span>` : ''}</button>`;
  const menu = $('#modelMenu');
  const markup = `<div role="group" aria-label="模型"><div class="model-menu-label" aria-hidden="true">模型</div>${
    models.map(item => choice('model',item.id,item.name || item.id,item.id === model,
      item.local ? '本机' : item.id === state.modelId ? '默认' : '')).join('')
  }</div><div role="group" aria-label="推理档位"><div class="model-menu-label" aria-hidden="true">推理档位</div>${
    levels.map(item => choice('thinking-level',item,effortLabels[item] || item,item === level,item)).join('')
  }</div>`;
  if (menu.dataset.markup !== markup) {
    menu.dataset.markup = markup;
    menu.innerHTML = markup;
  }
}

function modelSettingsPatch(item) {
  return item.model && item.thinkingLevel ? {
    model:item.model, thinkingLevel:item.thinkingLevel, thinkingLevels:item.thinkingLevels,
  } : {};
}

function renderSessions() {
  const groups = ['今天', '本周', '更早'];
  let html = '';
  for (const group of groups) {
    const items = state.sessions.filter(s => s.group === group);
    if (!items.length) continue;
    html += `<div class="sess-group">${group}</div>`;
    html += items.map(s => `
      <button class="sess${s.id === state.activeSession ? ' is-active' : ''}" data-session="${s.id}">
        <span class="sess-title">${esc(s.title)}</span>
        <span class="sess-time">${esc(s.time)}</span>
      </button>`).join('');
  }
  $('#sessionList').innerHTML = html || `<div class="sess-empty">还没有会话</div>`;
}

function renderProjectMenu() {
  const list = $('#projectMenuList');
  if (!list) return;
  list.innerHTML = projectMenuHTML(state.projects, state.project.id);
}

function renderAllChrome() {
  const title = activeSession()?.title || 'Workbench';
  $('#chatTitle').textContent = title;
  $('#docTitle').textContent = title;
  $('#docSpace').textContent = state.project.name;
  $('#wsName').textContent = state.project.name;
  $('#wsSub').textContent = projectSubtitle(state.project);
  document.title = `${title} · ${state.project.name} — Workbench`;
  renderProjectMenu();
  renderModelSettings();
}


function toggleMenu(menu, btn, force) {
  const open = force !== undefined ? force : menu.hidden;
  menu.hidden = !open;
  btn.setAttribute('aria-expanded', String(open));
}

/* ---------- dialogs: shared keys ---------- */

function activeDialog() {
  if (!projectOverlay.hidden) return $('#projectDialog');
  if (!taskOverlay.hidden) return $('#taskDialog');
  if (!overlay.hidden) return $('#dialog');
  return null;
}

function trapFocus(e) {
  const dialog = activeDialog();
  if (!dialog) return;
  if (e.key === 'Escape') {
    e.preventDefault();
    if (!projectOverlay.hidden) closeProjectDialog();
    else if (!taskOverlay.hidden) closeTask();
    else closeFile();
    return;
  }
  if (e.key !== 'Tab') return;
  const nodes = $$('button, [href], input, [tabindex]:not([tabindex="-1"])', dialog).filter(n => !n.disabled);
  if (!nodes.length) return;
  const first = nodes[0], last = nodes[nodes.length - 1];
  const active = document.activeElement;
  if (active === dialog) {
    e.preventDefault();
    (e.shiftKey ? last : first).focus();
  } else if (e.shiftKey && active === first) {
    e.preventDefault();
    last.focus();
  } else if (!e.shiftKey && active === last) {
    e.preventDefault();
    first.focus();
  }
}


/* ---------- real backend ---------- */

function decorateSession(item) {
  const created = new Date(item.createdAt || item.updatedAt || NaN);
  if (!Number.isFinite(created.getTime())) return { ...item, group: '更早', time: '' };
  const now = new Date();
  const sameDay = created.toDateString() === now.toDateString();
  const diffDays = (now - created) / 86400000;
  const group = sameDay ? '今天' : diffDays < 7 ? '本周' : '更早';
  const time = sameDay
    ? `${String(created.getHours()).padStart(2, '0')}:${String(created.getMinutes()).padStart(2, '0')}`
    : diffDays < 7
      ? `周${'日一二三四五六'[created.getDay()]}`
      : `${created.getMonth() + 1}/${created.getDate()}`;
  return { ...item, group, time };
}

/* Focus to restore when the project dialog closes. Declared here (not in
   materials.js) because open/closeProjectDialog own the focus lifecycle. */
let projectLastFocus = null;

function sessionFromLocation() {
  return /^\/sessions\/([^/]+)\/?$/.exec(location.pathname)?.[1] || null;
}

function syncSessionUrl(id, mode) {
  const url = new URL(location.href);
  url.pathname = `/sessions/${encodeURIComponent(id)}`;
  url.searchParams.set('project', state.project.id);
  if (url.href === location.href) return;
  if (mode === 'push') {
    url.hash = '';
    history.pushState(null, '', url);
  } else {
    history.replaceState(null, '', url);
  }
}

async function loadProjects() {
  const items = await api('/api/projects');
  state.projects = Array.isArray(items) ? items : [];
  const requested = new URLSearchParams(location.search).get('project');
  const stored = requested || localStorage.getItem('workbench.project');
  let id = state.project.id;
  if (stored && state.projects.some(p => p.id === stored)) id = stored;
  if (!state.projects.some(p => p.id === id)) id = state.projects[0]?.id || id;
  const match = state.projects.find(p => p.id === id);
  if (match) state.project = match;
  renderProjectMenu();
}

function openProjectDialog() {
  toggleMenu($('#wsMenu'), $('#workspaceBtn'), false);
  projectLastFocus = document.activeElement;
  $('#projectName').value = '';
  $('#projectNote').value = '';
  $('#projectError').textContent = '';
  projectOverlay.hidden = false;
  $('#projectDialog').focus();
  requestAnimationFrame(() => $('#projectName').focus());
}

function closeProjectDialog(restoreFocus = true) {
  if (projectOverlay.hidden) return;
  projectOverlay.hidden = true;
  if (restoreFocus && projectLastFocus) {
    projectLastFocus.focus();
    projectLastFocus = null;
  }
}

async function submitProjectDialog(event) {
  event.preventDefault();
  const name = $('#projectName').value.trim();
  const note = $('#projectNote').value.trim();
  const errorEl = $('#projectError');
  if (!name) {
    errorEl.textContent = '请填写项目名称';
    $('#projectName').focus();
    return;
  }
  const button = $('#projectCreate');
  button.disabled = true;
  button.textContent = '创建中…';
  try {
    const created = await api('/api/projects', { method: 'POST', body: { name, note } });
    state.projects.push(created);
    closeProjectDialog(false);
    await switchProject(created.id);
    toast(`已创建项目「${created.name}」`);
  } catch (error) {
    errorEl.textContent = error.message || '创建项目失败';
  } finally {
    button.disabled = false;
    button.textContent = '创建项目';
  }
}

async function switchProject(id) {
  const project = state.projects.find(item => item.id === id);
  if (!project) return;
  toggleMenu($('#wsMenu'), $('#workspaceBtn'), false);
  if (project.id === state.project.id) {
    renderAllChrome();
    return;
  }
  // Everything below belongs to the previous project: close its UI and
  // transports, then clear project-scoped state through one action.
  closeFile(false);
  closeTask(false);
  runtime.clearCaches?.();
  runtime.pilot?.resetForProject?.();
  window.Tracking?.reset?.();
  resetWatchPanel();
  closeStreams();
  resetForProject(project);
  localStorage.setItem('workbench.project', project.id);
  renderNotifications();
  $$('#fileFilters .filter').forEach(btn => {
    const on = btn.dataset.filter === 'all';
    btn.classList.toggle('is-active', on);
    btn.setAttribute('aria-selected', String(on));
  });

  renderAllChrome();
  renderSessions();
  renderThread();
  renderPanel();
  renderAttachments();
  syncComposer();
  syncStop();
  connectGlobalEvents();
  void loadNotifications();
  void loadApprovals();

  try {
    await loadSessions({ historyMode: 'push' });
    await loadFoundation();
    await window.Tracking?.reload?.();
    void window.Watch?.load?.();
    resetTraceView();
    void loadTrace();
    renderPanel();
  } catch (error) {
    toast(error.message || '加载项目失败');
  }
  window.NextActions?.refresh?.();
}

function handleGlobalEvent(payload) {
  if (payload.type === 'material.updated' || payload.type === 'material.parsed') upsertMaterial(payload.material);
  if (payload.type === 'material.deleted') {
    state.files = state.files.filter(item => item.id !== payload.id);
    if (state.openFileId === payload.id) closeFile(false);
    renderPanel();
  }
  if (payload.type === 'plan.updated') upsertPlan(payload.plan);
  if (payload.type === 'trace.updated') void loadTrace();
  if (payload.type === 'event.created') window.Tracking?.receiveEvent?.(payload.event);
  if (payload.type === 'tracking.updated') window.Tracking?.upsert?.(payload.tracking);
  if (payload.type === 'tracking.deleted') window.Tracking?.remove?.(payload.id);
  if (payload.type === 'notification.updated') void loadNotifications();
  if (payload.type === 'notification.created') {
    void loadNotifications();
    Promise.resolve(window.Tracking?.reload?.()).catch(() => {});
  }
  if (payload.type === 'monitor.updated') {
    Promise.resolve(window.Tracking?.reload?.()).catch(() => {});
  }
  if (payload.type === 'watch.updated') upsertWatch(payload.watch);
  if (payload.type === 'watch.message') pushWatchMessage(payload.message);
  if (payload.type === 'watch.deleted') removeWatch();
  if (payload.type === 'approval.created' || payload.type === 'approval.updated') {
    if (payload.approval) {
      upsertApproval(payload.approval);
      if (payload.approval.threadId === state.activeSession) void runtime.refreshSnapshot?.({ preserveLive: true });
      renderThread(false);
    }
    if (payload.tracking) window.Tracking?.upsert?.(payload.tracking);
  }
}

function connectGlobalEvents() {
  openGlobalStream(handleGlobalEvent);
}

async function installPilotIfRequested(health) {
  const requestedByUrl = new URLSearchParams(location.search).get('agentTransport') === 'copilotkit';
  const requestedByEnv = health?.features?.copilotkit === true;
  if (!requestedByUrl && !requestedByEnv) return;
  state.agentTransport = 'copilotkit';
  try {
    const pilot = await import('./copilot-pilot/pilot.bundle.js');
    pilot.install();
  } catch (error) {
    // Fail closed: never silently fall back to the legacy stream after the
    // user selected the pilot for this session.
    state.agentTransport = 'unavailable';
    console.error('[copilot-pilot] bundle failed to load', error);
    toast('CopilotKit 试点 bundle 未构建：请运行 npm run build:copilot-pilot');
  }
}

async function boot() {
  try {
    const health = await api('/api/health');
    if (health.model) {
      state.modelId = health.model;
      state.defaultThinkingLevel = health.defaultThinkingLevel || 'high';
      state.models = health.models || [];
      renderModelSettings();
    }
    await installPilotIfRequested(health);
  } catch {
    toast('本地服务未连接');
    return;
  }
  try {
    await loadProjects();
  } catch (error) {
    toast(error.message || '加载项目失败');
  }
  connectGlobalEvents();
  void loadNotifications();
  void loadApprovals();
  try {
    await loadSessions({ requestedId: sessionFromLocation() });
  } catch (error) {
    toast(error.message || '加载会话失败');
  }
  await loadFoundation();
  await initTrace();
  initTraceHitl();
}

async function loadSessions({ requestedId = null, historyMode = 'replace' } = {}) {
  const projectId = state.project.id;
  const items = await api('/api/sessions');
  if (state.project.id !== projectId) return;
  state.sessions = items.map(decorateSession);
  const requested = state.sessions.find(item => item.id === requestedId);
  if (requestedId && !requested) toast('该会话不存在或不属于当前项目');
  if (!state.sessions.length) {
    await createSession({ historyMode });
    return;
  }
  openSession(requested?.id || state.sessions[0].id, historyMode);
}

async function createSession({ historyMode = 'push' } = {}) {
  const projectId = state.project.id;
  const created = await api('/api/sessions', { method: 'POST' });
  const item = decorateSession(created);
  if (state.project.id !== projectId) return item;
  state.sessions.unshift(item);
  openSession(item.id, historyMode);
  inputEl.focus();
  return item;
}

function openSession(id, historyMode = 'push') {
  syncSessionUrl(id, historyMode);
  if (state.activeSession === id) {
    win.classList.remove('side-open');
    return;
  }
  if (state.activeSession) state.pending = [];
  state.activeSession = id;
  state.followUpFiles = true;
  state.sessionAttachments = null;
  renderAttachments();
  state.messages = [];
  state.pendingMerges = [];
  state.streaming = false;
  state.live = { text: '', tools: [], startedAt: 0 };
  syncStop();
  renderAllChrome();
  renderSessions();
  renderThread();
  connectSession(id);
  window.NextActions?.refresh?.();
  win.classList.remove('side-open');
}

function connectSession(id) {
  if (state.agentTransport !== 'legacy') {
    if (state.agentTransport === 'copilotkit' && runtime.pilot) {
      void runtime.pilot.connect(id).catch((error) => {
        toast(error.message || 'CopilotKit 连接失败');
      });
    }
    return;
  }
  openAgentStream(id, handleServerEvent);
}

function updateSessionItem(id, patch) {
  const index = state.sessions.findIndex(item => item.id === id);
  if (index < 0) return;
  Object.assign(state.sessions[index], patch);
  state.sessions[index] = decorateSession(state.sessions[index]);
}

let snapshotPollTimer = null;

function scheduleSnapshotPoll(delay = 500) {
  clearTimeout(snapshotPollTimer);
  snapshotPollTimer = setTimeout(async () => {
    snapshotPollTimer = null;
    await refreshSnapshot();
    if (state.streaming) scheduleSnapshotPoll(700);
  }, delay);
}

function handleServerEvent(ev) {
  if (ev.turnId && wasDelivered(state.messages, ev.turnId)) return;
  switch (ev.type) {
    case 'turn.started':
      if (!startTurn(state, ev)) return;
      runtime.resetLive?.();
      syncStop();
      renderThread('follow');
      break;
    case 'turn.delivered':
      if (!receiveDelivery(state, ev.record)) return;
      runtime.resetLive?.();
      syncStop();
      renderThread('follow');
      window.NextActions?.refresh?.();
      break;
    case 'snapshot':
      if (!applyTurnSnapshot(state, ev)) return;
      if (state.sessionAttachments === null && Array.isArray(ev.sessionAttachments)) {
        state.sessionAttachments = ev.sessionAttachments;
        renderAttachments();
      }
      state.pendingMerges = ev.pendingMerges || [];
      if (Array.isArray(ev.approvals) && ev.approvals.length) {
        for (const approval of ev.approvals) {
          if (!state.approvals.some((item) => item.id === approval.id)) state.approvals.push(approval);
        }
      }
      // A reconnecting SSE may receive a snapshot from just before the final
      // message append. One deferred re-read makes recovery deterministic.
      scheduleSnapshotPoll(800);
      updateSessionItem(ev.sessionId, {
        title: ev.title,
        ...(ev.createdAt ? { createdAt: ev.createdAt } : {}),
        ...modelSettingsPatch(ev),
      });
      syncStop();
      renderSessions();
      renderAllChrome();
      runtime.resetLive?.();
      renderThread('follow');
      window.NextActions?.refresh?.();
      break;
    case 'run.started':
      if (state.live.turnId || ev.turnId) break;
      if (!state.streaming) state.live = { text: '', tools: [], startedAt: Date.now() };
      state.streaming = true;
      syncStop();
      window.NextActions?.refresh?.();
      renderThread('follow');
      break;
    case 'turn.retrying':
      if (state.streaming && ev.turnId === state.live.turnId) {
        state.live.retrying = ev.attempt;
        scheduleThread();
      }
      break;
    case 'turn.verifying':
      if (state.streaming && ev.turnId === state.live.turnId) {
        state.live.verifying = true;
        scheduleThread();
      }
      break;
    case 'tool.started':
      if (ev.turnId && ev.turnId !== state.live.turnId) break;
      if (state.live.tools.some(item => item.id === ev.id)) break;
      state.live.tools.push({ id: ev.id, name: ev.name, detail: ev.detail, status: 'running', output: '' });
      scheduleThread();
      break;
    case 'tool.updated': {
      if (ev.turnId && ev.turnId !== state.live.turnId) break;
      const tool = state.live.tools.find(item => item.id === ev.id && item.status === 'running');
      if (tool) {
        tool.output = ev.output || '';
        scheduleThread();
      }
      break;
    }
    case 'tool.completed': {
      if (ev.turnId && ev.turnId !== state.live.turnId) break;
      const tool = state.live.tools.find(item => item.id === ev.id);
      if (tool) {
        tool.status = ev.status;
        tool.detail = ev.detail || tool.detail;
        tool.output = ev.output || '';
        if (Array.isArray(ev.citations)) tool.citations = ev.citations;
        if (ev.validation) tool.validation = ev.validation;
        if (ev.presentation) tool.presentation = ev.presentation;
        if (ev.presentationError) tool.presentationError = ev.presentationError;
      } else {
        state.live.tools.push({
          id: ev.id, name: ev.name, detail: ev.detail, status: ev.status, output: ev.output || '',
          ...(ev.validation ? { validation:ev.validation } : {}),
          ...(Array.isArray(ev.citations) && ev.citations.length ? { citations: ev.citations } : {}),
          ...(ev.presentation ? { presentation: ev.presentation } : {}),
          ...(ev.presentationError ? { presentationError: ev.presentationError } : {}),
        });
      }
      scheduleThread();
      break;
    }
    case 'approval.created':
    case 'approval.updated': {
      if (!ev.approval) break;
      upsertApproval(ev.approval);
      if (ev.approval.threadId === state.activeSession) void runtime.refreshSnapshot?.({ preserveLive: true });
      renderThread(false);
      break;
    }
    case 'run.settled':
      if (state.live.turnId || ev.turnId) break;
      retainLiveUntilSnapshot();
      state.streaming = false;
      syncStop();
      window.NextActions?.refresh?.();
      // 保留进度提示，等会话快照返回最终消息。
      void refreshSnapshot();
      break;
    case 'session.updated':
      updateSessionItem(ev.id, {
        title: ev.title,
        ...(ev.updatedAt ? { updatedAt: ev.updatedAt } : {}),
        ...modelSettingsPatch(ev),
      });
      renderSessions();
      renderAllChrome();
      break;
    case 'material.updated':
      upsertMaterial(ev.material);
      break;
    case 'run.error':
      state.streaming = false;
      syncStop();
      scheduleThread();
      toast(ev.message || '运行失败');
      break;
  }
}

async function refreshSnapshot({
  watch = true,
  forceStopped = false,
  preserveLive = Boolean(state.streaming),
  guard = null,
  throwOnError = false,
} = {}) {
  const id = state.activeSession;
  if (!id) return null;
  try {
    const snap = await api(`/api/sessions/${id}/state`);
    if (state.activeSession !== id) return null;
    if (guard && !guard()) return null;
    if (snap?.sessionId !== id || !Array.isArray(snap.messages) || typeof snap.streaming !== 'boolean') {
      throw new Error('会话快照不完整');
    }
    if (!applyTurnSnapshot(state, snap, { forceStopped, preserveLive })) return null;
    state.pendingMerges = snap.pendingMerges || [];
    if (Array.isArray(snap.approvals)) {
      for (const item of [...snap.approvals].reverse()) upsertApproval(item);
    }
    if (state.streaming && (watch || snap.activeTurnId)) scheduleSnapshotPoll(700);
    else {
      clearTimeout(snapshotPollTimer);
      snapshotPollTimer = null;
    }
    updateSessionItem(id, { title: snap.title, ...modelSettingsPatch(snap) });
    syncStop();
    renderSessions();
    renderAllChrome();
    runtime.resetLive?.();
    renderThread('follow');
    return snap;
  } catch (error) {
    if (state.activeSession !== id || (guard && !guard())) return null;
    runtime.resetLive?.();
    scheduleThread();
    if (throwOnError) throw error;
    return null;
  }
}

function syncStop() {
  $('#stopBtn').hidden = !state.streaming;
  renderModelSettings();
}

/* ---------- wiring ---------- */

async function init() {
  initScenarios();
  renderAllChrome();
  renderSessions();
  renderThread();
  renderPanel();
  renderAttachments();
  syncComposer();
  setFilesOpen(!isNarrow());
  loadMarked().then(() => renderThread()).catch(() => {});

  $('#sessionList').addEventListener('click', e => {
    const btn = e.target.closest('[data-session]');
    if (!btn) return;
    openSession(btn.dataset.session);
  });

  window.addEventListener('popstate', () => {
    const id = sessionFromLocation();
    const projectId = new URLSearchParams(location.search).get('project');
    if (!id || projectId !== state.project.id || !state.sessions.some(item => item.id === id)) {
      location.reload();
      return;
    }
    openSession(id, 'replace');
  });

  $('#newSession').addEventListener('click', () => {
    void createSession().catch(error => toast(error.message || '新建会话失败'));
  });

  $('#composer').addEventListener('submit', e => {
    e.preventDefault();
    send();
  });
  inputEl.addEventListener('input', () => { autosize(); syncComposer(); });
  inputEl.addEventListener('keydown', e => {
    if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      $('#composer').requestSubmit();
    }
  });

  $('#stopBtn').addEventListener('click', async () => {
    if (!state.activeSession) return;
    if (state.agentTransport === 'copilotkit' && runtime.pilot) {
      try {
        await runtime.pilot.stop();
      } catch { /* the snapshot reconciles the UI */ }
      return;
    }
    try {
      await api(`/api/sessions/${state.activeSession}/abort`, { method: 'POST' });
    } catch { /* ignore */ }
  });

  fileListEl.addEventListener('click', e => {
    const file = e.target.closest('[data-file]');
    if (file) { openFile(file.dataset.file); return; }
    const task = e.target.closest('[data-task]');
    if (task) openTask(task.dataset.task);
  });
  $('#planForm').addEventListener('submit', async event => {
    event.preventDefault();
    const form=event.currentTarget;
    const project=state.project?.id;
    const values=new FormData(form);
    const button=form.querySelector('button');
    button.disabled=true;
    try {
      const plan=await api('/api/plans',{method:'POST',body:{title:values.get('title'),prompt:values.get('prompt'),intervalMinutes:Number(values.get('minutes')),inputIds:[...state.picked]}});
      if(state.project?.id!==project) return;
      upsertPlan(plan);
      form.reset();
      $('#planCreator').open=false;
      openTask(plan.id);
    } catch(error){toast(error.message || '创建计划失败');}
    finally {button.disabled=false;}
  });
  fileListEl.addEventListener('change', e => {
    const box = e.target.closest('[data-pick]');
    if (box) togglePick(box.dataset.pick, box.checked);
  });
  $('#pickAllBtn').addEventListener('click', togglePickAll);
  $('#pickClear').addEventListener('click', clearPicks);
  $('#pickReference').addEventListener('click', referencePicked);
  $('#referenceFile').addEventListener('click', () => {
    const f = fileById(state.openFileId);
    if (f) referenceMaterials([f], { closeDialog: true });
  });
  threadEl.addEventListener('click', e => {
    const attachment = e.target.closest('[data-question-file]');
    if (attachment) {
      const id = attachment.dataset.questionFile;
      const version = Number(attachment.dataset.version);
      if (!fileById(id)?.versions.some(v => v.v === version)) {
        toast('引用时的文件版本已不可用');
        return;
      }
      openFile(id, version);
      return;
    }
    if (e.target.closest('[data-follow-files]')) {
      state.followUpFiles = state.followUpFiles === false;
      renderThread();
      return;
    }
    const cellCite = e.target.closest('[data-cell-cite]');
    if (cellCite) {
      const version = Number(cellCite.dataset.version);
      openFile(
        cellCite.dataset.materialId,
        Number.isInteger(version) && version > 0 ? version : undefined,
        cellCite.dataset.locator || undefined,
      );
      return;
    }
    const approvalAction = e.target.closest('[data-approval-action]');
    if (approvalAction) {
      const id = approvalAction.dataset.approvalId;
      const reason = document.querySelector(`[data-approval-reason="${CSS.escape(id)}"]`)?.value || '';
      void decideApproval(id, approvalAction.dataset.approvalAction, reason);
      return;
    }
    const link = e.target.closest('[data-file]');
    if (link) openFile(link.dataset.file);
  });
  $('#fileFilters').addEventListener('click', e => {
    const btn = e.target.closest('[data-filter]');
    if (btn) setFilter(btn.dataset.filter);
  });
  $('#filesToggle').addEventListener('click', () => setFilesOpen(!state.filesOpen));
  $('#filesClose').addEventListener('click', () => {
    if (isNarrow()) closeDrawers();
    else setFilesOpen(false);
  });
  $('#sideToggle').addEventListener('click', () => {
    win.classList.toggle('side-open');
  });
  $('#drawerScrim').addEventListener('click', closeDrawers);

  // file dialog
  $('#dClose').addEventListener('click', () => closeFile());
  overlay.addEventListener('click', e => { if (e.target === overlay) closeFile(); });
  $('#dVersions').addEventListener('click', e => {
    const row = e.target.closest('[data-ver]');
    if (row) selectVersion(Number(row.dataset.ver));
  });
  $('#dLineage').addEventListener('click', e => {
    const chip = e.target.closest('[data-file]');
    if (chip) openFile(chip.dataset.file);
  });
  $('#dTrack').addEventListener('click', () => {
    const taskId = $('#dTrack').dataset.task;
    if (taskId) { openTask(taskId); return; }
    const trackId = $('#dTrack').dataset.track;
    if (trackId && window.Tracking) { window.Tracking.openDetail(trackId); return; }
    if (window.Tracking && state.openFileId) window.Tracking.openSetup(state.openFileId);
  });
  $('#restoreVersion').addEventListener('click', restoreVersion);
  $('#deleteFile').addEventListener('click', deleteOpenFile);
  $('#downloadFile').addEventListener('click', downloadOpenFile);
  $('#copyPath').addEventListener('click', copyPath);

  const previewEl = $('#dPreview');
  previewEl.addEventListener('click', onPreviewClick);
  previewEl.addEventListener('scroll', onPreviewScroll, true);
  previewEl.addEventListener('pointerdown', onPreviewPointerDown);
  previewEl.addEventListener('dblclick', onPreviewDoubleClick);
  previewEl.addEventListener('keydown', onPreviewKeyDown);
  previewEl.addEventListener('wheel', onPreviewWheel, { passive: false });

  // task dialog
  $('#tClose').addEventListener('click', () => closeTask());
  taskOverlay.addEventListener('click', e => { if (e.target === taskOverlay) closeTask(); });
  $('#taskToggle').addEventListener('click', toggleTask);
  $('#taskRun').addEventListener('click', runTask);
  $('#tLinks').addEventListener('click', e => {
    const chip = e.target.closest('[data-file]');
    if (chip) openFile(chip.dataset.file);
  });

  // upload
  $('#attachBtn').addEventListener('click', () => fileInput.click());
  fileInput.addEventListener('change', () => {
    if (fileInput.files && fileInput.files.length) addFiles(fileInput.files);
    fileInput.value = '';
  });
  attachmentsEl.addEventListener('click', e => {
    const btn = e.target.closest('[data-remove]');
    if (!btn || state.uploading) return;
    const id = btn.dataset.remove;
    state.pending = state.pending.filter(f => f.id !== id);
    renderAttachments();
    syncComposer();
    refreshFileCards();
  });

  const dropZone = $('#dropZone');
  let dragDepth = 0;
  ['dragenter', 'dragover'].forEach(type => {
    dropZone.addEventListener(type, e => {
      if (!e.dataTransfer || !Array.from(e.dataTransfer.types).includes('Files')) return;
      e.preventDefault();
      if (type === 'dragenter') dragDepth++;
      dropZone.classList.add('is-drag');
    });
  });
  dropZone.addEventListener('dragleave', () => {
    dragDepth = Math.max(0, dragDepth - 1);
    if (!dragDepth) dropZone.classList.remove('is-drag');
  });
  dropZone.addEventListener('drop', e => {
    e.preventDefault();
    dragDepth = 0;
    dropZone.classList.remove('is-drag');
    if (e.dataTransfer.files && e.dataTransfer.files.length) addFiles(e.dataTransfer.files);
  });

  // project switcher
  $('#workspaceBtn').addEventListener('click', e => {
    e.stopPropagation();
    toggleMenu($('#wsMenu'), $('#workspaceBtn'));
  });
  $('#wsMenu').addEventListener('click', e => {
    const group = e.target.closest('[data-project-group]');
    if (group) return toggleProjectGroup(group);
    const item = e.target.closest('[data-project]');
    if (!item) return;
    void switchProject(item.dataset.project).catch(error => toast(error.message || '切换项目失败'));
  });
  $('#newProjectBtn').addEventListener('click', () => openProjectDialog());
  $('#projectClose').addEventListener('click', () => closeProjectDialog());
  $('#projectCancel').addEventListener('click', () => closeProjectDialog());
  projectOverlay.addEventListener('click', e => { if (e.target === projectOverlay) closeProjectDialog(); });
  $('#projectDialog').addEventListener('submit', submitProjectDialog);
  $('#notifyBtn').addEventListener('click', e => {
    e.stopPropagation();
    toggleMenu($('#notifyMenu'), $('#notifyBtn'));
    if (!$('#notifyMenu').hidden) void loadNotifications();
  });
  $('#notifyList').addEventListener('click', e => {
    const item = e.target.closest('[data-notification]');
    if (item) void openNotification(item.dataset.notification);
  });
  $('#modelBtn').addEventListener('click', e => {
    e.stopPropagation();
    toggleMenu($('#modelMenu'), $('#modelBtn'));
    if (!$('#modelMenu').hidden) $('#modelMenu button[aria-checked="true"]:not(:disabled)')?.focus();
  });
  $('#modelMenu').addEventListener('click', saveModelChoice);
  $('#thinkingMode').addEventListener('change', saveModelChoice);
  async function saveModelChoice(e) {
    const fromMenu = e.currentTarget.id === 'modelMenu';
    const item = e.target.closest('[data-model], [data-thinking-level]');
    const id = state.activeSession;
    const project = state.project.id;
    if (!item || !id || state.streaming || modelUpdates.has(id)) return;
    const body = item.dataset.model ? { model:item.dataset.model } : { thinkingLevel:item.dataset.thinkingLevel };
    modelUpdates.add(id);
    renderModelSettings();
    try {
      const saved = await api(`/api/sessions/${id}/model`, { method:'POST', body });
      if (state.project.id === project) updateSessionItem(id, modelSettingsPatch(saved));
      if (fromMenu && state.project.id === project && state.activeSession === id) {
        toggleMenu($('#modelMenu'), $('#modelBtn'), false);
        $('#modelBtn').focus();
      }
    } catch (error) {
      if (state.project.id === project && state.activeSession === id) toast(error.message || '会话设置保存失败');
    } finally {
      modelUpdates.delete(id);
      renderModelSettings();
    }
  }
  $('#modelMenu').addEventListener('keydown', e => {
    if (!['ArrowDown','ArrowUp','Home','End','Escape'].includes(e.key)) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.key === 'Escape') {
      toggleMenu($('#modelMenu'),$('#modelBtn'),false);
      $('#modelBtn').focus();
      return;
    }
    const items = $$('#modelMenu button:not(:disabled)');
    if (!items.length) return;
    const index = items.indexOf(document.activeElement);
    const next = e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 :
      (index + (e.key === 'ArrowDown' ? 1 : items.length - 1)) % items.length;
    items[next]?.focus();
  });

  document.addEventListener('click', e => {
    if (!e.target.closest('.ws-wrap')) toggleMenu($('#wsMenu'), $('#workspaceBtn'), false);
    if (!e.target.closest('.pop-wrap')) {
      toggleMenu($('#modelMenu'), $('#modelBtn'), false);
      toggleMenu($('#notifyMenu'), $('#notifyBtn'), false);
    }
  });
  document.addEventListener('keydown', e => {
    if (!projectOverlay.hidden || !taskOverlay.hidden || !overlay.hidden) { trapFocus(e); return; }
    if (e.key === 'Escape') {
      toggleMenu($('#wsMenu'), $('#workspaceBtn'), false);
      toggleMenu($('#modelMenu'), $('#modelBtn'), false);
      toggleMenu($('#notifyMenu'), $('#notifyBtn'), false);
      closeDrawers();
    }
  });

  window.addEventListener('resize', () => {
    if (isNarrow()) {
      win.classList.remove('files-collapsed');
      win.classList.toggle('files-open', state.filesOpen);
    } else {
      win.classList.remove('files-open');
      win.classList.toggle('files-collapsed', !state.filesOpen);
    }
  });

  document.addEventListener('keydown', e => {
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
      e.preventDefault();
      inputEl.focus();
    }
  });

  // An attachment can render a suggestion while optional panels are
  // still loading. Bind its click handler before the first refresh.
  window.NextActions?.init?.();
  await boot();
  try {
    await window.Tracking?.init?.();
  } catch {
    /* the tracking panel reports its own error */
  }
  try {
    await initWatch();
  } catch {
    /* the watch panel reports its own error */
  }
  window.NextActions?.refresh?.();

  // deep links: #file=<id>, #task=<id>
  const heavy = location.hash.match(/^#(file|task)=(.+)$/);
  if (heavy) {
    const id = decodeURIComponent(heavy[2]);
    if (heavy[1] === 'file' && fileById(id)) openFile(id);
    if (heavy[1] === 'task' && taskById(id)) openTask(id);
  }
}

Object.assign(runtime, {
  renderThread,
  scheduleThread,
  toast,
  loadApprovals,
  upsertMaterial,
  upsertPlan,
  refreshSnapshot,
  renderPanel,
  openFile,
  closeFile,
  openTask,
  closeTask,
  closeDrawers,
  renderTaskDialog,
  renderFileDialog,
  toggleMenu,
  renderAttachments,
  syncReferenceButton,
  mdToHtml,
  loadFoundation,
  syncStop,
  resetLive,
  clearCaches,
  createSession,
  openSession,
  connectSession,
  renderTraceHitl,
});

// Classic companion scripts (tracking.js, suggestions.js) run before this
// module and read the shared workbench state during init. Expose a narrow
// compatibility surface here; new UI modules import the store instead.
Object.assign(window, {
  state,
  withProject,
  toast,
  autosize,
  syncComposer,
  renderPanel,
  openFile,
  closeFile,
  closeTask,
  syncReferenceButton,
  latest,
});
window.__peRenderPanel = renderPanel;
window.__peConnectSession = connectSession;

export { init };

export async function startWorkbench() {
  try {
    await init();
  } catch (error) {
    console.error(error);
    toast('初始化失败，请检查本地服务');
  }
}
