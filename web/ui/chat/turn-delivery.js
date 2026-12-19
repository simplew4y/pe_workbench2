/** Reconcile the persisted user turn on both chat transports. */
const terminal = new Set(['completed', 'locally_rechecked', 'revision_checked', 'partial', 'failed', 'cancelled']);

export function wasDelivered(messages, turnId) {
  return Boolean(turnId && messages.some(message =>
    message.role === 'assistant' && message.turnId === turnId && terminal.has(message.status)));
}

export function startTurn(state, { turnId, question, startedAt, sessionAttachments, inheritedAttachments }) {
  if (!turnId || state.live.turnId === turnId || wasDelivered(state.messages, turnId)) return false;
  const publicQuestion = question?.replace(/\n\n\[已上传资料\][\s\S]*$/, '');
  const existing = state.messages.find(message => message.role === 'user' && message.turnId === turnId);
  const user = existing ?? state.messages.find(message => message.role === 'user' && message.pendingDelivery && !message.turnId && message.text === publicQuestion);
  state.messages = state.messages.filter(item => !(item.role === 'assistant' && item.status === 'pending' && item.turnId === turnId));
  const row = user || { role: 'user', text: publicQuestion };
  row.turnId = turnId;
  if (Array.isArray(sessionAttachments)) {
    row.attachments = sessionAttachments;
    row.attachmentSource = inheritedAttachments ? 'inherited' : 'explicit';
    state.sessionAttachments = sessionAttachments;
    state.followUpFiles = true;
  }
  if (!user && publicQuestion) state.messages.push(row);
  state.live = { turnId, text: '', tools: [], startedAt: Date.parse(startedAt) || Date.now() };
  state.streaming = true;
  return true;
}

// A terminal, qualified answer must keep the explanation that goes with it.
// Old provisional snapshots and interrupted streams have no such notice.
export function hasReviewNotice(record) {
  const notice = record.reviewNotice;
  return record.status === 'partial' && ['needs_review', 'unavailable'].includes(record.verificationStatus)
    && Boolean(record.text?.trim() && notice?.title && notice.items?.length);
}

export function isLocallyRechecked(record) {
  return record.status === 'locally_rechecked' && record.verificationStatus === 'locally_rechecked'
    && ['revised','compressed'].includes(record.verificationMethod) && Boolean(record.text?.trim() && record.reason);
}

export function isRevisionChecked(record) {
  return record.status === 'revision_checked' && record.verificationStatus === 'revision_checked'
    && record.verificationMethod === 'targeted' && Boolean(record.text?.trim() && record.reason);
}

function publicMessage(record) {
  if (record.role === 'user') return record;
  if (record.verificationStatus === 'async_pending') {
    return { turnId:record.turnId, role:'assistant', status:'pending', text:'', verifying:true };
  }
  if (record.status === 'completed' && (!record.verificationStatus || record.verificationStatus === 'reviewed')) return record;
  if (isLocallyRechecked(record) || isRevisionChecked(record) || hasReviewNotice(record)) return record;
  if (record.status === 'pending') {
    return { turnId:record.turnId, turnStartedAt:record.turnStartedAt, role:'assistant',
      status:'pending', tools:record.tools, verifying:record.verifying, retrying:record.retrying, text:'' };
  }
  return { turnId:record.turnId, role:'assistant', status:record.status === 'completed' ? 'partial' : record.status,
    text:'', reason:record.text ? '本次分析未完成，请重试。' : record.reason,
    readingNotes:record.text ? [] : record.readingNotes };
}

export function receiveDelivery(state, record) {
  if (!record?.turnId || !terminal.has(record.status) || wasDelivered(state.messages, record.turnId)) return false;
  record = publicMessage(record);
  if (record.status === 'pending') return false;
  const active = state.live.turnId;
  const tools = record.tools ?? ((!active || active === record.turnId) ? state.live.tools : []);
  const message = {
    ...record, role: 'assistant', turnId: record.turnId, text: record.text || '',
    citations: record.citations || [], status: record.status, reason: record.reason,
    turnStartedAt: record.turnStartedAt ?? (active === record.turnId ? state.live.startedAt : undefined),
    finishedAt: record.finishedAt, tools: tools.map(tool => tool.status === 'running' ? { ...tool, status: 'error' } : tool),
    ...(record.analysisState ? {
      analysisState: record.analysisState, analysisStatePath: record.analysisStatePath,
      analysisStatePendingMerge: record.analysisStatePendingMerge === true,
    } : {}),
  };
  state.messages = state.messages.filter(item => !(item.role === 'assistant' && item.turnId === record.turnId && item.status === 'pending'));
  const userAt = state.messages.findIndex(item => item.role === 'user' && item.turnId === record.turnId);
  if (userAt >= 0) state.messages.splice(userAt + 1, 0, message);
  else state.messages.push(message);
  if (!active || active === record.turnId) {
    state.streaming = false;
    state.live = { text: '', tools: [], startedAt: 0 };
  }
  return true;
}

export function applyTurnSnapshot(state, snapshot, { preserveLive = false, forceStopped = false } = {}) {
  const messages = (snapshot.messages || []).map(publicMessage);
  // A poll issued before delivery or the opening frame of an old connection
  // may still contain a pending row (or no row) for this turn.
  const finals = new Set(messages.filter(m => m.role === 'assistant' && terminal.has(m.status)).map(m => m.turnId));
  if (state.messages.some(m => m.role === 'assistant' && m.turnId && terminal.has(m.status) && !finals.has(m.turnId))) return false;
  const active = snapshot.activeTurnId;
  const live = state.live;
  if (live.turnId && live.turnId !== active && !finals.has(live.turnId)) return false;
  const pending = messages.find(m => m.role === 'assistant' && m.turnId === active && m.status === 'pending');
  state.messages = messages.filter(m => m !== pending);
  state.streaming = Boolean(active || (snapshot.streaming && !forceStopped));
  if (active) {
    const tools = new Map((pending?.tools || []).map(tool => [tool.id, tool]));
    if (live.turnId === active) {
      for (const tool of live.tools) {
        if (!tools.has(tool.id) || tools.get(tool.id).status === 'running') tools.set(tool.id, tool);
      }
    }
    state.live = {
      retrying: pending?.retrying,
      ...(pending?.verifying || (live.turnId===active && live.verifying) ? {verifying:true} : {}),turnId: active, text: '', tools: [...tools.values()], startedAt: new Date(pending?.turnStartedAt).getTime() || live.startedAt || Date.now() };
  } else if (!state.streaming || !preserveLive) {
    state.live = { text: '', tools: [], startedAt: state.streaming ? Date.now() : 0 };
  }
  return true;
}
