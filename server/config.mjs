/**
 * Environment and path configuration.
 *
 * Importing this module has no side effects beyond reading a local env file. It
 * never starts a server, a scheduler or an interval.
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { getModel } from "@earendil-works/pi-ai/compat";
import { sofficeInfo } from "../lib/calc-engine.mjs";
import { DEFAULT_PROJECT_ID } from "../store.mjs";

export const QWEN4_PROVIDER = "workbench-qwen4";
const QWEN4_MODEL_ID = "qwen4-35b-a3b-fp8";

export const REPO_ROOT = path.dirname(path.dirname(fileURLToPath(import.meta.url)));

export function loadEnvFile(file, env = process.env) {
  try {
    const raw = fs.readFileSync(file, "utf8");
    for (const line of raw.split("\n")) {
      const match = line.match(/^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)\s*$/);
      if (!match) continue;
      const [, key, value] = match;
      if (!env[key]) env[key] = value.replace(/^["']|["']$/g, "");
    }
  } catch {
    /* optional */
  }
}

export async function loadConfig({ env = process.env, root = REPO_ROOT } = {}) {
  loadEnvFile(path.join(root, ".env.local"), env);

  const storageRoot = path.resolve(env.WORKBENCH_STORAGE_ROOT || root);
  const projectsDir = path.resolve(env.WORKBENCH_PROJECTS_DIR || path.join(storageRoot, "projects"));
  const defaultProjectRoot = path.join(projectsDir, DEFAULT_PROJECT_ID);
  const deepSeekModels = new Set(["deepseek-flash"]);
  const openRouterModels = (env.PI_OPENROUTER_MODELS || "").split(",").map(id => id.trim()).filter(Boolean);
  if (openRouterModels.some(id => !/^[\w.-]+\/[\w.-]+:free$/.test(id))) {
    throw new Error("PI_OPENROUTER_MODELS requires explicit :free model IDs");
  }
  const modelProvider = openRouterModels.length ? "openrouter" : "deepseek";
  const primaryModels = openRouterModels.length ? new Set(openRouterModels) : deepSeekModels;
  const requestedId = openRouterModels[0] || env.PI_MODEL || "deepseek-flash";
  const modelId = primaryModels.has(requestedId) ? requestedId : [...primaryModels][0];
  const qwen4BaseUrl = env.PI_QWEN4_BASE_URL?.trim().replace(/\/+$/, "");
  const qwen4Model = qwen4BaseUrl ? {
    id: QWEN4_MODEL_ID,
    name: "Qwen4 35B A3B FP8",
    provider: QWEN4_PROVIDER,
    api: "openai-completions",
    baseUrl: qwen4BaseUrl,
    input: ["text"],
    reasoning: true,
    thinkingLevelMap: { minimal: null, low: null, medium: null },
    contextWindow: 131072,
    maxTokens: 16384,
    cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
    compat: { supportsStore: false, supportsDeveloperRole: false, supportsReasoningEffort: false },
  } : undefined;
  const allowedModels = new Set(primaryModels);
  if (qwen4Model) allowedModels.add(qwen4Model.id);
  const resolveModel = id => {
    if (qwen4Model && id === qwen4Model.id) return qwen4Model;
    if (!primaryModels.has(id)) return undefined;
    if (modelProvider === "deepseek") return getModel("deepseek", id);
    return getModel("openrouter", id) ?? {
      ...getModel("openrouter", "openrouter/free"),
      id,
      name: id,
      input: ["text"],
    };
  };
  const indexModelId = openRouterModels.length
    ? modelId
    : deepSeekModels.has(env.PI_INDEX_MODEL) ? env.PI_INDEX_MODEL : "deepseek-flash";
  // Free endpoints vary in whether reasoning can be disabled. Keep the exact model ID on the request.
  const modelPayload = modelProvider === "openrouter" ? (payload, model) => {
    if (model?.provider !== "openrouter") return payload;
    const { reasoning, ...request } = payload;
    return request;
  } : undefined;
  const workbookQuery = env.WORKBOOK_QUERY !== "0";
  const pdfRead = env.PDF_READ !== "0";
  const westockQuery = env.WESTOCK_QUERY !== "0";
  const anysearchQuery = env.ANYSEARCH_QUERY !== "0";
  // DeepSeek Search / Fetch share the model API key. Enabled when the key
  // exists; DEEPSEEK_SEARCH=0 keeps the old AnySearch-only path.
  const deepseekSearch = env.DEEPSEEK_SEARCH !== "0" && Boolean(env.DEEPSEEK_API_KEY);
  const webFetch = env.WEB_FETCH !== "0";
  const asrEnabled = env.ASR !== "0";
  const toolNames = ["read", "write", "edit", "grep", "find", "ls", "create_tracking", "validate_state", "calc", "unit_convert"];
  if (workbookQuery) {
    toolNames.push("workbook_query", "workbook_trace");
    toolNames.push("model_whatif");
  }
  if (pdfRead) toolNames.push("pdf_read");
  if (westockQuery) toolNames.push("westock_query");
  if (anysearchQuery) toolNames.push("anysearch_search");
  if (deepseekSearch) toolNames.push("deepseek_search", "deepseek_fetch");
  if (webFetch) toolNames.push("web_fetch");
  if (asrEnabled) toolNames.push("asr_read");

  const fakeAgent = env.PI_FAKE_AGENT === "1";
  const model = fakeAgent ? null : resolveModel(modelId);

  return Object.freeze({
    root,
    storageRoot,
    dataDir: path.join(storageRoot, "data"),
    projectsDir,
    defaultProjectRoot,
    legacyWorkspace: path.join(storageRoot, "agent-workspace"),
    agentDir: path.join(root, ".pi-agent"),
    skillsDir: path.join(root, "skills"),
    defaultProjectId: DEFAULT_PROJECT_ID,
    port: Number(env.PORT || 8080),
    host: env.HOST || "127.0.0.1",
    modelId,
    modelProvider,
    modelKeyName: modelProvider === "openrouter" ? "OPENROUTER_API_KEY" : "DEEPSEEK_API_KEY",
    modelPayload,
    qwen4Model,
    qwen4ApiKey: env.PI_QWEN4_API_KEY?.trim() || "local-vllm",
    resolveModel,
    indexModelId,
    indexModel: resolveModel(indexModelId),
    allowedModels,
    model,
    fakeAgent,
    testMode: env.WORKBENCH_TEST === "1",
    // Opt-in only. The pilot bundle is never requested when this is false and
    // the URL flag is absent.
    copilotkitEnabled: env.COPILOTKIT_CORE_EXPERIMENT === "1",
    workbookQuery,
    pdfRead,
    westockQuery,
    anysearchQuery,
    anysearchApiKey: env.ANYSEARCH_API_KEY || "",
    anysearchApiBase: env.ANYSEARCH_API_BASE || "https://api.anysearch.com",
    deepseekSearch,
    deepseekApiKey: env.DEEPSEEK_API_KEY || "",
    deepseekApiBase: env.DEEPSEEK_API_BASE || "https://api.deepseek.com",
    webFetch,
    webFetchAllowPrivate: env.WEB_FETCH_ALLOW_PRIVATE === "1",
    asrEnabled,
    asrApiKey: env.ASR_API_KEY || env.ZHILING_API_KEY || "",
    asrApiBase: env.ASR_API_BASE || "https://api.17zhiling.com",
    seedDemo: env.WORKBENCH_SEED === "1",
    toolNames,
    trackingSchedulerEnabled: env.TRACKING_SCHEDULER !== "0",
    monitorSchedulerEnabled: env.MONITOR_SCHEDULER !== "0",
    sourceSchedulerEnabled: env.SOURCE_SCHEDULER !== "0",
    trackingMaxRuntimeMs: Number(env.TRACKING_MAX_RUNTIME_MS || 15 * 60 * 1000),
    // 「盯」: read-only watcher. The rule scan is cheap; the LLM gate only runs
    // when candidates appear, plus one deep check per day.
    watchSchedulerEnabled: env.WATCH_SCHEDULER !== "0",
    watchIntervalMinutes: Number(env.WATCH_INTERVAL_MINUTES || 30),
    watchDeepCheckTime: env.WATCH_DEEP_CHECK_TIME || "18:30",
    watchMaxRuntimeMs: Number(env.WATCH_MAX_RUNTIME_MS || 5 * 60 * 1000),
    watchAskTimeoutMs: Number(env.WATCH_ASK_TIMEOUT_MS || 3 * 60 * 1000),
    calcInfo: await sofficeInfo(),
  });
}
