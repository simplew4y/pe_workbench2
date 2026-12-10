import { guardToolProtocol } from '../../lib/tool-call-protocol.mjs';
import { reconcileEvidence, reviewEvidenceBindings } from '../../lib/evidence-reconciliation.mjs';
import { createUpdateModelTool } from "../../lib/tracking-tool.mjs";
import { createFactMemoryTools, withFactCapture } from '../../lib/fact-memory/tools.mjs';
/**
 * Session lifecycle and persistence.
 *
 * One entry = one Pi session (or a deterministic fake session in tests). The
 * service owns streaming entries, session listing and the AG-UI adapter; route
 * handlers only parse HTTP input and call these methods.
 */

import {createResearchAuditor} from "../../lib/research-audit.mjs";
import { guardResearchDelivery } from "../../lib/research-delivery.mjs";
import {publishReportWithMaterials} from './report-materials.mjs';
import {createResearchReview} from "../../lib/research-review.mjs";
import {createResearchWriteTool} from '../../lib/research-write-tool.mjs';
import fs from "node:fs";
import {readLedger} from "../../lib/ledger.mjs";
import {createLedgerTool} from "../../lib/ledger-tool.mjs";
import {createTranscriptSearchTool} from "../../lib/transcript-search-tool.mjs";
import {createTraceReplayTool} from "../../lib/trace-replay.mjs";
import path from "node:path";
import { normalizeContext } from "@earendil-works/pi-ai";
import {
  createAgentSession,
  createWriteToolDefinition,
  DefaultResourceLoader,
  ModelRuntime,
  SessionManager,
} from "@earendil-works/pi-coding-agent";

import { QWEN4_PROVIDER } from "../config.mjs";
import { recoverInterruptedTurns, cancelActiveTurn, turnTimeline } from "./turn-delivery.mjs";
import { runWithPostAnswer } from "./post-answer.mjs";
import { createFrameworkEditTool } from "./framework-edit.mjs";
import { PiAgUiAdapter } from "../../lib/agent-protocol/pi-ag-ui-adapter.mjs";
import { createFakeSession } from "./fake-agent.mjs";
import { attachSessionEvents } from "./event-bridge.mjs";
import {
  makeTitle,
  serializeSession,
  transcriptMessages,
  titleFromMessages,
} from "./snapshot.mjs";
import { assessContextBudget, contextBudgetFailureStream, fitContextMessages } from "../../lib/context-budget.mjs";
import { systemHint } from "../project-context.mjs";
import { defaultThinkingLevel, modelThinkingLevels, sessionModelSettings } from "./session-model-settings.mjs";

export function createSessionService({
  config,
  bus,
  projectManager,
  live,
  onMaterialSaved = () => {},
  onRunSettled = () => {},
}) {
  if (!config || !bus || !projectManager || !live) {
    throw new Error("createSessionService requires config, bus, projectManager and live");
  }

  function isProjectSkill(skill, ctx) {
    const file = path.resolve(skill.filePath);
    const roots = [
      path.join(ctx.root, ".agents", "skills"),
      path.join(ctx.root, ".pi", "skills"),
      path.join(config.agentDir, "skills"),
      config.skillsDir,
    ];
    return roots.some((root) => file === root || file.startsWith(root + path.sep));
  }

  function makeLoader(ctx) {
    return new DefaultResourceLoader({
      cwd: ctx.root,
      agentDir: config.agentDir,
      additionalSkillPaths: [config.skillsDir],
      appendSystemPromptOverride: (base) => [...base, systemHint(ctx, config)],
      skillsOverride: (base) => ({
        skills: base.skills.filter((skill) => isProjectSkill(skill, ctx)),
        diagnostics: base.diagnostics,
      }),
    });
  }

  function blockOutsideProject(ctx, toolName, args) {
    if (!args || typeof args !== "object") return null;
    if (
      toolName === "bash"
      && typeof args.command === "string"
      && /(?:^|[/\s])model[/\\][^\s]+\.(?:xlsx|xlsm)|工作模型\.xlsx/i.test(args.command)
    ) {
      return { block: true, reason: "工作模型只能通过人工审批写入" };
    }
    const candidate = args.path;
    if (typeof candidate !== "string" || !candidate) return null;
    const root = path.resolve(ctx.root);
    const absolute = path.resolve(root, candidate);
    let realParent=absolute;
    while(!fs.existsSync(realParent) && realParent!==path.dirname(realParent)) realParent=path.dirname(realParent);
    const real=fs.realpathSync(realParent),realRoot=fs.realpathSync(root);
    const resolved=path.resolve(real,path.relative(realParent,absolute));
    const allowedSkill=["read","grep","find","ls"].includes(toolName) && absolute.startsWith(config.skillsDir+path.sep) && resolved.startsWith(fs.realpathSync(config.skillsDir)+path.sep);
    if (!allowedSkill && resolved!==realRoot && !resolved.startsWith(realRoot+path.sep)) return {block:true,reason:'路径不能通过符号链接离开当前项目'};
    const inside = absolute === root || absolute.startsWith(root + path.sep);
    if (inside) {
      const rel = path.relative(realRoot, resolved).split(path.sep).join("/");
      if (["write", "edit"].includes(toolName) && /^(?:\.pi\/(?:ledger|fact-memory|topics)(?:\/|$)|exports\/fact-memory(?:\/|$))/.test(rel)) {
        return {block:true,reason:"事实库、台账与已发布视图只能通过受控工具写入"};
      }
      // The prepared working model must only change through the approval path.
      // Blocking direct write/edit keeps a prompt-injected agent from bypassing
      // backup, recalculation and human review.
      if (
        ["write", "edit"].includes(toolName)
        && (/(?:^|\/)model\/[^/]+\.(?:xlsx|xlsm)$/i.test(rel)
          || /^(?:uploads|inputs)\/.+\.(?:xlsx|xlsm)$/i.test(rel)
          || /^exports\/model-updates\/[^/]+\/model\/analysis-state\.json$/.test(rel))
      ) {
        return { block: true, reason: "工作模型只能通过人工审批写入" };
      }
      return null;
    }
    if (["read", "grep", "find", "ls"].includes(toolName) && absolute.startsWith(config.skillsDir + path.sep)) {
      return null;
    }
    return { block: true, reason: `${toolName} 只能访问当前项目内的路径` };
  }

  /**
   * Optional per-session write scope: when `writeRoots` is provided, write/edit
   * may only target those project-relative prefixes. The watcher uses this to
   * stay read-only: it can write its result JSON under `.watch/` but never the
   * report, state file or model.
   */
  function blockOutsideWriteRoots(ctx, toolName, args, writeRoots) {
    if (!Array.isArray(writeRoots) || !writeRoots.length) return null;
    if (!["write", "edit"].includes(toolName)) return null;
    const candidate = args?.path;
    if (typeof candidate !== "string" || !candidate) {
      return { block: true, reason: "「盯」是只读的：写操作必须给出项目内路径" };
    }
    const root = path.resolve(ctx.root);
    const absolute = path.resolve(root, candidate);
    const rel = path.relative(root, absolute).split(path.sep).join("/");
    const allowed = writeRoots.some((scope) => {
      const prefix = String(scope || "").replace(/^\/+/, "").replace(/\/+$/, "");
      return prefix && (rel === prefix || rel.startsWith(`${prefix}/`));
    });
    if (allowed) return null;
    return { block: true, reason: `「盯」是只读的：只能写 ${writeRoots.join("、")} 下的结果文件` };
  }

  async function createEntry({ id, file, ctx, writeRoots = null, automated = false }) {
    if (!ctx) throw Object.assign(new Error("project not found"), { status: 404 });

    // Restore the persisted background boundary even through generic session routes.
    const restoredManager = !config.fakeAgent && file ? SessionManager.open(file, ctx.sessionsDir) : null;
    const branch = restoredManager?.getBranch();
    const savedSelection = branch?.findLast(item => item.type === "model_change");
    const savedModel = savedSelection && config.resolveModel(savedSelection.modelId);
    const selectedModel = savedModel?.provider === savedSelection?.provider && savedModel ? savedModel : config.model;
    const savedLevel = branch?.findLast(item => item.type === "thinking_level_change")?.thinkingLevel;
    const selectedLevel = modelThinkingLevels(selectedModel).includes(savedLevel) ? savedLevel : defaultThinkingLevel(selectedModel);
    const restoredName = restoredManager?.getSessionName?.() || "";
    if (/^\[(计划|跟踪|盯)\]/.test(restoredName)) automated = true;
    if (/^\[盯\]/.test(restoredName) && !writeRoots) writeRoots = [".watch/"];
    const researchReview = createResearchReview({ctx,
      authorizeWrite: args => blockOutsideProject(ctx, "write", args) ?? blockOutsideWriteRoots(ctx, "write", args, writeRoots),
    });
    let session;
    let entry;
    const metadata=()=>({session_id:session?.sessionId || id || '',run_id:entry?.localRunId || '',turn:session?.messages?.filter(m=>m.role==='user'&&!m.peInternal&&!m.customType).length || 0,actor:automated||writeRoots?'automation':'agent'});
    const memoryTools=ctx.factMemory ? createFactMemoryTools({memory:ctx.factMemory,getMetadata:metadata}) : [];
    const deliveredPdfReads = new Set((restoredManager?.getBranch() || [])
      .filter(e => e.type === "custom" && e.customType === "pe_disclosure_read").flatMap(e => e.data.ids));
    const traceReplay = config.workbookQuery ? [createTraceReplayTool({ getMessages: () => session.sessionManager.getBranch()
      .filter(entry => entry.type === "message").map(entry => entry.message) })] : [];
    const sessionTools = automated || writeRoots ? [...memoryTools.filter(t=>t.name==='fact_query'), ...traceReplay] : [
      ...(ctx.updateModel ? [createUpdateModelTool(args => ctx.updateModel(args, metadata().session_id),
        { store: ctx.store, pdfs: ctx.pdfs, workbooks:ctx.workbooks, messages: () => session.sessionManager?.getBranch?.()
          .filter(e => e.type === "message" && (e.message.toolName !== "pdf_read" || deliveredPdfReads.has(e.message.toolCallId)))
          .map(e => e.message) ?? session.messages })] : []),
      ...memoryTools,
      ...traceReplay,
      createLedgerTool({ctx, getSessionId: () => session.sessionId,
        getTurn: () => session.messages.filter(m => m.role === "user" && !m.peInternal && !m.customType).length,
        broadcast: event => bus.broadcastGlobal(event, ctx.id),
        onChange: () => { if (entry) bus.broadcast(entry, entry.snapshot()); },
      }),
      createTranscriptSearchTool({getMessages: () => transcriptMessages(session, ctx, { beforeTurnId: entry?.activeTurn?.turnId, legacyBoundary: entry?.transcriptBoundary }), getLedger: () => readLedger(ctx.root, session.sessionId)}),
    ];
    if (config.fakeAgent) {
      session = await createFakeSession({ id: id || undefined, ctx, config });
      await session.setModel(selectedModel);
      session.setThinkingLevel(selectedLevel);
    } else {
      const sessionManager = file
        ? restoredManager
        : SessionManager.create(ctx.root, ctx.sessionsDir, id ? { id } : undefined);
      const loader = makeLoader(ctx);
      await loader.reload();
      let modelRuntime;
      if (config.qwen4Model) {
        modelRuntime = await ModelRuntime.create({
          authPath: path.join(config.agentDir, "auth.json"),
          modelsPath: path.join(config.agentDir, "models.json"),
        });
        modelRuntime.registerProvider(QWEN4_PROVIDER, {
          api: config.qwen4Model.api,
          baseUrl: config.qwen4Model.baseUrl,
          apiKey: config.qwen4ApiKey,
          models: [config.qwen4Model],
        });
      }
      const created = await createAgentSession({
        cwd: ctx.root,
        agentDir: config.agentDir,
        modelRuntime,
        model: selectedModel,
        thinkingLevel: selectedLevel,
        sessionManager,
        resourceLoader: loader,
        tools: [...config.toolNames, "review_research", ...sessionTools.map(t => t.name)],
        customTools: ctx.tools
          .map(tool => withFactCapture(tool, ctx.factMemory, metadata))
          .concat(researchReview.tool, sessionTools, createFrameworkEditTool(ctx.root, () => entry?.activeTurn),
            createResearchWriteTool({rawWrite:createWriteToolDefinition(ctx.root),review:researchReview,
              authorizeWrite:args=>blockOutsideProject(ctx,'write',args) ?? blockOutsideWriteRoots(ctx,'write',args,writeRoots)})),
      });
      session = created.session;
      const stream = session.agent.streamFunction;
      session.agent.streamFunction = async (model, context, options) => {
        const transcript = normalizeContext(context);
        const messages = fitContextMessages(transcript.messages, model, undefined, options?.maxTokens, { traceReplay: traceReplay.length > 0 });
        if (!assessContextBudget(messages, model, options?.maxTokens).ok) return contextBudgetFailureStream(model);
        const request = { messages };
        let sentIds = [];
        const response = await stream(model, request, {
          ...options,
          onPayload: async (payload, requestModel) => {
            const transformed = await options?.onPayload?.(payload, requestModel) ?? payload;
            const providerPayload = model.provider === QWEN4_PROVIDER ? {
              ...transformed,
              chat_template_kwargs: {
                ...transformed.chat_template_kwargs,
                enable_thinking: options?.reasoning === "high",
              },
            } : transformed;
            const outgoing = config.modelPayload ? await config.modelPayload(providerPayload, requestModel) : providerPayload;
            // Only count a page batch when the provider request actually includes its full text.
            // Persist call IDs on this branch so compaction does not force a second reading.
            const pdfReads = transcript.messages.filter(m => m.role === "toolResult" && m.toolName === "pdf_read" &&
              m.details?.fullPageBatch && !deliveredPdfReads.has(m.toolCallId));
            sentIds = pdfReads.filter(m => outgoing?.messages?.some(w => w.role === "tool" &&
              w.tool_call_id === m.toolCallId && m.content.filter(b => b.type === "text").every(b =>
                typeof w.content === "string" ? w.content.includes(b.text) : w.content?.some(c => c.text?.includes(b.text)))))
              .map(m => m.toolCallId);
            // Record only non-secret execution settings, never request content or keys.
            if (entry?.activeTurn && !entry.activeTurn.modelRequestRecorded) {
              entry.activeTurn.modelRequestRecorded = true;
              session.sessionManager?.appendCustomEntry('pe_model_request', {
                turnId:entry.activeTurn.turnId,model:requestModel?.id || model.id,
                thinkingType:outgoing?.thinking?.type || null,
                reasoningEffort:outgoing?.reasoning_effort || outgoing?.reasoning?.effort || null,
                toolNames:(outgoing?.tools || []).map(tool=>tool.function?.name || tool.name).filter(Boolean),
              });
            }
            return outgoing;
          },
        });
        void response.result().then(answer => {
          const confirmed = sentIds.filter(id => !deliveredPdfReads.has(id));
          if (!confirmed.length || !["stop","length","toolUse"].includes(answer.stopReason)) return;
          session.sessionManager.appendCustomEntry("pe_disclosure_read", {ids:confirmed});
          for (const id of confirmed) deliveredPdfReads.add(id);
        }).catch(() => { /* A failed request or persistence error leaves the batch pending. */ });
        return response;
      };
      researchReview.restoreEvidence(session.messages);
      // Use the configured provider for review and repair requests as well as chat.
      const provider = guardToolProtocol(session.agent.streamFunction);
      const auditResearch = createResearchAuditor();
      const recordAudit = record => {
        fs.appendFileSync(path.join(ctx.root, ".pi", "research-audit.jsonl"), JSON.stringify(record) + "\n");
      };
      const researchStream = guardResearchDelivery(provider, {
        recordAudit,
        getSessionMessages: () => session.messages,
        getReportDraft: () => researchReview.draftSnapshot(),
        getArtifacts: () => researchReview.artifactSnapshot(),
        getContinuation: () => entry?.activeTurn?.continueResearchAnswer,
        getRecovery: () => entry?.activeTurn?.researchRecovery,
        queueReviewCorrection: request => entry?.activeTurn?.queueReviewCorrection?.(request),
        getAnswerLengthHint: () => entry?.activeTurn?.answerLengthHint,
        getCalculation: () => entry?.activeTurn?.calculation,
        getCompactAnswer: () => entry?.activeTurn?.compactAnswer,
        getPriorAnswers: () => entry?.activeTurn?.priorAnswers,
        getResearchIntent: () => entry?.activeTurn?.intent,
        getPriorPublicDialogue: () => entry?.activeTurn?.priorPublicDialogue,
        getPdfDisclosure: () => entry?.activeTurn?.pdfDisclosure,
        audit: (source, model, context, options, draft, extra) =>
          auditResearch(source, model, context, options, draft, { ...extra, workbookEvidence: researchReview.evidenceSnapshot() }),
        onContext: (model, context, options) => {
          researchReview.restoreEvidence(context.messages);
          if (entry) entry.reconcileEvidence = async (answer, findings, lintContext) => {
            const result=await reconcileEvidence(findings,lintContext,pending=>
              reviewEvidenceBindings(provider,model,options,entry.activeTurn?.question || '',answer,pending));
            recordAudit({kind:'answer_binding',at:new Date().toISOString(),status:result.status,accepted:result.accepted,usage:result.usage});
            return result;
          };
          researchReview.setAuditor(async (content, extra) => {
            const verdict = await auditResearch(provider, model, context, options, content, {
              question:entry?.activeTurn?.question || '',
              researchIntent:entry?.activeTurn?.intent,
              priorPublicDialogue:entry?.activeTurn?.priorPublicDialogue,
              ...extra, workbookEvidence: researchReview.evidenceSnapshot(),deliveredFiles:researchReview.artifactSnapshot(),
            });
            recordAudit({ ...verdict, kind: "report", at: new Date().toISOString() });
            return verdict;
          },JSON.stringify([model.provider,model.id,options?.reasoning,options?.maxTokens]));
        },
      });
      // Pi omits reasoning when thinking is off. Keep the explicit choice on
      // review/repair requests, which otherwise have their own reasoning default.
      session.agent.streamFunction = (model, context, options) => {
        const mode = entry?.activeTurn?.thinkingMode;
        const level = mode === "normal" ? "off" : mode === "deep" ? defaultThinkingLevel(model) : session.thinkingLevel;
        return researchStream(model, context, model.reasoning && level ? { ...options, reasoning:level } : options);
      };
    }

    session.agent.beforeToolCall = async ({ toolCall, args }) => {
      const outside = blockOutsideProject(ctx, toolCall.name, args);
      if (outside) return outside;
      return blockOutsideWriteRoots(ctx, toolCall.name, args, writeRoots) ??
        (toolCall.name==='write' && !config.fakeAgent ? undefined : researchReview.before(toolCall.name, args)) ?? undefined;
    };

    const afterToolCall = session.agent.afterToolCall;
    session.agent.afterToolCall = async (context, signal) => {
      // Shared skills may be read from outside the project. Their instructions
      // do not establish project evidence or an editable file baseline.
      const externalRead = context.toolCall.name === "read" && typeof context.args?.path === "string"
        && !path.resolve(ctx.root, context.args.path).startsWith(path.resolve(ctx.root) + path.sep);
      const review = externalRead || context.result?.details?.researchWriteHandled ? undefined : researchReview.record(context);
      if (!review) return afterToolCall?.(context, signal);
      const result = { ...context.result, ...review };
      const normalized = await afterToolCall?.({ ...context, result, isError: review.isError ?? context.isError }, signal);
      return { ...review, ...normalized };
    };

    if (!config.fakeAgent && config.model) {
      const currentId = session.model?.id;
      if (!currentId || !config.allowedModels.has(currentId)) {
        await session.setModel(config.model);
      }
    }

    const headerTime = session.sessionManager?.getHeader?.()?.timestamp;
    const createdAt = headerTime || (file ? undefined : new Date().toISOString());
    entry = {
      reportDraftSnapshot:researchReview.draftSnapshot,
      artifactSnapshot:researchReview.artifactSnapshot,
      publishReportDelivery:(outcome,question)=>publishReportWithMaterials(researchReview.publishDelivery,onMaterialSaved,entry,outcome,question),
      id: session.sessionId,
      sessionTools,
      automated: Boolean(automated || writeRoots),
      session,
      ctx,
      clients: new Set(),
      toolArgs: new Map(),
      title: session.sessionName || titleFromMessages(session),
      modelId: session.model?.id || config.modelId,
      indexModel: config.indexModel,
      modelPayload: config.modelPayload,
      createdAt,
      // Reopening a session is read-only. Keep its persisted activity until a new turn.
      updatedAt: file ? undefined : createdAt,
      unsubscribe: null,
      localRunId: null,
    };
    if (restoredManager && !entry.automated) recoverInterruptedTurns(entry);
    entry.snapshot = () => serializeSession(entry);
    attachSessionEvents(entry, { bus, onMaterialSaved, onRunSettled, onRunStarted: researchReview.startRun });
    entry.agui = new PiAgUiAdapter({
      session,
      threadId: entry.id,
      workspaceId: ctx.id,
      log: ctx.agentEvents,
      isBusy: () => Boolean(entry.postAnswerPending || entry.modelSettingsPending),
      ...(entry.automated ? {} : {
        promptRunner: (text, options) => runWithPostAnswer(entry, text, options, event => bus.broadcast(entry, event)),
        cancelTurn: () => cancelActiveTurn(entry),
      }),
    });
    entry.recoverProtocol = () => {
      for (const item of turnTimeline(session)) {
        if (item.kind === "delivery" && item.record.runId) entry.agui.recoverDelivery(item.record);
      }
    };
    entry.agui.attach();
    live.set(entry.id, entry);
    return entry;
  }

  const loading = new Map();

  async function ensureEntry(id, ctx = null, scope = {}) {
    const existing = live.get(id);
    if (existing) {
      if (ctx && existing.ctx.id !== ctx.id) return null;
      return existing;
    }
    if (config.fakeAgent) return null;
    const candidates = ctx ? [ctx] : projectManager.list();
    for (const candidate of candidates) {
      const file = SessionManager.findById(candidate.root, id, candidate.sessionsDir);
      if (file) {
        if (!loading.has(file)) {
          loading.set(file, createEntry({ id, file, ctx: candidate, ...scope }).finally(() => loading.delete(file)));
        }
        return loading.get(file);
      }
    }
    return null;
  }

  async function listSessions(ctx) {
    const infos = config.fakeAgent ? [] : await SessionManager.list(ctx.root, ctx.sessionsDir);
    const items = infos
      .filter((info) => !/^\[(计划|跟踪|盯)\]/.test(String(info.name || "")))
      .map((info) => ({
        id: info.id,
        title: info.name || (info.messageCount ? makeTitle(info.firstMessage) : "新会话") || "未命名会话",
        messageCount: info.messageCount,
        createdAt: Number.isFinite(info.created.getTime()) ? info.created.toISOString() : undefined,
        updatedAt: info.modified.toISOString(),
      }));

    for (const entry of live.values()) {
      if (entry.ctx.id !== ctx.id) continue;
      if (/^\[(计划|跟踪|盯)\]/.test(String(entry.session.sessionName || entry.title || ""))) continue;
      const index = items.findIndex((candidate) => candidate.id === entry.id);
      const persisted = items[index];
      const item = {
        id: entry.id,
        title: entry.session.sessionName || entry.title || "新会话",
        messageCount: entry.session.messages.length,
        createdAt: persisted?.createdAt ?? entry.createdAt,
        updatedAt: entry.updatedAt ?? persisted?.updatedAt ?? entry.createdAt,
        ...sessionModelSettings(entry),
      };
      if (index >= 0) items[index] = item;
      else items.unshift(item);
    }
    return items.sort((a, b) => String(b.updatedAt).localeCompare(String(a.updatedAt)));
  }

  function close() {
    for (const entry of live.values()) {
      try {
        entry.unsubscribe?.();
        entry.agui?.detach();
        entry.session.dispose?.();
      } catch {
        /* ignored */
      }
    }
    live.clear();
  }

  return { createEntry, ensureEntry, listSessions, close };
}
