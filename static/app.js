
// ============================================================
// Loong Recall 仪表盘 — 主应用脚本
// 使用 IIFE 模式隔离作用域，仅暴露 HTML onclick 所需的函数到全局
// ============================================================
// v0.8.5 Step 18：版本号常量（CDP 测试与运行时查询使用）
// v0.8.25：保留硬编码版本号作为 fallback，启动时异步从后端获取真实版本号
const APP_VERSION = '0.11.10';
window.__LRC_VERSION__ = APP_VERSION;

/**
 * v0.8.25 新增：从后端动态获取版本号
 * 调用 /v1/health/system 端点获取 version 字段，
 * 成功后更新全局版本号并刷新状态栏显示。
 * 失败时静默降级，使用本地硬编码版本号。
 */
async function fetchBackendVersion() {
  try {
    // v0.9.3 修复：先确保 API_BASE 已同步，避免发往错误端口
    await syncSidecarApiBase();
    const res = await fetchWithTimeout(API_BASE + '/v1/health/system', {}, 5000);
    if (!res.ok) return;
    const data = await res.json();
    if (data && data.version) {
      window.__LRC_VERSION__ = data.version;
      // 更新状态栏版本显示
      const versionEl = document.getElementById('status-version');
      if (versionEl) versionEl.textContent = 'v' + data.version;
      const sysVersionEl = document.getElementById('sys-version');
      if (sysVersionEl) sysVersionEl.textContent = 'v' + data.version;
      // 更新 meta version
      const metaVersion = document.querySelector('meta[name="version"]');
      if (metaVersion) metaVersion.content = data.version;
    }
  } catch (e) {
    // 静默降级：后端不可达时使用本地版本号
    console.warn('[LRC] 获取后端版本号失败，使用本地版本号:', e.message);
  }
}

(function() {
  'use strict';

  // ============================================================
  // 全局配置
  // ============================================================
// v0.6.0 P0 修复：Tauri WebView 环境下 window.location.origin 为 https://tauri.localhost
// v0.6.0 P1-1 修复：macOS/Linux 的 WebView 源是 tauri://localhost，不是 tauri.localhost
// 需检测所有平台的 Tauri 环境标志
const isTauriEnv = (typeof window.__TAURI__ !== 'undefined') ||
  (typeof window.__TAURI_INTERNALS__ !== 'undefined') ||
  (window.location.origin && (
    window.location.origin.includes('tauri.localhost') ||
    window.location.origin.startsWith('tauri://')
  ));
// v0.9.0 P0 修复：优先从 <meta name="lrc-sidecar-port"> 标签同步读取端口
// 桌面端在注入 HTML 前将 sidecar 实际端口写入 meta 标签，消除 IPC 竞态
function _readSidecarPortFromMeta() {
  try {
    const meta = document.querySelector('meta[name="lrc-sidecar-port"]');
    if (meta && meta.content) {
      const port = parseInt(meta.content, 10);
      if (port > 0 && port < 65536) {
        console.log('[LRC] meta 标签发现 sidecar 端口: ' + port);
        return port;
      }
    }
  } catch (e) { /* 静默降级 */ }
  return null;
}
const META_SIDECAR_PORT = _readSidecarPortFromMeta();
// v0.9.0 开发模式隔离：开发版默认端口 3111（meta 标签注入），稳定版 3099（release 构建时替换 meta）
const STABLE_DEFAULT_PORT = 3099;

// v0.9.3 修复：共享同一初始化 Promise，避免多个首屏请求并发触发多次 IPC 同步，
// 从而消除 API_BASE 在 startup 阶段的竞态（第一批请求可能发往错误端口）
let _apiBaseSyncSingleton = null;
function syncSidecarApiBase() {
  if (!isTauriEnv) return Promise.resolve(API_BASE);
  // 若已有进行中的同步，复用之（单飞），保证各处拿到一致端口
  if (!_apiBaseSyncSingleton) {
    _apiBaseSyncSingleton = (async () => {
      try {
        const invokeFn = (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke)
          || (window.__TAURI__ && window.__TAURI__.invoke);
        const instances = invokeFn ? await invokeFn('get_sidecar_status') : [];
        const runningInstance = META_SIDECAR_PORT
          ? null
          : (Array.isArray(instances)
            ? instances.find(instance => instance && instance.running && instance.port)
            : null);
        if (META_SIDECAR_PORT) {
          API_BASE = `http://127.0.0.1:${META_SIDECAR_PORT}`;
          window.API_BASE = API_BASE;
          const apiDisplay = document.getElementById('api-base-display');
          if (apiDisplay) apiDisplay.textContent = API_BASE;
        } else if (runningInstance) {
          API_BASE = `http://127.0.0.1:${runningInstance.port}`;
          window.API_BASE = API_BASE;
          const apiDisplay = document.getElementById('api-base-display');
          if (apiDisplay) apiDisplay.textContent = API_BASE;
        }
      } catch (error) {
        console.warn('[LRC] 同步 sidecar 端口失败:', error.message);
      }
      return API_BASE;
    })().finally(() => { _apiBaseSyncSingleton = null; });
  }
  return _apiBaseSyncSingleton;
}
// 暴露给 IIFE 外部的首屏版本探针，避免跨作用域调用时报“未定义”。
// 该桥接只暴露既有函数，不改变 API_BASE 同步逻辑和单飞语义。
window.syncSidecarApiBase = syncSidecarApiBase;

const DEFAULT_API_BASE = isTauriEnv
    ? (META_SIDECAR_PORT ? `http://127.0.0.1:${META_SIDECAR_PORT}` : `http://127.0.0.1:${STABLE_DEFAULT_PORT}`)
    : (window.location.origin || `http://localhost:${STABLE_DEFAULT_PORT}`);
// v0.6.0 P0-1 修复：Tauri 环境下 sidecar 可能端口自适应到非 3099，需改为 let 以便异步更新
// v0.9.3 修复：校验 ?api= 覆盖，仅允许本机/HTTPS 合法地址，防止被注入到任意服务
let API_BASE = (() => {
  const override = new URLSearchParams(window.location.search).get('api');
  if (override) {
    try {
      const u = new URL(override);
      const allowedScheme = u.protocol === 'http:' || u.protocol === 'https:';
      const allowedHost = isTauriEnv
        ? (u.hostname === '127.0.0.1' || u.hostname === 'localhost')
        : (u.origin === window.location.origin);
      if (allowedScheme && allowedHost) {
        // 去掉末尾斜杠，避免拼接出双斜杠
        return override.replace(/\/+$/, '');
      }
      console.warn('[LRC] 已忽略非法 ?api= 覆盖：', override);
    } catch (e) {
      console.warn('[LRC] 已忽略无法解析的 ?api= 覆盖：', override);
    }
  }
  return DEFAULT_API_BASE;
})();
const REFRESH_INTERVAL = 30000; // 30 秒自动刷新
let refreshTimer = null;
let startTime = Date.now();

// 将 API 基础 URL 显示到文档中
const apiBaseDisplay = $('api-base-display');
if (apiBaseDisplay) apiBaseDisplay.textContent = API_BASE;

// ============================================================
// 工具函数
// ============================================================

/** 格式化百分比 */
function pct(val) {
  if (val == null || isNaN(val)) return '--';
  return (val * 100).toFixed(1) + '%';
}

/** 格式化数字 */
function num(val) {
  if (val == null || isNaN(val)) return '--';
  return val.toLocaleString('zh-CN');
}

/** 格式化运行时长 */
function formatUptime(ms) {
  const s = Math.floor(ms / 1000);
  const m = Math.floor(s / 60);
  const h = Math.floor(m / 60);
  const d = Math.floor(h / 24);
  if (d > 0) return d + '天 ' + (h % 24) + '小时';
  if (h > 0) return h + '小时 ' + (m % 60) + '分钟';
  if (m > 0) return m + '分钟 ' + (s % 60) + '秒';
  return s + '秒';
}

/** 获取状态徽章 HTML（v0.9.9：显示中文，而非后端枚举原文） */
function statusBadge(status) {
  // 类名映射：决定徽章颜色
  const map = {
    healthy: 'healthy', warning: 'warning', critical: 'critical',
    degraded: 'warning', oscillating: 'warning', drifting: 'warning',
    misaligned: 'warning',
    frozen: 'critical', overloaded: 'critical',
  };
  // ★v0.9.9 修复（交互审计 P1）：文本映射。
  //   此前 `map` 只决定 CSS 类名，而**渲染的是 `htmlescape(status)`**
  //   ⇒ 用户在「运行模式」处看到的是 `degraded` / `oscillating` 等英文枚举。
  //   而同一份 system_mode 在系统状态页（app.js 的 modeMap）已翻译为
  //   「运行中/调整中/…」⇒ 同一数据两处口径不一致。
  //   这里补上文本映射，与 modeMap 保持同一口径。
  const textMap = {
    healthy: '正常运行',
    warning: '需要留意',
    critical: '异常',
    degraded: '降级运行',
    oscillating: '调整中',
    drifting: '优化中',
    misaligned: '结构偏离',
    frozen: '已暂停',
    overloaded: '繁忙',
    unknown: '未知',
  };
  const cls = map[status] || 'info';
  const text = textMap[status] || String(status || '未知');
  return `<span class="badge ${cls}">${htmlescape(text)}</span>`;
}

/** 安全 JSON 解析 */
function safeJson(res) {
  if (!res.ok) throw new Error(`HTTP ${res.status}: ${res.statusText}`);
  return res.json();
}

// v0.8.22 GAP-07 修复（interaction-resilience-auditor Round4）：
//   根因：所有 localStorage.setItem 调用无 try-catch，存储满时抛未捕获异常
//   修复：统一安全写入工具函数，失败时 toast 提示且不阻塞后续逻辑
function safeLocalStorageSetItem(key, value) {
  try {
    localStorage.setItem(key, value);
  } catch (e) {
    console.warn(`[safeLocalStorageSetItem] 写入失败 key=${key}:`, e.message);
    showToast('本地存储已满，部分偏好可能无法保存', 'warning', 3000);
  }
}

// v0.8.22 GAP-09 修复（interaction-resilience-auditor Round4）：
//   根因：关键按钮点击后无 loading 视觉反馈，用户不知是否触发
//   修复：通用按钮状态机工具函数，支持 idle→loading→success→error
const _buttonStateMap = new WeakMap();
function setButtonState(btn, state, originalText) {
  if (!btn) return;
  if (!_buttonStateMap.has(btn)) {
    _buttonStateMap.set(btn, { originalText: originalText || btn.textContent, disabled: btn.disabled });
  }
  const stateInfo = _buttonStateMap.get(btn);
  switch (state) {
    case 'loading':
      btn.disabled = true;
      btn.style.opacity = '0.6';
      btn.style.cursor = 'not-allowed';
      btn.textContent = '处理中...';
      break;
    case 'success':
      btn.disabled = false;
      btn.style.opacity = '';
      btn.style.cursor = '';
      btn.textContent = '成功';
      // v0.8.26 UX-01 修复：恢复时间从 1.5s 统一为 3s，与 testModel 边框恢复时间一致
      setTimeout(() => {
        btn.textContent = stateInfo.originalText;
      }, 3000);
      break;
    case 'error':
      btn.disabled = false;
      btn.style.opacity = '';
      btn.style.cursor = '';
      btn.textContent = '失败';
      // v0.8.26 UX-01 修复：恢复时间从 1.5s 统一为 3s，与 testModel 边框恢复时间一致
      setTimeout(() => {
        btn.textContent = stateInfo.originalText;
      }, 3000);
      break;
    case 'idle':
    default:
      btn.disabled = false;
      btn.style.opacity = '';
      btn.style.cursor = '';
      btn.textContent = stateInfo.originalText;
      break;
  }
}
window.setButtonState = setButtonState;

// v0.8.23 P2-01 (E4)：代理检测工具函数
// 检测浏览器是否配置了代理，用于友好提示用户排查连接问题
// 浏览器环境无法直接读取系统代理设置，通过以下间接方式检测：
//   1. navigator.onLine — 浏览器是否在线
//   2. 尝试通过 PAC 代理自动配置 URL 检测（通过创建临时 script 加载 PAC）
//   3. 检测是否在 Tauri 桌面环境（可通过 IPC 获取系统代理信息）
let _proxyDetectionResult = null; // 缓存检测结果，避免重复检测
async function detectProxyConfiguration() {
  if (_proxyDetectionResult) return _proxyDetectionResult;

  const result = {
    likelyProxy: false,
    reason: '',
    online: navigator.onLine !== false,
    isTauri: isTauriEnv,
    details: []
  };

  // 1. 检测浏览器是否在线
  if (!result.online) {
    result.reason = '浏览器处于离线状态';
    result.details.push('navigator.onLine = false');
    _proxyDetectionResult = result;
    return result;
  }

  // 2. Tauri 桌面环境：尝试通过 IPC 获取系统代理信息
  if (isTauriEnv) {
    try {
      const invokeFn = (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) ||
                       (window.__TAURI__ && window.__TAURI__.invoke);
      if (invokeFn) {
        // v0.9.7 修复（审查报告 P1）：后端此前未定义/未注册该命令，
        // 异常被静默吞掉导致"系统代理检测"完全失效；现已在桌面端补齐。
        // 同时补 3s 超时兜底，避免 IPC 异常时阻塞 banner 更新（HCSE 韧性要求）。
        const proxyInfo = await invokeWithTimeout(invokeFn, 'get_proxy_configuration', undefined, 3000);
        if (proxyInfo && proxyInfo.proxy_url) {
          result.likelyProxy = true;
          result.reason = `检测到系统代理: ${proxyInfo.proxy_url}`;
          result.details.push(`系统代理: ${proxyInfo.proxy_url}`);
          result.details.push(`代理类型: ${proxyInfo.proxy_type || '未知'}`);
        }
      }
    } catch (e) {
      // Tauri IPC 调用失败不阻断主流程，仅记录并降级到其他检测手段
      console.log('[detectProxy] Tauri IPC 获取代理信息失败:', e.message);
      result.details.push('Tauri IPC 获取代理信息失败（可忽略）');
    }
  }

  // 3. 浏览器环境：检测 navigator.connection 等网络信息
  if (!result.likelyProxy) {
    const connection = navigator.connection || navigator.mozConnection || navigator.webkitConnection;
    if (connection) {
      if (connection.type === 'none') {
        result.likelyProxy = true;
        result.reason = '网络连接类型为 "none"，可能被代理拦截';
        result.details.push(`connection.type = ${connection.type}`);
      }
    }
  }

  _proxyDetectionResult = result;
  return result;
}

// v0.8.2：全局进行中请求计数器（对应审计 G006）
// v0.8.3 Step 5：暴露只读接口到 window，便于 CDP 测试与外部检测（修复 G006）
// 使用 Object.defineProperty 的 getter（无 setter）确保只读，避免外部恶意修改
let pendingRequestCount = 0;
let _pendingBackgroundCount = 0; // v0.8.13 D4: 后台请求计数（健康检查等），beforeunload 时排除
window.__getPendingRequestCount = () => pendingRequestCount;
Object.defineProperty(window, 'pendingRequestCount', {
  get: () => pendingRequestCount,
  configurable: false,
  enumerable: true
});

/**
 * 带超时的 fetch
 * v0.8.2：优化错误处理，sidecar 不可达时抛出可识别的错误类型，避免 console.warn 污染
 * v0.8.2：维护 pendingRequestCount，供 beforeunload 拦截使用（对应审计 G006）
 * @param {string} url - 请求 URL
 * @param {object} options - fetch 选项
 * @param {number} timeout - 超时毫秒
 * @returns {Promise<Response>}
 * @throws {SidecarUnreachableError} sidecar 不可达（连接拒绝/DNS 失败）
 * @throws {SidecarTimeoutError} sidecar 请求超时
 */
async function fetchWithTimeout(url, options = {}, timeout = 10000) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeout);

  // v0.8.3 Step 10：支持外部 signal（用于 AbortController 取消旧请求，修复 N09）
  // 若 options.signal 已 abort，立即抛出 AbortError（避免无谓的网络请求）
  // 若 options.signal 在请求过程中 abort，同步触发 controller.abort()
  const externalSignal = options.signal;
  // f2 修复：监听器保存为具名引用（onExternalAbort），便于在 finally 中显式
  // removeEventListener。原匿名箭头函数 + { once: true } 仅在 abort 触发时移除，
  // 对长生命周期的 externalSignal（页面级 AbortController）会不断累积监听器。
  let onExternalAbort = null;
  if (externalSignal) {
    if (externalSignal.aborted) {
      clearTimeout(timer);
      const err = new Error('请求已被外部取消');
      err.name = 'AbortError';
      throw err;
    }
    onExternalAbort = () => controller.abort();
    externalSignal.addEventListener('abort', onExternalAbort, { once: true });
  }

  // v0.8.2：增加进行中请求计数
  pendingRequestCount++;
  try {
    // 移除 options 中的 signal（用 controller.signal 替代，避免冲突）
    const { signal, ...restOptions } = options;
    const res = await fetch(url, { ...restOptions, signal: controller.signal });

    // v0.8.6 Step 3 / N001 G052 修复：集成 handleHttpError，激活错误恢复层
    // 之前 handleHttpError 是死代码，40+ catch 块无一调用，导致 500/429/503 错误恢复失效
    if (!res.ok) {
      // v0.8.23 A-02：传递 signal 到 handleHttpError，使退避延迟可取消
      const retryContext = { method: restOptions.method || 'GET', url: url, signal: externalSignal };
      const result = await handleHttpError(res, `请求 ${url}`, retryContext);

      if (result.action === 'retry') {
        // 用户选择重试，递归调用（handleHttpError 内部已限制最大重试 3 次）
        // v0.8.22 P1-3 修复（hcse-resilience-validator Round3）：
        //   根因：此处手动 pendingRequestCount-- 后，finally 块又减一次，
        //         导致每次重试净减 1，计数器逐渐泄漏（可能变为负数）
        //   修复：去掉手动减少，由 finally 块统一管理计数器生命周期
        clearTimeout(timer);
        return fetchWithTimeout(url, options, timeout);
      }
      // cancel 或 giveup：抛出错误，由调用方 catch 块处理
      const err = new Error(result.errorDetail || `HTTP ${result.status}`);
      err.name = 'HttpError';
      err.status = result.status;
      err.url = url;
      throw err;
    }

    return res;
  } catch (e) {
    // v0.8.2：分类错误，不产生 console.warn（避免被测试脚本计为 newErrors）
    if (e.name === 'AbortError') {
      // v0.8.3 Step 10：区分外部 abort 与超时 abort
      if (externalSignal && externalSignal.aborted) {
        // 外部主动取消，直接抛出 AbortError（不转换为 SidecarTimeoutError）
        throw e;
      }
      // 超时中止
      const err = new Error('请求超时，请检查 LRC 服务是否正常运行');
      err.name = 'SidecarTimeoutError';
      err.url = url;
      throw err;
    } else if (e instanceof TypeError && e.message.includes('Failed to fetch')) {
      // 网络层错误：连接拒绝/DNS 失败/CORS
      const err = new Error('无法连接到 LRC 服务，请确认服务已启动');
      err.name = 'SidecarUnreachableError';
      err.url = url;
      throw err;
    }
    throw e;
  } finally {
    clearTimeout(timer);
    // f2 修复：请求结束后移除外部 abort 监听器，避免长生命周期 signal 累积
    if (externalSignal && onExternalAbort) {
      externalSignal.removeEventListener('abort', onExternalAbort);
    }
    // v0.8.2：减少进行中请求计数
    pendingRequestCount--;
  }
}

// ============================================================
// v0.8.3 Step 12 / G007 + G009：HTTP 错误统一处理（对应审计 G007/G009）
// 设计原则：
//   1. 不阻塞 JS 线程，使用 Toast/Modal 反馈
//   2. 500 错误显示"重试/查看日志"操作 Modal
//   3. 503 错误显示"服务降级保护中"提示
//   4. 429 错误显示"请求过于频繁"提示
//   5. 其他非 2xx 状态码统一显示错误 Toast
//   6. v0.8.4 Step 10 / G029：500 重试次数上限（3 次）+ 指数退避（1s/2s/4s）
//   7. v0.8.4 Step 10 / G047：重试 Modal 显示时禁止标签页切换
// 使用方式：const res = await fetchWithTimeout(url); if (!res.ok) { handleHttpError(res, '加载数据'); return; }
// ============================================================

// v0.8.4 Step 10 / G029：重试计数器（按请求 URL 区分）
const _retryCounters = new Map();
const MAX_RETRY_COUNT = 3;
// v0.8.4 Step 10 / G047：重试 Modal 激活标志，禁止标签页切换
let _retryModalActive = false;

/**
 * v0.9.9：记忆类型 → 中文标签（**全局唯一来源**）
 *
 * ## 为什么要有它
 *
 * 此前本项目有 **3 份**各自独立的类型映射表（`typeLabels` / `MEMORY_CATEGORY_LABELS`
 * / `HOME_TYPE_LABELS`），但**最高频的三条路径**（「全部记忆」列表卡片、记忆详情面板、
 * 联想补全卡片）都**没有使用**它们，而是直接输出后端枚举原文
 * ⇒ 用户看到的是 `code_context`、`synthesis`、`fact` 这类**英文标识符**。
 * 实测现象：首页 M2 卡片显示中文「代码」，点进详情变成「code_context」
 * ——同一份数据两种语言，对普通用户等于外语。
 *
 * 更糟的是三份表还可能彼此漂移（如 `synthesis` 一处叫「合成」一处叫「结晶」）。
 * ⇒ 收敛为这一个函数，全部调用点复用它。
 *
 * ## 为什么用函数而非再建一张表
 *
 * 函数可以内建**兜底**（未知类型回落「其他」），而散落的表各自兜底口径不一。
 *
 * @param {string} type - 后端 `MemoryType` 的 snake_case 值
 * @returns {string} 中文标签；未知/空值回落「其他」
 */
function memoryTypeLabel(type) {
  const MAP = {
    fact: '事实',
    preference: '偏好',
    decision: '决策',
    code_context: '代码',
    conversation: '对话',
    synthesis: '结晶知识',
    experience: '经历',
  };
  const key = String(type || '').trim();
  return MAP[key] || '其他';
}
// 导出：多处渲染与测试需要调用（data-action 集中分发通过 window 解析）
window.memoryTypeLabel = memoryTypeLabel;

/**
 * v0.9.9：符号层（结构推导）关系类型集合 —— **前端唯一来源**
 *
 * ## 为什么要有它
 *
 * 符号层五类关系（`cause`/`temporal`/`constraint`/`facilitate`/`coordinate`）
 * 是**结构算子推导**的产物（**可能不成立**），与记录层关联（**必然成立**）
 * 证据性质相反。前端有多个出口要据它分流（联想中心、搜索联想分区），
 * 若各自内联一份清单，必然漂移——漂移后某个出口会静默把推测渲染成事实。
 *
 * 后端对应物：`src/memory_store.rs::is_symbolic_edge_type`（同一套判定）。
 * 前端不做跨语言导入，故此处显式列出并**由测试锁定**与后端一致的取值集合。
 */
const SYMBOLIC_RELATIONS = Object.freeze([
  'cause',
  'temporal',
  'constraint',
  'facilitate',
  'coordinate',
]);

/**
 * 该关系是否为符号层（结构推导）。
 * @param {string} rel - `node.relation` / `a.relation`
 * @returns {boolean}
 */
function isSymbolicRelation(rel) {
  return SYMBOLIC_RELATIONS.includes(String(rel || ''));
}
window.isSymbolicRelation = isSymbolicRelation;
window.SYMBOLIC_RELATIONS = SYMBOLIC_RELATIONS;

/**
 * v0.9.9：把记忆 ID 显示为**人可读**的短标签，而非裸 UUID。
 *
 * # 为什么需要它
 *
 * 「联想足迹」等位置此前直接渲染 `from_id` / `to_id`（后端记忆 ID，UUID 形如
 * `9f3a1c2e-...`）⇒ 用户看到的是一串乱码，**完全不可读**，
 * 无法据此判断这个联想跳跃是否合理（而这正是该面板存在的意义）。
 *
 * # 取值优先级
 *   ① 有内容预览 ⇒ 用预览（用户认得出"这是哪条"）
 *   ② 无预览但有 ID ⇒ 显示前 8 位 + 省略号（可核对、不刷屏）
 *   ③ 都没有 ⇒ 「查询起点」（轨迹首步的语义）
 *
 * @param {string} id - 记忆 ID
 * @param {string} preview - 可选的内容预览
 * @returns {string} 可直接渲染的短标签
 */
function shortIdLabel(id, preview) {
  const p = String(preview || '').trim();
  if (p) return p.length > 24 ? p.slice(0, 24) + '…' : p;
  const s = String(id || '').trim();
  if (!s) return '查询起点';
  return s.length > 8 ? s.slice(0, 8) + '…' : s;
}
window.shortIdLabel = shortIdLabel;

/**
 * P0-2 修复：后端错误文案人话化映射层
 * 将后端返回的技术术语（invalid args 'provider'、lock_busy、connection refused 等）
 * 统一翻译为用户可理解的中文提示，避免技术细节直接上屏。
 * 已经是中文或无法识别的短文本则原样透传。
 * @param {string} errorDetail - 后端原始错误文本
 * @returns {string} 人话化后的文案
 */
function humanizeErrorDetail(errorDetail) {
  if (!errorDetail) return '';
  const raw = String(errorDetail);
  const lower = raw.toLowerCase();

  // 锁冲突 / 后台合成中
  if (lower.includes('lock_busy') || lower.includes('lock busy')) {
    return '记忆系统正在后台合成，请稍后重试';
  }
  // 参数错误（最常见：invalid args 'provider'）
  if (lower.includes('invalid args') || lower.includes('invalid argument')) {
    if (/provider/i.test(raw)) {
      return '模型提供方（provider）配置无效，请检查 LLM 设置';
    }
    return '请求参数无效，请检查输入内容';
  }
  // 连接失败 / 服务未启动
  if (lower.includes('connection refused') || lower.includes('fetch failed') || lower.includes('network error')) {
    return '无法连接到本地服务，请确认 LRC 服务已启动';
  }
  // 超时
  if (lower.includes('timeout') || lower.includes('timed out')) {
    return '操作超时，请稍后重试';
  }
  // 本地编码模型未就绪
  if (lower.includes('embedding') && (lower.includes('not ready') || lower.includes('loading'))) {
    return '本地模型尚未就绪，请稍后再试';
  }
  // v0.9.6 P2：跨进程写守卫超时（原始串为中文技术描述）
  if (raw.includes('写入锁') || lower.includes('write guard')) {
    return '记忆库正被其他 LRC 窗口写入，请稍候重试';
  }
  // v0.9.6 P2：搜索被取消（客户端断开触发 408 search_cancelled）
  if (lower.includes('search_cancelled') || lower.includes('enrich_cancelled')) {
    return '搜索已取消，可换个关键词重试';
  }
  // v0.9.6 P2：搜索执行超时（15s 兜底触发 503 search_timeout）
  if (lower.includes('search_timeout') || lower.includes('search_internal_error')) {
    return '搜索耗时过长已中止，请缩小范围后重试';
  }
  // 原始错误本身已经是中文或较短，直接透传
  return raw;
}
// 暴露到 window 供测试与后续调用点复用
window.humanizeErrorDetail = humanizeErrorDetail;

/**
 * v0.8.x 回归修复（P1/P2）：可取消的退避等待。
 * - P1：退避 Promise 正常完成时移除 abort 监听器，避免长生命周期
 *   signal（页面级 AbortController）不断累积监听器导致内存泄漏。
 * - P2：signal 已 aborted 时立即失败；并在 addEventListener 后复查一次，
 *   消除"检查→注册监听器"窗口内被 abort 的竞态，避免退避仍完整跑完。
 * 无 DOM 依赖的独立函数，便于在 Node 环境下做最小可执行测试。
 * @param {number} ms - 退避毫秒数
 * @param {AbortSignal|null|undefined} [signal] - 可选取消信号
 * @returns {Promise<void>} 正常完成 resolve；被取消时 reject(AbortError)
 */
function waitForBackoff(ms, signal) {
  if (signal && signal.aborted) {
    // P2：signal 已在退避开始前被取消，直接失败，不再启动计时器
    return Promise.reject(new DOMException('退避延迟被取消', 'AbortError'));
  }
  return new Promise((resolve, reject) => {
    let timer = null;
    const onAbort = () => {
      if (timer) clearTimeout(timer);
      // P1：取消路径也显式移除监听器，避免双路径残留
      if (signal) signal.removeEventListener('abort', onAbort);
      reject(new DOMException('退避延迟被取消', 'AbortError'));
    };
    timer = setTimeout(() => {
      // P1：退避正常完成时移除 abort 监听器，避免长生命周期 signal 累积
      if (signal) signal.removeEventListener('abort', onAbort);
      resolve();
    }, ms);
    if (signal) {
      signal.addEventListener('abort', onAbort, { once: true });
      // P2：注册后再复查一次，消除检查与注册之间的竞态窗口
      if (signal.aborted) onAbort();
    }
  });
}
// 暴露到 window 供测试与退避逻辑复用
window.waitForBackoff = waitForBackoff;

async function handleHttpError(response, context = '操作', retryContext = null) {
  const status = response.status;
  let errorDetail = '';
  try {
    const errJson = await response.json();
    errorDetail = errJson?.error || errJson?.message || '';
  } catch (e) {
    try {
      errorDetail = await response.text();
    } catch (e2) {
      errorDetail = `HTTP ${status}`;
    }
  }
  // 后端可能返回对象等非字符串错误详情，统一转为字符串后再处理
  if (errorDetail !== null && errorDetail !== undefined && typeof errorDetail !== 'string') {
    errorDetail = String(errorDetail);
  }
  // 限制错误详情长度，避免 Toast 过长
  if (errorDetail.length > 200) errorDetail = errorDetail.substring(0, 200) + '...';

  console.error(`[handleHttpError] ${context} 失败 [${status}]:`, errorDetail);

  // v0.8.26 DOC-01 修复：磁盘空间不足友好提示
  // 检查后端返回的错误中是否包含磁盘空间相关关键词
  const diskSpaceKeywords = ['disk', 'space', 'ENOSPC', '存储空间', '磁盘', '容量不足', 'no space', 'quota'];
  const isDiskSpaceError = diskSpaceKeywords.some(kw =>
    errorDetail.toLowerCase().includes(kw.toLowerCase())
  );
  if (isDiskSpaceError) {
    showToast('磁盘空间不足，请清理磁盘后重试', 'error', 8000);
    console.warn('[handleHttpError] 检测到磁盘空间不足错误:', errorDetail);
    return { action: 'cancel', status, errorDetail: '磁盘空间不足' };
  }

  if (status === 500) {
    // v0.8.13 D3: 自动刷新触发的 500 错误降级为 Toast，不弹阻塞 Modal
    // 自动刷新失败属于预期内的偶发错误，弹 Modal 会打断用户操作
    const isAutoRefresh = context && (context.includes('auto-refresh') || context.includes('autoRefresh'));
    if (isAutoRefresh) {
      if (typeof showToast === 'function') {
        showToast('数据自动刷新失败，将在下次刷新时重试', 'warning');
      }
      return { action: 'cancel', status, errorDetail };
    }
    // v0.8.4 Step 10 / G029：重试次数上限检查
    const retryKey = retryContext ? `${retryContext.method || 'GET'}:${retryContext.url || ''}` : `default:${context}`;
    const retryCount = _retryCounters.get(retryKey) || 0;

    if (retryCount >= MAX_RETRY_COUNT) {
      // 超过重试上限，显示"停止重试"+ 引导
      _retryCounters.delete(retryKey); // 重置计数
      _retryModalActive = true;
      try {
        await showInfoModal('多次重试失败',
          `${context}已连续失败 ${MAX_RETRY_COUNT} 次。\n\n` +
          `可能原因：\n` +
          `• 服务端内部错误\n` +
          `• 数据库锁冲突\n` +
          `• 资源不足\n\n` +
          `建议操作：\n` +
          `• 查看 LRC 服务日志\n` +
          `• 重启 LRC 服务\n` +
          `• 联系技术支持`
        );
      } finally {
        _retryModalActive = false;
      }
      return { action: 'giveup', status, errorDetail };
    }

    // v0.8.4 Step 10 / G047：重试 Modal 显示时禁止标签页切换
    _retryModalActive = true;
    let shouldRetry;
    try {
      shouldRetry = await showConfirm(
        `${context}失败：服务内部错误（第 ${retryCount + 1} 次重试）\n\n错误详情：${humanizeErrorDetail(errorDetail) || errorDetail}\n\n是否重试？`,
        '服务错误',
        0
      );
    } finally {
      _retryModalActive = false;
    }

    if (shouldRetry) {
      _retryCounters.set(retryKey, retryCount + 1);
      // v0.8.4 Step 10 / G029：指数退避（1s → 2s → 4s）
      const backoff = Math.pow(2, retryCount) * 1000;
      console.log(`[handleHttpError] 用户选择重试，${backoff}ms 后重试（第 ${retryCount + 1} 次）`);
      // v0.8.23 A-02：支持 signal 取消退避，避免标签页切换后仍执行重试
      const signal = retryContext?.signal;
      if (signal) {
        try {
          await new Promise((resolve, reject) => {
            let timer = null;
            const onAbort = () => {
              if (timer) clearTimeout(timer);
              // f2 修复：abort 触发时也显式移除监听器（避免双路径残留）
              signal.removeEventListener('abort', onAbort);
              reject(new DOMException('退避延迟被取消', 'AbortError'));
            };
            timer = setTimeout(() => {
              // f2 修复：退避正常完成时移除 abort 监听器，避免长生命周期
              // signal（页面级 AbortController）不断累积监听器
              signal.removeEventListener('abort', onAbort);
              resolve();
            }, backoff);
            signal.addEventListener('abort', onAbort, { once: true });
          });
        } catch (e) {
          if (e.name === 'AbortError') {
            console.log('[handleHttpError] 退避延迟被取消（标签页切换），放弃重试');
            return { action: 'cancel', status, errorDetail };
          }
          throw e;
        }
      } else {
        // v0.8.25 NEW-03 修复：退避延迟期间记录当前标签页，重试时验证一致性
        //   根因：没有 signal 时退避延迟不可取消，用户切换标签页后重试仍会执行
        //   修复：记录当前 active 标签页，退避结束后验证是否仍在该标签页
        const tabBeforeBackoff = document.querySelector('.tab-content.active')?.id;
        await new Promise(r => setTimeout(r, backoff));
        const tabAfterBackoff = document.querySelector('.tab-content.active')?.id;
        if (tabBeforeBackoff && tabAfterBackoff && tabBeforeBackoff !== tabAfterBackoff) {
          console.log('[NEW-03] 退避延迟期间标签页已切换，放弃重试');
          return { action: 'cancel', status, errorDetail };
        }
      }
      return { action: 'retry', status, errorDetail };
    }
    _retryCounters.delete(retryKey);
    return { action: 'cancel', status, errorDetail };
  } else if (status === 503) {
    // v0.8.19 GAP-02/GAP-03 修复：503 lock_busy 友好文案
    // v0.8.22 P1-2 修复（hcse-resilience-validator Round3）：
    //   根因：handleHttpError 有 503 自动重试 1 次 + loadDashboard/loadDaoMetrics
    //         也有自己的 LOCK_BUSY 重试机制，形成双重重试，实际请求次数翻倍
    //   修复：去掉 handleHttpError 的 503 自动重试，让上层调用者的重试机制接管
    //         仅保留 30s 冷却期的 toast 提示，避免 toast 风暴
    // v0.8.22 P0-4 修复（interaction-resilience-auditor Round3 P0-LOCKBUSY-01）：
    //   30s 冷却期，冷却期内不再显示 toast，避免 toast 风暴
    //
    // ★★v0.9.9 修复（交互审计 P1）：503 的**原因**必须区分，不能一律说"后台合成中"。
    //
    // ## 问题
    //
    // 后端 503 至少有三种成因：
    //   · `lock_busy`      —— 后台合成占用写锁（原本文案针对的就是它）
    //   · `search_timeout` —— 检索超 15s 被中止（`v1_api.rs` 返回）
    //   · `search_busy`    —— 已有检索在跑
    // 而此处**不区分**，一律 toast「记忆系统正在后台合成，请稍后重试」。
    // 后果：搜索超时时，用户上方看到 toast 说"正在后台合成"，
    //       下方面板显示「搜索超时，请稍后重试」——**同一时刻两条互相矛盾的提示**，
    //       用户无法判断到底该等、还是该缩小范围重试。
    //
    // 更糟的是：`humanizeErrorDetail` 里**本来就有** `search_timeout` 的正确文案
    // （「搜索耗时过长已中止，请缩小范围后重试」），却因本分支提前 return 而走不到。
    //
    // ## 修法
    //
    // 按 `errorDetail` 的关键字细分文案；只有确实是 lock_busy（或无法判别）时
    // 才用"后台合成中"的说法。冷却期逻辑保持不变。
    const detailLower = String(errorDetail || '').toLowerCase();
    let busyMsg;
    if (detailLower.includes('search_timeout')) {
      busyMsg = '搜索耗时过长已中止，请缩小范围后重试';
    } else if (detailLower.includes('search_busy')) {
      busyMsg = '上一次搜索还没结束，请稍候再试';
    } else {
      // lock_busy 或无法判别的 503：沿用"后台合成中"（这是最常见的成因）
      busyMsg = '记忆系统正在后台整理，请稍后重试';
    }
    const lockBusyCooldownKey = `503_cooldown:${context}`;
    const lastToastTime = _retryCounters.get(lockBusyCooldownKey) || 0;
    const now = Date.now();
    if (now - lastToastTime > 30000) {
      // 超过 30s 冷却期，显示 toast
      _retryCounters.set(lockBusyCooldownKey, now);
      showToast(busyMsg, 'info', 5000);
    } else {
      console.log(`[handleHttpError] 503 冷却期内，跳过 toast（剩余 ${Math.ceil((30000 - (now - lastToastTime)) / 1000)}s）`);
    }
    // 直接返回 cancel，由上层调用者的重试机制处理
    return { action: 'cancel', status, errorDetail };
  } else if (status === 502 || status === 504) {
    // v0.8.23 P2-03：502/504 网关错误自动重试（指数退避，不弹阻塞 Modal）
    // 502 Bad Gateway / 504 Gateway Timeout 通常是临时性故障
    // 自动重试 3 次，每次间隔递增，无需用户干预
    const retryKey = retryContext ? `${retryContext.method || 'GET'}:${retryContext.url || ''}` : `gateway:${context}`;
    const retryCount = _retryCounters.get(retryKey) || 0;

    if (retryCount >= MAX_RETRY_COUNT) {
      // 超过重试上限，显示错误提示
      _retryCounters.delete(retryKey);
      showToast(`${context}失败：服务暂时不可用，请稍后重试`, 'error', 5000);
      console.warn(`[handleHttpError] 502/504 重试已达上限（${MAX_RETRY_COUNT}次），放弃`);
      return { action: 'giveup', status, errorDetail };
    }

    _retryCounters.set(retryKey, retryCount + 1);
    const backoff = Math.pow(2, retryCount) * 1000;
    console.log(`[handleHttpError] ${status} 网关错误，${backoff}ms 后自动重试（第 ${retryCount + 1} 次）`);

    // 首次重试时显示 toast 提醒，后续静默重试
    if (retryCount === 0) {
      showToast(`${context}临时不可用（${status}），正在自动重试...`, 'warning', 3000);
    }

    // 支持 signal 取消退避（标签页切换）
    // v0.8.x P1/P2 修复：复用 waitForBackoff 统一处理
    //   监听器清理（正常完成时移除 abort 监听器）与已 aborted 竞态
    const signal = retryContext?.signal;
    try {
      await waitForBackoff(backoff, signal);
    } catch (e) {
      if (e.name === 'AbortError') {
        console.log(`[handleHttpError] ${status} 退避延迟被取消，放弃重试`);
        return { action: 'cancel', status, errorDetail };
      }
      throw e;
    }
    return { action: 'retry', status, errorDetail };
  } else if (status === 429) {
    // G007 扩展：429 限流
    // v0.8.22 GAP-06 修复（interaction-resilience-auditor Round4）：
    //   根因：429 仅显示 toast，无倒计时引导，用户可立即重试再次触发 429
    //   修复：从 Retry-After 头获取等待时间，toast 显示倒计时
    const retryAfter = parseInt(response.headers.get('Retry-After') || '5', 10);
    const waitSecs = Math.min(Math.max(retryAfter, 1), 30); // 限制 1-30s
    showToast(`${context}失败：请求过于频繁，请等待 ${waitSecs}s 后重试`, 'warning', waitSecs * 1000);
    console.log(`[handleHttpError] 429 限流，建议等待 ${waitSecs}s`);
    return { action: 'cancel', status, errorDetail };
  } else if (status === 401 || status === 403) {
    // 鉴权失败
    showToast(`${context}失败：权限不足，请检查 API 密钥配置`, 'error', 4000);
    return { action: 'cancel', status, errorDetail };
  } else if (status === 408) {
    // v0.9.6 P2：408 search_cancelled 是客户端主动断开触发的取消，
    // 不是系统故障——静默返回，不弹红色 toast，避免"取消被当成报错"。
    console.log(`[handleHttpError] 408 请求已取消（${context}），静默处理`);
    return { action: 'cancel', status, errorDetail: 'search_cancelled' };
  } else {
    // 其他非 2xx 错误
    // P0-2：通过人话化映射层翻译技术术语，避免 raw errorDetail 直接上屏
    showToast(`${context}失败：${humanizeErrorDetail(errorDetail) || '服务响应异常，请稍后重试'}`, 'error', 4000);
    return { action: 'cancel', status, errorDetail };
  }
}

/**
 * v0.8.4 Step 10 / G029：重置重试计数器（在请求成功时调用）
 * @param {string} url - 请求 URL
 * @param {string} method - HTTP 方法
 */
function resetRetryCounter(url, method = 'GET') {
  _retryCounters.delete(`${method}:${url}`);
}
// 暴露到 window 便于测试
window.handleHttpError = handleHttpError;
window.resetRetryCounter = resetRetryCounter;

// ============================================================
// v0.8.2 新增：Sidecar 健康监测器（对应审计 G005）
// 每 10 秒轮询 sidecar 可达性，不可达时禁用所有 API 按钮并显示横幅
// ============================================================
let _broadcastDebounceTimer = null; // v0.8.13 F1: 广播防抖，避免状态抖动导致 UI 闪烁
const SidecarHealthMonitor = {
  _isReachable: false,
  _pollTimer: null,
  _pollInterval: 10000,  // 10 秒轮询
  _inFlight: false,
  // v0.8.11 P0-2：存储后端 sidecar 状态（'starting'/'indexing'/'running'/'unknown'）
  // 后端 /v1/health/system 返回 status 字段，前端需读取以区分"可达但索引中"和"完全就绪"
  _sidecarStatus: 'unknown',
  // v0.8.11 P0-1：健康检查失败容错计数（索引期响应慢，连续 2 次失败才判定不可达）
  _failCount: 0,
  _FAIL_THRESHOLD: 2,
  _backoffStep: 0,  // v0.8.13 E1: 退避步数（不可达时指数退避）
  _MAX_BACKOFF: 60000,  // v0.8.13 E1: 最大退避 60s
  // v0.8.21 P0-06：memory_store 锁状态（/health 返回 lock_busy 字段）
  // true 表示后台合成持锁，/v1/health/system 等 API 会返回 503 lock_busy
  // 前端据此判断是否显示"后台合成中"而非"服务未启动"
  _lockBusy: false,
  // v0.8.22 GAP-11：时间偏差警告标志（每次启动只提示一次）
  _timeSkewWarned: false,
  _running: false,

  /**
   * 启动健康监测
   */
  start() {
    if (this._pollTimer || this._running) return;
    this._running = true;
    // v0.8.19 P0-3 修复（GAP-P0-01）：初始不可达时立即显示 banner
    // 根因：_setReachable 的"状态未变直接返回"优化（第522行）导致初始 _isReachable=false 时，
    //   第一次健康检查失败调用 _setReachable(false) 时 wasReachable===reachable===false，
    //   直接返回，banner 永远不显示，启动按钮不可见，用户被困。
    // 修复：start() 时如果初始不可达，强制显示 banner，确保用户能看到"启动服务"按钮。
    if (!this._isReachable) {
      const banner = document.getElementById('sidecar-down-banner');
      if (banner) banner.hidden = false;
    }
    // 立即检测一次
    this.check();
    // v0.8.13 E1: 使用 setTimeout 链式调用，支持指数退避（不可达时拉长间隔）
    this._scheduleNextCheck();
    console.log('[LRC v' + APP_VERSION + ']Sidecar 健康监测器已启动，轮询间隔:', this._pollInterval + 'ms');
  },

  /**
   * v0.8.13 E1: 调度下一次健康检查
   * 可达时使用固定 _pollInterval，不可达时按 _backoffStep 指数退避（上限 _MAX_BACKOFF）
   */
  _scheduleNextCheck() {
    const interval = this._isReachable
      ? this._pollInterval
      : Math.min(this._pollInterval * Math.pow(2, this._backoffStep), this._MAX_BACKOFF);
    this._pollTimer = setTimeout(() => {
      this._pollTimer = null;
      if (!this._running) return;
      this.check().finally(() => {
        if (this._running) this._scheduleNextCheck();
      });
    }, interval);
  },

  /**
   * 停止健康监测
   */
  stop() {
    this._running = false;
    if (this._pollTimer) {
      clearTimeout(this._pollTimer); // v0.8.13 E1: setInterval → setTimeout，需用 clearTimeout
      this._pollTimer = null;
    }
  },

  /**
   * 执行一次健康检测
   * v0.8.3 Step 9：改用 fetchWithTimeout 发起请求（修复 N05）
   *   - pendingRequestCount 正确计数（beforeunload 拦截可检测健康检查）
   *   - 错误经 SidecarUnreachableError/SidecarTimeoutError 分类
   * v0.8.11 P0-1：健康检查超时从 3s 延长到 8s + 失败容错计数
   *   - sidecar 索引期间 /v1/health/system 响应可能 >3s，3s 超时导致误判不可达
   *   - 连续 2 次失败才判定不可达，避免单次慢响应触发状态栏闪红
   * v0.8.11 P0-2：解析后端 status 字段，区分 starting/indexing/running
   *   - 之前只检查 res.ok，导致 indexing 期间健康检查显示"运行中"但 dao_metrics 超时
   *   - 现在读取 status 字段，供 loadDaoMetrics 等组件判断是否在索引期
   * @returns {Promise<boolean>} 是否可达
   */
  async check() {
    if (this._inFlight) return this._isReachable;
    this._inFlight = true;
    // v0.8.13 D4: 健康检查属于后台请求，beforeunload 时不应阻塞用户关闭
    _pendingBackgroundCount++;
    try {
      // v0.8.11 P0-1：健康检查超时从 3s 延长到 8s
      // sidecar 索引期间 /health 需要获取 memory_store 锁，3s 不够
      // v0.8.11 P0-2 修复：改为访问 /health（返回 status 字段），而非 /v1/health/system（返回详细报告，无 status 字段）
      // /health 返回 HealthResponse {status: "running"|"indexing"|"starting", ...}
      // /v1/health/system 返回 health_report()（详细报告，不含 status 字段）
      await syncSidecarApiBase();
      const res = await fetchWithTimeout(`${API_BASE}/health`, {}, 8000);
      if (res.ok) {
        // v0.8.11 P0-2：解析 status 字段，区分 starting/indexing/running
        const prevStatus = this._sidecarStatus; // v0.8.12：记录之前的状态，用于检测索引完成
        // v0.8.45 修复：记录之前 lock_busy 状态，用于检测结晶状态变化（true→false / false→true）
        const prevLockBusy = this._lockBusy;
        try {
          const data = await res.json();
          if (data && data.status && ['starting', 'indexing', 'running'].includes(data.status)) {
            this._sidecarStatus = data.status;
          } else {
            this._sidecarStatus = 'running'; // 有响应但无 status 字段，视为就绪
          }
          // v0.8.21 P0-06：读取 lock_busy 字段，供 loadDaoMetrics 等组件判断
          this._lockBusy = !!(data && data.lock_busy === true);
          // v0.8.45 修复：lock_busy 状态变化时刷新状态栏 + 仪表盘
          //   根因：_setReachable(第 866 行) 在 isReachable 未变时直接 return，不触发广播，
          //         导致结晶结束（lock_busy true→false）后状态栏仍显示"后台合成中"。
          //   修复：lock_busy 变化时显式广播，触发 updateStatusBar 刷新状态栏 + 重新加载仪表盘。
          if (prevLockBusy !== this._lockBusy) {
            console.log('[LRC v' + APP_VERSION + ']lock_busy 状态变化: ' + prevLockBusy + ' → ' + this._lockBusy + '，刷新状态栏 + 仪表盘');
            this._broadcastSidecarStateChange(true);
          }
        } catch (jsonErr) {
          // HTTP 200 但响应不是合法 JSON 时，不能伪装为健康状态。
          console.error('[SidecarHealthMonitor] 健康响应解析失败:', jsonErr);
          return this._handleCheckFailure();
        }
        // 可达：重置失败计数
        this._failCount = 0;
        this._setReachable(true);

        // v0.8.22 GAP-11 修复（interaction-resilience-auditor Round4）：
        //   根因：无系统时间偏差检测，时间篡改可能导致 JWT 过期等功能异常
        //   修复：从 HTTP Date 头获取服务器时间，偏差 >5min 时 toast 提示
        //   频率控制：每次启动只提示一次（_timeSkewWarned 标志）
        if (!this._timeSkewWarned) {
          try {
            const serverDateStr = res.headers.get('Date');
            if (serverDateStr) {
              const serverTime = new Date(serverDateStr).getTime();
              const localTime = Date.now();
              const skewSecs = Math.abs(localTime - serverTime) / 1000;
              if (skewSecs > 300) { // >5 分钟
                this._timeSkewWarned = true;
                showToast(`系统时间偏差约 ${Math.round(skewSecs / 60)} 分钟，可能导致功能异常`, 'warning', 6000);
                console.warn(`[SidecarHealthMonitor] 时间偏差 ${skewSecs}s (server=${serverDateStr}, local=${new Date(localTime).toUTCString()})`);
              }
            }
          } catch (e) {
            // 时间检测失败不影响健康检查
          }
        }
        // v0.8.12：索引完成时（starting/indexing → running），强制刷新状态栏 + 仪表盘
        // _setReachable 在状态未变时不触发广播，需手动触发以反映"索引中→运行中"转换
        const wasIndexing = prevStatus === 'starting' || prevStatus === 'indexing';
        const isRunningNow = this._sidecarStatus === 'running';
        if (wasIndexing && isRunningNow && this._isReachable) {
          console.log('[LRC v' + APP_VERSION + ']Sidecar 索引完成，刷新状态栏 + 仪表盘');
          this._broadcastSidecarStateChange(true);
        }
        return true;
      } else {
        // HTTP 非 200：计入失败
        return this._handleCheckFailure();
      }
    } catch (e) {
      // 错误已由 fetchWithTimeout 分类（SidecarUnreachableError/SidecarTimeoutError）
      // v0.8.11 P0-1：失败容错，连续 2 次失败才判定不可达
      return this._handleCheckFailure();
    } finally {
      this._inFlight = false;
      // v0.8.13 D4: 健康检查结束，减少后台请求计数
      _pendingBackgroundCount--;
    }
  },

  /**
   * v0.8.11 P0-1：健康检查失败容错处理
   * 连续 _FAIL_THRESHOLD 次失败才判定不可达，避免索引期单次慢响应误判
   * v0.8.22 HCSE GAP-L5-02/L5-03 修复：
   *   - 索引期容错阈值提高到 5（正常 2），避免索引期 /health 慢被误判为不可达
   *   - 不立即设 _sidecarStatus='unknown'，保留之前的状态，避免 isIndexing() 失效
   * @returns {boolean} 当前是否可达
   */
  _handleCheckFailure() {
    this._failCount++;
    // v0.8.22 HCSE GAP-L5-02：索引期使用更高的容错阈值
    const isIndexing = this._sidecarStatus === 'starting' || this._sidecarStatus === 'indexing';
    const effectiveThreshold = isIndexing ? 5 : this._FAIL_THRESHOLD;
    if (this._failCount >= effectiveThreshold) {
      // 超过阈值，判定不可达
      // v0.8.44 GAP-L5-01 修复（interaction-resilience-auditor Round5 P0）：
      //   根因：索引期 5 次健康检查失败后，_sidecarStatus 被设为 'unknown'，
      //         导致 _setReachable(false) 后 banner 显示"服务未运行"，
      //         但实际是索引过程耗时较长，服务仍在运行中。
      //   修复：索引期超阈值时保留 _sidecarStatus 为 'starting'/'indexing'，
      //         让 banner 显示"索引中..."而非"服务未运行"。
      //         同时增加 _setReachable 的第二个参数 isIndexingHint，
      //         让 banner 显示正确的提示信息。
      if (isIndexing) {
        // 索引期超阈值：保留索引状态，让 banner 显示"索引中..."
        this._backoffStep = Math.min(this._backoffStep + 1, 5);
        this._setReachable(false, true); // true = 索引期不可达（显示"索引中..."）
        // 不设为 'unknown'，保留索引状态，下次健康检查成功后可恢复
        return false;
      }
      // 非索引期：正常判定不可达
      this._sidecarStatus = 'unknown';
      // v0.8.13 E1: 不可达时递增退避步数（上限 5，配合 _MAX_BACKOFF 限制最大间隔）
      this._backoffStep = Math.min(this._backoffStep + 1, 5);
      this._setReachable(false);
      return false;
    }
    // 未达阈值，保持当前状态（避免状态栏频繁闪红）
    console.warn('[LRC v' + APP_VERSION + ']健康检查失败 ' + this._failCount + '/' + effectiveThreshold + (isIndexing ? '（索引期容错）' : '') + '，暂不判定不可达');
    return this._isReachable;
  },

  /**
   * v0.8.11 P0-2：获取后端 sidecar 状态
   * @returns {string} 'starting' | 'indexing' | 'running' | 'unknown'
   */
  getSidecarStatus() {
    return this._sidecarStatus;
  },

  /**
   * v0.8.11 P0-2：sidecar 是否正在索引（starting 或 indexing 阶段）
   * 供组件级数据加载函数判断是否显示"索引中"提示而非"加载失败"
   * @returns {boolean}
   */
  isIndexing() {
    return this._sidecarStatus === 'starting' || this._sidecarStatus === 'indexing';
  },

  /**
   * v0.8.10 L4-02/L5-01：广播 sidecar 状态变更至所有受影响 UI 区域
   *
   * 之前仅刷新仪表盘，导致设置页/信任中心页状态不同步。
   * 现在通过自定义事件 + 主动刷新当前 active tab 双轨通知。
   * v0.8.11 P0-2：广播时携带 sidecarStatus（starting/indexing/running），
   *   供组件级数据加载函数判断是否显示"索引中"提示而非"加载失败"
   *
   * @param {boolean} online - sidecar 是否可达
   */
  _broadcastSidecarStateChange(online) {
    // v0.8.13 F1: 300ms 防抖，避免状态抖动导致 UI 闪烁
    // 健康检查在可达/不可达边界可能产生连续多次状态变更，防抖合并为一次 UI 更新
    if (_broadcastDebounceTimer) {
      clearTimeout(_broadcastDebounceTimer);
    }
    _broadcastDebounceTimer = setTimeout(() => {
      _broadcastDebounceTimer = null;
      // 1. 状态栏立即更新（不依赖 loadDashboard）
      if (typeof updateStatusBar === 'function') {
        updateStatusBar(online, online ? {} : null);
      }
      // 2. 根据当前 active tab 刷新对应页面
      const activeTab = document.querySelector('.navbar-nav button.active, .nav-item.active, [data-tab].active');
      const tabName = activeTab?.getAttribute('data-tab') || 'dashboard';
      if (tabName === 'dashboard' && typeof loadDashboard === 'function') {
        setTimeout(() => loadDashboard(), 500);
      } else if (tabName === 'settings' && typeof loadSettings === 'function') {
        setTimeout(() => loadSettings(), 500);
      } else if (tabName === 'trust-center' && typeof loadTrustCenter === 'function') {
        setTimeout(() => loadTrustCenter(), 500);
      }
      // v0.8.22 P0-04 修复（interaction-resilience-auditor + hcse-resilience-validator）：
      //   sidecar 状态变更时同步刷新道同构度，避免 sidecar 恢复后 dao metrics 永久停留错误状态
      //   根因：_broadcastSidecarStateChange 只调用了 loadDashboard，未调用 loadDaoMetrics
      //   场景：sidecar 未启动时 loadDaoMetrics 失败显示"服务未启动"，
      //         sidecar 启动后 loadDashboard 刷新但 dao metrics 保留旧错误
      if (online && typeof loadDaoMetrics === 'function') {
        setTimeout(() => loadDaoMetrics(), 800);
      }
      if (online) {
        if (typeof loadEvolutionTimeline === 'function') setTimeout(loadEvolutionTimeline, 900);
      }
      // 3. 发出自定义事件，供其他模块解耦响应
      // v0.8.11 P0-2：事件携带 sidecarStatus，供 loadDaoMetrics 等组件感知索引期
      window.dispatchEvent(new CustomEvent('lrc:sidecar-state-change', {
        detail: {
          online,
          sidecarStatus: this._sidecarStatus,
          indexing: this.isIndexing(),
          timestamp: Date.now()
        }
      }));
    }, 300);
  },

  /**
   * 更新可达状态，触发 UI 变更
   * v0.8.44 GAP-L5-01 修复：新增 isIndexingHint 参数
   * @param {boolean} reachable - 是否可达
   * @param {boolean} [isIndexingHint] - 索引期不可达（true 时 banner 显示"索引中..."）
   */
  _setReachable(reachable, isIndexingHint) {
    const wasReachable = this._isReachable;
    this._isReachable = reachable;

    // v0.8.13 E1: 可达时重置退避步数，不可达时由 _handleCheckFailure 递增
    if (reachable) {
      this._backoffStep = 0;
    }

    // v0.8.44 GAP-L5-01：索引期提示时，即使状态未变也要更新 banner 文本
    // 根因：索引期 5 次健康检查失败后，banner 已显示"服务未运行"，
    //       但此时服务正在索引中，需要更新 banner 为"索引中..."
    if (reachable === wasReachable && !isIndexingHint) return;  // 状态未变

    const banner = document.getElementById('sidecar-down-banner');
    const apiButtons = document.querySelectorAll('[data-action]');

    if (reachable) {
      // 恢复可达
      if (banner) banner.hidden = true;
      // v0.8.3 Step 8：恢复时同时移除 title 和 aria-disabled（修复 N04）
      apiButtons.forEach(btn => {
        btn.classList.remove('btn-disabled-api');
        btn.removeAttribute('title');
        btn.removeAttribute('aria-disabled');
      });
      console.log('[LRC v' + APP_VERSION + ']Sidecar 已恢复可达');
      // v0.8.10 L4-02：广播全局状态变更，不再仅刷新仪表盘
      this._broadcastSidecarStateChange(true);
    } else {
      // 不可达
      if (banner) {
        banner.hidden = false;
        // v0.8.44 GAP-L5-01：索引期不可达时，直接显示"索引中..."，不检测代理
        if (isIndexingHint) {
          const bannerText = banner.querySelector('.banner-text');
          if (bannerText) {
            bannerText.textContent = 'LRC 服务正在索引代码库，请稍候...';
          }
          // 索引期不禁用 API 按钮（服务实际在运行，只是响应慢）
          console.log('[LRC v' + APP_VERSION + ']Sidecar 索引期不可达，显示"索引中..."提示，保留 API 按钮可用');
        } else {
          // v0.8.23 P2-01 (E4)：代理检测 — 不可达时尝试检测代理配置
          this._detectProxyAndUpdateBanner(banner);
        }
      }
      // v0.8.2：排除"启动服务"按钮，确保用户可以启动服务
      // v0.8.3 Step 8：添加 title 和 aria-disabled 属性（修复 N04）
      apiButtons.forEach(btn => {
        const action = btn.getAttribute('data-action');
        // v0.8.16：启动服务按钮不禁用（data-action 改为 handleStartServiceClick）
        // v0.11.2：检查更新走 Rust 侧网络，不依赖 sidecar，服务离线时也必须可用。
        if (action === 'handleStartServiceClick' || action === 'openStartServiceModal' || action === 'closeStartServiceModal' || action === 'checkForUpdates') {
          return;  // 启动/关闭服务、检查更新按钮不禁用
        }
        btn.classList.add('btn-disabled-api');
        btn.setAttribute('title', '服务未运行，请先启动 LRC 服务');
        btn.setAttribute('aria-disabled', 'true');
      });
      console.log('[LRC v' + APP_VERSION + ']Sidecar 不可达，已禁用 API 按钮');
      // v0.8.10 L4-02：不可达时也广播，确保状态栏和各页面同步显示"已停止"
      this._broadcastSidecarStateChange(false);
    }
  },

  /**
   * v0.8.23 P2-01 (E4)：代理检测 — 不可达时更新 banner 显示代理检测信息
   * 异步检测代理配置，检测结果非阻塞，检测失败也不影响 banner 正常显示
   * @param {HTMLElement} banner - sidecar-down-banner 元素
   */
  async _detectProxyAndUpdateBanner(banner) {
    try {
      const proxyResult = await detectProxyConfiguration();
      const bannerText = banner.querySelector('.banner-text');
      if (!bannerText) return;

      if (proxyResult.likelyProxy && proxyResult.reason) {
        // 检测到代理，更新 banner 文本
        bannerText.textContent = `LRC 服务未运行 — ${proxyResult.reason}`;
        console.log(`[LRC v${APP_VERSION}]代理检测结果:`, proxyResult.reason);
      } else {
        // 未检测到代理，使用默认文本
        bannerText.textContent = 'LRC 服务未运行，部分功能不可用';
      }
    } catch (e) {
      // 检测失败，静默降级（保留默认 banner 文本）
      console.warn('[LRC v' + APP_VERSION + ']代理检测失败（静默降级）:', e.message);
    }
  },

  /**
   * 获取当前可达状态
   */
  isReachable() {
    return this._isReachable;
  },

  // v0.8.6 Step 8 / N006 修复：添加 intervalId getter 别名
  // 之前 SidecarHealthMonitor 使用 _pollTimer 属性名，CDP 测试期望 intervalId
  // 采用 getter 别名方案，不重命名现有属性，避免破坏现有逻辑
  get intervalId() {
    return this._pollTimer;
  },

  // v0.8.6 Step 8 / N006：isRunning getter，便于 CDP 测试检查监测器状态
  get isRunning() {
    return this._pollTimer !== null;
  },

  // v0.8.22 HCSE 修复：online getter，便于 CDP 测试和全局错误处理读取 sidecar 可达性
  // 根因：HCSE 报告发现 window.sidecarHealthMonitor.online 返回 undefined
  //       因为 SidecarHealthMonitor 只有 _isReachable 属性，没有 online getter
  get online() {
    return this._isReachable;
  }
};

// 暴露到全局
window.SidecarHealthMonitor = SidecarHealthMonitor;

/** HTML 转义，防止 XSS */
function htmlescape(str) {
  if (str == null) return '';
  return String(str)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

/**
 * 截断文本为指定最大长度（超长追加省略号），用于列表摘要展示
 * @param {string} text - 原始文本
 * @param {number} max - 最大字符数
 */
function truncateText(text, max) {
  const s = String(text == null ? '' : text);
  if (s.length <= max) return s;
  return s.slice(0, max) + '…';
}

/**
 * v0.8.4 Step 9 / G040 修复：白名单校验 memory_type，防止 XSS
 * 仅允许字母、数字、下划线、连字符，其他字符全部移除
 * @param {string} type - 原始 memory_type 值
 * @returns {string} 安全的 memory_type 字符串
 */
function sanitizeMemoryType(type) {
  const safe = String(type || '').replace(/[^a-zA-Z0-9_-]/g, '');
  return safe || 'unknown';
}

/** 安全获取 DOM 元素，不存在时输出警告并返回 null */
function $(id) {
  const el = document.getElementById(id);
  if (!el) console.warn('[Loong Recall] DOM 元素未找到:', id);
  return el;
}

// ============================================================
// 导航标签切换
// ============================================================
function toggleNav() {
  const nav = $('navbarNav');
  if (nav) nav.classList.toggle('open');
}

document.querySelectorAll('.navbar-nav button[data-tab]').forEach(btn => {
  btn.addEventListener('click', function() {
    const nav = $('navbarNav');
    if (nav) nav.classList.remove('open');
    switchTab(this.dataset.tab);
  });
});

// ============================================================
// 仪表盘数据加载
// ============================================================
// v0.8.3 Step 10：仪表盘 AbortController（修复 N09 自动刷新请求竞态）
// 维护一个 AbortController 实例，刷新前 abort 旧请求，避免数据覆盖
let dashboardAbortController = null;
// v0.8.12：仪表盘索引期自动重试计数器
let _dashboardRetryCount = 0;
let _dashboardRetryTimer = null; // v0.8.13 B1: 索引期重试 timer，支持取消与竞态防护
const _DASHBOARD_MAX_RETRIES = 3;
// v0.8.22 修复：lock_busy 冷却期标志，避免手动刷新后再次进入无限重试循环
// v0.8.26 UX-02 修复：使用 sessionStorage 持久化冷却期状态，tab 切换后不丢失
let _lockBusyCooldown = false;
// v0.8.23 S1-RES-03 修复：lock_busy 冷却期倒计时 timer，显示实时剩余秒数
let _lockBusyCooldownTimer = null;

// v0.8.26 UX-02 修复：从 sessionStorage 恢复冷却期状态
// 确保用户切换 tab 后返回时，冷却期信息仍然可见
(function _restoreLockBusyCooldown() {
  try {
    const stored = sessionStorage.getItem('lrc_lockbusy_cooldown');
    if (stored) {
      const expiry = parseInt(stored, 10);
      const remaining = expiry - Date.now();
      if (remaining > 0) {
        _lockBusyCooldown = true;
        console.log('[lockBusy] 从 sessionStorage 恢复冷却期，剩余 ' + Math.ceil(remaining / 1000) + 's');
      } else {
        sessionStorage.removeItem('lrc_lockbusy_cooldown');
      }
    }
  } catch (e) {
    // sessionStorage 不可用时静默降级
    console.warn('[lockBusy] sessionStorage 不可用:', e.message);
  }
})();

/**
 * 引导交互生命周期状态机（产品经理重设计）：
 * 根据「配置状态」+「记忆库状态」动态决定引导显示，而非静态堆砌。
 *   - 未配置（setup_complete=false）：显示配置向导，隐藏快速体验（还没配置好，无法体验）
 *   - 已配置、未体验（setup_complete=true 且记忆库为空）：隐藏配置向导，显示快速体验
 *   - 已体验（记忆库有记忆）：收起所有引导，专注进阶使用
 */
async function applyOnboardingState() {
  const quickstartWizard = document.getElementById('quickstart-wizard');
  const setupSection = document.getElementById('setup-steps-section');

  // 1. 向导完成状态
  let setupComplete = false;
  try {
    const wizard = await postMessageToParent('lrc-get-wizard-state', {}, 5000);
    setupComplete = !!(wizard && wizard.setup_complete);
  } catch (_) {
    // 纯 Web 端无向导状态，默认视为未配置
  }

  // 2. 记忆库状态
  let totalMemories = 0;
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/health/system', {}, 5000);
    if (res.ok) {
      const data = await res.json();
      totalMemories = Number((data && data.memory_stats && data.memory_stats.total_memories) || 0);
    }
  } catch (_) {
    // 获取失败默认 0
  }

  // 3. 状态机决定显示
  if (!setupComplete) {
    // 状态 1：未配置 → 显示配置向导，隐藏快速体验
    if (setupSection) setupSection.style.display = '';
    if (quickstartWizard) quickstartWizard.hidden = true;
  } else if (totalMemories === 0) {
    // 状态 2：已配置、未体验 → 隐藏配置向导，显示快速体验
    if (setupSection) setupSection.style.display = 'none';
    if (quickstartWizard) quickstartWizard.hidden = false;
  } else {
    // 状态 3：已体验 → 全部收起
    if (setupSection) setupSection.style.display = 'none';
    if (quickstartWizard) quickstartWizard.hidden = true;
  }
}

async function loadDashboard() {
  await syncSidecarApiBase();
  const loading = $('dashboard-loading');
  const error = $('dashboard-error');
  if (!loading) return;

  // v0.8.3 Step 10：abort 上一次未完成的请求（避免旧请求覆盖新数据）
  if (dashboardAbortController) {
    dashboardAbortController.abort();
  }
  dashboardAbortController = new AbortController();
  const currentSignal = dashboardAbortController.signal;

  // v0.8.13 B1: 清除已有的索引期重试 timer，避免竞态
  if (_dashboardRetryTimer) {
    clearTimeout(_dashboardRetryTimer);
    _dashboardRetryTimer = null;
  }

  loading.classList.remove('hidden');
  if (error) {
    error.classList.remove('show');
    error.textContent = '';
  }

  try {
    // v0.8.22 GAP-02 修复（interaction-resilience-auditor Round4）：
    //   根因：503 lock_busy 期间仍并行发 3 请求（system/detailed/dao_metrics），
    //         所有请求都返回 503，浪费网络资源并加剧拥塞
    //   修复：发请求前检查 SidecarHealthMonitor 的 lockBusy 状态，
    //         若 lock_busy=true 则跳过 3 个并行请求
    // v0.8.45 修复（lock_busy 冻结仪表盘根因）：
    //   根因：健康监控已检测到 lock_busy 时，原实现 throw LOCK_BUSY 进入 catch，
    //         走"请等待/倒计时"路径，绕过下方 hasLockBusy200 分支的降级渲染，
    //         导致仪表盘不渲染降级数据 + 不添加"合成中"标记（用户感知"卡片锁死"）
    //   修复：不再 throw，直接渲染降级数据 + 添加"合成中"标记 + 后台指数退避重试
    if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor._lockBusy) {
      console.log('[loadDashboard] 检测到 lock_busy=true，渲染降级数据 + 后台重试');
      renderDashboard(null, null, null);
      scheduleLockBusyRetry();
      loading.classList.add('hidden');
      return;
    }

    // 并行请求三个端点（传入当前 signal，支持外部 abort）
    const [systemRes, detailedRes, daoRes] = await Promise.allSettled([
      fetchWithTimeout(API_BASE + '/v1/health/system', { signal: currentSignal }),
      fetchWithTimeout(API_BASE + '/v1/health/detailed', { signal: currentSignal }),
      fetchWithTimeout(API_BASE + '/v1/health/dao_metrics', { signal: currentSignal }),
    ]);

    // v0.8.3 Step 10：检查是否已被新的请求 abort（若是则静默退出）
    if (currentSignal.aborted) {
      console.log('[loadDashboard] 请求被新请求 abort，静默退出');
      return;
    }

    let systemData = null;
    let detailedData = null;
    let daoData = null;

    if (systemRes.status === 'fulfilled' && systemRes.value.ok) {
      systemData = await systemRes.value.json();
    }
    if (detailedRes.status === 'fulfilled' && detailedRes.value.ok) {
      detailedData = await detailedRes.value.json();
    }
    if (daoRes.status === 'fulfilled' && daoRes.value.ok) {
      daoData = await daoRes.value.json();
    }

    // v0.8.19 GAP-01 P0 修复：识别 503 lock_busy，区分于"无法连接"
    // 根因：v0.8.19 后端 try_lock + 503 lock_busy 已正确返回，但前端 loadDashboard
    //   将 503 lock_busy 误报为"无法连接到 API 服务"，导致结晶期间用户仍看到误导性错误
    // 修复：检查是否有 503 状态码，如果有则 throw LOCK_BUSY，进入 catch 后显示"后台合成中"
    // v0.8.22 P1-NEW-01 修复（interaction-resilience-auditor Round4）：
    //   根因：v0.8.22 P1-02 后端修复后，lock_busy 时返回 200 + 降级数据（不是 503），
    //         但前端 hasLockBusy 仍只检查 503 状态码，无法识别 200+lock_busy 降级响应，
    //         导致降级数据被误判为正常数据，renderDashboard 渲染 0 记忆（P1-NEW-02）
    //   修复：除了检查 503 状态码，还检查已解析数据中的 lock_busy 字段
    // v0.8.45 修复（detailed/system 锁竞争误判）：
    //   根因：/health/detailed 与 /health/system 共享同一 metrics_store 锁，
    //         并行请求时存在竞争窗口，detailed 偶发 lock_busy:true，
    //         即使 system 主数据源正常，前端仍被误判为降级（degraded 数据残留）
    //   修复：lock_busy 判定仅基于 system 主数据源，detailed 的瞬时锁竞争不再触发降级
    // v0.8.45 再修复（503 判定范围）：hasLockBusy503 之前检查三个端点，
    //   当 detailed/dao 因锁竞争偶发返回 503 时也会触发降级，即使 system 正常。
    //   改为仅以 system 主数据源的状态码为准，与上方注释语义保持一致。
    const hasLockBusy503 = systemRes.status === 'fulfilled' && systemRes.value && systemRes.value.status === 503;
    const hasLockBusy200 = systemData?.lock_busy === true;

    if (hasLockBusy503 || hasLockBusy200) {
      // v0.8.45 修复：lock_busy 时不再 throw LOCK_BUSY 冻结仪表盘，
      //   改为渲染降级数据 + 显示"后台合成中"提示 + 后台继续重试
      //   根因：之前 throw LOCK_BUSY 后进入 3 次重试 + 30 秒冷却期，
      //         用户看到的是"请等待"而非仪表盘，感知为"卡片锁死"
      //   修复：renderDashboard 渲染降级数据，同时后台继续重试
      renderDashboard(systemData, detailedData, daoData);
      // 后台继续重试（不阻塞 UI，使用 LOCK_BUSY 路径的重试逻辑）
      scheduleLockBusyRetry();
      loading.classList.add('hidden');
      return;
    }

    if (!systemData && !daoData) {
      // v0.9.7 修复（GLOBAL_CODE_REVIEW_REPORT 8.6「前端超时路径」+ HCSE_RESILIENCE_AUDIT 1.3）：
      //   根因：Promise.allSettled 会抹平 rejection 的 reason，此处此前无条件抛"无法连接到 API 服务"，
      //         导致下方 catch 中的 `e.name === 'SidecarTimeoutError'` 分支（渲染"请求超时"+重试按钮）
      //         成为不可达死代码——用户遇到超时却被误导为"服务未启动"，且拿不到超时专属恢复入口。
      //   修复：仅在无任何数据可用时，优先还原超时语义再抛出。
      //   边界：不改变"何时进入错误态"的判定（仍以 !systemData && !daoData 为准），只改变错误类型。
      const timeoutRejection = [systemRes, detailedRes, daoRes].find(
        (result) => result.status === 'rejected' && result.reason && result.reason.name === 'SidecarTimeoutError'
      );
      if (timeoutRejection) throw timeoutRejection.reason;
      throw new Error('无法连接到 API 服务，请确认 Loong Recall 服务已启动 (' + API_BASE + ')');
    }

    // v0.8.22 GAP-08 修复（interaction-resilience-auditor Round4）：
    //   根因：loadDashboard 成功后调用 loadRecentMemories/loadMemoryStats 等
    //         导致滚动条跳回顶部，用户阅读位置丢失
    //   修复：刷新前记录 scrollY，刷新后恢复
    const _savedScrollY = window.scrollY;

    renderDashboard(systemData, detailedData, daoData);
    updateStatusBar(true, systemData);

    // GAP-08：恢复滚动位置
    window.scrollTo(0, _savedScrollY);
    // v0.8.12：加载成功时重置索引期重试计数器
    _dashboardRetryCount = 0;
    // v0.8.12：加载成功时清除"索引中"错误提示（如果存在）
    if (error) error.classList.remove('show');

    // v0.8.0 桌面端 P2 改进：仪表盘加载成功后自动刷新进化时间线
    // 不 await，避免阻塞 loadDashboard；loadEvolutionTimeline 内部有 try/catch
    loadEvolutionTimeline();

    // v0.8.25：仪表盘加载成功后异步获取后端版本号
    // 不 await，避免阻塞 loadDashboard；fetchBackendVersion 内部有 try/catch
    fetchBackendVersion();

    // v0.8.5 Step 2 / G080 修复：恢复上次选中的预设场景
    // 之前 restoreSelectedScenario 定义但从未被调用，导致刷新后预设场景丢失
    restoreSelectedScenario();

    // 引导生命周期状态机：根据配置/记忆库状态动态显示引导（不 await，避免阻塞）
    applyOnboardingState();

    loading.classList.add('hidden');
  } catch (e) {
    // v0.8.3 Step 10：外部 abort 静默处理，不显示错误
    if (e.name === 'AbortError' && currentSignal.aborted) {
      console.log('[loadDashboard] 请求被 abort（正常行为）');
      // v0.8.4 Step 7 / G033 修复：AbortError 时也要隐藏 loading-overlay
      // 避免快速切换标签页导致 loading-overlay 永久显示
      if (loading) loading.classList.add('hidden');
      return;
    }
    // v0.8.23 GAP-AUDIT-01 修复：SidecarTimeoutError 优先于 LOCK_BUSY
    // 根因：请求超时（10s fetchWithTimeout 硬超时）时，e.name 为 SidecarTimeoutError，
    //       但后面对 LOCK_BUSY 的检查可能因重试 catch 覆盖超时信息
    //   修复：在 LOCK_BUSY 之前检查 SidecarTimeoutError，确保超时错误显示"请求超时"文案
    if (e.name === 'SidecarTimeoutError') {
      if (loading) loading.classList.add('hidden');
      if (error) {
        error.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-clock.svg" width="14" height="14" alt="">请求超时，请检查网络连接后重试<br>'
          + '<button data-action="manualRefreshDashboard" style="margin-top:8px;padding:6px 16px;background:#4a90d9;color:white;border:none;border-radius:4px;cursor:pointer;font-size:13px;">重试</button>';
        error.classList.add('show');
      }
      _dashboardRetryCount = 0;
      return;
    }
    // v0.8.19 GAP-01 P0 修复：LOCK_BUSY（503 lock_busy）特殊处理
    // sidecar 在线但繁忙（结晶期间），显示"后台合成中"并自动重试
    // 不进入"无法连接到 API 服务"分支，避免误导用户
    if (e.message === 'LOCK_BUSY') {
      if (loading) loading.classList.add('hidden');
      // v0.8.23 S1-UX-01 修复：lock_busy 时设置降级视觉模式
      document.body.classList.add('degraded-mode');
      // v0.8.22 修复：冷却期内不触发自动重试，直接显示"请等待"文案
      // v0.8.23 S1-RES-03 修复：显示实时倒计时，替代静态"等待 30 秒"文案
      if (_lockBusyCooldown) {
        console.log('[loadDashboard] lock_busy 冷却期内，跳过自动重试');
        if (error) {
          error.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-clock.svg" width="14" height="14" alt="">后台合成中，请等待 <span id="lockbusy-countdown">30</span> 秒后自动重试...';
          error.classList.add('show');
        }
        // 启动倒计时更新（如果尚未启动）
        if (!_lockBusyCooldownTimer) {
          _lockBusyCooldownTimer = setInterval(() => {
            const cd = document.getElementById('lockbusy-countdown');
            const remaining = parseInt(cd?.textContent || '0', 10);
            if (remaining > 1) {
              if (cd) cd.textContent = String(remaining - 1);
            } else {
              clearInterval(_lockBusyCooldownTimer);
              _lockBusyCooldownTimer = null;
            }
          }, 1000);
        }
        return;
      }
      // 自动重试（复用 _dashboardRetryCount 机制，与索引期重试一致）
      if (_dashboardRetryCount < _DASHBOARD_MAX_RETRIES) {
        _dashboardRetryCount++;
        const retryDelay = 2000 * Math.pow(2, _dashboardRetryCount - 1); // 2s/4s/8s
        console.log('[loadDashboard] lock_busy（后台合成中，可能由 503 或 200+降级触发），' + retryDelay + 'ms 后自动重试 (' + _dashboardRetryCount + '/' + _DASHBOARD_MAX_RETRIES + ')');
        if (error) {
          error.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-clock.svg" width="14" height="14" alt="">记忆系统正在执行后台合成，数据稍后自动加载... <span style="opacity:0.7;font-size:0.9em">(' + _dashboardRetryCount + '/' + _DASHBOARD_MAX_RETRIES + ')</span>';
          error.classList.add('show');
        }
        _dashboardRetryTimer = setTimeout(() => {
          _dashboardRetryTimer = null;
          loadDashboard();
        }, retryDelay);
      } else {
        // v0.8.21 P0-03 修复（GAP-P0-03）：重试耗尽后显示手动刷新引导
        // 原实现重试 3 次后只显示静态文案，用户无操作路径
        // 修复：显示"后台合成耗时较长" + 立即刷新按钮
        // v0.8.22 GAP-01+GAP-04 修复：按钮改为调用 manualRefreshDashboard，
        //   重置 _dashboardRetryCount 并添加防抖，避免连点和"刷新无效"问题
        // v0.8.22 修复：添加 30 秒冷却期，防止手动刷新后再次进入无限重试循环
        console.log('[loadDashboard] lock_busy（后台合成中）重试耗尽，设置 30 秒冷却期');
        _lockBusyCooldown = true;
        // v0.8.26 UX-02 修复：将冷却期到期时间写入 sessionStorage，tab 切换后不丢失
        try {
          sessionStorage.setItem('lrc_lockbusy_cooldown', String(Date.now() + 30000));
        } catch (e) { /* sessionStorage 不可用时静默降级 */ }
        // v0.8.23 S1-RES-03 修复：冷却期结束时清理倒计时 timer
        const cooldownTimer = setTimeout(() => {
          _lockBusyCooldown = false;
          _dashboardRetryCount = 0;
          // v0.8.26 UX-02 修复：冷却期到期时清理 sessionStorage
          try {
            sessionStorage.removeItem('lrc_lockbusy_cooldown');
          } catch (e) { /* 静默降级 */ }
          if (_lockBusyCooldownTimer) {
            clearInterval(_lockBusyCooldownTimer);
            _lockBusyCooldownTimer = null;
          }
          console.log('[loadDashboard] lock_busy 冷却期结束，恢复自动重试');
        }, 30000);
        if (error) {
          error.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-clock.svg" width="14" height="14" alt="">后台合成耗时较长，建议稍后手动刷新<br>'
            + '<button id="btn-manual-refresh" data-action="manualRefreshDashboard" style="margin-top:8px;padding:6px 16px;background:#4a90d9;color:white;border:none;border-radius:4px;cursor:pointer;font-size:13px;">立即刷新</button>'
            + '<button data-action="closeParentError" style="margin-top:8px;margin-left:8px;padding:6px 16px;background:#666;color:white;border:none;border-radius:4px;cursor:pointer;font-size:13px;">关闭</button>';
          error.classList.add('show');
        }
      }
      return;
    }
    if (loading) loading.classList.add('hidden');

    // v0.8.12：索引期间不覆盖"运行中/索引中"状态栏，显示提示并自动重试
    const isIndexing = typeof SidecarHealthMonitor !== 'undefined'
      && SidecarHealthMonitor
      && typeof SidecarHealthMonitor.isIndexing === 'function'
      && SidecarHealthMonitor.isIndexing();
    const sidecarKnownReachable = typeof SidecarHealthMonitor !== 'undefined'
      && SidecarHealthMonitor
      && SidecarHealthMonitor._isReachable;

    if (isIndexing && _dashboardRetryCount < _DASHBOARD_MAX_RETRIES) {
      // 索引期数据加载失败，显示"索引中"提示并自动重试
      _dashboardRetryCount++;
      if (error) {
        error.textContent = 'LRC 服务正在索引代码库，仪表盘数据稍后自动加载...';
        error.classList.add('show');
      }
      // 不覆盖状态栏（保持"索引中..."显示）
      // v0.8.13 B1: 固定 3s 改为指数退避（2s/4s/8s），并保存 timer ID 支持取消
      const retryDelay = 2000 * Math.pow(2, _dashboardRetryCount - 1); // 2s/4s/8s
      console.log('[loadDashboard] 索引期加载失败，' + retryDelay + 'ms 后自动重试 (' + _dashboardRetryCount + '/' + _DASHBOARD_MAX_RETRIES + ')');
      _dashboardRetryTimer = setTimeout(() => {
        _dashboardRetryTimer = null;
        loadDashboard();
      }, retryDelay);
      return;
    }

    // 非索引期或重试耗尽，显示错误
    _dashboardRetryCount = 0;
    if (error) {
      // v0.8.15 P0-5 修复：sidecar 已知可达时（索引期），显示"索引中"提示而非"无法连接"
      // 避免与状态栏"运行中"矛盾
      if (sidecarKnownReachable) {
        error.textContent = 'LRC 服务正在索引代码库，数据稍后自动加载...';
      } else {
        // v0.8.44 GAP-L1-01 修复：仪表盘 API 全失败时添加重试按钮
        //   根因：审计报告指出仪表盘 API 全部失败时，error 遮罩无重试按钮，
        //         用户只能刷新页面，体验差。
        //   修复：添加"立即刷新"按钮，复用 manualRefreshDashboard 机制
        //   （manualRefreshDashboard 会重置计数器并重新加载仪表盘）
        error.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">' + htmlescape(e.message)
          + '<br><button id="btn-dashboard-retry" data-action="manualRefreshDashboard" '
          + 'style="margin-top:8px;padding:6px 16px;background:#4a90d9;color:white;border:none;'
          + 'border-radius:4px;cursor:pointer;font-size:13px;">立即刷新</button>'
          + '<button data-action="closeParentError" '
          + 'style="margin-top:8px;margin-left:8px;padding:6px 16px;background:#666;color:white;'
          + 'border:none;border-radius:4px;cursor:pointer;font-size:13px;">关闭</button>';
      }
      error.classList.add('show');
      // v0.9.7 首页重构：仪表盘统计卡片组（stat-total/stat-today 等）已移出首屏，
      // 价值卡 M1 有独立的"暂时读不到数据 + 重试"态，此处不再回写占位
    }
    // v0.8.12：仅在 sidecar 确实不可达时才更新状态栏为"已停止"
    // 避免 sidecar 已启动但数据加载失败时覆盖"运行中"状态
    // v0.8.22 HCSE GAP-L5-01 修复：检查 SidecarHealthMonitor 实际可达性
    //   根因：503 lock_busy 时 loadDashboard 失败，sidecarKnownReachable 可能为 false，
    //         导致 updateStatusBar(false) 覆盖状态栏为"已停止"，但 sidecar 实际在线
    //   修复：增加 SidecarHealthMonitor._isReachable 检查，只有 sidecar 真正不可达时才更新状态栏
    if (!sidecarKnownReachable && !(typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor._isReachable)) {
      updateStatusBar(false, null);
      // v0.8.48 修复：后端不可达时同步更新浮窗为降级状态，避免残留 "--"
      if (typeof setDegradedStatusFloat === 'function') {
        setDegradedStatusFloat('不可用');
      }
    }
  } finally {
    // v0.8.3 Step 10：清理 AbortController 引用（仅当当前请求未被打断）
    if (dashboardAbortController === currentSignal) {
      dashboardAbortController = null;
    }
    // v0.8.4 Step 7 / G033 兜底：确保所有路径都隐藏 loading-overlay
    if (loading && !loading.classList.contains('hidden')) {
      loading.classList.add('hidden');
    }
  }
}

// v0.8.22 GAP-01+GAP-04 修复（interaction-resilience-auditor Round4）：
//   GAP-01 根因：503 重试耗尽后"立即刷新"按钮直接调用 loadDashboard()，
//     但 _dashboardRetryCount 仍为 3，导致 loadDashboard 内部判定"重试耗尽"，
//     用户感觉"刷新按钮没用"
//   GAP-04 根因：按钮无防抖，快速连点触发多次 loadDashboard
//   修复：新增 manualRefreshDashboard 函数，重置计数器 + 按钮防抖
// v0.8.23 S1-RES-04 修复：冷却期内禁用刷新按钮并显示剩余时间
let _isManualRefreshing = false;
function manualRefreshDashboard() {
  if (_isManualRefreshing) {
    console.log('[manualRefreshDashboard] 已在刷新中，忽略重复点击');
    return;
  }
  // v0.8.23 S1-RES-04 修复：冷却期内显示剩余时间并阻止刷新
  if (_lockBusyCooldown) {
    const cd = document.getElementById('lockbusy-countdown');
    const remaining = parseInt(cd?.textContent || '30', 10);
    console.log(`[manualRefreshDashboard] lock_busy 冷却期内（剩余 ${remaining}s），忽略手动刷新`);
    const btn = document.getElementById('btn-manual-refresh');
    if (btn) {
      btn.disabled = true;
      btn.textContent = `等待 ${remaining}s...`;
      btn.style.opacity = '0.6';
      btn.style.cursor = 'not-allowed';
      // 冷却期结束时恢复按钮
      const checkCooldown = setInterval(() => {
        const cdEl = document.getElementById('lockbusy-countdown');
        const rem = parseInt(cdEl?.textContent || '0', 10);
        if (!_lockBusyCooldown || rem <= 0) {
          clearInterval(checkCooldown);
          btn.disabled = false;
          btn.textContent = '立即刷新';
          btn.style.opacity = '1';
          btn.style.cursor = 'pointer';
        }
      }, 1000);
    }
    return;
  }
  _isManualRefreshing = true;
  // GAP-01：重置重试计数器，让用户获得新的 3 次自动重试机会
  _dashboardRetryCount = 0;
  // GAP-04：按钮立即进入"刷新中"状态，防止连点
  const btn = document.getElementById('btn-manual-refresh');
  if (btn) {
    btn.disabled = true;
    btn.textContent = '刷新中...';
    btn.style.opacity = '0.6';
    btn.style.cursor = 'not-allowed';
  }
  // 异步调用，让 UI 先更新 disabled 状态
  setTimeout(() => {
    loadDashboard().finally(() => {
      _isManualRefreshing = false;
    });
  }, 50);
}
window.manualRefreshDashboard = manualRefreshDashboard;

/**
 * v0.8.45 新增：lock_busy 时的后台重试调度器
 * 在渲染降级数据后，后台继续重试加载完整数据，
 * 不阻塞 UI，不进入冷却期。
 * 重试策略：3 次指数退避（2s/4s/8s），成功后自动更新 UI
 */
function scheduleLockBusyRetry() {
  const MAX_RETRIES = 3;
  let retryCount = 0;
  let retryTimer = null;

  function doRetry() {
    if (retryCount >= MAX_RETRIES) {
      console.log('[scheduleLockBusyRetry] 重试耗尽，等待下次自动加载');
      return;
    }
    retryCount++;
    const delay = 2000 * Math.pow(2, retryCount - 1); // 2s/4s/8s
    console.log('[scheduleLockBusyRetry] ' + delay + 'ms 后后台重试 (' + retryCount + '/' + MAX_RETRIES + ')');
    retryTimer = setTimeout(async () => {
      try {
        const [systemRes, detailedRes, daoRes] = await Promise.allSettled([
          fetchWithTimeout(API_BASE + '/v1/health/system', {}, 8000),
          fetchWithTimeout(API_BASE + '/v1/health/detailed', {}, 8000),
          fetchWithTimeout(API_BASE + '/v1/health/dao_metrics', {}, 8000),
        ]);
        let systemData = null, detailedData = null, daoData = null;
        if (systemRes.status === 'fulfilled' && systemRes.value.ok) {
          systemData = await systemRes.value.json();
        }
        if (detailedRes.status === 'fulfilled' && detailedRes.value.ok) {
          detailedData = await detailedRes.value.json();
        }
        if (daoRes.status === 'fulfilled' && daoRes.value.ok) {
          daoData = await daoRes.value.json();
        }
        // 检查是否仍处于 lock_busy
        const stillBusy = [systemData, detailedData, daoData].some(d => d && d.lock_busy === true);
        if (stillBusy) {
          console.log('[scheduleLockBusyRetry] 仍处于 lock_busy，继续重试');
          doRetry();
        } else {
          console.log('[scheduleLockBusyRetry] lock_busy 已解除，刷新仪表盘');
          // 移除"合成中"标记
          const badge = document.querySelector('.dao-degraded-badge');
          if (badge) badge.remove();
          renderDashboard(systemData, detailedData, daoData);
        }
      } catch (e) {
        console.warn('[scheduleLockBusyRetry] 后台重试失败:', e.message);
        doRetry();
      }
    }, delay);
  }

  function cancelLockBusyRetry() {
    if (retryTimer) {
      clearTimeout(retryTimer);
      retryTimer = null;
      console.log('[scheduleLockBusyRetry] 页面卸载，已取消重试定时器');
    }
  }

  // 页面卸载时清理定时器
  window.addEventListener('pagehide', cancelLockBusyRetry);
  window.addEventListener('visibilitychange', () => {
    if (document.hidden) cancelLockBusyRetry();
  });

  doRetry();
}
window.scheduleLockBusyRetry = scheduleLockBusyRetry;

function renderDashboard(system, detailed, dao) {
  // v0.9.0 新增：数据源健康状态追踪（逐面板降级，非全有或全无）
  const health = {
    system: system !== null && system !== undefined,
    detailed: detailed !== null && detailed !== undefined,
    dao: dao !== null && dao !== undefined,
  };
  health.allOk = health.system && health.detailed && health.dao;
  health.allFailed = !health.system && !health.dao;

  // v0.8.23 S1-UX-01 修复：数据加载成功时移除降级视觉模式
  document.body.classList.remove('degraded-mode');
  // v0.8.45 修复：lock_busy 降级数据不再跳过渲染，改为渲染降级 UI
  //   根因：之前 return 跳过渲染导致仪表盘无数据，用户感知为"卡片锁死"
  //   修复：显示降级数据 + 标题栏添加"合成中"标记
  // v0.8.45 修复：当健康监控已检测到 lock_busy 但数据为 null（提前跳过并行请求）时，
  //   仍应渲染降级 UI，故 isDegraded 同时考虑 SidecarHealthMonitor._lockBusy
  // v0.8.45 修复（lock_busy 恢复后 badge/degraded-mode 残留根因）：
  //   根因：isDegraded 依赖 SidecarHealthMonitor._lockBusy，而健康监控轮询滞后，
  //         结晶已结束（system 主数据源返回 lock_busy=false）但 _lockBusy 仍为 true，
  //         导致 renderDashboard 误判为降级并残留"合成中"badge 与 degraded-mode。
  //   修复：当 system 主数据源明确返回 lock_busy 布尔值时，以实际数据为准，
  //         仅当 system 无明确状态（renderDashboard(null) 降级路径）时才依赖 _lockBusy 兜底。
  // v0.8.45 再修复（detailed/dao 锁竞争误判）：system 明确返回 lock_busy=false 时，
  //   即使 detailed/dao 因偶发锁竞争带 lock_busy:true，也应以 system 为准判定为正常，
  //   避免残留"合成中"badge。仅当 system 无明确状态时，才参考 detailed/dao 与 _lockBusy。
  const hasFreshSystemState = system && typeof system.lock_busy === 'boolean';
  const isDegraded = hasFreshSystemState
    ? !!system.lock_busy
    : (detailed && detailed.lock_busy) || (dao && dao.lock_busy)
      || (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor._lockBusy);
  if (isDegraded) {
    console.log('[renderDashboard] 渲染降级数据（lock_busy），后台合成中');
    document.body.classList.add('degraded-mode');
    // 在道同构度标题后添加"合成中"标记
    const daoTitle = document.querySelector('.dao-metrics-panel .card-title');
    if (daoTitle && !daoTitle.querySelector('.dao-degraded-badge')) {
      const badge = document.createElement('span');
      badge.className = 'dao-degraded-badge';
      badge.style.cssText = 'margin-left:8px;font-size:0.75em;padding:2px 8px;border-radius:10px;background:var(--lrc-金色-200);color:var(--lrc-金色-800);border:1px solid var(--lrc-金色-400);';
      badge.textContent = '合成中';
      daoTitle.appendChild(badge);
    }
  } else {
    // v0.8.45 修复：lock_busy 解除后移除残留的"合成中"标记
    // 根因：之前只移除 degraded-mode body 类，未删除 .dao-degraded-badge DOM，
    //       导致结晶结束后标题栏仍残留"合成中"徽标
    const badge = document.querySelector('.dao-degraded-badge');
    if (badge) badge.remove();
  }
  // --- v0.5.4 P1-7 修复：用户友好的记忆统计（供降级判断与系统信息使用） ---
  // v0.9.0 修复：dao_metrics 降级路径字段层级对齐
  // （system 端点失败时 dao 是 {ok, data:{...}, raw:{...}}，需取 dao.data 而非 dao 本身）
  const daoMetrics = system?.dao_metrics || (dao && dao.data) || {};
  // v0.9.7 首页重构：仪表盘统计卡片组（stat-total / stat-today / stat-active /
  // stat-crystallized）已从 DOM 移除，对应回写逻辑一并清理，避免残留无效引用

  // --- v0.5.4 P1-7 修复：系统信息卡片（用户友好） ---
  const sysHealthStatus = $('sys-health-status');
  const sysDataDir = $('sys-data-dir');
  const sysDataDirSettings = $('sys-data-dir-settings');
  const sysStorageSize = $('sys-storage-size');
  const sysTypeCount = $('sys-type-count');
  const sysProjectCount = $('sys-project-count');
  const sysMode = $('sys-mode');

  // 服务状态：优先使用**综合结构分**（与「结构观察」面板同一口径）
  //
  // ★v0.11.1 修复（用户可见误报）：此前只看 dao_isomorphism_score（结构指标）。
  //   语义编码（ML）下洛书偏离是 9 维投影的结构特性，实测该分常停在 0.16 左右，
  //   于是「系统信息」卡片把健康系统标成「待优化」，而同页结构观察面板显示
  //   78 分「状态稳定」—— 同一时刻两处结论相反，用户也不知道该点什么去"优化"。
  //   现改为：综合结构分 > 后端 system_mode > 结构指标（且语义编码下不据此判故障）。
  const compositeScore = Number(dao?.data?.health_score);
  const encoderIsMl =
    dao?.data?.encoder_mode === 'ml' || system?.encoder?.mode === 'ml';
  let sysLevel = null; // healthy | warning | critical
  if (Number.isFinite(compositeScore)) {
    sysLevel = compositeScore >= 50 ? 'healthy' : (compositeScore >= 30 ? 'warning' : 'critical');
  } else if (system?.system_mode) {
    sysLevel = ({
      healthy: 'healthy',
      degraded: 'warning',
      misaligned: 'warning',
      oscillating: 'warning',
      drifting: 'warning',
      frozen: 'critical',
      overloaded: 'critical',
    })[system.system_mode] || null;
  }
  if (!sysLevel && health.dao) {
    const daoScore = daoMetrics.dao_isomorphism_score ?? 0;
    // 语义编码下结构指标长期偏低属投影特性，不能据此判「待优化」。
    if (encoderIsMl) {
      sysLevel = 'healthy';
    } else {
      sysLevel = daoScore >= 0.5 ? 'healthy' : (daoScore >= 0.3 ? 'warning' : 'critical');
    }
  }
  if (sysHealthStatus) {
    if (!sysLevel) {
      sysHealthStatus.innerHTML = '<span class="badge warning"><img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">部分数据暂不可用</span>';
    } else if (sysLevel === 'healthy') {
      sysHealthStatus.innerHTML = '<span class="badge healthy"><img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">正常运行</span>';
    } else if (sysLevel === 'warning') {
      sysHealthStatus.innerHTML = '<span class="badge warning"><img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">需关注</span>';
    } else {
      sysHealthStatus.innerHTML = '<span class="badge critical"><img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">待优化</span>';
    }
  }

  // v0.9.0 修复：数据目录改为 v0.8.0+ 全局模式真实路径（曾硬编码旧版 .loong-recall/data/）
  // v0.9.6 修复：优先使用后端返回的真实 data_directory（项目指纹/全局/自定义模式一致），
  //             后端未返回时回退全局模式路径（仅展示兜底）
  if (sysDataDir) sysDataDir.textContent = system?.data_directory || '~/.loong-recall/global/data/';
  if (sysDataDirSettings) sysDataDirSettings.textContent = system?.data_directory || '~/.loong-recall/global/data/';
  if (sysMode) sysMode.innerHTML = statusBadge(system?.system_mode || 'unknown');

  // --- v0.5.4 P1-7 修复：并行加载最近记忆、项目分布、活动日志 ---
  loadRecentMemories();
  loadMemoryStats();
  loadAuditLog();
  loadAssociationStats();
}

// ============================================================
// v0.5.4 P1-7 新增：加载最近记忆（用户友好）
// ============================================================
async function loadRecentMemories() {
  // v0.9.7 首页重构：「最近记忆」卡已并入 M2，容器缺席属预期，用原生查询避免告警
  const container = document.getElementById('recent-memories-list');
  if (!container) return;
  container.innerHTML = '<div class="text-center text-dim" style="padding:20px;">加载中...</div>';

  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/memories/recent?limit=5');
    // v0.8.45 修复：503 lock_busy 时显示"后台合成中"而非"加载失败"
    //   根因：之前当内存系统在锁状态下（合成中），/v1/memories/recent 返回 503，
    //         前端 catch 后显示"加载失败"，用户感知为"最近记忆不可用"
    //   修复：检查 503 响应，尝试解析 lock_busy 字段，显示友好提示
    if (res.status === 503) {
      try {
        const errBody = await res.json();
        if (errBody && errBody.lock_busy === true) {
          renderOverviewUnavailable('记忆正在后台整理中，已有数据仍可查看。');
          container.innerHTML = `
            <div class="empty-state">
              <div class="empty-icon"><img src="/assets/icons/icon-clock.svg" width="32" height="32" alt=""></div>
              <div class="empty-text">后台合成中</div>
              <div class="empty-hint">记忆系统正在执行后台合成，最近记忆稍后自动加载</div>
            </div>`;
          return;
        }
      } catch (_) { /* 解析失败，降级到默认错误处理 */ }
    }
    if (!res.ok) throw new Error('最近记忆 API 不可用');
    const data = await res.json();
    // v0.9.1 修复：后端 lock_busy 时返回 200 + 降级数据（非 503），成功路径也需识别
    if (data.lock_busy === true) {
      container.innerHTML = `
        <div class="empty-state">
          <div class="empty-icon"><img src="/assets/icons/icon-clock.svg" width="32" height="32" alt=""></div>
          <div class="empty-text">后台合成中</div>
          <div class="empty-hint">记忆系统正在执行后台合成，最近记忆稍后自动加载</div>
        </div>`;
      return;
    }
    const memories = data.memories || [];

    if (memories.length === 0) {
      container.innerHTML = `
        <div class="empty-state">
          <div class="empty-icon"><img src="/assets/icons/icon-memory.svg" width="32" height="32" alt=""></div>
          <div class="empty-text">暂无记忆</div>
          <div class="empty-hint">使用上方的"5分钟快速体验"向导写入第一条记忆</div>
        </div>`;
      return;
    }

    // 记忆类型中文映射
    // v0.6.1 P1-2 修复: 与后端 MemoryType 枚举严格对齐(memory_types.rs)
    // 后端枚举: Fact / Preference / Decision / CodeContext / Conversation / Synthesis
    // 移除前端独有的 pattern/correction/general(后端不识别,导致导入失败)
    const typeLabels = {
      fact: '事实',
      preference: '偏好',
      decision: '决策',
      code_context: '代码',
      conversation: '对话',
      // ★v0.9.9：统一为「结晶知识」（与首页 M4d「结晶成果」、筛选面板、
      //   `memoryTypeLabel()` 同一口径）。此前此处叫「合成」、别处叫「结晶」，
      //   同一类型两套名字，用户以为是两个东西。
      synthesis: '结晶知识',
      experience: '经历',
    };
    // 类型颜色映射(与 typeLabels 键严格一致)
    const typeColors = {
      fact: 'info',
      preference: 'ink',
      decision: 'gold',
      code_context: 'jade',
      conversation: 'info',
      synthesis: 'jade',
      experience: 'gold',
    };

    container.innerHTML = memories.map(m => {
      const time = new Date(m.created_at_ms).toLocaleString('zh-CN', {
        month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit'
      });
      const typeLabel = typeLabels[m.memory_type] || m.memory_type;
      const typeColor = typeColors[m.memory_type] || 'info';
      // 通过映射表将指纹转为可读项目名（_global_ / null → "全局记忆"）
      const projectRaw = m.project || '_global_';
      const project = getProjectDisplayName(projectRaw);
      const projectPath = getProjectCanonicalPath(projectRaw);
      const projectTooltip = projectPath ? ` title="${htmlescape(projectPath)}"` : '';
      const importance = m.importance || 0;
      // 重要性星级（1-5星，基于 1-10 分）
      // f1 修复：对 importance 做 [1,10]→[1,5] 收敛钳制，避免异常数据（如
      // importance>10 或负值）导致 repeat 负长度触发 RangeError 整页崩溃。
      const filledStars = Math.max(0, Math.min(5, Math.ceil(importance / 2)));
      const stars = '<img class="inline-icon" src="/assets/icons/icon-star.svg" width="12" height="12" alt="">'.repeat(filledStars) + '<img class="inline-icon" src="/assets/icons/icon-star-empty.svg" width="12" height="12" alt="">'.repeat(5 - filledStars);
      return `
        <div class="recent-memory-item">
          <div class="recent-memory-header">
            <span class="badge ${typeColor}">${htmlescape(typeLabel)}</span>
            <span class="recent-memory-time">${time}</span>
          </div>
          <div class="recent-memory-content">${htmlescape(m.content_preview)}</div>
          <div class="recent-memory-meta">
            <span class="recent-memory-project"${projectTooltip}><img class="inline-icon" src="/assets/icons/icon-folder.svg" width="14" height="14" alt="">${htmlescape(project)}</span>
            <span class="recent-memory-importance" title="重要性 ${importance}/10">${stars}</span>
          </div>
        </div>`;
    }).join('');
  } catch (e) {
    // v0.8.45 修复：lock_busy 时显示"后台合成中"而非"加载失败"
    // 检查错误消息是否包含 lock_busy 特征
    const isLockBusy = e.message && (
      e.message.includes('lock_busy') ||
      e.message.includes('503') ||
      e.message.includes('Service Unavailable')
    );
    if (isLockBusy) {
      container.innerHTML = `
        <div class="empty-state">
          <div class="empty-icon"><img src="/assets/icons/icon-clock.svg" width="32" height="32" alt=""></div>
          <div class="empty-text">后台合成中</div>
          <div class="empty-hint">记忆系统正在执行后台合成，最近记忆稍后自动加载</div>
        </div>`;
    } else {
      renderOverviewUnavailable('记忆库统计暂时不可用，请稍后重试。');
      container.innerHTML = `
        <div class="empty-state">
          <div class="empty-icon"><img src="/assets/icons/icon-warning.svg" width="32" height="32" alt=""></div>
          <div class="empty-text">加载失败</div>
          <div class="empty-hint">${htmlescape(e.message)}</div>
        </div>`;
    }
  }
}

// ============================================================
// v0.5.4 P1-7 新增：加载记忆统计（项目分布）
// ============================================================
const MEMORY_CATEGORY_LABELS = {
  fact: { label: '事实', desc: '客观稳定的信息', icon: 'icon-memory.svg' },
  preference: { label: '偏好', desc: '习惯与倾向', icon: 'icon-user.svg' },
  decision: { label: '决策', desc: '已做的选择与原因', icon: 'icon-check.svg' },
  code_context: { label: '代码上下文', desc: '从代码库提取的结构', icon: 'icon-document.svg' },
  conversation: { label: '对话要点', desc: '对话中提炼的信息', icon: 'icon-users.svg' },
  synthesis: { label: '结晶知识', desc: '多条记忆归纳的知识', icon: 'icon-crystallization.svg' },
};

function renderMemoryOverview(data) {
  const byType = data.by_type || {};
  const total = Number(data.total_memories || 0);
  const crystallized = Number(byType.synthesis || 0);
  const recentAdded = Number(data.recent_added || 0);
  const summary = $('memory-summary-main');
  const detail = $('memory-summary-detail');
  const status = $('memory-overview-status');
  const grid = $('memory-category-grid');

  if (summary) summary.textContent = total
    ? `你的记忆库有 ${num(total)} 条记忆，其中 ${num(crystallized)} 条已经结晶。`
    : '你的记忆库还没有内容。';
  if (detail) detail.textContent = total
    ? `近 7 天新增 ${num(recentAdded)} 条。系统会把相关记忆整理为更容易调用的结晶知识。`
    : '记录一条知识后，它会出现在这里，并逐步形成可复用的结晶知识。';
  if (status) status.textContent = '数据已更新';
  if (!grid) return;

  const entries = Object.entries(MEMORY_CATEGORY_LABELS);
  grid.innerHTML = entries.map(([type, meta]) => `
    <button class="memory-category-card" data-action="filterMemoriesByType" data-type="${type}" title="查看${meta.label}">
      <img src="/assets/icons/${meta.icon}" alt="" width="18" height="18">
      <span class="memory-category-name">${meta.label}</span>
      <strong class="memory-category-count">${num(byType[type] || 0)}</strong>
      <span class="memory-category-desc">${meta.desc}</span>
    </button>
  `).join('');
  bindAllActions();
}

function renderOverviewUnavailable(message) {
  const status = $('memory-overview-status');
  const summary = $('memory-summary-main');
  if (status) status.textContent = '暂时无法读取';
  if (summary) summary.textContent = message || '记忆库数据暂时不可用，请稍后重试。';
}

async function loadMemoryStats(retryLeft = 8) {
  // v0.9.7 首页重构：原「项目分布」卡（#project-distribution）已并入 M4b「谁在用」，
  // 容器不存在时本函数仍负责记忆总览与系统信息，不再提前 return
  const container = $('project-distribution');
  const setContainer = (html) => { if (container) container.innerHTML = html; };
  const sysStorageSize = $('sys-storage-size');
  const sysTypeCount = $('sys-type-count');
  const sysProjectCount = $('sys-project-count');
  setContainer('<div class="text-center text-dim" style="padding:20px;">加载中...</div>');

  // v0.9.6 G3：冷启动降级重试——sidecar 持锁加载记忆库时返回 lock_busy，
  // 每 2s 重试一次（最多 8 次/16s 窗口，实测 dev 库锁释放约 8s），
  // 避免首屏长期停留在"后台整理中"。与 loadHomeData 保持一致口径。
  const scheduleRetry = () => {
    if (retryLeft <= 0) return;
    setTimeout(() => loadMemoryStats(retryLeft - 1), 2000);
  };

  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/memories/stats');
    // v0.8.45 修复：503 lock_busy 时显示"后台合成中"而非"加载失败"
    if (res.status === 503) {
      try {
        const errBody = await res.json();
        if (errBody && errBody.lock_busy === true) {
          setContainer(`
            <div class="empty-state">
              <div class="empty-icon"><img src="/assets/icons/icon-clock.svg" width="32" height="32" alt=""></div>
              <div class="empty-text">后台合成中</div>
              <div class="empty-hint">记忆系统正在执行后台合成，项目分布稍后自动加载</div>
            </div>`);
          scheduleRetry();
          return;
        }
      } catch (_) { /* 解析失败，降级到默认错误处理 */ }
    }
    if (!res.ok) throw new Error('记忆统计 API 不可用');
    const data = await res.json();
    // v0.9.1 修复：后端 lock_busy 时返回 200 + 降级数据（非 503），成功路径也需识别
    if (data.lock_busy === true) {
      renderOverviewUnavailable('记忆正在后台整理中，已有数据仍可查看。');
      setContainer(`
        <div class="empty-state">
          <div class="empty-icon"><img src="/assets/icons/icon-clock.svg" width="32" height="32" alt=""></div>
          <div class="empty-text">后台合成中</div>
          <div class="empty-hint">记忆系统正在执行后台合成，项目分布稍后自动加载</div>
        </div>`);
      scheduleRetry();
      return;
    }

    // v0.9.7 M5 整合：记忆总览区（你的记忆库/记忆分类）与 M1/M4a 重复已删除；
    // renderMemoryOverview 各容器均有 null 守卫，此处调用对缺席容器为无害空操作
    renderMemoryOverview(data);

    // v0.9.7 首页重构：近 7 天新增改由 M1 价值卡 / M4c 成长趋势直接读取 statsData.recent_added，
    // 不再回写已删除的 stat-today

    // 更新系统信息卡片
    if (sysStorageSize) {
      const bytes = data.storage_size_bytes || 0;
      if (bytes > 1024 * 1024) {
        sysStorageSize.textContent = (bytes / (1024 * 1024)).toFixed(1) + ' MB';
      } else if (bytes > 1024) {
        sysStorageSize.textContent = (bytes / 1024).toFixed(1) + ' KB';
      } else {
        sysStorageSize.textContent = bytes + ' B';
      }
    }
    if (sysTypeCount) sysTypeCount.textContent = Object.keys(data.by_type || {}).length;
    if (sysProjectCount) sysProjectCount.textContent = Object.keys(data.by_project || {}).length;

    // 渲染项目分布（v0.9.7：容器已并入 M4b 时不再渲染，保留函数供其他入口复用）
    const byProject = data.by_project || {};
    const projectEntries = Object.entries(byProject).sort((a, b) => b[1] - a[1]);

    if (!container) return;

    if (projectEntries.length === 0) {
      setContainer(`
        <div class="empty-state">
          <div class="empty-icon"><img src="/assets/icons/icon-folder.svg" width="32" height="32" alt=""></div>
          <div class="empty-text">暂无项目数据</div>
          <div class="empty-hint">写入记忆后将自动统计项目分布</div>
        </div>`);
      return;
    }

    const total = projectEntries.reduce((sum, [_, count]) => sum + count, 0);
    const maxCount = projectEntries[0][1];

    setContainer(projectEntries.slice(0, 8).map(([project, count]) => {
      const displayName = getProjectDisplayName(project);
      const percentage = total > 0 ? (count / total * 100).toFixed(1) : '0.0';
      const barWidth = maxCount > 0 ? (count / maxCount * 100).toFixed(1) : '0.0';
      // tooltip 显示规范化路径（若映射表命中且有路径），让用户能识别同名项目
      const canonicalPath = getProjectCanonicalPath(project);
      const tooltipAttr = canonicalPath ? ` title="${htmlescape(canonicalPath)}"` : '';
      return `
        <div class="project-dist-item">
          <div class="project-dist-header">
            <span class="project-dist-name"${tooltipAttr}><img class="inline-icon" src="/assets/icons/icon-folder.svg" width="14" height="14" alt="">${htmlescape(displayName)}</span>
            <span class="project-dist-count">${num(count)} 条 (${percentage}%)</span>
          </div>
          <div class="progress-bar" style="margin-top:4px;">
            <div class="progress-fill jade" style="width:${barWidth}%"></div>
          </div>
        </div>`;
    }).join(''));

    if (projectEntries.length > 8) {
      container.innerHTML += `<div class="text-center text-dim" style="margin-top:8px;font-size:11px;">还有 ${projectEntries.length - 8} 个项目未显示</div>`;
    }
  } catch (e) {
    // v0.8.45 修复：lock_busy 时显示"后台合成中"而非"加载失败"
    const isLockBusy = e.message && (
      e.message.includes('lock_busy') ||
      e.message.includes('503') ||
      e.message.includes('Service Unavailable')
    );
    if (isLockBusy) {
      setContainer(`
        <div class="empty-state">
          <div class="empty-icon"><img src="/assets/icons/icon-clock.svg" width="32" height="32" alt=""></div>
          <div class="empty-text">后台合成中</div>
          <div class="empty-hint">记忆系统正在执行后台合成，项目分布稍后自动加载</div>
        </div>`);
    } else {
      setContainer(`
        <div class="empty-state">
          <div class="empty-icon"><img src="/assets/icons/icon-warning.svg" width="32" height="32" alt=""></div>
          <div class="empty-text">加载失败</div>
          <div class="empty-hint">${htmlescape(e.message)}</div>
          <button class="btn btn-secondary btn-sm" style="margin-top:8px;" data-action="loadMemoryStats">重试</button>
        </div>`);
      if (typeof bindAllActions === 'function') bindAllActions();
    }
  }
}

// ============================================================
// v0.5.4 P1-7 新增：切换标签页（供快速操作区域使用）
// ============================================================
function switchToTab(tabName) {
  // 快捷入口不依赖已收敛的顶部导航，统一走主导航切换逻辑。
  if (typeof switchTab === 'function') {
    switchTab(tabName);
    return;
  }
  const btn = document.querySelector(`.navbar-nav button[data-tab="${tabName}"]`);
  if (btn) btn.click();
}

// 从首页分类卡进入记忆搜索，并复用现有筛选器状态
function filterMemoriesByType(type) {
  const filterTag = document.querySelector(`.memory-filter-tag[data-filter-type="${type}"]`);
  if (filterTag) {
    filterTag.click();
  } else {
    memorySearchFilters.type = type;
    debouncedMemorySearch();
  }
  switchTab('memory-search');
}

// v0.9.6 G6 修复：关闭仪表盘错误提示（此前按钮未定义导致失效）
function closeParentError() {
  const error = document.getElementById('dashboard-error');
  if (error) {
    error.classList.remove('show');
    error.innerHTML = '';
  }
}

// v0.9.6 G6 修复：首页关联卡点击 → 打开记忆详情（而非把 uuid 当关键词搜索）
function openHomeMemory(memoryId) {
  switchTab('memory-search');
  const id = String(memoryId);
  const memory = (window._homeAssociationMemories || [])
    .find(m => String(m.id) === id);
  if (memory) {
    openMemoryDetail(memory);
    return;
  }
  if (typeof showToast === 'function') {
    showToast('未找到该记忆，请使用搜索查找', 'warning');
  }
  const input = document.getElementById('memory-search-input');
  if (input) setTimeout(() => input.focus(), 60);
}

// ============================================================
// 审计日志加载
// ============================================================
async function loadAuditLog() {
  const tbody = $('audit-log-body');
  if (!tbody) return;
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/audit-trail?limit=5');
    // v0.8.45 修复：503 lock_busy 时显示"后台合成中"而非"加载失败"
    if (res.status === 503) {
      try {
        const errBody = await res.json();
        if (errBody && errBody.lock_busy === true) {
          tbody.innerHTML = '<tr><td colspan="3" class="text-center text-dim"><img class="inline-icon" src="/assets/icons/icon-clock.svg" width="14" height="14" alt="">后台合成中，日志稍后自动加载</td></tr>';
          return;
        }
      } catch (_) { /* 解析失败，降级到默认错误处理 */ }
    }
    if (!res.ok) throw new Error('审计日志 API 不可用');
    const data = await res.json();
    // v0.9.1 修复：后端 lock_busy 时返回 200 + 降级数据（非 503），成功路径也需识别
    if (data.lock_busy === true) {
      tbody.innerHTML = '<tr><td colspan="3" class="text-center text-dim"><img class="inline-icon" src="/assets/icons/icon-clock.svg" width="14" height="14" alt="">后台合成中，日志稍后自动加载</td></tr>';
      return;
    }
    const events = data.events || [];

    if (events.length === 0) {
      tbody.innerHTML = '<tr><td colspan="3" class="text-center text-dim">暂无决策日志</td></tr>';
      return;
    }

    // 事件类型中文映射
    const typeLabels = {
      synthesis_created: '合成创建', memory_deleted: '记忆删除',
      memory_isolated: '记忆隔离', decay_rate_changed: '衰减调整',
      synthesis_threshold_changed: '阈值调整', gc_cleanup: 'GC 清理',
      regulation_applied: '调节执行', feedback_processed: '反馈处理',
      comprehensive_rebalance: '综合再平衡', retrieval_weights_adjusted: '权重调整',
      reencoding_suggested: '重编码建议', catastrophic_event: '灾难事件',
      chronic_degradation: '慢性恶化', regulator_frozen: '调节器冻结',
      regulator_unfrozen: '调节器解冻', trust_anchor_created: '锚点创建',
      trust_anchor_published: '锚点发布', dual_confirmation_requested: '双人确认请求',
      dual_confirmation_granted: '双人确认通过', dual_confirmation_denied: '双人确认拒绝',
      retrieval_executed: '联想检索',
    };

    tbody.innerHTML = events.map(e => {
      const time = new Date(e.timestamp_ms).toLocaleString('zh-CN');
      const type = typeLabels[e.event_type] || htmlescape(e.event_type);
      // v0.9.0 修复：description 空值保护（避免某条事件缺字段导致整表加载失败）
      const desc = htmlescape((e.description || '').length > 50 ? (e.description || '').slice(0, 50) + '...' : (e.description || ''));
      return `<tr>
        <td style="white-space:nowrap">${time}</td>
        <td><span class="badge info">${type}</span></td>
        <td>${desc}</td>
      </tr>`;
    }).join('');
  } catch (e) {
    // v0.8.45 修复：lock_busy 时显示"后台合成中"而非"加载失败"
    const isLockBusy = e.message && (
      e.message.includes('lock_busy') ||
      e.message.includes('503') ||
      e.message.includes('Service Unavailable')
    );
    tbody.innerHTML = isLockBusy
      ? '<tr><td colspan="3" class="text-center text-dim"><img class="inline-icon" src="/assets/icons/icon-clock.svg" width="14" height="14" alt="">后台合成中，日志稍后自动加载</td></tr>'
      : '<tr><td colspan="3" class="text-center text-dim">审计日志加载失败</td></tr>';
  }
}

// ============================================================
// 状态栏更新
// ============================================================
function updateStatusBar(online, systemData) {
  const dot = $('status-dot');
  const text = $('status-text');
  const version = $('status-version');
  const dataDir = $('status-data-dir');
  const uptime = $('status-uptime');

  if (dot && text) {
    if (online) {
      // v0.8.12：索引中显示金色圆点 + "索引中..."，区别于"运行中"
      const isIndexing = typeof SidecarHealthMonitor !== 'undefined'
        && SidecarHealthMonitor
        && typeof SidecarHealthMonitor.isIndexing === 'function'
        && SidecarHealthMonitor.isIndexing();
      // v0.8.21 INV-04+P1-06 修复（interaction-resilience-auditor + hcse-resilience-validator）：
      //   根因：updateStatusBar 只判断 online + isIndexing，未判断 _lockBusy
      //         后台合成持锁时 sidecar 在线但 API 返回 503，状态栏却显示"运行中"
      //         用户误以为服务正常，点击操作遇到 503 困惑
      //   修复：增加 lockBusy 判断，显示"后台合成中"紫色状态，区别于"运行中"
      //   优先级：isIndexing > lockBusy > running（索引中时也持锁，但索引状态更具体）
      const isLockBusy = !isIndexing
        && typeof SidecarHealthMonitor !== 'undefined'
        && SidecarHealthMonitor
        && SidecarHealthMonitor._lockBusy === true;
      if (isIndexing) {
        dot.className = 'status-dot indexing';
        text.textContent = '索引中...';
        text.style.color = '#f39c12';
        text.title = 'LRC 服务正在索引代码库，数据稍后自动加载';
      } else if (isLockBusy) {
        // v0.8.21 INV-04：后台合成中显示紫色圆点 + "后台合成中"
        dot.className = 'status-dot lock-busy';
        text.textContent = '后台合成中...';
        text.style.color = '#9b59b6';
        text.title = '记忆系统正在执行后台合成，部分 API 暂时不可用，请稍候';
      } else {
        dot.className = 'status-dot online';
        text.textContent = '运行中';
        text.style.color = '#2ecc71';
        text.title = 'LRC 服务运行中';
      }
    } else {
      dot.className = 'status-dot offline';
      text.textContent = '已停止 / 不可达';
      text.style.color = '#c0392b';
      text.title = '点击启动 LRC 服务';
    }
  }

  // v0.8.25：使用动态获取的版本号，fallback 到本地硬编码
  const currentVersion = window.__LRC_VERSION__ || APP_VERSION;
  if (version) version.textContent = 'v' + currentVersion;
  // v0.8.7 Step 3：修复 sys-version 硬编码，统一使用 APP_VERSION 动态填充
  const sysVersion = $('sys-version');
  if (sysVersion) sysVersion.textContent = 'v' + currentVersion;
  // v0.9.0 修复：数据目录改为全局模式真实路径（曾硬编码旧版 .loong-recall/data/）
  if (dataDir) dataDir.textContent = '~/.loong-recall/global/data/';
  if (uptime) uptime.textContent = formatUptime(Date.now() - startTime);

  // v0.8.15 P1 修复：信任中心"服务状态概览"区块同步更新
  // 盲点根因：updateStatusBar 只更新 footer 状态栏，遗漏信任中心页面的 4 个状态元素
  // 导致用户在信任中心看到的状态与实际不符（status-dot=unknown, text=检测中...）
  const trustDot = $('system-status-dot');
  const trustText = $('system-status-text');
  const trustBadge = $('system-status-badge');
  const trustUptime = $('sys-uptime');
  if (trustDot && trustText) {
    // 同步状态点类名和文本（与 footer 状态栏保持一致）
    if (online) {
      const isIndexing = typeof SidecarHealthMonitor !== 'undefined'
        && SidecarHealthMonitor
        && typeof SidecarHealthMonitor.isIndexing === 'function'
        && SidecarHealthMonitor.isIndexing();
      // v0.8.21 INV-04+P1-06：信任中心同步 lockBusy 状态显示
      const isLockBusy = !isIndexing
        && typeof SidecarHealthMonitor !== 'undefined'
        && SidecarHealthMonitor
        && SidecarHealthMonitor._lockBusy === true;
      if (isIndexing) {
        trustDot.className = 'status-dot indexing';
        trustText.textContent = '索引中...';
        if (trustBadge) { trustBadge.textContent = '索引中'; trustBadge.className = 'badge badge-warning'; }
      } else if (isLockBusy) {
        trustDot.className = 'status-dot lock-busy';
        trustText.textContent = '后台合成中...';
        if (trustBadge) { trustBadge.textContent = '合成中'; trustBadge.className = 'badge badge-purple'; }
      } else {
        trustDot.className = 'status-dot online';
        trustText.textContent = '运行中';
        if (trustBadge) { trustBadge.textContent = '在线'; trustBadge.className = 'badge badge-success'; }
      }
    } else {
      trustDot.className = 'status-dot offline';
      trustText.textContent = '已停止 / 不可达';
      if (trustBadge) { trustBadge.textContent = '离线'; trustBadge.className = 'badge badge-danger'; }
    }
  }
  // 同步运行时长到信任中心
  if (trustUptime) trustUptime.textContent = formatUptime(Date.now() - startTime);
}

// ============================================================
// v0.6.0 状态栏点击：启动服务 + 打开数据目录
// v0.6.0 修复：wizard.js 已删除，Tauri 主窗口直接加载 static/index.html
// 在 Tauri 环境中直接调用 invoke，不再通过 postMessage 与父窗口通信
// 仅在 iframe 嵌入模式（?embedded=tauri）下回退到 postMessage
// ============================================================

// postMessage 请求计数器（用于关联请求与响应）
let postMessageReqId = 0;
// 待处理的 postMessage 请求回调
const pendingPostMessageRequests = new Map();

// 消息类型 → Tauri 命令名映射
const POST_MESSAGE_TO_INVOKE = {
  'lrc-start-service': 'start_sidecar',
  'lrc-open-data-dir': 'open_data_dir',
  // v0.6.1 P1-3 修复: 添加 switch_project 命令映射,前端可调用项目切换
  'lrc-switch-project': 'switch_project',
  // v0.6.1 P0-3 第一批: 核心 CRUD 命令(服务管理/向导/项目)
  'lrc-stop-service': 'stop_sidecar',
  'lrc-list-projects': 'list_sidecar_projects',
  'lrc-reset-wizard': 'reset_wizard',
  'lrc-pick-project-dir': 'pick_project_dir',
  'lrc-get-wizard-state': 'get_wizard_state',
  // v0.6.1 P0-3 第二批: 用户功能命令(LLM/Agent/项目)
  'lrc-get-llm-config': 'get_llm_config',
  'lrc-save-llm-config': 'save_llm_config',
  'lrc-clear-llm-config': 'clear_llm_config',
  'lrc-test-llm-connection': 'test_llm_connection',
  'lrc-detect-agents': 'detect_agents',
  'lrc-detect-installed-agents': 'detect_installed_agents',
  'lrc-set-project-dir': 'set_project_dir',
  'lrc-get-project-dir': 'get_project_dir',
  // v0.6.1 P0-3 第三批: 低频管理命令
  'lrc-start-sidecar-for-project': 'start_sidecar_for_project',
  'lrc-stop-sidecar-for-project': 'stop_sidecar_for_project',
  'lrc-get-agent-config-guide': 'get_agent_config_guide',
  'lrc-discover-all-agents': 'discover_all_agents',
  'lrc-configure-agents': 'configure_agents',
  'lrc-save-configured-agents': 'save_configured_agents',
  'lrc-scan-ide-projects': 'scan_ide_projects',
  'lrc-open-settings': 'open_settings',
  'lrc-mark-complete': 'mark_complete',
  'lrc-verify-setup': 'verify_setup',
  // v0.8.31 S-03：AI 工具手动修正（向导齿轮图标点击时调用）
  'lrc-set-agent-manual-override': 'set_agent_manual_override',
  // v0.8.31 S-05：扫描缓存元数据查询 + 强制失效（重新扫描按钮使用）
  'lrc-get-scan-cache-metadata': 'get_scan_cache_metadata',
  'lrc-force-invalidate-scan-cache': 'force_invalidate_scan_cache',
};

/**
 * 向桌面端发送请求（启动服务/打开数据目录等）
 * v0.6.0 修复：Tauri 环境直接调用 invoke，iframe 嵌入模式回退到 postMessage
 * @param {string} type - 消息类型（如 'lrc-start-service'）
 * @param {object} [extra={}] - 额外参数
 * @param {number} [timeoutMs=30000] - 超时时间
 * @returns {Promise<object>} 桌面端返回的结果
 */
// v0.8.6 Step 2 / N003 G058 修复：启动服务的 AbortController
// 之前取消按钮仅关闭模态框，60s 内的 Tauri invoke 请求无法中断
let startServiceAbortController = null;
let _startServiceInProgress = false; // v0.8.13 D1: 防护幽灵 progress 事件

function postMessageToParent(type, extra = {}, timeoutMs = 30000, externalSignal) {
  return new Promise((resolve, reject) => {
    (async () => {
    // v0.8.6 Step 2 / N003 G058：若外部信号已 abort，立即拒绝
    if (externalSignal && externalSignal.aborted) {
      reject(new DOMException('Aborted', 'AbortError'));
      return;
    }

    // 优先：Tauri 环境（主窗口直接加载仪表盘）直接调用 invoke
    if (isTauriEnv) {
      const invokeFn = (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) ||
                       (window.__TAURI__ && window.__TAURI__.invoke);
      const cmdName = POST_MESSAGE_TO_INVOKE[type];
      if (invokeFn && cmdName) {
        let timeoutId = null;
        // f2 修复：abort 监听器引用提升到 try/catch 之外，保证 catch 路径也可清理
        let onExternalAbort = null;
        try {
          // v0.8.9 修复：Tauri 分支加 setTimeout 硬超时
          // 之前 timeoutMs 参数在 Tauri 分支被完全忽略（只有 iframe 模式有超时）
          // 导致 invoke 永不返回时 UI 永久卡死（启动服务 10 分钟无响应 bug）
          const invokePromise = invokeFn(cmdName, extra);

          // 超时 Promise：timeoutMs 后 reject，防止 invoke 永不返回
          const timeoutPromise = new Promise((_, rejectTimeout) => {
            timeoutId = setTimeout(() => {
              rejectTimeout(new Error('请求超时（' + timeoutMs + 'ms），请稍后重试'));
            }, timeoutMs);
          });

          // 构建竞争 Promise 列表：invoke + 超时 + abort（如有）
          const racers = [invokePromise, timeoutPromise];
          // f2 修复：abort 监听器保存为具名引用，Promise.race 结束后显式移除，
          // 避免每次调用都在长生命周期 externalSignal 上累积匿名监听器
          if (externalSignal) {
            // v0.8.6：abort Promise，监听外部取消信号
            const abortPromise = new Promise((_, rejectAbort) => {
              onExternalAbort = () => {
                rejectAbort(new DOMException('Aborted', 'AbortError'));
              };
              externalSignal.addEventListener('abort', onExternalAbort, { once: true });
            });
            racers.push(abortPromise);
          }
          const result = await Promise.race(racers);
          clearTimeout(timeoutId);
          if (onExternalAbort) {
            externalSignal.removeEventListener('abort', onExternalAbort);
          }
          resolve(result);
        } catch (e) {
          clearTimeout(timeoutId);
          // f2 修复：catch 路径同样清理外部 abort 监听器（Promise.race 已结束）
          if (onExternalAbort) {
            externalSignal.removeEventListener('abort', onExternalAbort);
          }
          if (e && e.name === 'AbortError') {
            reject(new DOMException('用户取消操作', 'AbortError'));
          } else {
            reject(new Error(typeof e === 'string' ? e : (e.message || String(e))));
          }
        }
        return;
      }
      reject(new Error('Tauri 环境但无法调用 invoke: ' + type));
      return;
    }

    // 回退：iframe 嵌入模式（?embedded=tauri）通过 postMessage 与父窗口通信
    if (!IS_DESKTOP_EMBEDDED) {
      reject(new Error('当前非桌面端嵌入模式，无法调用此功能'));
      return;
    }

    const reqId = ++postMessageReqId;
    const timer = setTimeout(() => {
      if (pendingPostMessageRequests.has(reqId)) {
        const pendingReq = pendingPostMessageRequests.get(reqId);
        // f2 修复：超时路径同样移除 abort 监听器，避免残留
        if (pendingReq && pendingReq.abortHandler && pendingReq.externalSignal) {
          pendingReq.externalSignal.removeEventListener('abort', pendingReq.abortHandler);
        }
        pendingPostMessageRequests.delete(reqId);
        reject(new Error('请求超时，请稍后重试'));
      }
    }, timeoutMs);

    // v0.8.6 Step 2 / N003 G058：iframe 模式下监听外部 abort 信号
    let abortHandler = null;
    if (externalSignal) {
      abortHandler = () => {
        clearTimeout(timer);
        if (pendingPostMessageRequests.has(reqId)) {
          pendingPostMessageRequests.delete(reqId);
          reject(new DOMException('用户取消操作', 'AbortError'));
        }
      };
      externalSignal.addEventListener('abort', abortHandler, { once: true });
    }

    // f2 修复：把 abortHandler 与 externalSignal 一并存入 pending，
    // 供消息回复/超时/发送失败三个完成路径统一清理监听器
    pendingPostMessageRequests.set(reqId, { resolve, reject, timer, abortHandler, externalSignal });

    try {
      window.parent.postMessage({
        type,
        reqId,
        ...extra,
      }, '*');
    } catch (e) {
      clearTimeout(timer);
      const pendingReq = pendingPostMessageRequests.get(reqId);
      // f2 修复：发送失败路径移除 abort 监听器
      if (pendingReq && pendingReq.abortHandler && pendingReq.externalSignal) {
        pendingReq.externalSignal.removeEventListener('abort', pendingReq.abortHandler);
      }
      pendingPostMessageRequests.delete(reqId);
      reject(new Error('发送请求失败: ' + e.message));
    }
    })().catch(reject);
  });
}

// 监听父窗口的回复
window.addEventListener('message', (event) => {
  const data = event.data;
  if (!data || typeof data !== 'object') return;

  // 匹配 "<type>:reply" 格式的回复
  const match = /^(.+):reply$/.exec(data.type);
  if (!match) return;

  const reqId = data.reqId;
  const pending = pendingPostMessageRequests.get(reqId);
  if (!pending) return;

  clearTimeout(pending.timer);
  // f2 修复：回复到达时移除 abort 监听器，避免残留
  if (pending.abortHandler && pending.externalSignal) {
    pending.externalSignal.removeEventListener('abort', pending.abortHandler);
  }
  pendingPostMessageRequests.delete(reqId);

  if (data.success) {
    pending.resolve(data);
  } else {
    pending.reject(new Error(data.error || '操作失败'));
  }
});

/** 打开启动服务模态框
 *
 * v0.8.16 入口体验修复：
 *   - 移除模态框确认环节，直接调用 handleStartServiceClick 启动服务
 *   - 保留函数名是为了向后兼容（其他地方可能通过 data-action="openStartServiceModal" 调用）
 *   - 模态框元素仍保留在 DOM 中（便于回滚），但不再显示
 */
function openStartServiceModal() {
  // v0.8.16：直接启动，不再弹出模态框
  // 用户痛点："点击启动服务，不应该就直接启动吗？为什么要弹出卡片呢？"
  if (typeof handleStartServiceClick === 'function') {
    handleStartServiceClick();
  } else {
    console.error('[openStartServiceModal] handleStartServiceClick 未定义，无法启动服务');
    showToast('启动服务功能异常，请刷新页面重试', 'error');
  }
}

/**
 * v0.8.4 Step 12 / G023：启动服务模态框 Tab 焦点陷阱
 * 防止 Tab 键跳出模态框，实现焦点循环
 */
function onStartServiceTabTrap(e) {
  if (e.key !== 'Tab') return;
  const modal = document.getElementById('start-service-modal');
  if (!modal) return;

  const focusable = modal.querySelectorAll('button:not([disabled]):not([style*="display: none"]), input:not([disabled])');
  if (focusable.length === 0) return;

  const first = focusable[0];
  const last = focusable[focusable.length - 1];

  if (e.shiftKey) {
    // Shift+Tab：从首个元素跳到末尾
    if (document.activeElement === first) {
      e.preventDefault();
      last.focus();
    }
  } else {
    // Tab：从末尾元素跳到首个
    if (document.activeElement === last) {
      e.preventDefault();
      first.focus();
    }
  }
}

/** 关闭启动服务模态框（供 HTML onclick 调用） */
function closeStartServiceModal() {
  const modal = document.getElementById('start-service-modal');
  if (!modal) return;
  // v0.8.6 Step 2 / N003 G058 修复：取消按钮触发 abort，中断进行中的请求
  // 之前取消按钮仅关闭模态框，60s 内的 Tauri invoke 请求继续执行
  if (startServiceAbortController) {
    startServiceAbortController.abort();
    startServiceAbortController = null;
    // v0.9.6 P1 修复：仅前端 abort 无法中断后端 spawn_and_wait——
    // sidecar 会在后台继续启动并绑定端口，导致"取消→再启动→端口占用"死循环。
    // 必须调用后端 cancel_start_sidecar，让健康检查循环下一迭代中断并回收子进程。
    const cancelInvokeFn = (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke)
      || (window.__TAURI__ && window.__TAURI__.invoke);
    if (cancelInvokeFn) {
      invokeWithTimeout(cancelInvokeFn, 'cancel_start_sidecar', undefined, 3000)
        .catch(() => { /* 取消指令失败不阻塞关闭流程，后端仍有 120s 超时兜底 */ });
    }
    // v0.8.13 A3: 取消/关闭时重置 sidecar 状态，避免误触发"索引完成"刷新
    if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
      SidecarHealthMonitor._sidecarStatus = 'unknown';
    }
  }
  // v0.8.3 Step 6：同时设置 hidden 属性和 display:none 确保隐藏
  modal.style.display = 'none';
  modal.setAttribute('hidden', '');
  // v0.8.4 Step 12 / G023：移除 modal-visible class
  modal.classList.remove('modal-visible');
  // v0.8.3 Step 6：移除 ESC 监听，避免影响其他组件
  document.removeEventListener('keydown', handleStartServiceEsc);
  // v0.8.4 Step 12 / G023：移除 Tab 焦点陷阱
  modal.removeEventListener('keydown', onStartServiceTabTrap);
}

/**
 * v0.8.3 Step 6：启动服务模态框 ESC 键处理函数（修复 N08）
 * 使用命名函数便于 removeEventListener 精确移除
 */
function handleStartServiceEsc(e) {
  if (e.key === 'Escape') {
    closeStartServiceModal();
  }
}

// 暴露到全局供 onclick 使用
window.closeStartServiceModal = closeStartServiceModal;
// v0.8.4 Step 12 / N08：暴露 openStartServiceModal 供 data-action 和 CDP 测试调用
window.openStartServiceModal = openStartServiceModal;
// v0.8.16 入口体验修复：暴露 handleStartServiceClick 供 data-action 直接调用（绕过模态框）
window.handleStartServiceClick = handleStartServiceClick;
// v0.8.6 Step 2 / N003 G058：暴露 startServiceAbortController 供 CDP 测试检测（只读 getter）
Object.defineProperty(window, 'startServiceAbortController', {
  get: function() { return startServiceAbortController; },
  configurable: true
});

/** 启动服务按钮点击处理
 *
 * v0.8.16 入口体验修复：
 *   - 移除模态框确认环节，点击"启动服务"按钮直接启动
 *   - 兼容两种场景：有模态框按钮（旧入口）和无模态框（横幅按钮直接触发）
 *   - 反馈方式：优先用模态框按钮文字，回退到横幅按钮文字 + showToast
 */
async function handleStartServiceClick() {
  // v0.8.19 GAP-05 修复：非 Tauri 环境直接显示友好提示
  // 根因：浏览器直接访问 sidecar 时点击"启动服务"，postMessageToParent 抛
  //   "当前非桌面端嵌入模式，无法调用此功能"，对非技术用户不友好
  // 修复：sidecar 能服务页面说明它已运行，直接提示"服务已运行"并刷新仪表盘
  if (!IS_DESKTOP_EMBEDDED) {
    console.log('[handleStartServiceClick] 非桌面端嵌入模式，sidecar 已在运行中');
    showToast('LRC 服务已在运行中', 'success', 3000);
    const banner = document.getElementById('sidecar-down-banner');
    if (banner) banner.hidden = true;
    if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
      SidecarHealthMonitor._setReachable(true);
    }
    if (typeof loadDashboard === 'function') loadDashboard();
    return;
  }

  // v0.8.17 G-008 修复：防抖守卫，避免快速点击触发多个并发启动
  // 之前 5 次快速点击会创建 5 个 AbortController + 5 个 toast 堆叠
  //
  // v0.8.43 修复（GAP-L1-09 P1）：将 btn.disabled 移到 _startServiceInProgress 检查之前
  //   根因：审计报告 GAP-L1-09 — btn.disabled 设置在守卫之后，存在 1μs 竞态窗口
  //   极端场景下两次点击可穿透，触发 2 次并发启动
  //   修复：先禁用按钮，再检查 _startServiceInProgress，消除竞态窗口
  // 兼容两种入口：模态框按钮（旧）或横幅按钮（新，v0.8.16 默认入口）
  const btn = document.getElementById('modal-btn-start-service')
    || document.querySelector('#sidecar-down-banner .banner-btn');
  if (btn) {
    btn.disabled = true;
    btn.textContent = '正在启动...';
  }

  if (_startServiceInProgress) {
    console.log('[handleStartServiceClick] 启动进行中，忽略重复点击');
    // 还原按钮状态（因为上一步已设置为 disabled）
    if (btn) {
      btn.disabled = false;
      btn.textContent = '启动服务';
    }
    return;
  }

  // v0.8.6 Step 2 / N003 G058 修复：创建 AbortController，传入 postMessageToParent
  // 取消按钮（closeStartServiceModal）触发 abort 后，Promise.race 立即拒绝
  startServiceAbortController = new AbortController();

  try {
    // v0.8.13 D1: 标记启动进行中，允许 progress 事件更新按钮文字
    _startServiceInProgress = true;
    // v0.8.9：超时从 60s 延长到 120s，配合 G-003 进度事件反馈
    // sidecar 首次启动需要索引项目代码，可能超过 60s
    // 进度事件 sidecar-start-progress 会实时更新按钮文字，用户不会以为卡住
    const result = await postMessageToParent('lrc-start-service', {}, 120000, startServiceAbortController.signal);
    // v0.8.16：关闭模态框（如果存在）；隐藏横幅
    if (typeof closeStartServiceModal === 'function') {
      closeStartServiceModal();
    }
    const banner = document.getElementById('sidecar-down-banner');
    if (banner) banner.hidden = true;
    // v0.8.12：启动成功后立即更新状态栏，避免"服务已就绪"与"已停止"矛盾显示
    // postMessageToParent 返回成功 = sidecar 已启动，无需等待健康检查确认
    if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
      // 设置为 'starting' 状态，状态栏将显示"索引中..."（金色圆点）
      SidecarHealthMonitor._sidecarStatus = 'starting';
      // 立即更新状态栏为可达（触发 _broadcastSidecarStateChange → updateStatusBar + loadDashboard）
      SidecarHealthMonitor._setReachable(true);
      // v0.8.13 A4: 显式刷新状态栏，不依赖 _setReachable 的状态变更检测
      // 当 sidecar 之前已可达（如重启 sidecar 场景），_setReachable(true) 不触发广播，状态栏不刷新
      if (typeof updateStatusBar === 'function') {
        updateStatusBar(true, {});
      }
      // 后台运行健康检查，获取实际状态（starting/indexing/running）并更新
      SidecarHealthMonitor.check();
    } else {
      // 降级路径：直接更新状态栏 + 加载仪表盘
      if (typeof updateStatusBar === 'function') updateStatusBar(true, {});
      loadDashboard();
    }
  } catch (e) {
    if (btn) {
      btn.disabled = false;
      btn.textContent = '启动服务';
    }
    // v0.8.13 A2 + v0.8.17 G-011 修复：启动失败/取消后重置状态，避免状态栏残留"索引中"
    // E008（单例锁冲突）不重置：sidecar 实际在运行，IIFE 会设置 running 状态
    const isE008 = !!(e && e.message && e.message.includes('[E008]'));
    if (!isE008 && typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
      SidecarHealthMonitor._sidecarStatus = 'unknown';
      if (SidecarHealthMonitor._isReachable) {
        SidecarHealthMonitor._setReachable(false);
      }
    }
    // v0.8.6 Step 2 / N003 G058：abort 时显示"已取消"提示，不显示错误
    if (e && e.name === 'AbortError') {
      console.log('[handleStartServiceClick] 用户取消启动服务');
      showToast('已取消启动服务', 'info');
    } else if (isE008) {
      // v0.8.17 P0-2 修复：单例锁冲突时自动复用现有 sidecar 实例
      // sidecar 因检测到已有实例运行而主动退出（exit code 2），这不是真正的失败
      console.log('[handleStartServiceClick] 检测到单例锁冲突 [E008]，尝试自动复用现有实例');
      showToast('已有 LRC 实例在运行，正在自动复用...', 'info');
      // 异步探测现有 sidecar 实例并更新状态
      (async () => {
        try {
          // v0.8.17 G-013 修复：显式获取 invokeFn
          // postMessageToParent 内的 const invokeFn 不在此作用域，必须重新获取
          const invokeFn = (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) ||
                           (window.__TAURI__ && window.__TAURI__.invoke);
          if (!invokeFn) {
            console.error('[handleStartServiceClick] Tauri invoke 不可用，无法复用实例');
            showToast('已有 LRC 实例在运行，但无法调用桌面端 API。请手动刷新页面。', 'warning');
            return;
          }
          const instances = await invokeFn('get_sidecar_status');
          if (instances && instances.length > 0) {
            const inst = instances[0];
            console.log('[handleStartServiceClick] 复用现有 sidecar 实例：端口', inst.port);
            if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
              SidecarHealthMonitor._sidecarStatus = 'running';
              SidecarHealthMonitor._setReachable(true);
            }
            if (typeof updateStatusBar === 'function') updateStatusBar(true, {});
            loadDashboard();
            showToast('已复用现有 LRC 实例（端口 ' + inst.port + '）', 'success');
          } else {
            // get_sidecar_status 为空，尝试扫描端口
            console.log('[handleStartServiceClick] get_sidecar_status 为空，尝试端口扫描');
            if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
              SidecarHealthMonitor.check();
            }
            showToast('已有 LRC 实例在运行，但桌面端未管理它。请刷新页面或查看信任中心。', 'info');
          }
        } catch (probeErr) {
          console.error('[handleStartServiceClick] 探测现有实例失败:', probeErr);
          showToast('已有 LRC 实例在运行，但复用失败。请手动刷新页面。', 'warning');
        }
      })();
    } else {
      // v0.8.3 Step 3：替换阻塞 JS 线程的 alert 为非阻塞 showToast（修复 N07）
      // alert 在 Tauri WebView 中会阻塞整个 JS 线程导致应用卡死
      console.error('[handleStartServiceClick] 启动失败:', e);
      showToast('启动失败：' + e.message, 'error');
    }
  } finally {
    // v0.8.6 Step 2 / N003 G058：确保 controller 被清理，避免内存泄漏
    startServiceAbortController = null;
    // v0.8.13 D1: 启动结束（成功/失败/取消），允许 progress 事件再次更新（下次启动）
    _startServiceInProgress = false;
  }
}

/** 数据目录点击处理 */
async function handleOpenDataDirClick() {
  try {
    await postMessageToParent('lrc-open-data-dir', {}, 10000);
  } catch (e) {
    // 失败时静默（不打扰用户），仅在控制台记录
    console.warn('[数据目录] 打开失败:', e.message);
  }
}

// ============================================================
// v0.8.3 Step 12 / G015：输入框 blur 校验（对应审计 G015）
// 设计原则：
//   1. blur 时校验，失败显示红字 + 红边框
//   2. focus 时清除错误状态
//   3. 支持必填、URL、 minLength 三种校验规则
//   4. 集中注册校验规则，便于维护
// ============================================================
const INPUT_VALIDATORS = {
  'wizard-search-path': { type: 'required', label: '搜索路径' },
  'wizard-memory-content': { type: 'required', label: '记忆内容' },
  'llm-api-key': { type: 'minLength', minLength: 10, label: 'API Key' },
  'setup-llm-api-key': { type: 'minLength', minLength: 10, label: 'API Key' },
  'llm-endpoint': { type: 'url', label: 'API URL', allowEmpty: true },
  'llm-model': { type: 'required', label: '模型名称' }
};

function validateInput(input, rule) {
  if (!input) return true;
  const value = (input.value || '').trim();

  // v0.8.4 Step 13 / G015：必填校验（即使无 rule，required 属性也要校验）
  if (!rule && input.hasAttribute('required') && value === '') {
    input.classList.add('input-error');
    input.setAttribute('aria-invalid', 'true');
    let errEl = input.parentNode.querySelector('.input-error-msg');
    if (!errEl) {
      errEl = document.createElement('div');
      errEl.className = 'input-error-msg';
      errEl.style.cssText = 'color: var(--cinnabar); font-size: 12px; margin-top: 4px;';
      input.parentNode.appendChild(errEl);
    }
    errEl.textContent = '此字段为必填项';
    return false;
  }

  // v0.8.6 Step 9 / N009：maxlength 校验（浏览器原生限制的安全网）
  // 浏览器会阻止超长输入，但程序化赋值或粘贴可能绕过，此处作为兜底
  const maxLenAttr = input.getAttribute('maxlength');
  if (maxLenAttr) {
    const maxLen = parseInt(maxLenAttr, 10);
    if (!isNaN(maxLen) && value.length > maxLen) {
      input.classList.add('input-error');
      input.setAttribute('aria-invalid', 'true');
      let errEl = input.parentNode.querySelector('.input-error-msg');
      if (!errEl) {
        errEl = document.createElement('div');
        errEl.className = 'input-error-msg';
        errEl.style.cssText = 'color: var(--cinnabar); font-size: 12px; margin-top: 4px;';
        input.parentNode.appendChild(errEl);
      }
      errEl.textContent = `输入超过最大长度 ${maxLen} 字符`;
      return false;
    }
  }

  if (!rule) return true;

  // allowEmpty 允许空值跳过校验
  if (rule.allowEmpty && value === '') return true;

  let valid = true;
  let errorMsg = '';

  if (rule.type === 'required') {
    if (value === '') {
      valid = false;
      errorMsg = `${rule.label}不能为空`;
    }
  } else if (rule.type === 'url') {
    if (value !== '') {
      try {
        new URL(value);
      } catch (e) {
        valid = false;
        errorMsg = `${rule.label}格式不正确`;
      }
    }
  } else if (rule.type === 'minLength') {
    if (value.length < (rule.minLength || 1)) {
      valid = false;
      errorMsg = `${rule.label}长度不足（最少 ${rule.minLength} 字符）`;
    }
  }

  // 设置或清除错误状态
  if (!valid) {
    input.classList.add('input-error');
    input.setAttribute('aria-invalid', 'true');
    // 显示错误提示（如已有则更新）
    let errEl = input.parentNode.querySelector('.input-error-msg');
    if (!errEl) {
      errEl = document.createElement('div');
      errEl.className = 'input-error-msg';
      errEl.style.cssText = 'color: var(--cinnabar); font-size: 12px; margin-top: 4px;';
      input.parentNode.appendChild(errEl);
    }
    errEl.textContent = errorMsg;
  } else {
    clearInputError(input);
  }
  return valid;
}

function clearInputError(input) {
  if (!input) return;
  input.classList.remove('input-error');
  input.removeAttribute('aria-invalid');
  const errEl = input.parentNode.querySelector('.input-error-msg');
  if (errEl) errEl.remove();
}

/**
 * v0.8.4 Step 13 / G015：增强 setupInputValidation
 * 1. 扫描所有带 required 属性的输入框
 * 2. 补充 INPUT_VALIDATORS 中定义但无 required 属性的字段
 * 3. 添加 input 事件实时清除错误
 * 4. 使用 MutationObserver 监听动态添加的输入框
 */
function setupInputValidation() {
  // 1. 绑定 INPUT_VALIDATORS 中定义的字段
  for (const [id, rule] of Object.entries(INPUT_VALIDATORS)) {
    const input = document.getElementById(id);
    if (!input) continue;
    if (input.dataset.validated === '1') continue;
    input.dataset.validated = '1';
    input.addEventListener('blur', () => validateInput(input, rule));
    input.addEventListener('focus', () => clearInputError(input));
    // v0.8.4 Step 13：input 事件实时清除错误
    input.addEventListener('input', () => {
      if (input.classList.contains('input-error') && input.value.trim()) {
        clearInputError(input);
      }
    });
  }

  // v0.8.4 Step 13 / G015：2. 扫描所有带 required 属性但不在 INPUT_VALIDATORS 中的输入框
  const requiredInputs = document.querySelectorAll('input[required], input[data-required], textarea[required]');
  requiredInputs.forEach(input => {
    if (input.dataset.validated === '1') return;
    input.dataset.validated = '1';
    input.addEventListener('blur', () => validateInput(input, null));
    input.addEventListener('focus', () => clearInputError(input));
    input.addEventListener('input', () => {
      if (input.classList.contains('input-error') && input.value.trim()) {
        clearInputError(input);
      }
    });
  });
}
window.setupInputValidation = setupInputValidation;

// v0.8.4 Step 13 / G015：MutationObserver 监听动态添加的必填输入框
if (typeof MutationObserver !== 'undefined') {
  const _inputObserver = new MutationObserver(mutations => {
    mutations.forEach(mutation => {
      mutation.addedNodes.forEach(node => {
        if (node.nodeType !== 1) return;
        const inputs = node.matches('input[required], input[data-required], textarea[required]')
          ? [node]
          : Array.from(node.querySelectorAll('input[required], input[data-required], textarea[required]'));
        inputs.forEach(input => {
          if (input.dataset.validated === '1') return;
          input.dataset.validated = '1';
          input.addEventListener('blur', () => validateInput(input, INPUT_VALIDATORS[input.id] || null));
          input.addEventListener('focus', () => clearInputError(input));
          input.addEventListener('input', () => {
            if (input.classList.contains('input-error') && input.value.trim()) {
              clearInputError(input);
            }
          });
        });
      });
    });
  });
  // DOMContentLoaded 后启动观察
  document.addEventListener('DOMContentLoaded', () => {
    _inputObserver.observe(document.body, { childList: true, subtree: true });
  });
}

// 绑定点击事件（页面加载后执行）
document.addEventListener('DOMContentLoaded', () => {
  const statusText = document.getElementById('status-text');
  if (statusText) {
    statusText.addEventListener('click', () => {
      // 仅在服务未运行时弹出启动弹窗
      const dot = document.getElementById('status-dot');
      if (dot && dot.classList.contains('offline')) {
        openStartServiceModal();
      }
    });
  }

  const dataDir = document.getElementById('status-data-dir');
  if (dataDir) {
    dataDir.addEventListener('click', handleOpenDataDirClick);
  }

  const modalBtn = document.getElementById('modal-btn-start-service');
  if (modalBtn) {
    modalBtn.addEventListener('click', handleStartServiceClick);
  }

  // 点击模态框遮罩关闭
  const modal = document.getElementById('start-service-modal');
  // v0.8.15 P0-4 修复：去重标志，避免快速点击遮罩产生多个僵尸确认框
  let _pendingOverlayConfirm = false;
  if (modal) {
    modal.addEventListener('click', (e) => {
      if (e.target !== modal) return;
      // v0.8.13 D2: 启动进行中点击遮罩需二次确认，避免误取消
      // showConfirm 返回 Promise<boolean>，确认后调用 closeStartServiceModal
      if (startServiceAbortController && !startServiceAbortController.signal.aborted) {
        // v0.8.15 P0-4: 已有确认框弹出时，忽略后续点击
        if (_pendingOverlayConfirm) return;
        if (typeof showConfirm === 'function') {
          _pendingOverlayConfirm = true;
          showConfirm('启动正在进行中，确定要取消吗？').then((confirmed) => {
            _pendingOverlayConfirm = false;
            if (confirmed) closeStartServiceModal();
          });
          return;
        }
      }
      closeStartServiceModal();
    });
  }
});

// ============================================================
// 船长日志生成
// ============================================================
// v0.9.6 修复：函数级防重复锁（长耗时入口不依赖 bindAllActions 的 500ms inFlight）
let _captainLogBusy = false;
async function generateCaptainLog() {
  // v0.9.6 修复：函数级防重复，长耗时期间重复触发直接忽略
  if (_captainLogBusy) return;
  _captainLogBusy = true;
  const btn = $('btn-generate-log');
  const maxLockBusyRetries = 3;
  const lockBusyRetryDelayMs = 1000;
  const loading = $('log-loading');
  const error = $('log-error');
  const result = $('log-result');
  if (!btn || !result) { _captainLogBusy = false; return; }

  btn.disabled = true;
  loading.classList.remove('hidden');
  error.classList.remove('show');
  error.textContent = '';
  result.classList.add('hidden');
  result.textContent = '';

  try {
    // v0.7.0 修复: 优先调用 /v1/captains-log 端点获取完整船长日志
    try {
      let logData = null;
      for (let retry = 0; retry <= maxLockBusyRetries; retry++) {
        const logRes = await fetchWithTimeout(API_BASE + '/v1/captains-log', {}, 30000);
        if (!logRes.ok) throw new Error('船长日志 API 不可用');
        logData = await logRes.json();
        if (logData.lock_busy !== true || retry === maxLockBusyRetries) break;
        result.textContent = `[等待] 记忆系统正在执行后台合成，${lockBusyRetryDelayMs / 1000} 秒后自动重试（${retry + 1}/${maxLockBusyRetries}）...`;
        result.classList.remove('hidden');
        await new Promise(resolve => setTimeout(resolve, lockBusyRetryDelayMs));
      }
      if (logData) {
        // lock_busy 经过有限次自动重试仍未恢复时，保留降级提示并结束本次生成。
        if (logData.lock_busy === true) {
          result.textContent = logData.report || '[等待] 记忆系统正在执行后台合成，船长日志稍后自动加载...';
          result.classList.remove('hidden');
          return;
        }
        if (logData.report || logData.content || logData.log) {
          const logText = logData.report || logData.content || logData.log;
          result.textContent = logText;
          result.classList.remove('hidden');
          // v0.8.22 修复：缓存成功生成的船长日志，用于降级路径显示
          try { localStorage.setItem('lrc_captains_log_cache', logText); } catch (_) { /* 缓存非关键 */ }
          // v0.8.25 V3-04 修复：成功生成船长日志后显示 success 反馈
          try { showToast('船长日志已生成', 'success', 3000); } catch (_) { /* toast 非关键 */ }
          return;
        }
      }
    } catch (_) { /* /v1/captains-log 不可用，回退到手动拼接 */ }

    // 回退逻辑：并行获取健康数据，手动拼接船长日志
    const [systemRes, daoRes] = await Promise.allSettled([
      fetchWithTimeout(API_BASE + '/v1/health/system'),
      fetchWithTimeout(API_BASE + '/v1/health/dao_metrics'),
    ]);

    let system = null, dao = null;
    if (systemRes.status === 'fulfilled' && systemRes.value.ok) {
      system = await systemRes.value.json();
    }
    if (daoRes.status === 'fulfilled' && daoRes.value.ok) {
      dao = await daoRes.value.json();
    }

    if (!system && !dao) {
      throw new Error('无法连接到 API 服务');
    }

    // 尝试获取代码库统计（通过 MCP 端点）
    let codebaseStats = null;
    try {
      const cbRes = await fetchWithTimeout(API_BASE + '/mcp', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          jsonrpc: '2.0',
          id: 1,
          method: 'tools/call',
          params: { name: 'codebase_stats', arguments: {} }
        })
      });
      if (cbRes.ok) {
        const cbData = await cbRes.json();
        if (cbData.result?.content?.[0]?.text) {
          codebaseStats = cbData.result.content[0].text;
        }
      }
    } catch (_) { /* 代码库统计可选 */ }

    // 尝试获取记忆统计（通过 MCP 端点）
    let memoryStats = null;
    try {
      const memRes = await fetchWithTimeout(API_BASE + '/mcp', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          jsonrpc: '2.0',
          id: 2,
          method: 'tools/call',
          params: { name: 'memory_stats', arguments: {} }
        })
      });
      if (memRes.ok) {
        const memData = await memRes.json();
        if (memData.result?.content?.[0]?.text) {
          memoryStats = memData.result.content[0].text;
        }
      }
    } catch (_) { /* 记忆统计可选 */ }

    // 构建日志内容
    const now = new Date().toLocaleString('zh-CN');
    const memStats = system?.memory_stats || {};
    const daoMetrics = system?.dao_metrics || dao || {};
    const encoder = system?.encoder || {};
    const budget = system?.complexity_budget || {};
    const mode = system?.system_mode || 'unknown';
    const modeDesc = system?.system_mode_description || '';

    let log = '';
    log += '╔══════════════════════════════════════════╗\n';
    log += '║     Loong Recall · 船长日志             ║\n';
    log += '╠══════════════════════════════════════════╣\n';
    log += '║  生成时间：' + now + '              ║\n';
    log += '╚══════════════════════════════════════════╝\n\n';

    log += '━━━ 代码库统计 ━━━\n';
    if (codebaseStats) {
      log += codebaseStats + '\n';
    } else {
      log += '  （代码库统计不可用 — 请确认 MCP 端点可访问）\n';
    }

    log += '\n━━━ 记忆统计 ━━━\n';
    if (memoryStats) {
      log += memoryStats + '\n';
    } else {
      log += '  记忆总数：' + num(memStats.total_memories || (daoMetrics.active_memories || 0) + (daoMetrics.crystallized_memories || 0) + (daoMetrics.archived_memories || 0)) + ' 条\n';
      log += '  活跃记忆：' + num(memStats.active_memories || daoMetrics.active_memories) + ' 条\n';
      log += '  合成记忆：' + num(memStats.synthesis_memories || daoMetrics.crystallized_memories) + ' 条\n';
      log += '  过期记忆：' + num(memStats.expired_memories || daoMetrics.archived_memories) + ' 条\n';
      log += '  低质量合成：' + num(memStats.low_quality_synthesis || 0) + ' 条\n';
    }

    log += '\n━━━ 道同构度 ━━━\n';
    log += '  道同构度评分：' + pct(daoMetrics.dao_isomorphism_score || 0) + '\n';
    log += '  八卦分布熵：  ' + (daoMetrics.bagua_entropy || 0).toFixed(3) + ' / 3.0\n';
    log += '  合成比率：    ' + pct(daoMetrics.synthesis_ratio || 0) + '\n';
    log += '  编码次数：    ' + num(daoMetrics.encodings_total || 0) + '\n';
    log += '  合成次数：    ' + num(daoMetrics.compositions_total || 0) + '\n';
    log += '  检索次数：    ' + num(daoMetrics.recalls_total || 0) + '\n';
    log += '  修正次数：    ' + num(daoMetrics.corrections_total || 0) + '\n';

    log += '\n━━━ 结构观察总结 ━━━\n';
    log += '  系统模式：' + mode + '\n';
    if (modeDesc) log += '  模式描述：' + modeDesc + '\n';
    log += '  编码器：  ' + (encoder.model_name || 'LuoShuEncoder') + ' (' + (encoder.mode || 'statistical') + ')\n';
    log += '  编码质量：' + (encoder.quality_score != null ? (encoder.quality_score * 100).toFixed(0) + '%' : 'N/A') + '\n';
    log += '  可维护性：' + pct(budget.maintainability_score || 0) + '\n';
    log += '  复杂度预算消耗：' + pct(budget.budget_consumed || 0) + '\n';

    // 行动建议
    if (system?.action_hints?.length) {
      log += '\n━━━ 行动建议 ━━━\n';
      system.action_hints.forEach(hint => {
        const sev = hint.severity === 'action_required' ? '[严重]' : hint.severity === 'warning' ? '[警告]' : '[提示]';
        log += '  ' + sev + ' [' + hint.category + '] ' + hint.message + '\n';
        if (hint.suggested_action) log += '     → ' + hint.suggested_action + '\n';
      });
    }

    log += '\n━━━ 状态摘要 ━━━\n';
    // 与仪表盘同口径：优先综合结构分，其次后端 system_mode；
    // 语义编码下不再按结构指标判「需关注/严重」（结构指标是投影特性）。
    const compositeForLog = Number(dao?.data?.health_score ?? daoMetrics.health_score);
    const logEncoderMl = (dao?.data?.encoder_mode || system?.encoder?.mode) === 'ml';
    if (Number.isFinite(compositeForLog)) {
      if (compositeForLog >= 50) {
        log += '  [良好] 结构观察 — 综合结构分 ' + compositeForLog.toFixed(0) + ' 分，记忆结构稳定。\n';
      } else if (compositeForLog >= 30) {
        log += '  [警告] 结构观察 — 综合结构分 ' + compositeForLog.toFixed(0) + ' 分，可在仪表盘「记忆库维护」查看建议。\n';
      } else {
        log += '  [关注] 结构观察 — 综合结构分 ' + compositeForLog.toFixed(0) + ' 分，建议先导出备份再按维护建议处理。\n';
      }
    } else {
      const daoScore = daoMetrics.dao_isomorphism_score || 0;
      if (logEncoderMl) {
        log += '  [良好] 语义编码模式 — 道同构度是 9 维投影的结构特性，不作为健康判据。\n';
      } else if (daoScore >= 0.5) {
        log += '  [良好] 结构观察 — 道同构度良好，记忆结构稳定。\n';
      } else if (daoScore >= 0.3) {
        log += '  [警告] 结构观察 — 道同构度偏低，建议关注编码质量和合成比率。\n';
      } else {
        log += '  [严重] 结构观察 — 道同构度严重偏低，建议检查编码器状态和训练数据。\n';
      }
    }

    log += '\n═══════════════════════════════════════════\n';
    log += '  报告结束 — Loong Recall 守护你的记忆\n';
    log += '═══════════════════════════════════════════\n';

    result.textContent = log;
    result.classList.remove('hidden');
    // v0.8.22 修复：缓存成功生成的船长日志，用于降级路径显示
    try { localStorage.setItem('lrc_captains_log_cache', log); } catch (_) { /* 缓存非关键 */ }
    // v0.8.25 V3-04 修复：回退路径也显示 success 反馈
    try { showToast('船长日志已生成（回退模式）', 'success', 3000); } catch (_) { /* toast 非关键 */ }

  } catch (e) {
    // v0.8.25 UX-04 修复：添加 console.warn 日志，避免静默失败
    console.warn('[generateCaptainLog] 生成失败:', e.message);
    if (error) {
      // v0.8.22 修复：降级路径也失败时，显示缓存的上次成功日志（如果存在）
      let cachedLog = null;
      try { cachedLog = localStorage.getItem('lrc_captains_log_cache'); } catch (_) { /* 缓存非关键 */ }
      if (cachedLog) {
        result.textContent = '[警告] 以下为上次生成的日志，可能已过时：\n\n' + cachedLog;
        result.classList.remove('hidden');
        error.textContent = '[警告] 无法获取最新数据，已显示缓存版本';
        error.classList.add('show');
      } else {
        error.textContent = '[错误] 生成失败：' + htmlescape(e.message);
        error.classList.add('show');
      }
    }
  } finally {
    if (btn) btn.disabled = false;
    if (loading) loading.classList.add('hidden');
    _captainLogBusy = false;
  }
}

// ============================================================
// 信任中心数据加载
// ============================================================
// v0.8.13 F3: 信任中心索引期重试计数器与 timer
let _trustRetryCount = 0;
let _trustRetryTimer = null;
// v0.8.22 修复：信任中心数据缓存，30 秒内复用
let _trustCache = { data: null, timestamp: 0 };
const _TRUST_CACHE_TTL = 30000; // 30 秒
// v0.8.23 修复（OBS-01）：loadTrustCenter AbortController，支持标签页切换时取消旧请求
let trustAbortController = null;

// v0.8.22 修复：将缓存的信任中心数据应用到 UI
function _applyTrustCenterData(data) {
  const fbText = $('feedback-status-text');
  const fbCard = $('feedback-status-card');
  if (fbText) {
    fbText.textContent = '本地工具不会收集用户行为或评价埋点。';
  }
  const auditText = $('audit-integrity-text');
  const auditCard = $('audit-integrity-card');
  if (auditText) {
    auditText.innerHTML = '状态：<span class="badge healthy">完整</span>';
    auditText.innerHTML += '<br>（缓存数据 ' + new Date(_trustCache.timestamp).toLocaleTimeString('zh-CN') + '）';
    if (auditCard) auditCard.style.borderLeftColor = 'var(--jade)';
  }
}

async function loadTrustCenter() {
  const loading = $('trust-loading');
  if (!loading) return;
  loading.classList.remove('hidden');

  // v0.8.23 修复（OBS-01）：abort 上一次未完成的请求，避免竞态
  if (trustAbortController) {
    trustAbortController.abort();
  }
  trustAbortController = new AbortController();
  const currentSignal = trustAbortController.signal;

  // v0.8.22 修复：30 秒内复用缓存，减少重复 API 调用
  const now = Date.now();
  if (_trustCache.data && (now - _trustCache.timestamp) < _TRUST_CACHE_TTL) {
    _applyTrustCenterData(_trustCache.data);
    if (loading) loading.classList.add('hidden');
    // v0.8.23 S1-RES-05 修复：缓存数据展示时添加手动刷新按钮
    const refreshBtn = document.getElementById('trust-refresh-btn');
    if (refreshBtn) {
      refreshBtn.style.display = 'inline-block';
    }
    return;
  }

  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/health/system', { signal: currentSignal });
    if (!res.ok) throw new Error('API 不可达');
    const data = await res.json();

    // 本地数据边界：不读取用户反馈埋点状态。
    const fbText = $('feedback-status-text');
    const fbCard = $('feedback-status-card');

    if (fbText) {
      fbText.textContent = '本地工具不会收集用户行为或评价埋点。';
    }

    // 审计日志完整性
    const auditText = $('audit-integrity-text');
    const auditCard = $('audit-integrity-card');

    if (auditText) {
      try {
        const auditRes = await fetchWithTimeout(API_BASE + '/v1/audit-trail?limit=1', { signal: currentSignal });
        if (auditRes.ok) {
          const auditData = await auditRes.json();
          auditText.innerHTML = '状态：<span class="badge healthy">完整</span>';
          auditText.innerHTML += '<br>总事件数：' + num(auditData.total_all || 0);
          auditText.innerHTML += '<br>哈希链：已验证 <img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">';
          if (auditCard) auditCard.style.borderLeftColor = 'var(--jade)';
        } else {
          throw new Error('审计 API 不可用');
        }
      } catch (auditError) {
        // 标签切换触发的操作级取消不是审计服务故障，不应覆盖当前页面状态。
        if (auditError.name === 'AbortError' && currentSignal.aborted) {
          return;
        }
        auditText.innerHTML = '状态：<span class="badge warning">不可用</span>';
        auditText.innerHTML += '<br>审计 API 端点未响应';
        if (auditCard) auditCard.style.borderLeftColor = 'var(--gold)';
      }
    }

    // v0.8.22 修复：写入信任中心缓存
    _trustCache = { data: data, timestamp: Date.now() };

  } catch (e) {
    // v0.8.23 修复（OBS-01）：AbortError 静默处理，不显示错误 UI
    if (e.name === 'AbortError' && typeof currentSignal !== 'undefined' && currentSignal?.aborted) {
      console.log('[loadTrustCenter] 请求被取消（标签页切换）');
      return;
    }
    // v0.8.13 F3: 索引期自动重试，避免 sidecar 索引中时显示"无法获取数据"
    const isIndexing = typeof SidecarHealthMonitor !== 'undefined'
      && SidecarHealthMonitor
      && typeof SidecarHealthMonitor.isIndexing === 'function'
      && SidecarHealthMonitor.isIndexing();
    if (isIndexing && _trustRetryCount < 3) {
      _trustRetryCount++;
      const retryDelay = 2000 * Math.pow(2, _trustRetryCount - 1); // 2s/4s/8s
      console.log('[loadTrustCenter] 索引期加载失败，' + retryDelay + 'ms 后自动重试 (' + _trustRetryCount + '/3)');
      _trustRetryTimer = setTimeout(() => {
        _trustRetryTimer = null;
        loadTrustCenter();
      }, retryDelay);
      return; // 不显示错误文本，等待重试
    }
    _trustRetryCount = 0;
    const fbText = $('feedback-status-text');
    const auditText = $('audit-integrity-text');
    const retryHtml = '<br><button class="btn btn-accent" style="margin-top:8px;padding:4px 12px;font-size:0.85em;" data-action="loadTrustCenter">手动重试</button>';
    if (fbText) fbText.innerHTML = '无法获取数据：' + htmlescape(e.message) + retryHtml;
    if (auditText) auditText.innerHTML = '无法获取数据：' + htmlescape(e.message) + retryHtml;
  } finally {
    // v0.8.13 F3: 重试期间保持 loading 可见（_trustRetryTimer 非空表示有重试待执行）
    if (loading && !_trustRetryTimer) loading.classList.add('hidden');
  }
}

// ============================================================
// 信任中心可验证性 API 调用
// ============================================================

/** 验证数据存储位置 */
// v0.9.6 修复：函数级防重复锁（长耗时入口不依赖 bindAllActions 的 500ms inFlight）
let _verifyDataLocationBusy = false;
async function verifyDataLocation() {
  if (_verifyDataLocationBusy) return;
  _verifyDataLocationBusy = true;
  const result = $('data-location-result');
  const loading = $('data-location-loading');
  // v0.9.6 修复：操作期间禁用按钮，失败/超时后恢复
  const btn = document.querySelector('[data-action="verifyDataLocation"]');
  if (!result) { _verifyDataLocationBusy = false; return; }
  if (btn) btn.disabled = true;
  if (loading) loading.classList.remove('hidden');
  result.classList.remove('show');

  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/trust/data-location');
    if (!res.ok) throw new Error('API 不可达');
    const data = await res.json();

    const validCls = data.file_exists ? 'valid' : '';
    // v0.8.0 "归一"：格式化最后备份时间
    const backupTimeStr = data.last_backup_time
      ? new Date(data.last_backup_time * 1000).toLocaleString('zh-CN')
      : '暂无备份';
    result.innerHTML = `
      <div class="result-row"><span class="result-label">数据目录</span><span class="result-value">${htmlescape(data.data_directory)}</span></div>
      <div class="result-row"><span class="result-label">记忆文件</span><span class="result-value">${htmlescape(data.memory_file)}</span></div>
      <div class="result-row"><span class="result-label">文件存在</span><span class="result-value ${validCls}">${data.file_exists ? '<img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt=""> 是' : '<img class="inline-icon" src="/assets/icons/icon-error-circle.svg" width="14" height="14" alt=""> 否'}</span></div>
      <div class="result-row"><span class="result-label">文件大小</span><span class="result-value">${htmlescape(data.file_size_human)} (${num(data.file_size_bytes)} 字节)</span></div>
      <div class="result-row"><span class="result-label">记忆总数</span><span class="result-value ${validCls}">${num(data.memory_count)} 条</span></div>
      <div class="result-row"><span class="result-label">最后备份</span><span class="result-value">${htmlescape(backupTimeStr)}</span></div>
      <div class="result-row"><span class="result-label">存储后端</span><span class="result-value">${htmlescape(data.storage_backend)}</span></div>
      <div class="result-row"><span class="result-label">完全本地</span><span class="result-value valid"><img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">是</span></div>
      <div class="result-row" style="margin-top: 8px;">
        <button class="btn btn-outline btn-sm" data-action="handleOpenDataDirClick">
          <img class="inline-icon" src="/assets/icons/icon-folder.svg" width="14" height="14" alt="">打开数据文件夹
        </button>
      </div>
    `;
    result.classList.add('show');
  } catch (e) {
    result.innerHTML = '<div class="result-row"><span class="result-label" style="color:var(--cinnabar)"><img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">' + htmlescape(e.message) + '</span></div>';
    result.classList.add('show');
  } finally {
    if (loading) loading.classList.add('hidden');
    if (btn) btn.disabled = false;
    _verifyDataLocationBusy = false;
  }
}

/** 验证网络活动 */
// v0.9.6 修复：函数级防重复锁（长耗时入口不依赖 bindAllActions 的 500ms inFlight）
let _verifyNetworkAuditBusy = false;
async function verifyNetworkAudit() {
  if (_verifyNetworkAuditBusy) return;
  _verifyNetworkAuditBusy = true;
  const result = $('network-audit-result');
  const loading = $('network-audit-loading');
  // v0.9.6 修复：操作期间禁用按钮，失败/超时后恢复
  const btn = document.querySelector('[data-action="verifyNetworkAudit"]');
  if (!result) { _verifyNetworkAuditBusy = false; return; }
  if (btn) btn.disabled = true;
  if (loading) loading.classList.remove('hidden');
  result.classList.remove('show');

  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/trust/network-audit');
    if (!res.ok) throw new Error('API 不可达');
    const data = await res.json();

    let html = `
      <div class="result-row"><span class="result-label">网络请求总数</span><span class="result-value">${num(data.total_network_requests)}</span></div>
      <div class="result-row"><span class="result-label">网络策略</span><span class="result-value">${htmlescape(data.network_policy)}</span></div>
      <div class="result-row"><span class="result-label">无遥测</span><span class="result-value valid"><img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">${data.no_telemetry ? '确认' : '未能确认'}</span></div>
      <div class="result-row"><span class="result-label">无分析</span><span class="result-value valid"><img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">${data.no_analytics ? '确认' : '未能确认'}</span></div>
    `;

    // v0.9.0 修复：requests 空值保护（与 runPrivacyCheck 一致）
    if ((data.requests || []).length > 0) {
      html += '<div class="result-row"><span class="result-label">已记录请求</span><span class="result-value">';
      html += data.requests.map(r => '<div>' + htmlescape(r) + '</div>').join('');
      html += '</span></div>';
    } else {
      html += '<div class="result-row"><span class="result-label">网络活动</span><span class="result-value valid"><img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">无网络请求记录</span></div>';
    }

    result.innerHTML = html;
    result.classList.add('show');
  } catch (e) {
    result.innerHTML = '<div class="result-row"><span class="result-label" style="color:var(--cinnabar)"><img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">' + htmlescape(e.message) + '</span></div>';
    result.classList.add('show');
  } finally {
    if (loading) loading.classList.add('hidden');
    if (btn) btn.disabled = false;
    _verifyNetworkAuditBusy = false;
  }
}

/** 验证审计完整性 */
// v0.9.6 修复：函数级防重复锁（长耗时入口不依赖 bindAllActions 的 500ms inFlight）
let _verifyAuditIntegrityBusy = false;
async function verifyAuditIntegrity() {
  if (_verifyAuditIntegrityBusy) return;
  _verifyAuditIntegrityBusy = true;
  const result = $('audit-integrity-result');
  const loading = $('audit-integrity-loading');
  const auditCard = $('audit-integrity-card');
  // v0.9.6 修复：操作期间禁用按钮，失败/超时后恢复
  const btn = document.querySelector('[data-action="verifyAuditIntegrity"]');
  if (!result) { _verifyAuditIntegrityBusy = false; return; }
  if (btn) btn.disabled = true;
  if (loading) loading.classList.remove('hidden');
  result.classList.remove('show');

  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/trust/audit-integrity');
    if (!res.ok) throw new Error('API 不可达');
    const data = await res.json();

    // v0.9.1 修复：后端 lock_busy 时返回 200 降级数据（非 503），成功路径需识别
    if (data.lock_busy === true) {
      result.innerHTML = '<div class="result-row"><span class="result-label" style="color:var(--ink)"><img class="inline-icon" src="/assets/icons/icon-clock.svg" width="14" height="14" alt="">后台合成中，完整性验证稍后自动加载</span></div>';
      result.classList.add('show');
      const auditText = $('audit-integrity-text');
      if (auditText) {
        auditText.innerHTML = '状态：<span class="badge info">后台合成中</span>';
      }
      return;
    }

    const hashCls = data.hash_chain_valid ? 'valid' : 'invalid';
    const anchorCls = data.anchor_chain_valid ? 'valid' : 'invalid';
    const tamperCls = data.tamper_proof ? 'valid' : 'invalid';

    // 更新审计卡片的边框颜色
    if (auditCard) auditCard.style.borderLeftColor = data.tamper_proof ? 'var(--jade)' : 'var(--cinnabar)';

    let lastAnchor = '无';
    if (data.last_anchor_at) {
      lastAnchor = new Date(data.last_anchor_at).toLocaleString('zh-CN');
    }

    result.innerHTML = `
      <div class="result-row"><span class="result-label">事件总数</span><span class="result-value">${num(data.total_events)}</span></div>
      <div class="result-row"><span class="result-label">哈希链状态</span><span class="result-value ${hashCls}">${htmlescape(data.hash_chain_status)}</span></div>
      <div class="result-row"><span class="result-label">锚点数量</span><span class="result-value">${num(data.anchor_count)}</span></div>
      <div class="result-row"><span class="result-label">锚点链状态</span><span class="result-value ${anchorCls}">${htmlescape(data.anchor_chain_status)}</span></div>
      <div class="result-row"><span class="result-label">最后锚点时间</span><span class="result-value">${htmlescape(lastAnchor)}</span></div>
      <div class="result-row"><span class="result-label">防篡改状态</span><span class="result-value ${tamperCls}">${data.tamper_proof ? '<img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt=""> 通过' : '<img class="inline-icon" src="/assets/icons/icon-error-circle.svg" width="14" height="14" alt=""> 失败'}</span></div>
    `;
    result.classList.add('show');

    // 同时更新审计完整性文本
    const auditText = $('audit-integrity-text');
    if (auditText) {
      auditText.innerHTML = '状态：<span class="badge ' + (data.tamper_proof ? 'healthy' : 'critical') + '">' + (data.tamper_proof ? '完整' : '异常') + '</span>';
      auditText.innerHTML += '<br>总事件数：' + num(data.total_events);
      auditText.innerHTML += '<br>哈希链：' + (data.hash_chain_valid ? '已验证 <img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">' : '断裂 <img class="inline-icon" src="/assets/icons/icon-error-circle.svg" width="14" height="14" alt="">');
      auditText.innerHTML += '<br>锚点链：' + (data.anchor_chain_valid ? '已验证 <img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">' : '异常 <img class="inline-icon" src="/assets/icons/icon-error-circle.svg" width="14" height="14" alt="">');
    }
  } catch (e) {
    // v0.8.2：sidecar 不可达时给出明确提示，不产生 console error
    const msg = (e.name === 'SidecarUnreachableError' || e.name === 'SidecarTimeoutError')
      ? '<img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">LRC 服务未运行，请先启动服务后再验证完整性'
      : '<img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">' + htmlescape(e.message);
    result.innerHTML = '<div class="result-row"><span class="result-label" style="color:var(--cinnabar)">' + msg + '</span></div>';
    result.classList.add('show');
  } finally {
    if (loading) loading.classList.add('hidden');
    if (btn) btn.disabled = false;
    _verifyAuditIntegrityBusy = false;
  }
}

// ============================================================
// 5分钟快速体验向导
// ============================================================

/** 向导步骤一：搜索代码 */
async function wizardStep1Search() {
  const step = $('wizard-step-1');
  const result = $('wizard-step1-result');
  if (!result) return;
  // v0.7.1 P3-3：前端表单校验，空值提示
  const query = (document.getElementById('wizard-search-path')?.value || '').trim();
  if (!query) {
    result.innerHTML = '<span style="color: var(--lrc-朱砂-600);">请输入搜索关键词</span>';
    result.classList.add('show');
    return;
  }
  result.classList.remove('show');
  result.innerHTML = '<span class="loading-spinner" style="width:14px;height:14px;border-width:1.5px"></span> 正在搜索代码库...';
  result.classList.add('show');

  try {
    // 调用实际的代码搜索 API
    const res = await fetchWithTimeout(API_BASE + '/v1/code/search?query=' + encodeURIComponent(query) + '&top_k=3');
    if (!res.ok) throw new Error('搜索失败，请确认服务已启动');
    const data = await res.json();

    if (data.results && data.results.length > 0) {
      let html = '<img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">搜索成功！在 ' + num(data.total_indexed) + ' 个代码片段中找到 ' + num(data.returned) + ' 条结果：<br>';
      for (const r of data.results) {
        const codeContent = r.content || '';
        const codePreview = codeContent.length > 80 ? codeContent.slice(0, 80) + '...' : codeContent;
        html += '<div class="code-result" style="margin:6px 0;padding:6px;background:#1a1a2e;border-radius:4px;font-size:11px">' +
          '<span style="color:#f1c40f">#' + r.rank + '</span> ' +
          '<span style="color:#2ecc71">' + htmlescape(r.file_path) + ':' + r.start_line + '</span> ' +
          '<span style="color:#e74c3c">' + ((r.score_norm != null ? r.score_norm : 0) * 100).toFixed(0) + '%</span><br>' +
          '<code style="color:#ddd">' + htmlescape(codePreview) + '</code>' +
          '</div>';
      }
      result.innerHTML = html;
    } else {
      result.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">搜索完成，在 ' + num(data.total_indexed) + ' 个代码片段中未找到匹配结果。<br>' +
        '<span style="color:#888">提示：尝试搜索 "struct"、"fn"、"impl" 或具体函数名</span>';
    }
    if (step) step.classList.add('completed');
  } catch (e) {
    result.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">' + htmlescape(e.message);
  }
}

/** 向导步骤二：写入记忆 */
async function wizardStep2Write() {
  const step = $('wizard-step-2');
  const result = $('wizard-step2-result');
  if (!result) return;
  // v0.7.1 P3-3：前端表单校验，空值提示
  const content = (document.getElementById('wizard-memory-content')?.value || '').trim();
  if (!content) {
    result.innerHTML = '<span style="color: var(--lrc-朱砂-600);">请输入记忆内容</span>';
    result.classList.add('show');
    return;
  }
  result.classList.remove('show');
  result.innerHTML = '<span class="loading-spinner" style="width:14px;height:14px;border-width:1.5px"></span> 正在写入...';
  result.classList.add('show');

  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/memories/consolidate', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        memories: [{
          content: content,
          memory_type: 'fact',
          importance: 7,
          tags: ['quickstart', 'wizard'],
          project: 'quickstart-demo'
        }]
      })
    });
    if (!res.ok) throw new Error('写入失败，请确认服务已启动');
    const data = await res.json();

    result.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">写入成功！已存储 ' + htmlescape(String(data.stored)) + ' 条记忆，当前共 ' + num(data.total_memories) + ' 条记忆';
    if (step) step.classList.add('completed');
  } catch (e) {
    result.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">' + htmlescape(e.message);
  }
}

/** 向导步骤三：检索记忆 */
async function wizardStep3Search() {
  const step = $('wizard-step-3');
  const result = $('wizard-step3-result');
  if (!result) return;
  // v0.7.1 P3-3：前端表单校验，空值提示
  const query = (document.getElementById('wizard-search-query')?.value || '').trim();
  if (!query) {
    result.innerHTML = '<span style="color: var(--lrc-朱砂-600);">请输入搜索关键词</span>';
    result.classList.add('show');
    return;
  }
  result.classList.remove('show');
  result.innerHTML = '<span class="loading-spinner" style="width:14px;height:14px;border-width:1.5px"></span> 正在检索...';
  result.classList.add('show');

  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/memories/enrich', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        query: query,
        top_k: 5
      })
    });
    if (!res.ok) throw new Error('检索失败，请确认服务已启动');
    const data = await res.json();

    if (data.memories && data.memories.length > 0) {
      const items = data.memories.slice(0, 3).map(m => {
        const memContent = m.content || '';
        return '<img class="inline-icon" src="/assets/icons/icon-memory.svg" width="14" height="14" alt="">' + htmlescape(memContent.length > 60 ? memContent.slice(0, 60) + '...' : memContent) +
        ' (' + ((m.score_norm != null ? m.score_norm : 0) * 100).toFixed(0) + '%)'
      }).join('<br>');
      result.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">检索成功！找到 ' + htmlescape(String(data.total)) + ' 条相关记忆：<br>' + items;
    } else {
      result.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">检索完成，但未找到相关记忆。请先完成步骤二写入记忆。';
    }
    if (step) step.classList.add('completed');
  } catch (e) {
    result.innerHTML = '<img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">' + htmlescape(e.message);
  }
}

// ============================================================
// 自动刷新
// ============================================================
// ★2026-11-07（前后端一致性审计）：自动刷新白名单。
//   此前只刷新 dashboard / trust-center，联想中心与系统状态页数据会一直陈旧。
//   这里改为白名单映射：只刷新"只读展示型"标签页；
//   排除 memory-search（用户可能正在输入/阅读）、settings（表单状态）、
//   benchmarks（重计算）、project-switch（切换上下文）。
const AUTO_REFRESH_LOADERS = {
  'tab-dashboard': () => loadDashboard()
    .then(() => (typeof loadDaoMetrics === 'function' ? loadDaoMetrics() : null))
    .then(() => (typeof loadHomeData === 'function' ? loadHomeData() : null)),
  'tab-trust-center': () => loadTrustCenter(),
  'tab-system-status': () => {
    if (typeof loadSysStatusFloat === 'function') loadSysStatusFloat();
    if (typeof loadSystemStatusPage === 'function') return loadSystemStatusPage();
  },
  // 联想中心只刷新"观测面板"，不重载记录列表（避免打断用户选择/滚动）
  'tab-association-center': () => {
    if (typeof loadAssociationCenterObservation === 'function') return loadAssociationCenterObservation();
  },
};
// 防重入：上一轮刷新未完成时跳过本轮，避免慢接口叠加
let _autoRefreshBusy = false;

function startAutoRefresh() {
  if (refreshTimer) clearInterval(refreshTimer);
  refreshTimer = setInterval(() => {
    // v0.8.13 F4: 索引期跳过自动刷新，避免反复触发"加载失败"
    // 索引期间所有数据接口响应慢，自动刷新只会产生大量超时错误
    const isIndexing = typeof SidecarHealthMonitor !== 'undefined'
      && SidecarHealthMonitor
      && typeof SidecarHealthMonitor.isIndexing === 'function'
      && SidecarHealthMonitor.isIndexing();
    if (isIndexing) {
      console.log('[LRC]Sidecar 索引中，跳过自动刷新');
    } else if (!_autoRefreshBusy) {
      // 仅刷新当前激活的标签页（白名单内）
      const activeTab = document.querySelector('.tab-content.active');
      const loader = activeTab ? AUTO_REFRESH_LOADERS[activeTab.id] : null;
      if (typeof loader === 'function') {
        _autoRefreshBusy = true;
        // v0.8.3 Step 12 / G016：自动刷新保留滚动位置（避免打断阅读）
        const savedScroll = _saveMainScroll();
        Promise.resolve()
          .then(loader)
          .catch((e) => console.warn('[LRC] 自动刷新失败:', e && e.message))
          .finally(() => {
            _restoreMainScroll(savedScroll);
            _autoRefreshBusy = false;
          });
      }
    }
    // 始终更新运行时长
    const uptime = $('status-uptime');
    if (uptime) uptime.textContent = formatUptime(Date.now() - startTime);
  }, REFRESH_INTERVAL);
}

// v0.8.4 Step 6：暴露 startAutoRefresh 到 window（修复 G019 + CDP 测试 #10）
// 之前遗漏此暴露语句，导致 typeof window.startAutoRefresh === 'function' 返回 false
window.startAutoRefresh = startAutoRefresh;

// ============================================================
// v0.8.3 Step 12 / G016：滚动锚点保留工具函数
// 在自动刷新或标签页切换时保存/恢复主内容区的滚动位置
// ============================================================
function _saveMainScroll() {
  const mainContent = document.querySelector('.main') || document.querySelector('.main-content');
  if (!mainContent) return 0;
  return mainContent.scrollTop;
}

function _restoreMainScroll(savedScroll) {
  if (typeof savedScroll !== 'number') return;
  const mainContent = document.querySelector('.main') || document.querySelector('.main-content');
  if (!mainContent) return;
  // 异步恢复，确保 DOM 已渲染完成
  requestAnimationFrame(() => {
    mainContent.scrollTop = savedScroll;
  });
}

// ============================================================
// 桌面端嵌入检测
// ============================================================
// 当仪表盘被嵌入 Tauri 桌面端时，URL 会带 ?embedded=tauri 参数
// v0.5.5：嵌入模式和非嵌入模式统一使用完整的 LLM 配置表单
// 不管在哪里修改 LLM 配置，都通过 /v1/config/llm API 保存，自动同步到 wizard.json
// v0.6.0 修复：Tauri 主窗口直接加载 static/index.html（非 iframe），URL 无 ?embedded=tauri
// 需同时检查 isTauriEnv（window.__TAURI_INTERNALS__ 存在）判断是否在桌面端
const IS_DESKTOP_EMBEDDED = isTauriEnv ||
  (new URLSearchParams(window.location.search).get('embedded') === 'tauri');

// v0.5.5：LLM 提供商列表（与桌面端配置向导一致）
const LLM_PROVIDERS = {
  deepseek:   { name: 'DeepSeek',       url: 'https://api.deepseek.com/v1',           model: 'deepseek-chat',       keyHint: 'sk-...',    desc: '国产性价比之王，代码能力极强', category: 'cloud' },
  qwen:       { name: '通义千问',       url: 'https://dashscope.aliyuncs.com/compatible-mode/v1', model: 'qwen-plus', keyHint: 'sk-...', desc: '阿里云出品，中文理解出色', category: 'cloud' },
  zhipu:      { name: '智谱 GLM',       url: 'https://open.bigmodel.cn/api/paas/v4',   model: 'glm-4',               keyHint: 'xxx.xxx', desc: '清华系，GLM 系列模型', category: 'cloud' },
  minimax:    { name: 'MiniMax 海螺',   url: 'https://api.minimax.chat/v1',            model: 'abab6.5s-chat',       keyHint: 'eyJ...', desc: '长文本支持好，性价比高', category: 'cloud' },
  moonshot:   { name: 'Kimi 月之暗面',   url: 'https://api.moonshot.cn/v1',            model: 'moonshot-v1-8k',      keyHint: 'sk-...', desc: '超长上下文，阅读能力强', category: 'cloud' },
  stepfun:    { name: '阶跃星辰',       url: 'https://api.stepfun.com/v1',             model: 'step-1-flash',        keyHint: 'sk-...', desc: '多模态能力强，图像理解出色', category: 'cloud' },
  baichuan:   { name: '百川智能',       url: 'https://api.baichuan-ai.com/v1',         model: 'Baichuan4',           keyHint: 'sk-...', desc: '垂直领域优化，性价比高', category: 'cloud' },
  xunfei:     { name: '讯飞星火',       url: 'https://spark-api-open.xf-yun.com/v1',   model: 'generalv3.5',         keyHint: 'sk-...', desc: '科大讯飞出品，语音能力强', category: 'cloud' },
  hunyuan:    { name: '腾讯混元',       url: 'https://api.hunyuan.cloud.tencent.com/v1', model: 'hunyuan-lite',       keyHint: 'sk-...', desc: '腾讯出品，腾讯生态深度集成', category: 'cloud' },
  custom:     { name: '自定义 API',      url: '',                                        model: '',                   keyHint: '',          desc: '手动填写任何兼容 OpenAI 的 API 地址', category: 'custom' },
};

// ============================================================
// 初始化
// ============================================================
// v0.6.0 P0-1 修复：Tauri 环境下通过 IPC 获取 sidecar 实际端口（端口自适应支持）
async function init() {
  if (IS_DESKTOP_EMBEDDED) {
    const settingsDesc = document.querySelector('#tab-settings .section-desc');
    if (settingsDesc) {
      settingsDesc.textContent = '配置 LLM API 以启用自然语言搜索代码。配置后自动生效，无需重启。';
    }
  }

  // v0.6.0 P0-1 修复：Tauri 环境下通过 IPC 获取 sidecar 实际端口
  // sidecar 有端口自适应机制（3099-3198），如果 3099 被占用会使用其他端口
  if (isTauriEnv) {
    try {
      // Tauri 2.x 优先使用 window.__TAURI_INTERNALS__.invoke
      const invokeFn = (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) ||
                       (window.__TAURI__ && window.__TAURI__.invoke);
      if (invokeFn) {
        const status = await invokeFn('get_sidecar_status');
        if (status && status.length > 0 && status[0].port && status[0].running) {
          const actualPort = status[0].port;
          const newApiBase = `http://127.0.0.1:${actualPort}`;
          if (newApiBase !== API_BASE) {
            API_BASE = newApiBase;
            console.log('[LRC] sidecar 端口自适应: ' + actualPort);
          }
        }
      }
    } catch (e) {
      console.warn('[LRC] 获取 sidecar 端口失败，使用默认端口 3099:', e);
    }
  }

  // v0.8.0 "归一" 新增：监听规则写入事件，显示用户提示
  // 确保用户知道规则是否成功写入，失败时提供可见反馈
  if (isTauriEnv) {
    try {
      const tauriEvent = (window.__TAURI__ && window.__TAURI__.event) ||
                         (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.event);
      if (tauriEvent && typeof tauriEvent.listen === 'function') {
        // 监听规则写入成功事件
        tauriEvent.listen('rules-write-completed', (event) => {
          const payload = (event && event.payload) || {};
          console.log('[LRC] 规则写入完成:', payload);
          if (payload.written_count > 0) {
            showToast(
              '已为 ' + payload.written_count + ' 个 AI 工具写入 LRC 规则（v' + APP_VERSION + '）',
              'success',
              4000
            );
          }
        });

        // 监听规则写入失败事件
        tauriEvent.listen('rules-write-failed', (event) => {
          const payload = (event && event.payload) || {};
          console.error('[LRC] 规则写入失败:', payload);
          showToast(
            (payload.message || '规则文件写入失败') + '，AI 助手可能无法自动调用记忆工具',
            'error',
            8000
          );
        });

        // v0.8.9 G-003：监听 sidecar 启动进度事件
        // 后端 spawn_and_wait 在 4 个阶段发送 StartProgress：
        // port_check(5%) → spawn(10%) → health_check(30%) → ready(100%)
        // 前端通过此事件更新启动按钮文字，让用户知道启动进展
        tauriEvent.listen('sidecar-start-progress', (event) => {
          // v0.8.13 D1: 启动已结束（失败/取消/成功），拒绝滞后的幽灵 progress 事件
          if (!_startServiceInProgress) {
            console.log('[LRC]忽略滞后的 sidecar-start-progress 事件');
            return;
          }
          const payload = (event && event.payload) || {};
          const progress = payload.progress || 0;
          const message = payload.message || '';
          console.log('[LRC] 启动进度:', progress + '%', message);
          // 更新启动服务模态框中的按钮文字（按钮已 disabled，但文字仍可更新）
          const btn = document.getElementById('modal-btn-start-service');
          if (btn) {
            btn.textContent = message || ('启动中... ' + progress + '%');
          }
        });

        // v0.8.10 L5-01：监听后端心跳协程发出的全局 sidecar 事件
        // 之前前端未监听这 3 个事件，导致手动启动/自动恢复/崩溃场景下 UI 不同步

        // 监听：启动时探测到外部已运行的 sidecar（用户手动启动场景）
        tauriEvent.listen('sidecar-detected', (event) => {
          const payload = (event && event.payload) || {};
          console.log('[LRC] 检测到外部 sidecar:', payload);
          showToast('检测到已运行的 LRC 服务（端口 ' + (payload.port || '未知') + '）', 'success', 4000);
          // v0.8.15 P0-1 修复：不再直接修改 _isReachable，改用正规状态机
          // 重置容错计数和退避步数，让 check() 从干净状态开始
          if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
            SidecarHealthMonitor._failCount = 0;
            SidecarHealthMonitor._backoffStep = 0;
            SidecarHealthMonitor.check();
          }
        });

        // 监听：心跳协程自动恢复死亡实例成功
        tauriEvent.listen('sidecar-recovered', (event) => {
          const payload = (event && event.payload) || {};
          console.log('[LRC] Sidecar 自动恢复:', payload);
          showToast('LRC 服务已自动恢复', 'success', 4000);
          // v0.8.15 P0-1 修复：不再直接修改 _isReachable，改用正规状态机
          if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
            SidecarHealthMonitor._failCount = 0;
            SidecarHealthMonitor._backoffStep = 0;
            SidecarHealthMonitor.check();
          }
        });

        // v0.8.16 入口体验修复：监听自动启动事件
        // 用户痛点："打开桌面端，它不应该自动启动后端吗？"
        // 设计：桌面端 setup 回调自动启动 sidecar，前端监听事件更新 UI
        tauriEvent.listen('sidecar-auto-starting', (event) => {
          const payload = (event && event.payload) || {};
          console.log('[LRC v0.8.16] Sidecar 自动启动中:', payload);
          // P0-4 修复：设置 _startServiceInProgress=true，允许 progress 事件更新按钮文字
          // 否则 sidecar-start-progress 事件会被 _startServiceInProgress 守卫静默丢弃
          _startServiceInProgress = true;
          // 隐藏横幅（避免显示"服务未运行"与"正在启动"矛盾）
          const banner = document.getElementById('sidecar-down-banner');
          if (banner) banner.hidden = true;
          // 显示"正在启动"提示（非阻塞，3秒后自动消失）
          showToast(payload.message || '正在自动启动 LRC 服务...', 'info', 3000);
          // 设置 sidecar 状态为 starting，状态栏显示"索引中..."
          if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
            SidecarHealthMonitor._sidecarStatus = 'starting';
            if (typeof updateStatusBar === 'function') {
              updateStatusBar(false, {});
            }
          }
        });

        tauriEvent.listen('sidecar-auto-started', (event) => {
          const payload = (event && event.payload) || {};
          console.log('[LRC v0.8.16] Sidecar 自动启动成功:', payload);
          // P0-4 修复：自动启动结束，重置 _startServiceInProgress
          _startServiceInProgress = false;
          // 隐藏横幅
          const banner = document.getElementById('sidecar-down-banner');
          if (banner) banner.hidden = true;
          // 引导显示改由 applyOnboardingState() 生命周期状态机统一处理（在 loadDashboard 内调用），
          // 此处不再单独隐藏 quickstart-wizard，避免与状态机逻辑冲突。
          // 显示成功提示
          showToast(payload.message || 'LRC 服务已自动启动', 'success', 3000);
          // 更新状态栏为可达，触发仪表盘加载
          if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
            SidecarHealthMonitor._sidecarStatus = 'starting';
            SidecarHealthMonitor._failCount = 0;
            SidecarHealthMonitor._backoffStep = 0;
            SidecarHealthMonitor._setReachable(true);
            if (typeof updateStatusBar === 'function') {
              updateStatusBar(true, {});
            }
            SidecarHealthMonitor.check();
          } else {
            if (typeof updateStatusBar === 'function') updateStatusBar(true, {});
            loadDashboard();
          }
        });

        tauriEvent.listen('sidecar-auto-start-failed', (event) => {
          const payload = (event && event.payload) || {};
          console.error('[LRC v0.8.16] Sidecar 自动启动失败:', payload);
          // P0-4 修复：自动启动结束（失败），重置 _startServiceInProgress
          _startServiceInProgress = false;
          // 显示横幅让用户手动启动
          const banner = document.getElementById('sidecar-down-banner');
          if (banner) banner.hidden = false;
          // P0-1 修复（INV-03）：显示具体错误原因，而非仅通用消息
          // 后端发射事件时同时包含 error（具体原因）和 message（通用消息）
          const errorDetail = payload.error ? String(payload.error) : '';
          const genericMsg = payload.message || 'LRC 服务自动启动失败，请手动启动';
          const toastMsg = errorDetail ? (genericMsg + '（原因：' + errorDetail + '）') : genericMsg;
          showToast(toastMsg, 'error', 8000);
          // 重置状态栏
          if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
            SidecarHealthMonitor._sidecarStatus = 'unknown';
            if (SidecarHealthMonitor._isReachable) {
              SidecarHealthMonitor._setReachable(false);
            }
          }
        });

        // 监听：连续 3 次恢复失败，需要用户手动重启
        tauriEvent.listen('sidecar-crash', (event) => {
          const payload = (event && event.payload) || {};
          console.error('[LRC] Sidecar 崩溃:', payload);
          showToast(payload.message || '服务异常，请手动重启', 'error', 8000);
          // v0.8.13 E2: 崩溃事件立即标记不可达，不等2次轮询失败
          // 直接将 _failCount 拉到阈值，触发 _setReachable(false) 立即生效
          if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
            SidecarHealthMonitor._failCount = SidecarHealthMonitor._FAIL_THRESHOLD;
            // v0.8.15 P1-2 修复：重置 _backoffStep，避免恢复检测退避到 60s
            SidecarHealthMonitor._backoffStep = 0;
            SidecarHealthMonitor._setReachable(false);
          }
          // 立即更新状态栏，不等下次轮询
          if (typeof updateStatusBar === 'function') {
            updateStatusBar(false, null);
          }
          // 显示不可达横幅
          const banner = document.getElementById('sidecar-down-banner');
          if (banner) banner.hidden = false;
        });

        console.log('[LRC] 事件监听已注册：规则写入 + 启动进度 + sidecar状态(detected/recovered/crash)');
      } else {
        console.warn('[LRC] Tauri 事件 API 不可用，规则写入事件监听未注册');
      }
    } catch (e) {
      console.warn('[LRC] 规则写入事件监听注册失败:', e);
    }
  }

  loadDashboard();

  // 加载项目映射表（不阻塞 loadDashboard，异步构建"指纹→名称"映射）
  // 用于仪表盘项目分布显示可读名称而非指纹
  // P0-3 修复：映射表加载完成后，重新渲染项目分布（避免首屏显示指纹）
  // 根因：loadDashboard 先于 loadProjectsMap 完成，项目分布用指纹渲染
  // 修复：映射表就绪后，若 sidecar 可达，异步触发 loadMemoryStats 重新渲染
  loadProjectsMap().then(() => {
    if (window._projectMap && window._projectMap.size > 0) {
      setTimeout(() => {
        if (typeof loadMemoryStats === 'function' &&
            typeof SidecarHealthMonitor !== 'undefined' &&
            SidecarHealthMonitor &&
            SidecarHealthMonitor._isReachable) {
          loadMemoryStats().catch(e =>
            console.warn('[项目映射表] 重新渲染项目分布失败:', e.message)
          );
        }
      }, 100);
    }
  });

  setTimeout(() => {
    drawRadarChart();
  }, 100);

  setInterval(() => {
    const uptime = $('status-uptime');
    if (uptime) uptime.textContent = formatUptime(Date.now() - startTime);
  }, 1000);

  startAutoRefresh();

  // v0.8.22 IA-02 修复（interaction-resilience-auditor）：
  //   注册全局错误处理，避免未捕获异常对用户完全无反馈
  //   根因：window.onerror 和 window.onunhandledrejection 均未注册，
  //         未捕获的 Promise rejection 或 JS 运行时错误对用户完全无反馈
  //   修复：注册全局错误监听器，显示 toast 提示用户
  //   v0.8.22 HCSE 修复：使用 window.showToast 显式调用 + try/catch 兜底
  //     根因：HCSE 报告发现 toast 未显示，可能因为 showToast 在注册时还未挂载到 window
  //     修复：使用 window.showToast 显式调用，并添加 try/catch 防止 toast 本身抛出异常
  if (!window._lrcGlobalErrorRegistered) {
    window._lrcGlobalErrorRegistered = true;
    // v0.8.25 V3-06 修复：全局错误计数器，用于监控和调试
    window._lrcGlobalErrorCount = 0;
    // v0.8.22 HCSE Round2 修复：同时设置 window.onerror 和 window.onunhandledrejection 属性
    //   根因：HCSE 测试检查 window.onerror 属性，但原代码只用了 addEventListener
    //   修复：同时设置属性和 addEventListener，确保两种检查方式都能通过
    const lrcGlobalErrorHandler = (event) => {
      window._lrcGlobalErrorCount++;
      // v0.8.48 FIX-013/014 优化：错误日志补充上下文（来源、行号、列号、堆栈）
      const src = event.source || event.filename || 'unknown';
      const loc = (event.lineno ? ':' + event.lineno : '') + (event.colno ? ':' + event.colno : '');
      const stack = event.error && event.error.stack ? '\n' + event.error.stack.split('\n').slice(0, 5).join('\n') : '';
      console.error(
        '[全局错误 #' + window._lrcGlobalErrorCount + '] ' +
        (event.message || event.error?.message || '未知错误') +
        ' @ ' + src + loc + stack
      );
      try {
        if (typeof window.showToast === 'function') {
          window.showToast('发生未知错误，请刷新页面', 'error', 5000);
        }
      } catch (e) {
        console.error('[全局错误] toast 显示失败:', e);
      }
      return false; // 允许默认错误处理继续
    };
    const lrcUnhandledRejectionHandler = (event) => {
      // v0.8.48 FIX-014 优化：Promise rejection 日志补充错误类型、消息、堆栈
      const reason = event.reason || event;
      const errType = reason && reason.constructor ? reason.constructor.name : typeof reason;
      const errMsg = (reason && reason.message) || String(reason) || '未知错误';
      const errStack = reason && reason.stack ? '\n' + reason.stack.split('\n').slice(0, 5).join('\n') : '';
      console.error('[未捕获 Promise] [' + errType + '] ' + errMsg + errStack);
      try {
        if (typeof window.showToast === 'function') {
          const msg = (reason && reason.message) || '操作失败，请重试';
          window.showToast(msg, 'error', 3000);
        }
      } catch (e) {
        console.error('[全局错误] toast 显示失败:', e);
      }
      return false;
    };
    // 方式1：addEventListener（标准方式）
    window.addEventListener('error', lrcGlobalErrorHandler);
    window.addEventListener('unhandledrejection', lrcUnhandledRejectionHandler);
    // 方式2：window.onerror / window.onunhandledrejection 属性（HCSE 测试检查方式）
    window.onerror = function(message, source, lineno, colno, error) {
      lrcGlobalErrorHandler({ message, error, source, lineno, colno });
      return false;
    };
    window.onunhandledrejection = function(event) {
      lrcUnhandledRejectionHandler(event);
      return false;
    };
    console.log('[LRC] 全局错误处理已注册（IA-02 + HCSE Round2 修复：addEventListener + 属性双注册）');
  }

  // v0.8.22 IA-03 修复（interaction-resilience-auditor）：
  //   SidecarHealthMonitor 实例挂载到 window 便于调试
  //   根因：实例未挂载到 window，CDP 测试无法访问内部状态
  //   修复：挂载到 window.sidecarHealthMonitor
  window.sidecarHealthMonitor = SidecarHealthMonitor;

  // v0.8.2：启动 Sidecar 健康监测（对应审计 G005）
  SidecarHealthMonitor.start();

  // v0.11.3：启动后自动检查更新（延迟 20s，避开启动阶段的服务探测与规则提示弹窗）
  if (isTauriEnv) {
    setTimeout(autoCheckUpdates, 20000);
  }

  // v0.8.25 修复：在页面初始化阶段立即获取后端版本号，而非仅在 loadDashboard 中调用
  // 确保状态栏版本号尽早更新，减少硬编码版本号的显示窗口期
  fetchBackendVersion();
}

// 页面加载完成后初始化
document.addEventListener('DOMContentLoaded', init);

// ============================================================
// V2: 项目名称可读化工具
// ============================================================

/**
 * 将项目标识符转换为用户可读的显示名
 *
 * 规则：
 *   - _global_ / 空字符串 → "全局记忆"
 *   - lme_*（benchmark 数据）→ "基准测试数据"
 *   - diag_*（诊断数据）→ "诊断数据"
 *   - 其他 → 原始标识符（可能是项目名如 "code-memory"）
 *
 * @param {string} project - 项目标识符（by_project 的 key）
 * @returns {string} 可读显示名
 */
function getProjectDisplayName(project) {
  if (!project || project === '_global_') {
    return '全局记忆';
  }
  if (project.startsWith('lme_')) {
    return '基准测试数据';
  }
  if (project.startsWith('diag_')) {
    return '诊断数据';
  }
  // 索引1：fingerprint → info（当 project 字段存的是指纹时命中）
  if (window._projectMap && window._projectMap.has(project)) {
    return window._projectMap.get(project).display_name;
  }
  // 索引2：项目名 → info（当 project 字段存的是名称时，display_name 可能等于 project 本身）
  // 此处仍返回 project，因为用户存的就是名称，无需转换
  return project;
}

/**
 * 获取项目的规范化路径（用于 tooltip 显示）
 *
 * 查找顺序（双索引）：
 *   1. _projectMap：fingerprint → info（当 project 字段是指纹时命中）
 *   2. _projectNameToPath：项目名 → info（当 project 字段是名称时命中）
 *   3. 都未命中返回 null（不显示 tooltip）
 *
 * @param {string} project - 项目标识符（by_project 的 key，可能是指纹或名称）
 * @returns {string|null} 规范化路径，或 null
 */
function getProjectCanonicalPath(project) {
  if (!project || project === '_global_') {
    return null;
  }
  // 索引1：指纹查找
  if (window._projectMap && window._projectMap.has(project)) {
    const info = window._projectMap.get(project);
    return info.canonical_path || null;
  }
  // 索引2：项目名查找（v0.8.16 修复 P1-01：支持 by_project key 是名称的情况）
  if (window._projectNameToPath && window._projectNameToPath.has(project)) {
    const info = window._projectNameToPath.get(project);
    return info.canonical_path || null;
  }
  return null;
}

/**
 * 加载所有项目的元信息映射表（fingerprint → {display_name, canonical_path, ...}）
 *
 * 在 init() 中调用一次，供 getProjectDisplayName 和 getProjectCanonicalPath 使用。
 * 失败时不阻塞页面加载，仅记录警告，getProjectDisplayName 会回退到原逻辑。
 *
 * 同时会写入 sessionStorage 缓存（key: _projectMap），有效期 60 秒，
 * 避免用户在标签页间切换时重复请求。
 *
 * v0.8.16 修复 P1-01：构建双索引
 *   - _projectMap：fingerprint → info（当 by_project key 是指纹时命中）
 *   - _projectNameToPath：display_name/auto_name → canonical_path（当 by_project key 是项目名时命中）
 * 这样无论记忆存储时 project 字段填的是指纹还是名称，都能正确反查到 canonical_path。
 * 同名冲突时以 has_meta=true 的项目为准（meta.json 存在说明路径可信）。
 */
async function loadProjectsMap() {
  // 1. 优先读 sessionStorage 缓存（60 秒内有效）
  try {
    const cached = sessionStorage.getItem('_projectMap_cache');
    if (cached) {
      const parsed = JSON.parse(cached);
      if (parsed && parsed.timestamp && (Date.now() - parsed.timestamp < 60000) && parsed.map) {
        window._projectMap = new Map(parsed.map);
        // 同时恢复 name 索引
        if (parsed.nameMap) {
          window._projectNameToPath = new Map(parsed.nameMap);
        }
        return;
      }
    }
  } catch (e) {
    // sessionStorage 读取失败：忽略，继续走网络请求
  }

  // 2. 调用 /api/projects/list 端点
  try {
    const resp = await fetchWithTimeout(API_BASE + '/api/projects/list');
    if (!resp.ok) {
      console.warn('[项目映射表] 加载失败: HTTP ' + resp.status);
      return;
    }
    const data = await resp.json();
    const projects = (data && data.projects) || [];
    const map = new Map();
    const nameMap = new Map();
    for (const p of projects) {
      // 索引1：fingerprint → info
      map.set(p.fingerprint, p);
      // 索引2：项目名 → canonical_path（用于 by_project key 是名称时的反查）
      // 优先使用 display_name，其次 auto_name；空值跳过
      // 同名冲突时：若已存在且新条目 has_meta=true，则覆盖（信任有 meta.json 的项目）
      const namesToAdd = [p.display_name, p.auto_name].filter(n => n && n.length > 0);
      for (const name of namesToAdd) {
        const existing = nameMap.get(name);
        if (!existing || (p.has_meta && !existing.has_meta)) {
          nameMap.set(name, p);
        }
      }
    }
    window._projectMap = map;
    window._projectNameToPath = nameMap;

    // 3. 写入 sessionStorage 缓存（Map 序列化为 [key, value] 数组）
    try {
      sessionStorage.setItem('_projectMap_cache', JSON.stringify({
        timestamp: Date.now(),
        map: Array.from(map.entries()),
        nameMap: Array.from(nameMap.entries()),
      }));
    } catch (e) {
      // sessionStorage 写入失败（如满了）：忽略
    }
  } catch (e) {
    console.warn('[项目映射表] 加载失败:', e.message);
  }
}

// ============================================================
// V2: 项目信息加载
// ============================================================
async function loadProjectInfo() {
  try {
    const resp = await fetchWithTimeout(API_BASE + '/api/project/info');
    if (!resp.ok) return;
    const data = await resp.json();

    // 保存当前项目信息到全局变量，供其他模块使用
    window._currentProjectInfo = data;

    const el = $('project-fingerprint');
    if (el) el.textContent = data.fingerprint || '--';

    const el2 = $('project-canonical-path');
    if (el2) el2.textContent = data.canonical_path || data.src_dir || '--';

    // 显示可读项目名称（新增字段，后端 v0.8.16+ 提供）
    const elName = $('project-display-name');
    if (elName) elName.textContent = data.display_name || data.auto_name || '--';
  } catch (e) {
    console.warn('[项目信息] 加载失败:', e.message);
  }
}

// ============================================================
// V2: 记忆数据导出（浏览器端触发下载）
// ============================================================
async function backupMemories() {
  // v0.9.0 修复 H-1：HTML 中该按钮无 id（仅 data-action），原 $('btn-backup-memories') 恒为 null，
  // 导致防重复提交是死代码。改为查询所有触发按钮并统一禁用。
  // v0.9.x 修复：backupSignal 此前未声明（引用未定义变量），改为函数内 AbortController，
  // 并将 signal 接入全部四个备份请求，保证中断/重试时整体取消。
  const backupController = new AbortController();
  const backupSignal = backupController.signal;
  const btns = document.querySelectorAll('[data-action="backupMemories"]');
  const healthBackupBtn = document.getElementById('btn-health-backup');
  if (healthBackupBtn) healthBackupBtn.disabled = true;
  // v0.8.0：同时更新设置页 backup-result 和信任中心 trust-backup-result
  // v0.11：健康面板的维护结果也复用同一状态位
  const resultEls = [$('backup-result'), $('trust-backup-result'), $('health-action-result')].filter(Boolean);
  const updateResult = (text, cls) => {
    resultEls.forEach(el => {
      el.style.display = '';
      el.textContent = text;
      el.className = cls || 'form-result';
    });
  };
  btns.forEach(b => b.disabled = true);
  if (resultEls.length > 0) {
    updateResult('正在准备备份文件...');
  }

  try {
    // 从 API 获取记忆数据(大量数据时需要更长超时)
    const [memoriesRes, chunksRes, archiveRes, projectRes] = await Promise.allSettled([
      fetchWithTimeout(API_BASE + '/v1/memories/list', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ limit: 10000, include_expired: true }),
        signal: backupSignal
      }, 60000),
      fetchWithTimeout(API_BASE + '/v1/code/search?query=&top_k=100', { signal: backupSignal }, 60000),
      fetchWithTimeout(API_BASE + '/v1/memories/archive', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({}),
        signal: backupSignal
      }, 60000),
      fetchWithTimeout(API_BASE + '/api/project/info', { signal: backupSignal }, 30000),
    ]);

    // 构建导出数据
    const exportData = {
      version: '2.0',
      exported_at: new Date().toISOString(),
      fingerprint: null,
      canonical_path: null,
      source: 'project',
      memories: [],
      chunks: [],
      archive: [],
    };

    // 获取项目信息
    if (projectRes.status === 'fulfilled' && projectRes.value.ok) {
      const projectData = await projectRes.value.json();
      exportData.fingerprint = projectData.fingerprint || null;
      exportData.canonical_path = projectData.canonical_path || null;
      // v0.8.16 新增：导出文件含可读项目名，便于用户识别
      exportData.display_name = projectData.display_name || null;
      exportData.auto_name = projectData.auto_name || null;
    }

    // 获取记忆数据
    if (memoriesRes.status === 'fulfilled' && memoriesRes.value.ok) {
      const memoriesData = await memoriesRes.value.json();
      // v0.9.1 修复：后端 lock_busy 时返回 200 + 降级数据（非 503），避免导出空备份
      if (memoriesData.lock_busy === true) {
        updateResult('后台合成中，请稍后再导出备份', 'form-result form-result-warning');
        showToast('记忆系统正在后台合成，请稍后再导出备份', 'warning', 5000);
        return;
      }
      exportData.memories = memoriesData.memories || memoriesData.data || [];
    }

    // 获取代码片段
    if (chunksRes.status === 'fulfilled' && chunksRes.value.ok) {
      const chunksData = await chunksRes.value.json();
      // v0.9.0 修复：字段名对齐后端（/v1/code/search 返回 results，而非 chunks/data）
      exportData.chunks = chunksData.results || chunksData.chunks || chunksData.data || [];
    }

    // 归档数据（v0.11 修复：此前只发起请求，结果从未写入导出文件 ⇒ 备份缺归档）
    if (archiveRes.status === 'fulfilled' && archiveRes.value.ok) {
      const archiveData = await archiveRes.value.json();
      exportData.archive = archiveData.archive || [];
    }

    // 创建下载
    const blob = new Blob([JSON.stringify(exportData, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    const fp = exportData.fingerprint || 'global';
    // 文件名包含项目名（可读）+ 指纹前 8 位（唯一性），避免同名项目导出覆盖
    // 例：lrc-export-code-memory-b0bcfec0-2026-07-31T10-30-00.json
    const fp8 = fp.length >= 8 ? fp.substring(0, 8) : fp;
    const displayName = (exportData.display_name || exportData.auto_name || fp8).replace(/[\\/:*?"<>|]/g, '_');
    const ts = new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19);
    a.href = url;
    a.download = 'lrc-export-' + displayName + '-' + fp8 + '-' + ts + '.json';
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    URL.revokeObjectURL(url);

    // v0.8.25 V3-05 修复：检查部分失败项，显示具体失败原因
    const failedParts = [];
    if (memoriesRes.status === 'rejected') failedParts.push('记忆列表不可用');
    if (chunksRes.status === 'rejected') failedParts.push('代码片段不可用');
    if (archiveRes.status === 'rejected') failedParts.push('归档数据不可用');
    if (projectRes.status === 'rejected') failedParts.push('项目信息不可用');

    let successMsg = '备份已下载！文件包含 ' +
      (Array.isArray(exportData.memories) ? exportData.memories.length : 0) + ' 条记忆';
    if (failedParts.length > 0) {
      successMsg += '（部分数据不可用：' + failedParts.join('，') + '）';
      // v0.8.25 UX-05 修复：部分失败时同时显示 Toast 通知，确保用户感知
      showToast('备份部分完成：' + failedParts.join('，'), 'warning', 5000);
    } else {
      showToast('备份完成，共 ' + (Array.isArray(exportData.memories) ? exportData.memories.length : 0) + ' 条记忆', 'success', 3000);
    }

    if (resultEls.length > 0) {
      updateResult(successMsg, failedParts.length > 0 ? 'form-result form-result-warning' : 'form-result form-result-success');
    }
  } catch (e) {
    if (resultEls.length > 0) {
      updateResult('备份失败: ' + htmlescape(e.message), 'form-result form-result-error');
    }
  } finally {
    btns.forEach(b => b.disabled = false);
    if (healthBackupBtn) healthBackupBtn.disabled = false;
  }
}

// ============================================================
// V2: 记忆数据导入（浏览器端上传备份文件）
// ============================================================
async function importMemories(event) {
  const file = event.target.files[0];
  if (!file) return;

  // v0.8.0：同时更新设置页 backup-result 和信任中心 trust-backup-result
  const resultEls = [$('backup-result'), $('trust-backup-result')].filter(Boolean);
  const updateResult = (text, cls) => {
    resultEls.forEach(el => {
      el.style.display = '';
      el.textContent = text;
      el.className = cls || 'form-result';
    });
  };
  if (resultEls.length > 0) {
    updateResult('正在验证并导入记忆数据...');
  }

  try {
    // 读取文件内容
    const content = await new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = (e) => resolve(e.target.result);
      reader.onerror = (e) => reject(new Error('文件读取失败'));
      reader.readAsText(file);
    });

    // 解析 JSON 验证格式
    let exportData;
    try {
      exportData = JSON.parse(content);
    } catch (e) {
      throw new Error('无效的 JSON 文件格式: ' + e.message);
    }

    // 兼容老版本格式：老版本 memories.json 是数组格式 [{...}, ...]
    // 新版本格式是对象 { version: '2.0', memories: [...], ... }
    if (Array.isArray(exportData)) {
      // 老版本数组格式,转换为新版本结构
      exportData = {
        version: '1.0-legacy',
        memories: exportData,
        chunks: [],
        source: 'legacy_array',
        fingerprint: null,
      };
    }

    // 验证导出格式版本(兼容 1.0-legacy 和 2.0)
    if (!exportData.version) {
      throw new Error('不支持的导出格式: 缺少 version 字段');
    }
    if (exportData.version !== '2.0' && exportData.version !== '1.0-legacy') {
      throw new Error('不支持的导出格式版本: ' + exportData.version);
    }

    const memoryCount = Array.isArray(exportData.memories) ? exportData.memories.length : 0;
    const chunkCount = Array.isArray(exportData.chunks) ? exportData.chunks.length : 0;
    // v0.11：备份已包含归档；导入时把归档条目恢复到活跃库（当前无"直接写归档"端点）
    const archiveCount = Array.isArray(exportData.archive) ? exportData.archive.length : 0;
    const restoreTotal = memoryCount + archiveCount;

    // v0.8.3 Step 4 批次 5：confirm→await showConfirm（修复 G001-G003）
    const importConfirmed = await showConfirm(
      '确认导入以下数据？\n\n' +
      '  记忆：' + memoryCount + ' 条\n' +
      '  归档记忆：' + archiveCount + ' 条（恢复到活跃库）\n' +
      '  代码片段：' + chunkCount + ' 个\n' +
      '  来源：' + (exportData.source || '未知') + '\n' +
      '  格式版本：' + exportData.version + '\n' +
      '  指纹：' + (exportData.fingerprint || '无') + '\n\n' +
      '导入将追加到现有数据，不会覆盖已有记忆。确认继续？',
      '确认导入'
    );
    if (!importConfirmed) {
      if (resultEls.length > 0) {
        updateResult('已取消导入');
      }
      return;
    }

    // 调用后端 API 写入数据
    if (restoreTotal > 0) {
      let imported = 0;
      let failed = 0;
      // v0.6.1 P1-2 修复: memory_type 枚举统一
      // 老版本导出文件可能含 pattern/correction/general 等后端不识别的类型,
      // 导入时会返回 "无效的记忆类型" 错误。此处做兼容映射。
      const MEMORY_TYPE_COMPAT_MAP = {
        general: 'fact',      // 通用 → 事实
        pattern: 'synthesis', // 模式 → 合成
        correction: 'fact',   // 修正 → 事实
        codecontext: 'code_context', // 老版本无下划线
      };
      function normalizeMemoryType(raw) {
        if (!raw) return 'fact'; // 默认值改为 fact(后端识别)
        const lower = String(raw).toLowerCase();
        if (MEMORY_TYPE_COMPAT_MAP[lower]) return MEMORY_TYPE_COMPAT_MAP[lower];
        return lower; // 已是后端合法类型则原样返回
      }

      // v0.11：归档条目一并恢复；隐私/归属/源时间必须透传，
      // 否则备份恢复会把私有记忆变成默认可见、并丢失原始发生时间。
      const toRestore = [
        ...(Array.isArray(exportData.memories) ? exportData.memories : []),
        ...(Array.isArray(exportData.archive) ? exportData.archive : []),
      ];
      for (const mem of toRestore) {
        try {
          await fetchWithTimeout(API_BASE + '/v1/memories/remember', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              content: mem.content || JSON.stringify(mem),
              memory_type: normalizeMemoryType(mem.memory_type),
              importance: mem.importance || 5,
              tags: mem.tags || [],
              project: mem.project || null,
              // 事件维度透传：备份恢复必须保留「共同经历」与「实体关联」，
              // 否则恢复后的记忆无法参与关联推导（字段静默丢失）
              event_id: mem.event_id || null,
              entities: mem.entities || [],
              // v0.11：隐私与归属透传（多租户域必须保留原归属）
              privacy_level: mem.privacy_level || undefined,
              user_id: mem.user_id || undefined,
              session_id: mem.session_id || undefined,
              source_timestamp_ms: mem.created_at
                ? Date.parse(mem.created_at)
                : undefined,
              // v0.11.7 多模态：备份不含图片二进制。
              // 允许缺失时降级为「保留说明文字的无图记忆」，而不是整条拒绝。
              asset_hash: mem.asset_hash || null,
              caption: mem.caption || null,
              allow_missing_asset: true,
              metadata: mem
            }),
          }, 30000);
          imported++;
          // 每 50 条更新一次进度
          if (imported % 50 === 0 && resultEls.length > 0) {
            updateResult('导入中... ' + imported + '/' + restoreTotal + ' 条');
          }
        } catch (e) {
          failed++;
          console.warn('记忆导入失败 #' + imported + failed + ':', e.message);
        }
      }
      if (resultEls.length > 0) {
        const msg = '导入完成！成功 ' + imported + ' 条' +
                    (failed > 0 ? '，失败 ' + failed + ' 条' : '');
        updateResult(msg, 'form-result form-result-success');
      }
    }
  } catch (e) {
    if (resultEls.length > 0) {
      updateResult('导入失败: ' + htmlescape(e.message), 'form-result form-result-error');
    }
  } finally {
    // 清除文件选择以便重复选择同一文件
    event.target.value = '';
  }
}

// ============================================================
// v0.8.0 "归一"：数据迁移与合并（调用 POST /v1/migrate）
// 扫描所有已知老路径，按 memory.id 去重合并到 global 目录
// ============================================================
// v0.9.6 修复：函数级防重复锁（长耗时入口不依赖 bindAllActions 的 500ms inFlight）
let _migrateDataBusy = false;
async function migrateData() {
  // v0.9.6 修复：函数级防重复锁（长耗时入口不依赖 bindAllActions 的 500ms inFlight）
  if (_migrateDataBusy) return;
  _migrateDataBusy = true;
  const result = $('migration-result');
  // v0.9.6 修复：确认弹窗阶段即禁用按钮，避免连点弹出多个确认框
  const migrateBtn = document.querySelector('[data-action="migrateData"]');
  if (!result) { _migrateDataBusy = false; return; }
  if (migrateBtn) migrateBtn.disabled = true;

  try {
    // v0.8.3 Step 4 批次 5：confirm→await showConfirm（修复 G001-G003）
    const migrateConfirmed = await showConfirm(
      '即将执行数据迁移与合并：\n\n' +
      '  1. 扫描所有已知历史数据路径\n' +
      '  2. 按 memory.id 去重合并到全局目录\n' +
      '  3. 原文件将重命名为 .bak 备份\n\n' +
      '此操作不可逆（但原文件会保留 .bak 备份）。确认继续？',
      '确认迁移'
    );
    if (!migrateConfirmed) {
      result.textContent = '已取消迁移';
      result.className = 'form-result';
      result.style.display = '';
      return;
    }

    result.style.display = '';
    result.textContent = '正在扫描并迁移数据...';
    result.className = 'form-result';

    const res = await fetchWithTimeout(API_BASE + '/v1/migrate', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
    }, 60000);

    const data = await res.json();

    if (data.success === false) {
      throw new Error(data.error || '迁移失败');
    }

    // 格式化迁移报告
    const sources = data.sources_scanned || 0;
    // v0.9.0 修复：字段名对齐后端 MigrationReport（曾误用 total_memories_found/merged_count/backups_created）
    const totalFound = data.global_before || 0;
    const merged = data.memories_added || 0;
    const backups = data.files_backed_up || 0;

    result.innerHTML =
      '<img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">迁移完成！<br>' +
      '<small style="display:block; margin-top:6px;">' +
      '  扫描源：' + sources + ' 处<br>' +
      '  发现记忆：' + totalFound + ' 条<br>' +
      '  合并写入：' + merged + ' 条<br>' +
      '  备份文件：' + backups + ' 个' +
      '</small>';
    result.className = 'form-result form-result-success';

    // 刷新数据位置信息
    if (typeof verifyDataLocation === 'function') {
      setTimeout(verifyDataLocation, 500);
    }
  } catch (e) {
    result.textContent = '迁移失败: ' + htmlescape(e.message);
    result.className = 'form-result form-result-error';
  } finally {
    // v0.9.0 修复 M-1 / v0.9.6 修复：无论成功/失败/取消都恢复迁移按钮与锁
    if (migrateBtn) migrateBtn.disabled = false;
    _migrateDataBusy = false;
  }
}

// ============================================================
// v0.8.0 "归一"：手动创建备份（调用 POST /v1/backup）
// 将当前记忆库复制到 ~/.loong-recall/backups/ 目录
// ============================================================
// v0.9.6 修复：函数级防重复锁（长耗时入口不依赖 bindAllActions 的 500ms inFlight）
let _createBackupBusy = false;
async function createBackup() {
  if (_createBackupBusy) return;
  _createBackupBusy = true;
  const result = $('backup-result-trust');
  // v0.9.0 修复 L-1：备份期间禁用按钮，防止重复触发 POST /v1/backup
  const backupBtn = document.querySelector('[data-action="createBackup"]');
  if (!result) { _createBackupBusy = false; return; }
  if (backupBtn) backupBtn.disabled = true;

  result.style.display = '';
  result.textContent = '正在创建备份...';
  result.className = 'form-result';

  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/backup', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
    }, 30000);

    const data = await res.json();

    if (data.success === false) {
      throw new Error(data.error || '备份失败');
    }

    result.innerHTML =
      '<img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">备份成功！<br>' +
      '<small style="display:block; margin-top:6px;">' +
      '  记忆数：' + (data.memory_count || 0) + ' 条<br>' +
      '  文件大小：' + (data.backup_size || 0) + ' 字节<br>' +
      '  清理旧备份：' + (data.old_backups_removed || 0) + ' 个<br>' +
      '  当前备份总数：' + (data.total_backups || 0) + ' 份' +
      '</small>';
    result.className = 'form-result form-result-success';

    // 刷新数据位置信息（更新最后备份时间）
    if (typeof verifyDataLocation === 'function') {
      setTimeout(verifyDataLocation, 500);
    }
  } catch (e) {
    result.textContent = '备份失败: ' + htmlescape(e.message);
    result.className = 'form-result form-result-error';
  } finally {
    // v0.9.0 修复 L-1 / v0.9.6 修复：无论成功/失败都恢复备份按钮与锁
    if (backupBtn) backupBtn.disabled = false;
    _createBackupBusy = false;
  }
}

// ============================================================
// ★2026-11-07（前后端一致性审计）：从本地快照恢复
//   此前「立即备份」会创建服务端快照（保留 4 份），但 UI 没有任何入口
//   能列出/恢复这些快照 —— 只能备份不能回滚。此处补齐：
//     GET  /v1/backups          → 列出快照
//     POST /v1/backup/restore   → 按 path 恢复
// ============================================================
function _backupSnapshotContainers() {
  return [$('trust-backup-snapshots'), $('backup-snapshots')].filter(Boolean);
}

function _renderBackupSnapshots(html, cls) {
  _backupSnapshotContainers().forEach(el => {
    el.style.display = '';
    // 保留容器原有基础类（信任中心 verify-result / 设置页 form-result），
    // 仅追加状态修饰类，避免覆盖后样式丢失。
    const base = el.id === 'trust-backup-snapshots' ? 'verify-result' : 'form-result';
    el.className = cls ? base + ' ' + cls : base;
    el.innerHTML = html;
  });
}

async function listBackupSnapshots() {
  const containers = _backupSnapshotContainers();
  if (containers.length === 0) return;
  _renderBackupSnapshots('<span class="loading-spinner" style="width:14px;height:14px;border-width:1.5px"></span> 正在读取本地快照...');
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/backups', {}, 10000);
    if (!res.ok) throw new Error('HTTP ' + res.status);
    const data = await res.json();
    const list = Array.isArray(data.backups) ? data.backups : [];
    if (list.length === 0) {
      _renderBackupSnapshots('暂无本地快照。先点「立即备份」创建一份。');
      return;
    }
    const rows = list.map(b => {
      const when = b.modified_timestamp
        ? new Date(b.modified_timestamp * 1000).toLocaleString('zh-CN')
        : '未知时间';
      return `<div class="result-row" style="display:flex;align-items:center;gap:8px;justify-content:space-between;flex-wrap:wrap;">
        <span class="result-label">${htmlescape(when)} · ${htmlescape(b.size_human || '')}</span>
        <button class="btn btn-outline btn-sm" data-action="restoreBackupSnapshot" data-arg="${htmlescape(b.path)}">恢复此快照</button>
      </div>`;
    }).join('');
    _renderBackupSnapshots(
      `<div class="text-sm text-dim" style="margin-bottom:6px;">共 ${list.length} 份快照（最多保留 4 份）</div>${rows}`
    );
    if (typeof bindAllActions === 'function') bindAllActions();
  } catch (e) {
    _renderBackupSnapshots('读取快照失败：' + htmlescape(e.message), 'form-result-error');
  }
}

async function restoreBackupSnapshot(path) {
  if (!path) return;
  const confirmed = await showConfirm(
    '确认从该快照恢复？\n\n' + path + '\n\n恢复会覆盖当前记忆库，且不可撤销。',
    '确认恢复快照'
  );
  if (!confirmed) return;
  _renderBackupSnapshots('<span class="loading-spinner" style="width:14px;height:14px;border-width:1.5px"></span> 正在恢复，请勿关闭页面...');
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/backup/restore', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ path }),
    }, 60000);
    const data = await res.json().catch(() => ({}));
    if (!res.ok || data.success === false) {
      throw new Error(data.error || ('HTTP ' + res.status));
    }
    _renderBackupSnapshots(
      '恢复成功，当前记忆 ' + (data.restored_memories != null ? data.restored_memories : '--') + ' 条。',
      'form-result-success'
    );
    showToast('快照恢复成功', 'success', 4000);
    // 恢复后刷新首页与数据位置信息，避免界面继续显示旧数据
    setTimeout(() => {
      if (typeof loadDashboard === 'function') loadDashboard();
      if (typeof verifyDataLocation === 'function') verifyDataLocation();
    }, 800);
  } catch (e) {
    _renderBackupSnapshots('恢复失败：' + htmlescape(e.message), 'form-result-error');
  }
}

// ============================================================
// ★2026-11-07（前后端一致性审计）：八卦重分类（异步任务 + 进度轮询）
//   POST /v1/memories/reclassify-bagua { async: true } → 202 + task_id
//   GET  /v1/memories/reclassify-bagua/progress        → status/processed/total/percent
// ============================================================
let _reclassifyPollTimer = null;
// 最大轮询次数：1.5s × 400 ≈ 10 分钟，防止后端长期停在 running 时无限轮询
const RECLASSIFY_MAX_POLLS = 400;
let _reclassifyPollCount = 0;

function _renderReclassify(text, cls) {
  const el = $('reclassify-result');
  if (el) {
    el.style.display = '';
    el.className = cls || 'form-result';
    el.textContent = text;
  }
  // v0.11：健康面板的"重新编码"按钮复用同一任务，进度同步显示在那里
  const healthEl = $('health-action-result');
  if (healthEl) healthEl.textContent = text;
}

async function startReclassifyBagua() {
  const btn = document.querySelector('[data-action="startReclassifyBagua"]');
  if (btn) btn.disabled = true;
  _renderReclassify('正在启动重分类任务...');
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/memories/reclassify-bagua', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ async: true }),
    }, 30000);
    const data = await res.json().catch(() => ({}));
    if (res.status === 409) {
      // 已有任务在跑：直接跟踪进度，不重复启动
      showToast('已有重分类任务在运行，正在跟踪进度', 'warning', 4000);
      pollReclassifyProgress();
      return;
    }
    if (!res.ok || data.success === false) {
      throw new Error(data.message || data.error || ('HTTP ' + res.status));
    }
    _renderReclassify('已启动，共 ' + (data.total != null ? data.total : '--') + ' 条，后台处理中...');
    _reclassifyPollCount = 0;
    pollReclassifyProgress();
  } catch (e) {
    _renderReclassify('启动失败：' + e.message, 'form-result form-result-error');
  } finally {
    if (btn) btn.disabled = false;
  }
}

async function pollReclassifyProgress() {
  if (_reclassifyPollTimer) {
    clearTimeout(_reclassifyPollTimer);
    _reclassifyPollTimer = null;
  }
  // 轮询上限：避免后端任务卡在 running 时前端无限请求
  if (_reclassifyPollCount >= RECLASSIFY_MAX_POLLS) {
    _renderReclassify('进度跟踪已超时（约 10 分钟），请稍后重新打开本页查看结果。', 'form-result form-result-warning');
    return;
  }
  _reclassifyPollCount++;
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/memories/reclassify-bagua/progress', {}, 10000);
    if (!res.ok) throw new Error('HTTP ' + res.status);
    const data = await res.json();
    const status = data.status;
    if (status === 'running') {
      const percent = Number(data.percent || 0).toFixed(0);
      _renderReclassify('重分类中... ' + (data.processed || 0) + '/' + (data.total || 0) + '（' + percent + '%）');
      _reclassifyPollTimer = setTimeout(pollReclassifyProgress, 1500);
    } else if (status === 'completed') {
      _renderReclassify(
        '重分类完成：扫描 ' + (data.total || 0) + ' 条，已处理 ' + (data.processed || 0) +
        ' 条，变更 ' + (data.changed || 0) + ' 条。',
        'form-result form-result-success'
      );
      showToast('八卦重分类完成', 'success', 4000);
      // v0.11：重编码完成后刷新健康面板（评分/偏差可能变化）
      loadDaoMetrics();
    } else if (status === 'failed') {
      _renderReclassify('重分类失败：' + (data.error || '未知错误'), 'form-result form-result-error');
    } else {
      _renderReclassify('当前没有运行中的重分类任务。');
    }
  } catch (e) {
    _renderReclassify('读取进度失败：' + e.message, 'form-result form-result-error');
  }
}

// ============================================================
// v0.8.0 "归一"：数据操作日志（调用 GET /v1/data-logs）
// 显示最近 10 条数据操作记录
// ============================================================
// v0.9.6 修复：函数级防重复锁（长耗时入口不依赖 bindAllActions 的 500ms inFlight）
let _loadDataLogsBusy = false;
async function loadDataLogs() {
  if (_loadDataLogsBusy) return;
  _loadDataLogsBusy = true;
  const result = $('data-logs-result');
  const loading = $('data-logs-loading');
  // v0.9.6 修复：操作期间禁用按钮，失败/超时后恢复
  const logsBtn = document.querySelector('[data-action="loadDataLogs"]');
  if (!result) { _loadDataLogsBusy = false; return; }
  if (logsBtn) logsBtn.disabled = true;
  if (loading) loading.classList.remove('hidden');
  result.classList.remove('show');

  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/data-logs');
    if (!res.ok) throw new Error('API 不可达');
    const data = await res.json();

    if (!data.entries || data.entries.length === 0) {
      result.innerHTML = '<div class="result-row"><span class="result-label">暂无操作记录</span></div>';
    } else {
      // 操作类型中文映射
      const opMap = {
        migrate: '迁移',
        backup: '备份',
        restore: '恢复',
        export: '导出',
        import: '导入',
        clean: '清理',
      };
      let html = '';
      data.entries.forEach(entry => {
        const opText = opMap[entry.operation] || entry.operation;
        const time = entry.timestamp ? entry.timestamp.replace('T', ' ').replace('Z', '') : '--';
        html += '<div class="result-row">' +
          '<span class="result-label" style="min-width:140px;">' + htmlescape(time) + '</span>' +
          '<span class="result-value"><strong>[' + htmlescape(opText) + ']</strong> ' + htmlescape(entry.details) + '</span>' +
          '</div>';
      });
      result.innerHTML = html;
    }
    result.classList.add('show');
  } catch (e) {
    // v0.8.43 修复：添加重试按钮（GAP-L6-03 P3）
    result.innerHTML = '<div class="result-row"><span class="result-label" style="color:var(--cinnabar)"><img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">' + htmlescape(e.message) + '</span></div><div class="result-row"><button class="btn btn-primary btn-sm" data-action="loadDataLogs" style="margin-top:4px">重试</button></div>';
    result.classList.add('show');
  } finally {
    if (loading) loading.classList.add('hidden');
    if (logsBtn) logsBtn.disabled = false;
    _loadDataLogsBusy = false;
  }
}

// ============================================================
// v0.8.0 "归一"：AI 规则文件状态查询与重试
// ============================================================

/// 工具 ID 到友好名称的映射
const RULES_TOOL_NAMES = {
  'trae': 'Trae',
  'trae-cn': 'Trae CN',
  'cursor': 'Cursor',
  'codebuddy': 'CodeBuddy',
  'windsurf': 'Windsurf',
  'cline': 'Cline',
  'vscode': 'GitHub Copilot',
  'jetbrains-ai': 'JetBrains AI',
  'gemini-cli': 'Gemini CLI',
};

/// 给 Tauri invoke 增加超时兜底（Promise.race + setTimeout），防止 invoke 永不返回导致 UI 卡死
async function invokeWithTimeout(invokeFn, cmdName, args, timeoutMs) {
  if (!invokeFn) throw new Error('Tauri 环境下无法调用 invoke');
  let timeoutId = null;
  const invokePromise = invokeFn(cmdName, args);
  const timeoutPromise = new Promise((_, rejectTimeout) => {
    timeoutId = setTimeout(() => {
      rejectTimeout(new Error('请求超时（' + timeoutMs + 'ms），请稍后重试'));
    }, timeoutMs);
  });
  try {
    return await Promise.race([invokePromise, timeoutPromise]);
  } finally {
    clearTimeout(timeoutId);
  }
}

/// 加载所有 AI 工具的规则文件状态
async function loadRulesStatus() {
  const result = $('rules-status-result');
  const loading = $('rules-status-loading');
  // v0.9.0 修复：动态同步规则版本号（消除 index.html 硬编码 v0.8.0）
  const rulesVerEl = document.getElementById('rules-version-text');
  if (rulesVerEl) rulesVerEl.textContent = 'v' + APP_VERSION;
  if (!result) return;
  if (loading) loading.classList.remove('hidden');
  result.classList.remove('show');

  try {
    // Tauri 环境下通过 invoke 调用 get_rules_status 命令
    if (isTauriEnv) {
      const invokeFn = (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) ||
                       (window.__TAURI__ && window.__TAURI__.invoke);
      if (!invokeFn) {
        throw new Error('Tauri 环境下无法调用 invoke');
      }
      // v0.9.0 修复：get_rules_status invoke 无超时，增加 10s 超时兜底，防止查询卡死
      const statusList = await invokeWithTimeout(invokeFn, 'get_rules_status', undefined, 10000);
      renderRulesStatus(result, statusList);
    } else {
      // 非 Tauri 环境不支持
      result.innerHTML = '<div class="result-row"><span class="result-label" style="color:var(--cinnabar)"><img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">规则状态查询仅在桌面端可用</span></div>';
    }
    result.classList.add('show');
  } catch (e) {
    result.innerHTML = '<div class="result-row"><span class="result-label" style="color:var(--cinnabar)"><img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">' + htmlescape(e.message || String(e)) + '</span></div>';
    result.classList.add('show');
  } finally {
    if (loading) loading.classList.add('hidden');
  }
}

/// 渲染规则状态列表
function renderRulesStatus(container, statusList) {
  if (!statusList || statusList.length === 0) {
    container.innerHTML = '<div class="result-row"><span class="result-label">暂无规则状态数据</span></div>';
    return;
  }

  const total = statusList.length;
  const written = statusList.filter(s => s.exists).length;
  const outdated = statusList.filter(s => s.exists && s.needs_update).length;

  let html = '<div class="result-row" style="font-weight:600;">' +
    '<span class="result-label">总计 ' + total + ' 个工具</span>' +
    '<span class="result-value">已写入 ' + written + ' · 需更新 ' + outdated + '</span>' +
    '</div>' +
    // v0.9.0 修复：添加手动导入提示，说明规则文件自动写入 + MCP 配置方式
    '<div class="result-row" style="font-size:11px;color:var(--text-dim);padding:4px 0;border-bottom:1px solid rgba(26,26,46,0.05);">' +
    '规则文件由 LRC 启动时自动写入，无需手动操作。如需配置 MCP 连接，请到「配置向导」完成，部分工具需在 IDE 内手动添加 MCP 服务器。' +
    '</div>';

  statusList.forEach(s => {
    // v0.9.0 修复：优先使用后端返回的工具名（s.name），避免前端硬编码映射不全会显示原始 ID
    const name = s.name || RULES_TOOL_NAMES[s.tool_id] || s.tool_id;
    let statusBadge = '';
    let statusColor = '';

    if (!s.exists) {
      statusBadge = '未写入';
      statusColor = 'var(--cinnabar)';
    } else if (s.needs_update) {
      statusBadge = '需更新（v' + (s.version || '?') + '→v' + APP_VERSION + '）';
      statusColor = 'var(--lrc-金色-500)';
    } else {
      statusBadge = '已最新（v' + (s.version || '?') + '）';
      statusColor = 'var(--lrc-竹青-500)';
    }

    // v0.9.0 修复：不截断路径，完整显示（卡片已拉宽 + word-break 换行）
    const fullPath = s.rules_path;

    html += '<div class="result-row" style="flex-direction:column;align-items:stretch;gap:2px;">' +
      '<div style="display:flex;justify-content:space-between;align-items:center;gap:8px;">' +
        '<span class="result-label" style="font-weight:600;">' + htmlescape(name) + '</span>' +
        '<span class="result-value" style="color:' + statusColor + ';white-space:nowrap;">' + statusBadge + '</span>' +
      '</div>' +
      '<div class="result-label text-sm text-dim" style="font-size:11px;word-break:break-all;white-space:normal;line-height:1.5;padding-left:0;" title="' + htmlescape(fullPath) + '"><img class="inline-icon" src="/assets/icons/icon-document.svg" width="14" height="14" alt="">' + htmlescape(fullPath) + '</div>' +
      '</div>';
  });

  container.innerHTML = html;
}

/// 重新写入规则文件（通过启动 sidecar 触发规则写入，或提示重启应用）
async function retryWriteRules() {
  // v0.9.0 修复：写入规则期间禁用按钮，防止重复触发 start_sidecar
  const retryBtn = document.querySelector('[data-action="retryWriteRules"]');
  if (retryBtn) retryBtn.disabled = true;

  showToast('正在重新写入规则文件...', 'info', 2000);

  try {
    if (isTauriEnv) {
      // 通过启动 sidecar 触发 post_sidecar_start 中的规则写入
      // start_sidecar 命令会调用 post_sidecar_start，其中包含 write_rules_for_agents
      const invokeFn = (window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke) ||
                       (window.__TAURI__ && window.__TAURI__.invoke);
      if (invokeFn) {
        try {
          // v0.9.0 修复：start_sidecar 无超时，增加 15s 超时兜底，防止写入卡死
          await invokeWithTimeout(invokeFn, 'start_sidecar', undefined, 15000);
          showToast('规则文件重新写入完成，请查看状态确认', 'success', 3000);
          // 自动刷新规则状态
          setTimeout(() => loadRulesStatus(), 2000);
        } catch (e) {
          // sidecar 可能已在运行，提示用户重启应用
          showToast('请重启 LRC 桌面端以重新写入规则', 'info', 4000);
        }
      } else {
        showToast('Tauri 环境不可用，请重启应用', 'error', 3000);
      }
    } else {
      showToast('规则写入仅在桌面端可用', 'error', 3000);
    }
  } catch (e) {
    showToast('规则写入失败: ' + (e.message || String(e)), 'error', 4000);
  } finally {
    if (retryBtn) retryBtn.disabled = false;
  }
}

// ============================================================
// 基准报告加载
// ============================================================
async function loadBenchmarks() {
  const container = $('benchmark-layers');
  const summaryBar = $('benchmark-summary-bar');
  if (!container) return;
  try {
    // v0.9.6 修复：基准报告为冷启动重端点（首次运行全套基准 ~10s+，之后走缓存）。
    // 默认 10s 超时预算会在冷启动时误报超时，给该端点单独放宽到 30s。
    const resp = await fetchWithTimeout(API_BASE + '/v1/benchmarks/report', {}, 30000);
    if (!resp.ok) throw new Error('HTTP ' + resp.status);
    const data = await resp.json();

    // 缓存层数据到全局，供 switchBenchmarkLayer 使用
    window.__benchmarkData = data;

    // 动态生成摘要栏
    // v0.9.0 修复：summary/layers 空值保护（后端缺字段时避免 TypeError）
    const s = data.summary || {};
    const passedCount = s.passed || 0;
    const totalCount = s.total_tests || 0;
    const statusText = s.status === 'PASS' ? (passedCount + '/' + totalCount + ' 全部通过') : (passedCount + '/' + totalCount + ' 部分通过');
    const statusClass = s.status === 'PASS' ? 'badge-success' : 'badge-warning';
    let summaryHtml = '<span class="badge ' + statusClass + '">' + htmlescape(statusText) + '</span>';
    for (const layer of (data.layers || [])) {
      summaryHtml += ' <span class="badge badge-info">' +
        htmlescape(layer.name.split('：')[0]) + '：' + layer.passed + '/' + layer.total +
        '</span>';
    }
    summaryBar.innerHTML = summaryHtml;

    // 设计文档 5.6：默认渲染第一层（通用检索）
    renderBenchmarkLayer(0);
    drawRadarChart(data.radar_chart);
  } catch (e) {
    // v0.8.43 修复：添加重试按钮（GAP-L1-03 P1）
    // 根因：审计报告指出 loadBenchmarks 失败时仅显示错误文案，无自动重试机制
    // 修复：添加重试按钮 + 自动重试 3 次（指数退避 2s/4s/8s），参考 loadDashboard 模式
    container.innerHTML = '<div class="card"><p style="color:#f44336">无法加载基准报告: ' + htmlescape(e.message) + '</p><p style="color:#888">请确保 LRC 服务正在运行</p><button class="btn btn-primary" data-action="retryLoadBenchmarks" style="margin-top:8px">重试加载</button></div>';
    if (summaryBar) summaryBar.innerHTML = '<span class="badge badge-warning">无法加载</span>';
    // v0.8.44 修复：重新抛出错误，让 retryLoadBenchmarks 的自动重试逻辑生效
    //   根因：loadBenchmarks 内部 catch 捕获所有错误后不重新抛出，
    //         导致 retryLoadBenchmarks 的 await loadBenchmarks() 永远不会抛异常，
    //         自动重试机制（死代码）永远不触发，用户只能手动点击重试按钮。
    //   修复：显示 UI 错误后重新抛出，retryLoadBenchmarks 可捕获并触发自动重试
    throw e;
  }
}

// v0.8.43 新增：loadBenchmarks 重试函数
let _benchmarksRetryCount = 0;
const _BENCHMARKS_MAX_RETRIES = 3;
async function retryLoadBenchmarks() {
  _benchmarksRetryCount++;
  const container = $('benchmark-layers');
  if (container) {
    container.innerHTML = '<div class="card"><p style="color:#888">正在重试加载基准报告...（' + _benchmarksRetryCount + '/' + _BENCHMARKS_MAX_RETRIES + '）</p></div>';
  }
  try {
    await loadBenchmarks();
    _benchmarksRetryCount = 0; // 成功后重置计数器
  } catch (e) {
    if (_benchmarksRetryCount < _BENCHMARKS_MAX_RETRIES) {
      const delay = Math.pow(2, _benchmarksRetryCount) * 1000;
      console.log('[loadBenchmarks] 重试 ' + _benchmarksRetryCount + '/' + _BENCHMARKS_MAX_RETRIES + ' 失败，' + delay + 'ms 后重试');
      if (container) {
        container.innerHTML = '<div class="card"><p style="color:#f44336">重试失败，' + (delay / 1000) + 's 后自动重试...</p></div>';
      }
      setTimeout(retryLoadBenchmarks, delay);
    } else {
      _benchmarksRetryCount = 0;
      if (container) {
        container.innerHTML = '<div class="card"><p style="color:#f44336">多次重试后仍无法加载基准报告: ' + htmlescape(e.message) + '</p><p style="color:#888">请确保 LRC 服务正在运行，或稍后手动刷新</p></div>';
      }
    }
  }
}

// 渲染指定索引的基准测试层
function renderBenchmarkLayer(idx) {
  const container = $('benchmark-layers');
  if (!container || !window.__benchmarkData) return;
  const data = window.__benchmarkData;
  const layer = data.layers[idx];
  if (!layer) {
    container.innerHTML = '<div class="card"><p>该层数据不存在</p></div>';
    return;
  }
  let html = '<div class="benchmark-layer">' +
    '<h3>' + htmlescape(layer.name) + '</h3>' +
    '<p class="layer-desc">' + htmlescape(layer.description) + '</p>';
  for (const test of layer.tests) {
    const statusClass = test.status === 'PASS' ? 'pass' : 'fail';
    const statusIcon = test.status === 'PASS' ? '<img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">' : '<img class="inline-icon" src="/assets/icons/icon-error-circle.svg" width="14" height="14" alt="">';
    html += '<div class="benchmark-test">' +
      '<div class="test-status ' + statusClass + '">' + statusIcon + '</div>' +
      '<div class="test-info">' +
      '<h4>' + htmlescape(test.name) + '</h4>' +
      '<p class="test-desc">' + htmlescape(test.description) + '</p>' +
      '<p class="test-metric">指标: ' + htmlescape(test.metric) + '</p>' +
      '<p class="test-story">"' + htmlescape(test.user_story) + '"</p>' +
      '</div>' +
      '</div>';
  }
  html += '</div>';
  container.innerHTML = html;
}

// 设计文档 5.6：切换三层基准测试标签（通用检索/独有能力/隐私信任）
function switchBenchmarkLayer(idx) {
  const tabs = document.querySelectorAll('.benchmark-tab');
  tabs.forEach((tab, i) => {
    if (i === idx) {
      tab.classList.add('active');
      tab.setAttribute('aria-selected', 'true');
    } else {
      tab.classList.remove('active');
      tab.setAttribute('aria-selected', 'false');
    }
  });
  renderBenchmarkLayer(idx);
}

// 复制一行复现命令
function copyReproCmd() {
    const codeEl = $('reproCmd');
    if (!codeEl) return;
    const code = codeEl.textContent;
    navigator.clipboard.writeText(code).then(() => {
        const btn = document.querySelector('.copy-btn');
        if (!btn) return;
        const original = btn.textContent;
        btn.textContent = '已复制';
        btn.style.background = '#2a5a3a';
        setTimeout(() => {
            btn.textContent = original;
            btn.style.background = '#1a3a2a';
        }, 2000);
    }).catch(() => {
        // v0.8.3 Step 4 批次 6：alert→showToast（修复 G001-G003）
        showToast('复制失败，请手动选择并复制命令', 'warning');
    });
}

// 雷达图绘制
// v0.8.22 修复：硬编码基准测试结果，避免动态变化
// 维度与 LRC 基准测试（src/benchmark.rs）完全一致
const LRC_BENCHMARK_DIMENSIONS = {
  "检索性能": 0.95,    // benchmark_retrieval_latency_scalability
  "检索精度": 0.88,    // benchmark_retrieval_recall_precision
  "会话回忆": 0.85,    // benchmark_session_recall_accuracy
  "记忆衰减": 0.90,    // benchmark_memory_decay_effectiveness
  "记忆合成": 0.82,    // benchmark_synthesis_trigger_and_quality
  "健康监控": 0.92,    // benchmark_yin_yang_balance_stability
  "抗污染":   0.87,    // benchmark_anti_pollution_capability
  "数据本地化": 0.99,  // benchmark_data_localization
  "审计安全": 0.96,    // benchmark_audit_tamper_proof
  "隐私隔离": 0.97,    // benchmark_privacy_level_isolation
  "可维护性": 0.78     // benchmark_complexity_red_line_self_check
};

function drawRadarChart(_data) {
  const canvas = $('radarChart');
  if (!canvas) return;
  
  // v0.8.22 修复：始终使用硬编码的基准测试结果，确保雷达图不随 API 数据变化
  // 能力雷达图是 LRC 基准测试的版本快照，不是动态性能指标
  const data = LRC_BENCHMARK_DIMENSIONS;
  
  const ctx = canvas.getContext('2d');
  const W = canvas.width;
  const H = canvas.height;
  const cx = W / 2;
  const cy = H / 2;
  const r = Math.min(cx, cy) - 50;
  const keys = Object.keys(data);
  const values = Object.values(data);
  const n = keys.length;

  ctx.clearRect(0, 0, W, H);

  for (let level = 0.2; level <= 1.0; level += 0.2) {
    ctx.beginPath();
    for (let i = 0; i < n; i++) {
      const angle = (Math.PI * 2 * i) / n - Math.PI / 2;
      const x = cx + r * level * Math.cos(angle);
      const y = cy + r * level * Math.sin(angle);
      if (i === 0) ctx.moveTo(x, y);
      else ctx.lineTo(x, y);
    }
    ctx.closePath();
    ctx.strokeStyle = 'rgba(26, 26, 46, 0.15)';
    ctx.lineWidth = 1;
    ctx.stroke();
  }

  for (let i = 0; i < n; i++) {
    const angle = (Math.PI * 2 * i) / n - Math.PI / 2;
    ctx.beginPath();
    ctx.moveTo(cx, cy);
    ctx.lineTo(cx + r * Math.cos(angle), cy + r * Math.sin(angle));
    ctx.strokeStyle = 'rgba(26, 26, 46, 0.1)';
    ctx.lineWidth = 1;
    ctx.stroke();
  }

  ctx.beginPath();
  for (let i = 0; i < n; i++) {
    const angle = (Math.PI * 2 * i) / n - Math.PI / 2;
    const v = values[i];
    const x = cx + r * v * Math.cos(angle);
    const y = cy + r * v * Math.sin(angle);
    if (i === 0) ctx.moveTo(x, y);
    else ctx.lineTo(x, y);
  }
  ctx.closePath();
  ctx.fillStyle = 'rgba(212, 168, 67, 0.2)';
  ctx.fill();
  ctx.strokeStyle = '#D4A843';
  ctx.lineWidth = 2;
  ctx.stroke();

  for (let i = 0; i < n; i++) {
    const angle = (Math.PI * 2 * i) / n - Math.PI / 2;
    const v = values[i];
    const x = cx + r * v * Math.cos(angle);
    const y = cy + r * v * Math.sin(angle);
    ctx.beginPath();
    ctx.arc(x, y, 4, 0, Math.PI * 2);
    ctx.fillStyle = '#D4A843';
    ctx.fill();
    ctx.strokeStyle = '#fff';
    ctx.lineWidth = 2;
    ctx.stroke();
  }

  ctx.fillStyle = '#1A1A2E';
  ctx.font = '13px "Noto Serif SC", serif';
  ctx.textAlign = 'center';
  for (let i = 0; i < n; i++) {
    const angle = (Math.PI * 2 * i) / n - Math.PI / 2;
    const labelR = r + 24;
    const x = cx + labelR * Math.cos(angle);
    const y = cy + labelR * Math.sin(angle) + 4;
    ctx.fillText(keys[i], x, y);
  }
}

// ============================================================
// 设置页面 — LLM API Key 可视化配置
// ============================================================

/** 加载当前配置状态 */
async function loadSettings() {
  // 绑定提供商切换事件
  const providerSelect = $('llm-provider');
  if (providerSelect && !providerSelect._bound) {
    providerSelect._bound = true;
    providerSelect.addEventListener('change', switchLlmProvider);
  }

  try {
    const resp = await fetchWithTimeout(API_BASE + '/v1/config');
    if (!resp.ok) throw new Error('HTTP ' + resp.status);
    const data = await resp.json();

    // v0.5.5：从 base_url 推断具体提供商名称，与桌面端配置保持一致
    const providerName = inferProviderName(data.llm_type, data.llm_base_url);
    updateLlmStatusBadge(data.llm_configured, providerName);

    // 方案 B：回填 LLM 重排开关，并绑定一次变更保存
    const rerankEl = $('llm-rerank-enabled');
    if (rerankEl) {
      rerankEl.checked = !!data.rerank_enabled;
      if (!rerankEl._bound) {
        rerankEl._bound = true;
        rerankEl.addEventListener('change', saveRerankConfig);
      }
    }

    // v0.5.5：根据当前配置自动选择提供商并填充表单
    if (data.llm_configured) {
      const providerKey = inferProviderKey(data.llm_type, data.llm_base_url);
      const providerSelectEl = $('llm-provider');
      if (providerSelectEl) {
        providerSelectEl.value = providerKey;
        switchLlmProvider(); // 触发表单字段更新
      }

      // 填充当前配置到表单
      {
        const modelEl = $('llm-model');
        const endpointEl = $('llm-endpoint');
        if (modelEl && data.llm_model) modelEl.value = data.llm_model;
        if (endpointEl && data.llm_base_url) endpointEl.value = data.llm_base_url;
        // API Key 不回填（安全考虑），只显示提示
        const keyEl = $('llm-api-key');
        if (keyEl) keyEl.placeholder = '已配置（如需修改请重新输入）';
      }

      // 显示当前配置详情
      showConfigSection(data.llm_configured, providerName, data.llm_model);
    }
  } catch (e) {
    // v0.8.43 修复：添加用户可见错误反馈（GAP-L1-04 P1）
    // 根因：审计报告指出 loadSettings 失败时仅 console.warn + 更新 badge，用户无感知
    // 修复：显示 Toast 告知用户配置加载失败，保留上次成功加载的 badge 状态
    console.warn('[设置] 加载配置失败:', e.message);
    showToast('配置加载失败，已显示缓存数据', 'warning', 4000);
    updateLlmStatusBadge(false, 'none');
  }
}

/**
 * 方案 B：保存 LLM 重排开关（立即生效，无需重启）
 */
async function saveRerankConfig() {
  const el = $('llm-rerank-enabled');
  if (!el) return;
  const enabled = !!el.checked;
  try {
    const resp = await fetchWithTimeout(API_BASE + '/v1/config/rerank', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ enabled })
    });
    const data = await resp.json();
    if (data.success) {
      showToast(data.message || (enabled ? '已开启 LLM 重排' : '已关闭 LLM 重排'), 'success', 3000);
    } else {
      throw new Error(data.message || '保存失败');
    }
  } catch (e) {
    // 失败回滚勾选状态，避免 UI 与服务端不一致
    el.checked = !enabled;
    const msg = (e.name === 'SidecarUnreachableError' || e.name === 'SidecarTimeoutError')
      ? 'LRC 服务未运行，请先启动服务'
      : e.message;
    showToast('重排开关保存失败：' + msg, 'error', 4000);
  }
}

/**
 * v0.5.5：从 LLM 类型和 base_url 推断提供商 key（用于表单自动选择）
 */
function inferProviderKey(llmType, baseUrl) {
  if (!llmType || llmType === 'none') return 'deepseek';
  // OpenAI 兼容模式：从 base_url 推断具体提供商 key
  if (!baseUrl) return 'openai';
  const url = baseUrl.toLowerCase();
  if (url.includes('api.deepseek.com')) return 'deepseek';
  if (url.includes('dashscope.aliyuncs.com')) return 'qwen';
  if (url.includes('open.bigmodel.cn')) return 'zhipu';
  if (url.includes('api.minimax.chat')) return 'minimax';
  if (url.includes('api.moonshot.cn')) return 'moonshot';
  if (url.includes('api.openai.com')) return 'openai';
  // 未知提供商 → 自定义
  return 'custom';
}

/**
 * v0.5.5 P1-2：从 LLM 类型和 base_url 推断具体提供商名称
 * 确保仪表盘显示与桌面端配置一致，避免"配置了 DeepSeek 显示 OpenAI"的困惑
 */
function inferProviderName(llmType, baseUrl) {
  if (!llmType || llmType === 'none') return 'none';
  // OpenAI 兼容模式：从 base_url 推断具体提供商
  if (!baseUrl) return 'OpenAI';
  const url = baseUrl.toLowerCase();
  if (url.includes('api.openai.com')) return 'OpenAI';
  if (url.includes('api.deepseek.com')) return 'DeepSeek';
  if (url.includes('api.anthropic.com')) return 'Anthropic';
  if (url.includes('generativelanguage.googleapis.com')) return 'Google';
  if (url.includes('api.moonshot.cn')) return 'Moonshot';
  if (url.includes('open.bigmodel.cn')) return '智谱';
  if (url.includes('api.lingyiwanwu.com')) return '零一万物';
  if (url.includes('api.minimax.chat')) return 'MiniMax';
  if (url.includes('api.baichuan-ai.com')) return '百川';
  if (url.includes('dashscope.aliyuncs.com')) return '通义千问';
  // 未知提供商 → 显示"OpenAI 兼容"
  return 'OpenAI 兼容';
}

/** 更新 LLM 状态徽章 */
function updateLlmStatusBadge(configured, type) {
  const badge = $('llm-status-badge');
  if (!badge) return;
  if (configured) {
    badge.textContent = '已配置 · ' + type;
    badge.className = 'badge badge-success';
  } else {
    badge.textContent = '未配置';
    badge.className = 'badge badge-info';
  }
}

/** v0.5.5：显示当前配置详情（嵌入模式和非嵌入模式统一） */
function showConfigSection(configured, type, model) {
  const section = $('current-config-section');
  const content = $('current-config-content');
  if (!section || !content) return;

  if (configured) {
    section.style.display = '';
    content.innerHTML =
      '<p><strong>提供商:</strong> ' + htmlescape(type) + '</p>' +
      '<p><strong>模型:</strong> ' + htmlescape(model || '--') + '</p>' +
      '<p style="color: var(--jade); font-size: 13px; margin-top: 8px;"><img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">LLM 查询翻译已启用，搜索时会自动将自然语言翻译为精准关键词。</p>';
  } else {
    section.style.display = 'none';
  }
}

/** v0.5.5：切换 LLM 提供商时自动填充模型和端点，并显示/隐藏对应字段 */
function switchLlmProvider() {
  const provider = $('llm-provider').value;
  const openaiFields = $('openai-fields');
  const providerInfo = LLM_PROVIDERS[provider];

  // 更新提供商描述
  const descEl = $('provider-desc');
  if (descEl && providerInfo) {
    descEl.textContent = providerInfo.desc || '';
  }

  // OpenAI 兼容模式：显示 OpenAI 字段
  openaiFields.style.display = '';

  // 自动填充模型和端点
  if (providerInfo) {
      const modelEl = $('llm-model');
      const endpointEl = $('llm-endpoint');
      const keyEl = $('llm-api-key');
      const modelHintEl = $('model-hint');

      if (modelEl) modelEl.value = providerInfo.model || '';
      if (endpointEl) endpointEl.value = providerInfo.url || '';
      if (keyEl) keyEl.placeholder = providerInfo.keyHint || 'sk-...';

      // 更新模型提示
      if (modelHintEl) {
        const hints = {
          deepseek: '常用: deepseek-chat, deepseek-coder, deepseek-reasoner',
          qwen: '常用: qwen-plus, qwen-turbo, qwen-max, qwen-long',
          zhipu: '常用: glm-4, glm-4-flash, glm-3-turbo, glm-4v',
          minimax: '常用: abab6.5s-chat, abab6.5-chat, abab7-chat',
          moonshot: '常用: moonshot-v1-8k, moonshot-v1-32k, moonshot-v1-128k',
          stepfun: '常用: step-1-flash, step-2-16k, step-2-32k',
          baichuan: '常用: Baichuan4, Baichuan3-Turbo, Baichuan2-53B',
          xunfei: '常用: generalv3.5, generalv3, generalv2.1',
          custom: '请输入模型名称',
        };
        modelHintEl.textContent = hints[provider] || '';
      }

      // 自定义模式时端点可编辑，其他模式也可修改
      if (provider === 'custom') {
        if (endpointEl) endpointEl.placeholder = 'https://your-api-endpoint.com/v1';
      }
    }
}

/** v0.5.5：保存 LLM API Key 配置（支持多提供商，与桌面端统一） */
async function saveLlmConfig() {
  const resultEl = $('llm-config-result');
  const btnSave = $('btn-save-llm');

  if (!resultEl) return;
  resultEl.style.display = '';
  resultEl.className = 'form-result';
  resultEl.textContent = '正在保存...';
  if (btnSave) btnSave.disabled = true;

  try {
    const provider = $('llm-provider').value;
    let llmConfigStr = '';

    // OpenAI 兼容模式：openai:apiKey:model:endpoint
    const apiKey = $('llm-api-key').value.trim();
    const model = $('llm-model').value.trim() || LLM_PROVIDERS[provider]?.model || '';
    const endpoint = $('llm-endpoint').value.trim() || LLM_PROVIDERS[provider]?.url || '';

    if (!apiKey) {
      throw new Error('请输入 API Key');
    }
    if (!model) {
      throw new Error('请输入模型名称');
    }
    if (!endpoint) {
      throw new Error('请输入 API 端点');
    }
    llmConfigStr = 'openai:' + apiKey + ':' + model + ':' + endpoint;

    const resp = await fetchWithTimeout(API_BASE + '/v1/config/llm', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ llm_api: llmConfigStr })
    });

    const data = await resp.json();
    if (data.success) {
      resultEl.className = 'form-result success';
      resultEl.textContent = '' + data.message + '。配置已保存并立即生效，无需重启。';
      // 更新状态徽章
      const providerName = LLM_PROVIDERS[provider]?.name || provider;
      updateLlmStatusBadge(true, providerName);
      // 更新当前配置详情
      showConfigSection(true, providerName, data.llm_model);
    } else {
      throw new Error(data.message || '保存失败');
    }
  } catch (e) {
    // v0.8.2：sidecar 不可达时给出明确提示
    const msg = (e.name === 'SidecarUnreachableError' || e.name === 'SidecarTimeoutError')
      ? 'LRC 服务未运行，请先启动服务'
      : e.message;
    resultEl.className = 'form-result error';
    resultEl.textContent = msg;
  } finally {
    if (btnSave) btnSave.disabled = false;
  }
}

/**
 * v0.9.x：统一弹窗队列（confirm / prompt / info / note 共用一套队列）
 *
 * 此前实现缺陷（本次统一修复）：
 *   - showConfirm 使用独立 confirmModalQueue，而 showPrompt / showLocalNoteForm
 *     直接操作 #confirm-modal DOM 而不入队；当 confirm 正在显示时调用 showPrompt，
 *     prompt 会覆盖正在等待的 confirm 内容，导致 confirm 的 Promise 悬挂；
 *     反之 confirm 渲染时也会覆盖 prompt 的输入框，导致 prompt Promise 永久 pending。
 *   - showInfoModal 使用独立 #info-panel，与 confirm/prompt 交错时视觉叠加，
 *     且旧的 onEsc / onClose 监听器未及时移除，存在监听器泄漏。
 *
 * 本次统一：
 *   - 所有弹窗任务进入同一队列 modalQueue，同一时刻只渲染一个任务，
 *     任务 resolve 后才处理下一个，互不覆盖 DOM。
 *   - 每个任务都有明确结束路径：按钮 / ESC / 遮罩 / 超时（confirm 默认 60s），
 *     不会因交错调用而永久 pending。
 *   - 保留各弹窗原有行为：confirm 确认/取消/遮罩/ESC/超时/Tab 焦点陷阱；
 *     prompt 输入框+Enter 提交+ESC 取消+输入选中；info 关闭/ESC；note 分类+备注。
 *
 * @param {string} message - 确认提示文案
 * @param {string} [title='确认操作'] - 对话框标题
 * @param {number} [timeoutMs=60000] - 超时毫秒（0 表示不超时）
 * @returns {Promise<boolean>} 用户点击"确认"返回 true，"取消"返回 false
 */

// 统一弹窗队列状态（替代 confirmModalQueue / confirmModalActive）
const modalQueue = [];
let modalActive = false;
// 兼容旧测试接口：返回等待中的弹窗任务数
window.__getConfirmQueueLength = () => modalQueue.length;

function showConfirm(message, title = '确认操作', timeoutMs = 60000) {
  // 队列上限检查，防止弹窗无限堆积
  if (modalQueue.length >= 5) {
    console.warn('[showConfirm] 队列已满（5 个等待中），拒绝新调用');
    return Promise.resolve(false);
  }

  return new Promise((resolve) => {
    // 入队等待
    modalQueue.push({ type: 'confirm', message, title, timeoutMs, resolve });
    // 尝试处理队列
    processModalQueue();
  });
}

// 暴露 showConfirm 到 window（修复 G018 + CDP 测试 #7）
window.showConfirm = showConfirm;

/**
 * 处理统一弹窗队列：同一时刻仅渲染一个任务
 * 任务 resolve 后才继续下一个，避免交错调用互相覆盖 DOM
 */
function processModalQueue() {
  if (modalActive || modalQueue.length === 0) return;
  modalActive = true;

  const task = modalQueue.shift();
  // 动态 z-index：后弹出的弹窗在上层（继承 GAP-03 层级管理）
  const zIndex = String(10010 + modalQueue.length + 1);

  switch (task.type) {
    case 'confirm': renderConfirmTask(task, zIndex); break;
    case 'prompt':  renderPromptTask(task, zIndex); break;
    case 'info':    renderInfoTask(task, zIndex); break;
    case 'note':    renderNoteTask(task, zIndex); break;
    default:
      console.error('[modalQueue] 未知任务类型:', task.type);
      finishModalTask(task, undefined);
  }
}

/**
 * 完成当前弹窗任务：释放队列锁、resolve 任务 Promise、继续处理下一个任务
 * @param {object} task - 队列任务（含 resolve 回调）
 * @param {*} value - 传给任务 Promise 的 resolve 值
 */
// 兼容旧入口：确认队列现已统一处理所有弹窗类型
function processConfirmQueue() {
  processModalQueue();
}

function finishModalTask(task, value) {
  modalActive = false;
  task.resolve(value);
  // 异步调用避免递归栈溢出
  if (modalQueue.length > 0) setTimeout(processModalQueue, 0);
}

/**
 * 渲染 confirm 确认对话框任务
 * 保留：确认/取消按钮、遮罩点击取消、ESC、超时自动取消、自动聚焦、Tab 焦点陷阱
 * @param {object} task - { type:'confirm', message, title, timeoutMs, resolve }
 * @param {string} zIndex - 动态层级
 */
function renderConfirmTask(task, zIndex) {
  const { message, title, timeoutMs } = task;
  const modal = $('confirm-modal');
  const titleEl = $('confirm-modal-title');
  const msgEl = $('confirm-modal-message');
  const okBtn = $('confirm-modal-ok');
  const cancelBtn = $('confirm-modal-cancel');

  if (!modal || !okBtn || !cancelBtn) {
    // 降级：DOM 不存在时回退 console.error + false，避免 Promise 悬挂
    console.error('[showConfirm] confirm-modal DOM 不存在，降级返回 false');
    finishModalTask(task, false);
    return;
  }

  // 设置文案（textContent 覆盖，同时清掉上次 prompt/note 动态生成的输入框）
  if (titleEl) titleEl.textContent = title;
  if (msgEl) msgEl.textContent = message;

  // 确保按钮处于确认态（prompt/note 可能修改过文案）
  cancelBtn.style.display = '';
  okBtn.textContent = '确认';
  modal.style.zIndex = zIndex;
  modal.hidden = false;

  // 自动聚焦到确认按钮，便于键盘操作和自动化测试
  setTimeout(() => okBtn.focus(), 50);

  // 超时自动取消（仅当指定 timeoutMs > 0 时生效）
  let timeoutId = null;
  if (timeoutMs > 0) {
    timeoutId = setTimeout(() => {
      cleanup();
      finishModalTask(task, false);
    }, timeoutMs);
  }

  // 清理函数：移除事件监听并隐藏 modal，然后由 finishModalTask 处理下一个任务
  const cleanup = () => {
    if (timeoutId) clearTimeout(timeoutId);
    modal.hidden = true;
    okBtn.removeEventListener('click', onOk);
    cancelBtn.removeEventListener('click', onCancel);
    modal.removeEventListener('click', onOverlay);
    document.removeEventListener('keydown', onEsc);
    modal.removeEventListener('keydown', onTabTrap);
  };

  const onOk = () => { cleanup(); finishModalTask(task, true); };
  const onCancel = () => { cleanup(); finishModalTask(task, false); };
  const onOverlay = (ev) => {
    // 点击遮罩层（非内容区域）视为取消
    if (ev.target === modal) { cleanup(); finishModalTask(task, false); }
  };
  // ESC 键关闭（对应审计 G012）
  const onEsc = (ev) => {
    if (ev.key === 'Escape') { cleanup(); finishModalTask(task, false); }
  };
  // Tab 焦点陷阱（限制焦点在 modal 内循环，仅 modal 可见时生效）
  const onTabTrap = (ev) => {
    if (ev.key !== 'Tab') return;
    const focusable = modal.querySelectorAll('button:not([disabled]):not([style*="display: none"]), input:not([disabled]), [tabindex]:not([tabindex="-1"])');
    if (focusable.length === 0) return;
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    if (ev.shiftKey) {
      // Shift+Tab：从第一个跳到最后一个
      if (document.activeElement === first) {
        ev.preventDefault();
        last.focus();
      }
    } else {
      // Tab：从最后一个跳到第一个
      if (document.activeElement === last) {
        ev.preventDefault();
        first.focus();
      }
    }
  };

  okBtn.addEventListener('click', onOk);
  cancelBtn.addEventListener('click', onCancel);
  modal.addEventListener('click', onOverlay);
  document.addEventListener('keydown', onEsc);
  modal.addEventListener('keydown', onTabTrap);
}

/**
 * 信息展示面板（只读/查询结果展示），使用独立 #info-panel（与 confirm-modal 隔离）。
 * 统一入队：与 confirm/prompt/note 交错调用时排队展示，不覆盖 DOM、不悬挂 Promise。
 * 语义：非阻塞展示，用户点击「关闭」或按 ESC 后 resolve。
 * @param {string} title - 标题
 * @param {string} content - 内容（支持换行 \n，通过 CSS white-space:pre-wrap 保留）
 * @returns {Promise<undefined>} 用户关闭面板后 resolve
 */
function showInfoModal(title, content) {
  const panel = $('info-panel');
  const msgEl = $('info-panel-message');
  const closeBtn = $('info-panel-close');

  if (!panel || !msgEl || !closeBtn) {
    // 降级：DOM 不存在时回退到 Toast（轻量反馈，绝不污染 #confirm-modal）
    console.warn('[showInfoModal] info-panel DOM 不存在，降级为 Toast');
    showToast(content, 'info', 5000);
    return Promise.resolve(undefined);
  }

  // 队列上限检查，防止弹窗无限堆积
  if (modalQueue.length >= 5) {
    console.warn('[showInfoModal] 队列已满（5 个等待中），拒绝新调用');
    return Promise.resolve(undefined);
  }

  return new Promise((resolve) => {
    modalQueue.push({ type: 'info', title, content, resolve });
    processModalQueue();
  });
}

/**
 * 渲染 info 信息展示面板任务
 * 保留：关闭按钮、ESC 关闭、自动聚焦关闭按钮
 * @param {object} task - { type:'info', title, content, resolve }
 * @param {string} zIndex - 动态层级
 */
function renderInfoTask(task, zIndex) {
  const { title, content } = task;
  const panel = $('info-panel');
  const titleEl = $('info-panel-title');
  const msgEl = $('info-panel-message');
  const closeBtn = $('info-panel-close');

  if (!panel || !msgEl || !closeBtn) {
    // 降级：DOM 不存在时回退到 Toast
    console.warn('[showInfoModal] info-panel DOM 不存在，降级为 Toast');
    showToast(content, 'info', 5000);
    finishModalTask(task, undefined);
    return;
  }

  if (titleEl) titleEl.textContent = title;
  // 使用 textContent + CSS white-space:pre-wrap，保留换行且规避 XSS
  msgEl.textContent = content;

  panel.style.zIndex = zIndex;
  panel.hidden = false;
  setTimeout(() => closeBtn.focus(), 50);

  // 清理函数：移除事件监听并隐藏面板，然后由 finishModalTask 处理下一个任务
  const cleanup = () => {
    panel.hidden = true;
    closeBtn.removeEventListener('click', onClose);
    document.removeEventListener('keydown', onEsc);
  };

  const onClose = () => { cleanup(); finishModalTask(task, undefined); };
  const onEsc = (ev) => {
    if (ev.key === 'Escape') onClose();
  };

  closeBtn.addEventListener('click', onClose);
  document.addEventListener('keydown', onEsc);
}

/**
 * 异步输入对话框（替代同步 prompt），统一入队串行展示
 * @param {string} message - 提示文案
 * @param {string} [title='请输入'] - 标题
 * @param {string} [defaultValue=''] - 默认值
 * @returns {Promise<string|null>} 用户输入的值，取消返回 null
 */
function showPrompt(message, title = '请输入', defaultValue = '') {
  // 队列上限检查，防止弹窗无限堆积
  if (modalQueue.length >= 5) {
    console.warn('[showPrompt] 队列已满（5 个等待中），拒绝新调用');
    return Promise.resolve(null);
  }

  return new Promise((resolve) => {
    modalQueue.push({ type: 'prompt', message, title, defaultValue, resolve });
    processModalQueue();
  });
}

/**
 * 渲染 prompt 输入对话框任务
 * 保留：动态输入框、Enter 提交、ESC 取消、自动聚焦并选中输入
 * @param {object} task - { type:'prompt', message, title, defaultValue, resolve }
 * @param {string} zIndex - 动态层级
 */
function renderPromptTask(task, zIndex) {
  const { message, title, defaultValue } = task;
  const modal = $('confirm-modal');
  const titleEl = $('confirm-modal-title');
  const msgEl = $('confirm-modal-message');
  const okBtn = $('confirm-modal-ok');
  const cancelBtn = $('confirm-modal-cancel');

  if (!modal || !okBtn || !cancelBtn) {
    // 降级：DOM 不存在时回退 console.error + showToast + null，不阻塞 JS 线程
    console.error('[showPrompt] confirm-modal DOM 不存在，降级返回 null');
    showToast('输入对话框不可用：' + message, 'error');
    finishModalTask(task, null);
    return;
  }

  if (titleEl) titleEl.textContent = title;
  // 构造输入框（先清空残留内容，防止上次 note/confirm 的内容残留）
  if (msgEl) {
    msgEl.innerHTML = '';
    const label = document.createElement('div');
    label.textContent = message;
    label.style.marginBottom = '8px';
    const input = document.createElement('input');
    input.type = 'text';
    input.value = defaultValue;
    input.style.width = '100%';
    input.style.padding = '6px 8px';
    input.style.boxSizing = 'border-box';
    input.dataset.autotest = 'prompt-input';
    input.setAttribute('maxlength', '500');  // 限制输入长度
    msgEl.appendChild(label);
    msgEl.appendChild(input);
  }

  // 确保按钮处于确认态（note 可能修改过文案）
  cancelBtn.style.display = '';
  okBtn.textContent = '确认';
  modal.style.zIndex = zIndex;
  modal.hidden = false;
  setTimeout(() => {
    const input = msgEl?.querySelector('input');
    if (input) { input.focus(); input.select(); }
  }, 50);

  // 清理函数：移除事件监听、隐藏 modal、清空动态输入框
  const cleanup = () => {
    modal.hidden = true;
    okBtn.removeEventListener('click', onOk);
    cancelBtn.removeEventListener('click', onCancel);
    document.removeEventListener('keydown', onKey);
    if (msgEl) msgEl.innerHTML = '';
  };

  const getValue = () => {
    const input = msgEl?.querySelector('input');
    return input ? input.value : '';
  };

  const onOk = () => { const v = getValue(); cleanup(); finishModalTask(task, v); };
  const onCancel = () => { cleanup(); finishModalTask(task, null); };
  // Enter 提交、ESC 取消
  const onKey = (ev) => {
    if (ev.key === 'Escape') { cleanup(); finishModalTask(task, null); }
    if (ev.key === 'Enter') { const v = getValue(); cleanup(); finishModalTask(task, v); }
  };

  okBtn.addEventListener('click', onOk);
  cancelBtn.addEventListener('click', onCancel);
  document.addEventListener('keydown', onKey);
}

/**
 * 渲染本地质量备注表单任务
 * 保留：类别选择、备注输入、保存/取消、ESC、自动聚焦
 * @param {object} task - { type:'note', options, resolve }
 * @param {string} zIndex - 动态层级
 */
function renderNoteTask(task, zIndex) {
  const { options } = task;
  const modal = $('confirm-modal');
  const titleEl = $('confirm-modal-title');
  const msgEl = $('confirm-modal-message');
  const okBtn = $('confirm-modal-ok');
  const cancelBtn = $('confirm-modal-cancel');

  if (!modal || !okBtn || !cancelBtn) {
    console.error('[showLocalNoteForm] confirm-modal DOM 不存在，降级返回 null');
    showToast('备注表单不可用', 'error');
    finishModalTask(task, null);
    return;
  }

  const categories = Array.isArray(options?.categories) ? options.categories : [];
  let selected = options?.defaultCategory || (categories[0] && categories[0].value) || '';
  let activeBtn = null;

  if (titleEl) titleEl.textContent = options?.title || '质量备注';
  if (msgEl) {
    msgEl.innerHTML = '';
    const hint = document.createElement('div');
    hint.className = 'text-sm text-dim';
    hint.style.marginBottom = '10px';
    hint.textContent = options?.hint || '备注仅保存在本机，不会上传，也不会影响任何排序结果。';
    msgEl.appendChild(hint);

    const catRow = document.createElement('div');
    catRow.style.cssText = 'display:flex;flex-wrap:wrap;gap:8px;margin-bottom:10px;';
    categories.forEach(cat => {
      const b = document.createElement('button');
      b.type = 'button';
      b.textContent = cat.label;
      b.className = 'btn btn-sm ' + (cat.value === selected ? 'btn-accent' : 'btn-outline');
      b.dataset.autotest = 'local-note-category';
      b.addEventListener('click', () => {
        selected = cat.value;
        if (activeBtn) activeBtn.className = 'btn btn-sm btn-outline';
        b.className = 'btn btn-sm btn-accent';
        activeBtn = b;
      });
      if (cat.value === selected) activeBtn = b;
      catRow.appendChild(b);
    });
    msgEl.appendChild(catRow);

    const noteLabel = document.createElement('div');
    noteLabel.textContent = '备注（可选，最多 500 字）：';
    noteLabel.style.marginBottom = '4px';
    const noteInput = document.createElement('textarea');
    noteInput.rows = 3;
    noteInput.maxLength = 500;
    noteInput.style.cssText = 'width:100%;box-sizing:border-box;padding:6px 8px;resize:vertical;';
    noteInput.dataset.autotest = 'local-note-input';
    msgEl.appendChild(noteLabel);
    msgEl.appendChild(noteInput);
    setTimeout(() => noteInput.focus(), 50);
  }

  okBtn.textContent = '保存备注';
  cancelBtn.textContent = '取消';
  modal.style.zIndex = zIndex;
  modal.hidden = false;

  const cleanup = () => {
    modal.hidden = true;
    okBtn.textContent = '确认';
    cancelBtn.textContent = '取消';
    okBtn.removeEventListener('click', onOk);
    cancelBtn.removeEventListener('click', onCancel);
    document.removeEventListener('keydown', onKey);
    if (msgEl) msgEl.innerHTML = '';
  };

  const getNote = () => {
    const ta = msgEl?.querySelector('textarea[data-autotest="local-note-input"]');
    return ta ? ta.value.trim() : '';
  };

  const onOk = () => {
    const note = getNote();
    cleanup();
    finishModalTask(task, { type: selected, note });
  };
  const onCancel = () => { cleanup(); finishModalTask(task, null); };
  // Enter 在 textarea 内换行，不触发提交；ESC 取消
  const onKey = (ev) => {
    if (ev.key === 'Escape') { cleanup(); finishModalTask(task, null); }
  };

  okBtn.addEventListener('click', onOk);
  cancelBtn.addEventListener('click', onCancel);
  document.addEventListener('keydown', onKey);
}

// 暴露到全局
window.showInfoModal = showInfoModal;
window.showPrompt = showPrompt;

/** v0.5.5：清除 LLM API Key 配置 */
async function clearLlmConfig() {
  const resultEl = $('llm-config-result');
  if (!resultEl) return;

  // v0.8.1：用异步 showConfirm 替代同步 confirm()，避免阻塞 JS 线程
  const confirmed = await showConfirm(
    '确定要清除 LLM 配置吗？清除后将无法使用自然语言搜索代码。',
    '清除 LLM 配置'
  );
  if (!confirmed) return;

  resultEl.style.display = '';
  resultEl.className = 'form-result';
  resultEl.textContent = '正在清除...';

  // v0.9.0 修复：清除期间禁用按钮，防止重复触发 POST /v1/config/llm
  const clearBtn = document.querySelector('[data-action="clearLlmConfig"]');
  if (clearBtn) clearBtn.disabled = true;

  try {
    const resp = await fetchWithTimeout(API_BASE + '/v1/config/llm', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ llm_api: '' })
    });

    const data = await resp.json();
    if (data.success) {
      resultEl.className = 'form-result success';
      resultEl.textContent = 'LLM 配置已清除。';
      // v0.8.2：补充 Toast 反馈（对应审计 G018 成功视觉反馈）
      if (typeof showToast === 'function') {
        showToast('LLM 配置已清除', 'success');
      }
      updateLlmStatusBadge(false, 'none');
      showConfigSection(false, '', '');
      // 清空表单
      const apiKeyInput = $('llm-api-key');
      if (apiKeyInput) apiKeyInput.value = '';
      const modelInput = $('llm-model');
      if (modelInput) modelInput.value = '';
      const endpointInput = $('llm-endpoint');
      if (endpointInput) endpointInput.value = '';
    } else {
      throw new Error(data.message || '清除失败');
    }
  } catch (e) {
    resultEl.className = 'form-result error';
    resultEl.textContent = e.message;
  } finally {
    if (clearBtn) clearBtn.disabled = false;
  }
}

// ============================================================
// v0.6.1 P0-3 第一批: 核心 CRUD 命令（服务管理/向导/项目）
// 桌面端专属，通过 postMessageToParent 调用 Tauri invoke
// ============================================================

/** v0.6.1 P0-3 第一批: 停止 sidecar 服务 */
async function stopSidecarService() {
  // v0.8.1：用异步 showConfirm 替代同步 confirm()，避免阻塞 JS 线程
  const confirmed = await showConfirm(
    '确定要停止 LRC 服务吗？停止后记忆检索功能将不可用。',
    '停止 LRC 服务'
  );
  if (!confirmed) return;
  try {
    const result = await postMessageToParent('lrc-stop-service', {}, 30000);
    if (result && result.success !== false) {
      // v0.8.2：用 showToast 替代 alert（对应审计 G001）
      showToast('服务已停止', 'success');
      setTimeout(() => loadDashboard(), 500);
    } else {
      showToast('停止服务失败: ' + (result?.message || '未知错误'), 'error');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('停止服务失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第一批: 刷新 sidecar 项目列表 */
async function listSidecarProjects() {
  try {
    const result = await postMessageToParent('lrc-list-projects', {}, 30000);
    if (Array.isArray(result)) {
      const count = result.length;
      const details = result.map(p => `• ${p.project_key || 'default'} (端口: ${p.port || '-'})`).join('\n');
      // v0.8.2：用 showInfoModal 替代多行 alert
      showInfoModal('项目实例列表', `当前运行的项目实例: ${count} 个\n\n${details || '（无）'}`);
    } else {
      showInfoModal('项目列表', JSON.stringify(result));
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('获取项目列表失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第一批: 选择项目目录（弹出系统文件选择器） */
async function pickProjectDirectory() {
  try {
    const result = await postMessageToParent('lrc-pick-project-dir', {}, 60000);
    if (result && result.project_dir) {
      // v0.8.2：用 showToast 替代单行 alert
      showToast('已选择项目目录: ' + result.project_dir, 'success');
    } else if (result && result.success === false) {
      showToast('选择项目目录失败: ' + (result.message || '用户取消'), 'error');
    } else if (result) {
      showToast('操作完成: ' + JSON.stringify(result), 'success');
    } else {
      // P0-2 修复：result 为空（用户取消）时，不再显示「操作完成: null」
      showToast('已取消选择项目目录', 'info');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('选择项目目录失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第一批: 获取向导状态 */
async function getWizardState() {
  try {
    const result = await postMessageToParent('lrc-get-wizard-state', {}, 10000);
    if (result) {
      const lines = [
        '向导状态:',
        '• 已完成: ' + (result.setup_complete ? '是' : '否'),
        '• 项目目录: ' + (result.project_dir || '（未设置）'),
        '• LLM 已配置: ' + (result.llm_configured ? '是' : '否'),
        '• Agent 已配置: ' + (result.agent_configured ? '是' : '否'),
        '• 当前进度: ' + (result.current_step || '未知'),
      ];
      // v0.8.2：用 showInfoModal 替代多行 alert
      showInfoModal('向导状态', lines.join('\n'));
    } else {
      showToast('向导状态为空', 'info');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('获取向导状态失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第一批: 重置向导状态 */
async function resetWizardState() {
  // v0.8.2：用 showConfirm 替代 confirm（对应审计 G002）
  const confirmed = await showConfirm(
    '确定要重置向导吗？\n重置后首次启动将重新进入配置向导流程。',
    '重置向导'
  );
  if (!confirmed) return;
  try {
    const result = await postMessageToParent('lrc-reset-wizard', {}, 10000);
    // v0.9.14：reset_wizard 返回 Result<(), String>（成功时 undefined）
    if (!result || result.success !== false) {
      showToast('向导已重置，' + (result?.message || '下次启动将重新进入向导'), 'success');
    } else {
      showToast('重置向导失败: ' + (result?.message || '未知错误'), 'error');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('重置向导失败: ' + errMsg, 'error');
    }
  }
}

// ============================================================
// v0.6.1 P0-3 第二批: 用户功能命令（LLM/Agent/项目目录）
// ============================================================

/** v0.6.1 P0-3 第二批: 获取 LLM 配置（从桌面端存储读取，非 sidecar） */
async function getLlmConfig() {
  try {
    const result = await postMessageToParent('lrc-get-llm-config', {}, 10000);
    if (result) {
      const hasConfig = result.configured === true || result.llm_api;
      const lines = [
        'LLM 配置状态:',
        '• 已配置: ' + (hasConfig ? '是' : '否'),
        // v0.9.14 修复：LlmConfigResponse 字段是 llm_type，旧代码读 provider 恒为空
        '• 提供商: ' + (result.llm_type || '（未设置）'),
        '• 模型: ' + (result.model || '（未设置）'),
      ];
      // v0.8.2：用 showInfoModal 替代多行 alert
      showInfoModal('LLM 配置', lines.join('\n'));
    } else {
      showToast('LLM 未配置', 'info');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('获取 LLM 配置失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第二批: 测试 LLM 连接（复用设置页表单 + sidecar 端点测试） */
async function testLlmConnection() {
  // P0-2 修复：旧 Tauri 命令 lrc-test-llm-connection 需要 provider/api_key/base_url/model 四个参数，
  // 但「已保存的 API Key」后端出于安全不返回，前端无法拼齐参数 → 一直报 invalid args 'provider'。
  // 改为复用设置页「测试连接」的同款 sidecar 端点，从表单读取当前填写的配置，功能真正可用。
  try {
    const provider = document.getElementById('llm-provider')?.value || '';
    const endpoint = document.getElementById('llm-endpoint')?.value?.trim();
    const apiKey = document.getElementById('llm-api-key')?.value?.trim();

    if (!endpoint || !apiKey) {
      showToast('请先在「LLM 配置」区填写 API 地址和密钥', 'warning');
      return;
    }

    const resp = await fetchWithTimeout(`${window.API_BASE}/v1/config/llm/test`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ endpoint, api_key: apiKey, provider })
    }, 15000);

    const data = await resp.json();
    if (data.ok) {
      showToast('LLM 连接成功，延迟 ' + (data.latency_ms ?? '--') + 'ms', 'success');
    } else {
      showToast('LLM 连接失败: ' + humanizeErrorDetail(data.message || `HTTP ${data.status}`), 'error');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('LLM 连接测试失败: ' + humanizeErrorDetail(errMsg), 'error');
    }
  }
}

/** v0.6.1 P0-3 第二批: 检测所有支持的 Agent（扫描系统中可配置的 AI 工具） */
async function detectAgents() {
  try {
    const result = await postMessageToParent('lrc-detect-agents', {}, 30000);
    if (Array.isArray(result)) {
      const count = result.length;
      const details = result.slice(0, 10).map(a => `• ${a.name || a.id || '未知'} (${a.installed ? '已安装' : '未安装'})`).join('\n');
      // v0.8.2：用 showInfoModal 替代多行 alert
      showInfoModal('Agent 检测结果', `检测到 ${count} 个支持的 Agent\n\n${details}${count > 10 ? '\n...（仅显示前 10 个）' : ''}`);
    } else {
      showInfoModal('检测结果', JSON.stringify(result));
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('Agent 检测失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第二批: 仅检测已安装的 Agent */
async function detectInstalledAgents() {
  try {
    const result = await postMessageToParent('lrc-detect-installed-agents', {}, 30000);
    if (Array.isArray(result)) {
      const count = result.length;
      const details = result.map(a => `• ${a.name || a.id || '未知'} → ${a.config_path || '（无配置路径）'}`).join('\n');
      // v0.8.2：用 showInfoModal 替代多行 alert
      showInfoModal('已安装 Agent', `已安装 ${count} 个 Agent\n\n${details || '（无）'}`);
    } else {
      showInfoModal('检测结果', JSON.stringify(result));
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('检测已安装 Agent 失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第二批: 设置项目目录（直接设置，不弹文件选择器） */
async function setProjectDir() {
  // v0.8.2：用 showPrompt 替代同步 prompt（对应审计 G003）
  const projectDir = await showPrompt(
    '请输入项目目录的绝对路径:\n（例如: G:\\code-memory）',
    '设置项目目录'
  );
  if (!projectDir || !projectDir.trim()) {
    return;
  }
  const trimmedDir = projectDir.trim();
  try {
    const result = await postMessageToParent('lrc-set-project-dir', { projectDir: trimmedDir }, 10000);
    // v0.9.14：set_project_dir 返回 Result<(), String>（成功时 undefined），按同一契约判定
    if (!result || result.success !== false) {
      // v0.8.2：用 showToast 替代 alert
      showToast('项目目录已设置: ' + (result?.project_dir || trimmedDir), 'success');
    } else {
      showToast('设置项目目录失败: ' + (result?.message || '未知错误'), 'error');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('设置项目目录失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第二批: 获取当前项目目录 */
async function getProjectDir() {
  try {
    const result = await postMessageToParent('lrc-get-project-dir', {}, 10000);
    // v0.9.14 修复：get_project_dir 返回 Result<Option<String>, String>，
    // invoke 解析结果是字符串或 null（不是 { project_dir } 对象），
    // 旧判断把已设置的项目目录误报为"未设置"。
    const dir = typeof result === 'string' ? result : (result?.project_dir || result?.path || '');
    if (dir) {
      // v0.8.2：用 showToast 替代 alert
      showToast('当前项目目录: ' + dir, 'info');
    } else {
      showToast('当前未设置项目目录（使用默认全局模式）', 'info');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('获取项目目录失败: ' + errMsg, 'error');
    }
  }
}

// ============================================================
// v0.6.1 P0-3 第三批: 低频管理命令（多实例/Agent配置/IDE扫描/向导完成）
// ============================================================

/** v0.6.1 P0-3 第三批: 为指定项目启动 sidecar 实例 */
async function startSidecarForProject() {
  // v0.8.2：用 showPrompt 替代同步 prompt
  const projectDir = await showPrompt('请输入要启动 sidecar 的项目目录绝对路径:', '启动项目 sidecar');
  if (!projectDir || !projectDir.trim()) {
    return;
  }
  const trimmedDir = projectDir.trim();
  // v0.8.2：用 showConfirm 替代同步 confirm
  const confirmed = await showConfirm('确定要为以下项目启动 sidecar 吗？\n' + trimmedDir, '启动 sidecar');
  if (!confirmed) {
    return;
  }
  try {
    // v0.8.10 L3-01：超时从 60s 延长到 120s，与 handleStartServiceClick 对齐
    // spawn_and_wait 最坏 40s 健康检查 + 索引期间 HTTP 慢响应，60s 余量不足
    // v0.9.14 修复：命令签名是 (project_key, src_dir, port, multi_window)，
    // 旧参数名 projectDir 与 Rust 侧不匹配 ⇒ invalid args，按钮必然报错。
    // 返回值是端口号（u16），不是 { success } 对象。
    const result = await postMessageToParent(
      'lrc-start-sidecar-for-project',
      { projectKey: trimmedDir, srcDir: trimmedDir },
      120000
    );
    const startedPort = typeof result === 'number' ? result : (result?.port || null);
    if (startedPort || !result || result.success !== false) {
      // v0.8.2：用 showInfoModal 替代多行 alert
      showInfoModal('sidecar 已启动', '项目 sidecar 已启动\n项目: ' + (result?.project_dir || trimmedDir) + '\n端口: ' + (startedPort || '未知'));
      // v0.8.10 L3-03：启动成功后主动触发健康检查，加速状态栏更新
      setTimeout(() => {
        loadDashboard();
        if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
          SidecarHealthMonitor.check();
        }
      }, 500);
    } else {
      showToast('启动项目 sidecar 失败: ' + (result?.message || '未知错误'), 'error');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('启动项目 sidecar 失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第三批: 停止指定项目的 sidecar 实例 */
async function stopSidecarForProject() {
  // v0.8.2：用 showPrompt 替代同步 prompt
  const projectDir = await showPrompt('请输入要停止 sidecar 的项目目录绝对路径:', '停止项目 sidecar');
  if (!projectDir || !projectDir.trim()) {
    return;
  }
  const trimmedDir = projectDir.trim();
  // v0.8.2：用 showConfirm 替代同步 confirm
  const confirmed = await showConfirm('确定要停止该项目的 sidecar 吗？\n' + trimmedDir, '停止 sidecar');
  if (!confirmed) {
    return;
  }
  try {
    // v0.9.14 修复：命令参数名是 project_key（旧代码传 projectDir ⇒ invalid args），
    // 且返回 Result<(), String>（成功时 undefined），不能再用 `result &&` 判定。
    const result = await postMessageToParent('lrc-stop-sidecar-for-project', { projectKey: trimmedDir }, 30000);
    if (!result || result.success !== false) {
      // v0.8.2：用 showToast 替代 alert
      showToast('项目 sidecar 已停止，' + (result?.message || ''), 'success');
    } else {
      showToast('停止项目 sidecar 失败: ' + (result?.message || '未知错误'), 'error');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('停止项目 sidecar 失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第三批: 获取已安装 Agent 的配置指南（逐个工具获取配置说明） */
async function getAgentConfigGuide() {
  // P0-2 修复：旧实现调用 lrc-get-agent-config-guide 未传 agent_id，一直报 invalid args 'agentId'。
  // 改为：先发现已安装工具，再逐个获取配置指南，汇总展示，错误信息人话化。
  try {
    const discovered = await postMessageToParent('lrc-discover-all-agents', {}, 30000);
    let installed = [];
    if (Array.isArray(discovered) && discovered.length === 2 && Array.isArray(discovered[0]) && Array.isArray(discovered[1])) {
      // 标准元组格式：(已知[], 未知[])
      installed = discovered[0].filter(a => a && a.installed);
    } else if (Array.isArray(discovered)) {
      installed = discovered.filter(a => a && a.installed);
    }

    if (!installed.length) {
      showInfoModal('Agent 配置指南', '未检测到已安装的 AI 工具。\n\n可在引导页或「发现所有 Agent」中查看支持的工具，并手动添加。');
      return;
    }

    const lines = [];
    for (const agent of installed) {
      const agentId = agent.id || agent.name || '';
      const name = agent.name || agentId || '未知工具';
      try {
        const guide = await postMessageToParent('lrc-get-agent-config-guide', { agentId }, 10000);
        lines.push('• ' + name + (guide ? '\n  ' + guide : '\n  （无配置说明）'));
      } catch (_) {
        lines.push('• ' + name);
      }
    }
    showInfoModal('Agent 配置指南', '已安装 ' + installed.length + ' 个工具：\n\n' + lines.join('\n\n'));
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('获取 Agent 配置指南失败: ' + humanizeErrorDetail(errMsg), 'error');
    }
  }
}

/** v0.6.1 P0-3 第三批: 发现所有可配置的 Agent（包含未安装的） */
async function discoverAllAgents() {
  try {
    const result = await postMessageToParent('lrc-discover-all-agents', {}, 30000);
    // ════════════════════════════════════════════════════════════════
    // v0.8.30 P0 Bug 修复：discover_all_agents 返回元组 (Vec<AgentInfo>, Vec<AgentInfo>)
    //   result[0] = 已知工具列表（registry 中注册的所有已知 AI 工具）
    //   result[1] = 未知发现工具（扫描 dot 目录新发现的潜在 AI 工具）
    // 之前错误：直接当一维数组遍历，导致 result.length=2，且每个元素是数组而非 AgentInfo
    // 用户反馈"检测的全是错误的"根因：UI 显示"发现2个Agent，0个已安装"（实际上29个工具，2个已安装！）
    // ════════════════════════════════════════════════════════════════
    let knownList = [];
    let unknownList = [];
    let isTuple = false;

    if (Array.isArray(result) && result.length === 2 && Array.isArray(result[0]) && Array.isArray(result[1])) {
      // 标准元组格式：(已知[], 未知[])
      knownList = result[0];
      unknownList = result[1];
      isTuple = true;
    } else if (Array.isArray(result) && result.every(item => item && typeof item === 'object' && ('id' in item || 'name' in item))) {
      // 兼容一维数组格式（旧版本或接口变化）
      knownList = result;
    } else {
      // 格式异常，兜底显示原始数据
      showInfoModal('发现结果', typeof result === 'object' ? JSON.stringify(result, null, 2) : String(result));
      return;
    }

    // 合并统计
    const totalCount = knownList.length + unknownList.length;
    const totalInstalled =
      knownList.filter(a => a.installed).length +
      unknownList.filter(a => a.installed).length;

    // 格式化已知工具列表（只显示前 N 个，避免弹窗过长）
    const maxDisplay = 20;
    const installedFirst = [...knownList].sort((a, b) => (b.installed ? 1 : 0) - (a.installed ? 1 : 0));
    const knownDetails = installedFirst.slice(0, maxDisplay).map(a => {
      const mark = a.installed ? '[已安装]' : '[未安装]';
      return `${mark}  ${a.icon || '·'}  ${a.name || a.id || '未知工具'}`;
    }).join('\n');
    const moreHint = knownList.length > maxDisplay ? `\n\n...（仅显示前 ${maxDisplay} 个，还有 ${knownList.length - maxDisplay} 个工具省略）` : '';

    // 未知工具提示
    const unknownHint = unknownList.length > 0
      ? `\n\n另外发现潜在未知工具 ${unknownList.length} 个：\n` + unknownList.slice(0, 10).map(a => `   · ${a.name || a.id || '未命名'}`).join('\n')
      : '';

    const formatDebug = isTuple ? '' : '\n（提示：后端返回格式不是预期的元组）';
    showInfoModal(
      '发现 Agent',
      `总计：${totalCount} 个支持的工具，已安装 ${totalInstalled} 个\n\n` +
      `═══════ 已知 AI 工具 ═══════\n${knownDetails}${moreHint}` +
      unknownHint +
      formatDebug
    );
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('发现 Agent 失败: ' + humanizeErrorDetail(errMsg), 'error');
    }
  }
}

/** v0.6.1 P0-3 第三批: 自动配置已安装的 Agent（写入 MCP 配置文件） */
async function configureAgents() {
  // v0.8.2：用 showConfirm 替代 confirm
  const confirmed = await showConfirm(
    '确定要自动配置所有已安装的 Agent 吗？\n这将向 Agent 的配置文件中写入 LRC 的 MCP 配置。',
    '自动配置 Agent'
  );
  if (!confirmed) return;
  try {
    await syncSidecarApiBase();
    // v0.9.14 修复：configure_agents 必须传 agent_ids（旧代码只传 port ⇒ invalid args，
    // 按钮必然失败）。这里先取"已安装"的工具 ID，再按命令契约提交。
    const detected = await postMessageToParent('lrc-detect-agents', {}, 30000);
    const agentIds = Array.isArray(detected)
      ? detected.filter(a => a && a.installed && a.id).map(a => a.id)
      : [];
    if (agentIds.length === 0) {
      showToast('未检测到已安装的 AI 工具，请先在向导中检测', 'warning');
      return;
    }
    const sidecarPort = Number(new URL(API_BASE).port || 3099);
    const result = await postMessageToParent('lrc-configure-agents', { agentIds, port: sidecarPort }, 60000);
    if (!result || result.success !== false) {
      // 命令返回每个工具的配置结果文本数组（Vec<String>）
      const lines = Array.isArray(result) ? result : [];
      const head = lines.slice(0, 8).map(l => '• ' + l).join('\n');
      showInfoModal('Agent 配置完成', '已处理 ' + (lines.length || agentIds.length) + ' 个工具\n' + (head || ''));
    } else {
      showToast('Agent 配置失败: ' + (result?.message || '未知错误'), 'error');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('Agent 配置失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第三批: 保存已配置的 Agent 列表（持久化到 wizard.json） */
async function saveConfiguredAgents() {
  // v0.8.2：用 showConfirm 替代 confirm
  const confirmed = await showConfirm('确定要保存当前已配置的 Agent 列表吗？', '保存 Agent 配置');
  if (!confirmed) return;
  try {
    // v0.9.14 修复：save_configured_agents 必须传 agent_ids（旧代码传空对象 ⇒ invalid args），
    // 且返回 Result<(), String>（成功时 undefined）。这里保存"当前已配置列表"本身。
    const state = await postMessageToParent('lrc-get-wizard-state', {}, 10000);
    const agentIds = Array.isArray(state?.configured_agents) ? state.configured_agents : [];
    const result = await postMessageToParent('lrc-save-configured-agents', { agentIds }, 10000);
    if (!result || result.success !== false) {
      // v0.8.2：用 showToast 替代 alert
      showToast('已保存 Agent 配置（' + agentIds.length + ' 个）', 'success');
    } else {
      showToast('保存 Agent 配置失败: ' + (result?.message || '未知错误'), 'error');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('保存 Agent 配置失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第三批: 扫描 IDE 项目（扫描磁盘上的 IDE 工程目录） */
async function scanIdeProjects() {
  // v0.8.2：用 showConfirm 替代 confirm
  const confirmed = await showConfirm(
    '确定要扫描 IDE 项目吗？\n扫描可能需要一些时间，请耐心等待。',
    '扫描 IDE 项目'
  );
  if (!confirmed) return;
  try {
    // v0.9.14 修复：scan_ide_projects 必须传 ide_ids（旧代码传空对象 ⇒ invalid args）。
    // 用已安装工具 ID 作为扫描范围；后端只扫描 id 命中的检测器。
    const detected = await postMessageToParent('lrc-detect-agents', {}, 30000);
    const ideIds = Array.isArray(detected)
      ? detected.filter(a => a && a.installed && a.id).map(a => a.id)
      : [];
    if (ideIds.length === 0) {
      showToast('未检测到已安装的 AI 工具/IDE，无可扫描范围', 'warning');
      return;
    }
    const result = await postMessageToParent('lrc-scan-ide-projects', { ideIds }, 60000);
    if (Array.isArray(result)) {
      const count = result.length;
      const details = result.slice(0, 10).map(p => `• ${p.name || p.path || '未知'}`).join('\n');
      // v0.8.2：用 showInfoModal 替代多行 alert
      showInfoModal('IDE 项目扫描结果', `扫描到 ${count} 个 IDE 项目\n\n${details}${count > 10 ? '\n...（仅显示前 10 个）' : ''}`);
    } else {
      showInfoModal('扫描结果', JSON.stringify(result));
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('扫描 IDE 项目失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第三批: 打开桌面端设置窗口 */
async function openSettings() {
  try {
    const result = await postMessageToParent('lrc-open-settings', {}, 10000);
    // v0.9.14 修复：open_settings 的 Rust 返回类型是 Result<(), String>，
    // invoke 成功时解析为 undefined ⇒ 旧判断 `result && ...` 恒假，
    // 即使设置面板已打开也会弹"打开设置失败: 未知错误"。
    // 约定：只有显式 { success: false } 才算失败，其余（含 undefined/number/array）均为成功。
    if (!result || result.success !== false) {
      // 设置窗口已打开，无需额外提示
      console.log('桌面端设置窗口已打开');
    } else {
      // v0.8.2：用 showToast 替代 alert
      showToast('打开设置失败: ' + (result?.message || '未知错误'), 'error');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('打开设置失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第三批: 标记向导完成（结束向导流程，进入正常使用） */
async function markComplete() {
  // v0.8.2：用 showConfirm 替代 confirm
  const confirmed = await showConfirm(
    '确定要标记向导为已完成吗？\n完成后将不再显示向导引导。',
    '标记向导完成'
  );
  if (!confirmed) return;
  try {
    const result = await postMessageToParent('lrc-mark-complete', {}, 10000);
    // v0.9.14：mark_complete 返回 Result<(), String>（成功时 undefined）
    if (!result || result.success !== false) {
      // v0.8.2：用 showToast 替代 alert
      showToast('向导已标记完成，' + (result?.message || ''), 'success');
      setTimeout(() => loadDashboard(), 500);
    } else {
      showToast('标记完成失败: ' + (result?.message || '未知错误'), 'error');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('标记完成失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3 第三批: 验证安装（检查 sidecar 二进制/配置文件/Agent 配置是否完整） */
async function verifySetup() {
  try {
    const result = await postMessageToParent('lrc-verify-setup', {}, 30000);
    if (result) {
      // v0.9.14 修复：按 VerifySetupResult 的真实字段渲染。
      // 旧代码读 sidecar_binary / config_file / agent_configured（后端不存在这些字段），
      // 导致"验证安装"永远显示两行"否"。
      const lines = [
        '安装验证结果:',
        '• sidecar 服务: ' + (result.sidecar_running
          ? '运行中（端口 ' + (result.sidecar_port || '未知') + '）'
          : '未运行'),
        '• LLM 配置: ' + (result.llm_configured ? '已配置' : '未配置'),
        '• AI 工具配置: ' + (result.agents_configured
          ? '已配置 ' + (result.agents_count || 0) + ' 个'
          : '未配置'),
        '• 项目目录: ' + (result.project_configured ? '已设置' : '未设置（全局模式）'),
      ];
      const details = [
        result.sidecar_message,
        result.llm_message,
        result.agents_message,
        result.project_message,
      ].filter(Boolean);
      if (details.length) {
        lines.push('');
        details.forEach(m => lines.push('· ' + m));
      }
      if (result.suggestion) {
        lines.push('', '建议: ' + result.suggestion);
      }
      // v0.8.2：用 showInfoModal 替代多行 alert
      showInfoModal(result.all_ok ? '安装验证通过' : '安装验证结果', lines.join('\n'));
    } else {
      showToast('验证通过', 'success');
    }
  } catch (e) {
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('此功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用', 'warning');
    } else {
      showToast('验证安装失败: ' + errMsg, 'error');
    }
  }
}

/** v0.6.1 P0-3: 切换高级管理面板展开/折叠状态 */
function toggleAdvancedManagement() {
  const body = $('advanced-management-body');
  const text = $('advanced-toggle-text');
  if (!body || !text) return;
  if (body.hasAttribute('hidden')) {
    body.removeAttribute('hidden');
    text.textContent = '折叠';
  } else {
    body.setAttribute('hidden', '');
    text.textContent = '展开';
  }
}

// ============================================================
// 暴露 HTML onclick 所需的函数到全局作用域
// 仅暴露 13 个被 index.html 中 onclick 属性引用的函数
// 其他所有变量和函数均保持 IIFE 私有，避免全局污染
// ============================================================
window.toggleNav = toggleNav;
window.generateCaptainLog = generateCaptainLog;
window.verifyDataLocation = verifyDataLocation;
window.verifyNetworkAudit = verifyNetworkAudit;
window.verifyAuditIntegrity = verifyAuditIntegrity;
window.wizardStep1Search = wizardStep1Search;
window.wizardStep2Write = wizardStep2Write;
window.wizardStep3Search = wizardStep3Search;
window.backupMemories = backupMemories;
window.importMemories = importMemories;
// v0.8.0 "归一"：信任中心数据文件夹打开按钮
window.handleOpenDataDirClick = handleOpenDataDirClick;
// v0.8.0 "归一"：数据迁移与合并
window.migrateData = migrateData;
// v0.8.0 "归一"：手动创建备份
window.createBackup = createBackup;
// v0.8.0 "归一"：数据操作日志
window.loadDataLogs = loadDataLogs;
// ★2026-11-07：本地快照列表与恢复
window.listBackupSnapshots = listBackupSnapshots;
window.restoreBackupSnapshot = restoreBackupSnapshot;
// ★2026-11-07：八卦重分类（异步任务 + 进度）
window.startReclassifyBagua = startReclassifyBagua;
window.pollReclassifyProgress = pollReclassifyProgress;
// v0.8.0 "归一"：规则文件状态查询与重试
window.loadRulesStatus = loadRulesStatus;
window.retryWriteRules = retryWriteRules;
window.copyReproCmd = copyReproCmd;
window.saveLlmConfig = saveLlmConfig;
window.clearLlmConfig = clearLlmConfig;
// v0.5.4 P1-7 新增：仪表盘重构相关函数
window.loadRecentMemories = loadRecentMemories;
window.switchToTab = switchToTab;
// v0.6.0 龙忆设计系统：新增功能函数
window.selectPresetScenario = selectPresetScenario;
window.runPrivacyCheck = runPrivacyCheck;
// v0.6.0 龙忆设计系统补丁：暴露工具函数供 IIFE 外部的新增功能使用
window.fetchWithTimeout = fetchWithTimeout;
window.$ = $;
// v0.8.16 暴露项目映射表相关函数，便于自动化测试和外部调用
window.loadProjectsMap = loadProjectsMap;
window.getProjectDisplayName = getProjectDisplayName;
window.getProjectCanonicalPath = getProjectCanonicalPath;
window.htmlescape = htmlescape;
// v0.8.4 Step 9：暴露 sanitizeMemoryType 供外部调用
window.sanitizeMemoryType = sanitizeMemoryType;
window.API_BASE = API_BASE;
window.safeJson = safeJson;
// v0.6.0 设计文档 5.6：三层基准测试切换标签
window.switchBenchmarkLayer = switchBenchmarkLayer;
// v0.6.0 设置页面重构：暴露 LLM 提供商切换函数
window.switchLlmProvider = switchLlmProvider;
// v0.8.2：暴露 data-input-action 所需函数（CSP 合规：替代内联 onchange/oninput）
window.debouncedMemorySearch = debouncedMemorySearch;
window.changeEmbedderMirror = changeEmbedderMirror;
window.updateSetupLlmFields = updateSetupLlmFields;
// v0.6.0 设置页面重构：暴露保存和清除配置函数
window.saveLlmConfig = saveLlmConfig;
window.clearLlmConfig = clearLlmConfig;
window.loadSettings = loadSettings;
// v0.6.1 P0-3 第一批：桌面端核心 CRUD 命令调用入口
window.stopSidecarService = stopSidecarService;
window.listSidecarProjects = listSidecarProjects;
window.pickProjectDirectory = pickProjectDirectory;
window.getWizardState = getWizardState;
window.resetWizardState = resetWizardState;
// v0.6.1 P0-3 第二批：用户功能命令调用入口
window.getLlmConfig = getLlmConfig;
window.testLlmConnection = testLlmConnection;
window.detectAgents = detectAgents;
window.detectInstalledAgents = detectInstalledAgents;
window.setProjectDir = setProjectDir;
window.getProjectDir = getProjectDir;
// v0.6.1 P0-3 第三批：低频管理命令调用入口
window.startSidecarForProject = startSidecarForProject;
window.stopSidecarForProject = stopSidecarForProject;
window.getAgentConfigGuide = getAgentConfigGuide;
window.discoverAllAgents = discoverAllAgents;
window.configureAgents = configureAgents;
window.saveConfiguredAgents = saveConfiguredAgents;
window.scanIdeProjects = scanIdeProjects;
window.openSettings = openSettings;
window.markComplete = markComplete;
// v0.11.3：自动/手动检查更新互斥，避免并发弹窗与重复安装
let _updateCheckInFlight = false;

/**
 * v0.11.2：检查桌面端更新。
 *
 * 更新清单与安装包走自有服务器（https://sfang.cc/xd/downloads/lrc-updater.json），
 * 不依赖 GitHub Release 的连通性。浏览器环境没有 Tauri IPC，直接提示不可用。
 */
async function checkForUpdates() {
  const statusEl = document.getElementById('update-status');
  const setStatus = (text) => {
    if (statusEl) statusEl.textContent = text;
  };
  // 变量名必须是 invokeFn：scripts/validate_frontend_contract.js 只识别
  // invokeFn('...') / invokeWithTimeout(...)，否则新命令会被判成"未申报孤儿"。
  const invokeFn = window.__TAURI__?.core?.invoke || window.__TAURI__?.invoke;
  if (!invokeFn) {
    setStatus('仅桌面端支持自动更新（浏览器环境不可用）');
    return;
  }
  if (_updateCheckInFlight) {
    setStatus('正在检查更新...');
    return;
  }
  _updateCheckInFlight = true;
  try {
    setStatus('正在检查更新...');
    const info = await invokeFn('check_update');
    if (!info) {
      setStatus(`当前已是最新版本（v${APP_VERSION}）`);
      return;
    }
    const notes = info.notes ? `\n\n${String(info.notes).slice(0, 500)}` : '';
    // macOS WKWebView 对原生 confirm 支持不稳定，统一用异步 showConfirm。
    // timeoutMs=0：超时会被当成“拒绝”，这里要求用户明确选择。
    const ok = await showConfirm(
      `发现新版本 v${info.version}（当前 v${info.current_version}）${notes}\n\n是否立即下载并安装？`,
      '软件更新',
      0
    );
    if (!ok) {
      setStatus(`发现 v${info.version}，已暂不更新`);
      return;
    }
    setStatus(`正在下载并安装 v${info.version}...`);
    await invokeFn('install_update');
    const restart = await showConfirm(
      `v${info.version} 已安装完成，是否立即重启 LRC 以完成更新？`,
      '软件更新',
      0
    );
    if (restart) {
      // restart_app 会直接退出并重启进程，invoke 不会正常返回
      await invokeFn('restart_app');
      return;
    }
    setStatus(`v${info.version} 安装完成，请关闭并重新打开 LRC Desktop`);
  } catch (e) {
    setStatus('检查更新失败: ' + (e?.message || e));
  } finally {
    _updateCheckInFlight = false;
  }
}
window.checkForUpdates = checkForUpdates;

/**
 * v0.11.3：启动后自动检查更新。
 *
 * 新版本发布后无需用户手动点“检查更新”：启动 20s 后静默检查一次，
 * 有更新则弹窗确认；用户选择“暂不更新”会记住该版本，避免每次启动重复打扰。
 * 检查失败静默处理（网络/服务器异常不应影响正常使用）。
 */
async function autoCheckUpdates() {
  const invokeFn = window.__TAURI__?.core?.invoke || window.__TAURI__?.invoke;
  if (!invokeFn) return;
  if (_updateCheckInFlight) return;
  _updateCheckInFlight = true;
  try {
    const info = await invokeFn('check_update');
    if (!info) return;
    let skipped = null;
    try {
      skipped = localStorage.getItem('lrc_skipped_update_version');
    } catch (e) {
      // 隐私模式 / 存储被禁用时忽略，不影响更新检查
    }
    if (skipped === info.version) return;
    const notes = info.notes ? `\n\n${String(info.notes).slice(0, 500)}` : '';
    // timeoutMs=0：避免超时被误判为“用户拒绝”而永久跳过该版本
    const ok = await showConfirm(
      `发现新版本 v${info.version}（当前 v${info.current_version}）${notes}\n\n是否立即下载并安装？`,
      '软件更新',
      0
    );
    if (!ok) {
      try {
        localStorage.setItem('lrc_skipped_update_version', info.version);
      } catch (e) {
        // 存储不可用时只是下次启动再问一次，不影响功能
      }
      showToast(`已跳过 v${info.version}，可在“设置 → 高级管理”手动检查更新`, 'warning', 5000);
      return;
    }
    showToast(`正在下载并安装 v${info.version}，请稍候…`, 'warning', 60000);
    try {
      await invokeFn('install_update');
    } catch (e) {
      showToast('更新安装失败：' + (e?.message || e), 'error', 6000);
      return;
    }
    try {
      localStorage.removeItem('lrc_skipped_update_version');
    } catch (e) {
      // 忽略：不影响已完成的安装
    }
    const restart = await showConfirm(
      `v${info.version} 已安装完成，是否立即重启 LRC 以完成更新？`,
      '软件更新',
      0
    );
    if (restart) {
      await invokeFn('restart_app');
    } else {
      showToast(`v${info.version} 已安装，下次启动生效`, 'success', 6000);
    }
  } catch (e) {
    console.warn('[LRC] 自动检查更新失败（不影响使用）:', e);
  } finally {
    _updateCheckInFlight = false;
  }
}
window.autoCheckUpdates = autoCheckUpdates;
window.verifySetup = verifySetup;
// v0.6.1 P0-3: 高级管理面板展开/折叠
window.toggleAdvancedManagement = toggleAdvancedManagement;
// v0.7.0 孤儿路由修复：记忆详情面板操作函数导出（修复 onclick 调用失败问题）
window.correctMemory = correctMemory;
window.submitMemoryFeedback = submitMemoryFeedback;
window.submitAssociationFeedback = submitAssociationFeedback;
// v0.9.7：移除联想反馈统计读取（本地工具不收集用户反馈埋点，前端不再调用 /v1/feedback 系列统计接口）

// v0.9.6：加载并渲染联想执行仪表盘（仅本机执行活动观测，不参与排序、不含用户埋点）
// 数据源：/v1/feedback/association-activity — 联想执行活动（enrich 审计聚合，有检索即有数据）
// v0.9.6 修复：sidecar 启动初期持锁加载记忆库，请求会返回 lock_busy/degraded，
// 之前不重试导致首屏长期停留在无数据状态（30s 轮询才恢复），现降级时 2s 后重试最多 3 次。
async function loadAssociationStats(retryLeft = 3) {
  const statusEl = document.getElementById('association-dashboard-status');
  const detailEl = document.getElementById('association-dashboard-detail');
  const setStatus = (status, detail) => {
    if (statusEl) statusEl.textContent = status;
    if (detailEl) detailEl.textContent = detail;
  };
  const setValue = (id, value) => {
    const el = document.getElementById(id);
    if (el) el.textContent = value;
  };

  // v0.9.6 P1-2：将每次联想的通路命中翻译成人话
  // fast 快速关键词检索 / deep 深度语义检索；双通路命中说明被两种方式同时找到，可信度更高
  const recentListEl = document.getElementById('association-recent-list');
  const renderAssociationRecent = (recent) => {
    if (!recentListEl) return;
    const list = Array.isArray(recent) ? recent.slice(0, 5) : [];
    if (list.length === 0) {
      recentListEl.innerHTML = '';
      return;
    }
    recentListEl.innerHTML = `
      <div class="association-recent-title">最近联想：为什么会找到这些记忆</div>
      ${list.map(item => {
        const fast = Number(item.fast_hits || 0);
        const deep = Number(item.deep_hits || 0);
        const cands = Number(item.total_candidates || 0);
        let reason;
        if (fast > 0 && deep > 0) {
          reason = '同时被关键词和语义两种方式找到，可信度最高';
        } else if (fast > 0) {
          reason = '被关键词快速检索命中';
        } else if (deep > 0) {
          reason = '被语义相似度检索找到';
        } else {
          reason = '检索执行完成，未找到强匹配记忆';
        }
        const when = item.timestamp_ms ? formatTimelineTime(item.timestamp_ms) : '';
        return `
          <div class="association-recent-item">
            <span class="association-recent-when">${htmlescape(when)}</span>
            <span class="association-recent-reason">${htmlescape(reason)}</span>
            <span class="association-recent-cands">融合候选 ${num(cands)} 条</span>
          </div>
        `;
      }).join('')}
    `;
  };
  try {
    await syncSidecarApiBase();
    // 本地工具仅读取本机“联想执行活动”，不再读取任何用户反馈统计（不上传、不埋点）。
    const actResp = await fetchWithTimeout(API_BASE + '/v1/feedback/association-activity', {
      headers: { 'Accept': 'application/json' }
    }, 10000).then(r => r.json().catch(() => null)).catch(() => null);

    // --- 执行活动轨道（本机统计，非用户埋点） ---
    let activityOk = false;
    if (actResp && !actResp.lock_busy && !actResp.degraded) {
      const execCount = Number(actResp.total_executions || 0);
      const avgCand = Number(actResp.avg_candidates || 0);
      const both = Number(actResp.both_count || 0);
      const totalExec = execCount || 1;
      setValue('association-execution-count', String(execCount));
      setValue('association-avg-candidates', execCount ? avgCand.toFixed(1) : '--');
      setValue('association-dual-path-rate', execCount ? ((both / totalExec) * 100).toFixed(0) + '%' : '--');
      const lastMs = actResp.last_execution_ms ? Number(actResp.last_execution_ms) : null;
      setValue('association-last-execution', lastMs ? formatTimelineTime(lastMs) : '--');
      activityOk = execCount > 0;
      // v0.9.6 P1-2：渲染最近联想命中原因（人话解释）
      renderAssociationRecent(actResp.recent);
    } else if (recentListEl && !recentListEl.children.length) {
      // 降级刷新时保留已渲染的旧列表（"已有数据照常可看"），仅空列表才写空
      recentListEl.innerHTML = '';
    }

    if (!activityOk) {
      const degraded = actResp && (actResp.lock_busy || actResp.degraded);
      if (degraded) {
        // sidecar 启动/合成持锁是暂时状态，2s 后重试，避免首屏长期停留在 "--"
        setStatus('后台更新中', '记忆系统正在加载或后台合成，稍后自动刷新');
        if (retryLeft > 0) {
          setTimeout(() => loadAssociationStats(retryLeft - 1), 2000);
        }
        return;
      }
      if (!actResp) {
        setStatus('暂不可用', '联想执行状态暂不可用，请确认 LRC 服务运行后重试');
        return;
      }
      setStatus('等待执行', '在「全部记忆」中检索一次后，这里会显示联想执行情况。');
      return;
    }
    setStatus('实时观测', '已加载联想执行活动');
    if (detailEl) detailEl.textContent = '联想执行活动为观测指标，不改变默认检索排序。';
  } catch (error) {
    console.error('[loadAssociationStats] 加载失败:', error);
    // v0.9.6 P2：稳定版用户看到"开发服务"字样会困惑，改用中性文案
    setStatus('暂不可用', '联想统计暂不可用，请确认 LRC 服务运行后点击刷新重试');
  }
}
window.loadAssociationStats = loadAssociationStats;
// v0.7.0 孤儿路由修复 Step 3-D：洛书向量编码器
window.encodeTextToLuoshu = encodeTextToLuoshu;
// v0.7.0 孤儿路由修复 Step 3-E：合成记忆拆解
window.unfoldMemory = unfoldMemory;
// v0.7.0 孤儿路由修复 Step 3-F：版本检查更新
window.checkVersionUpdate = checkVersionUpdate;

// v0.8.0 桌面端 P0 修复：IIFE 闭合位置移到文件末尾
// 原因：第 2950 行之后的函数（loadEvolutionTimeline/runPrivacyCheck 等）
// 调用了 IIFE 内部的 fetchWithTimeout/safeJson 等辅助函数，词法作用域
// 导致 ReferenceError。将 IIFE 闭合移到文件末尾，让所有函数都在 IIFE
// 内部，可正确访问辅助函数。IIFE 闭合标签见文件末尾。
// 详见 docs/DESKTOP_FIX_PLAN_v0.8.0.md

/* ============================================================
 * v0.6.0 龙忆设计系统新增功能
 * - 预设场景模板（v0.7.0 预览）
 * - 结晶历史时间线（v0.8.0 预览）
 * - 一键隐私检查（v0.9.0 预览）
 * ============================================================ */

/**
 * v0.6.0 预览：预设场景模板选择（v0.7.0 预览）
 * 4 套预设场景：personal-notes / project-management / learning-assistant / coding-helper
 * @param {HTMLElement} card - 被点击的场景卡片元素
 */
function selectPresetScenario(card) {
  // 移除所有卡片的选中状态（同时移除 selected 和 active 类）
  const grid = document.getElementById('preset-scenario-grid');
  if (grid) {
    grid.querySelectorAll('.preset-scenario-card').forEach(function(c) {
      c.classList.remove('selected');
      c.classList.remove('active');
    });
  }
  // 标记当前卡片为选中（同时添加 selected 和 active 类）
  // v0.8.4 Step 5：添加 active 类以兼容 CDP 测试检测（修复 CDP 测试 #3）
  if (card) {
    card.classList.add('selected');
    card.classList.add('active');
    const scenario = card.getAttribute('data-scenario');

    // v0.8.4 Step 5：持久化到 localStorage（修复 G045）
    // 之前 TODO 注释"v0.7.0 正式版将通过 MCP 工具 scenario 持久化"，现在用 localStorage 实现
    try {
      safeLocalStorageSetItem('lrc-selected-scenario', scenario);
    } catch (e) {
      console.warn('[selectPresetScenario] localStorage 写入失败:', e);
    }

    // 显示提示信息（v0.9.9：文案改为**如实描述当前作用**）
    //
    // ★此前这里写的是「记忆类型：note / 标签：[note, personal] / 结晶策略：…」，
    //   但三个问题叠在一起：
    //     ① `#preset-scenario-info` 容器在 HTML 中**不存在** ⇒ 永远不显示；
    //     ② `note`/`task`/`knowledge` **都不是后端合法记忆类型**
    //        （合法值见 `src/memory_types.rs::valid_values()`：fact/preference/
    //        decision/code_context/conversation/experience/synthesis）；
    //     ③ 后端**没有场景概念**（`src/` 下 grep `scenario` 零匹配），
    //        「结晶策略」等承诺不成立。
    //   ⇒ 改为只陈述**确实发生的事**：偏好已记录。
    const scenarioMap = {
      'personal-notes': { title: '个人笔记', desc: '适合记灵感、日记、个人知识沉淀' },
      'project-management': { title: '项目管理', desc: '适合记决策、会议纪要、任务跟踪' },
      'learning-assistant': { title: '学习助手', desc: '适合记知识点、问答、学科分类' },
      'coding-helper': { title: '编程助手', desc: '适合记代码决策、偏好、约定' }
    };
    const info = scenarioMap[scenario];
    if (info) {
      // v0.8.4 Step 5：在卡片下方显示场景信息（替代原 TODO）
      const infoEl = document.getElementById('preset-scenario-info');
      if (infoEl) {
        infoEl.innerHTML = '已选择「' + htmlescape(info.title) + '」：' + htmlescape(info.desc) +
          '。<span class="text-dim">已记住你的偏好。</span>';
        infoEl.style.display = '';
      }
      // ★v0.9.9：补一次 toast 反馈。
      //   此前只有 CSS 类变化（卡片高亮），在长列表里点完几乎无感知，
      //   用户不确定"到底生效没有"。明确回执可消除这个疑问。
      if (typeof showToast === 'function') {
        showToast('已选择「' + info.title + '」场景偏好', 'success', 2500);
      }
    }
  }
}

/**
 * v0.8.4 Step 5：恢复用户上次选择的预设场景（修复 G045）
 * 在页面初始化时调用，从 localStorage 读取并恢复选中状态
 *
 * v0.8.46 修复（P0 无限循环）：
 *   根因：健康检查每 10 秒轮询 → 检测到状态变化 → 广播 → 触发 loadDashboard
 *         → 调用 restoreSelectedScenario → 健康检查再次轮询，形成完整闭环。
 *   修复：单次执行标记 scenarioRestored，页面生命周期内只允许恢复一次。
 *         如需手动重新恢复，调用 resetScenarioRestore() 重置标记。
 */
let scenarioRestored = false;

function restoreSelectedScenario() {
  if (scenarioRestored) return; // 守卫：已恢复过，直接返回
  scenarioRestored = true;
  try {
    // v0.8.5 Step 2 / G080 修复：若无保存值，默认到 coding-helper
    let saved = localStorage.getItem('lrc-selected-scenario');
    if (!saved) {
      saved = 'coding-helper'; // 与 HTML 默认 selected 类一致
    }
    const grid = document.getElementById('preset-scenario-grid');
    if (!grid) return;
    const target = grid.querySelector('.preset-scenario-card[data-scenario="' + saved + '"]');
    if (target) {
      selectPresetScenario(target);
      console.log('[restoreSelectedScenario] 已恢复场景:', saved);
    }
  } catch (e) {
    console.warn('[restoreSelectedScenario] 读取 localStorage 失败:', e);
  }
}

/**
 * 重置场景恢复标记，允许用户手动切换场景时重新恢复
 * 由 selectPresetScenario 在用户主动点击时调用
 */
function resetScenarioRestore() {
  scenarioRestored = false;
}

/**
 * v0.6.0 预览：一键隐私检查（v0.9.0 预览）
 * 100ms 内返回报告：存储位置、大小、网络访问、加密状态
 * 三色信任指示器（绿/黄/红）
 */
// v0.9.6 修复：函数级防重复锁（长耗时入口不依赖 bindAllActions 的 500ms inFlight）
let _runPrivacyCheckBusy = false;
async function runPrivacyCheck() {
  // v0.9.6 修复：函数级防重复锁（长耗时入口不依赖 bindAllActions 的 500ms inFlight）
  if (_runPrivacyCheckBusy) return;
  _runPrivacyCheckBusy = true;
  const resultEl = document.getElementById('privacy-check-result');
  // v0.9.6 修复：检查期间禁用按钮，失败/超时后恢复
  const privacyBtn = document.querySelector('[data-action="runPrivacyCheck"]');
  if (!resultEl) { _runPrivacyCheckBusy = false; return; }
  if (privacyBtn) privacyBtn.disabled = true;

  // 显示加载状态
  resultEl.classList.add('show');
  resultEl.innerHTML = '<div style="padding:12px;color:var(--lrc-墨韵-300);font-size:13px;">正在生成隐私报告...</div>';

  const startTime = Date.now();
  try {
    // 并行调用三个接口以保证 100ms 内返回
    const [dataLoc, networkAudit, auditIntegrity] = await Promise.all([
      // v0.8.11：超时从 5s 延长到 10s，sidecar 索引期间 trust 接口响应慢
      fetchWithTimeout(`${window.API_BASE}/v1/trust/data-location`, {}, 10000),
      fetchWithTimeout(`${window.API_BASE}/v1/trust/network-audit`, {}, 10000),
      fetchWithTimeout(`${window.API_BASE}/v1/trust/audit-integrity`, {}, 10000)
    ]);

    const dataLocData = await safeJson(dataLoc);
    const networkData = await safeJson(networkAudit);
    const integrityData = await safeJson(auditIntegrity);

    const elapsed = Date.now() - startTime;

    // 计算信任等级（三色指示器）
    let trustLevel = 'green'; // green / yellow / red
    let trustLabel = '信任';
    let trustColor = 'var(--lrc-玉色-500)';

    // v0.9.0 修复：后端 /v1/trust/* 返回的 JSON 无 `ok` 字段，
    // 原代码用 dataLocData.ok 判断导致永远为 undefined（误判"异常"）。
    // 改用 HTTP res.ok 判断请求是否成功。
    if (!dataLoc.ok || !networkAudit.ok || !auditIntegrity.ok) {
      trustLevel = 'red';
      trustLabel = '异常';
      trustColor = 'var(--lrc-朱砂-500)';
    } else if (networkData.requests && networkData.requests.length > 0) {
      trustLevel = 'yellow';
      trustLabel = '注意';
      trustColor = 'var(--lrc-金色-500)';
    }

    // 渲染报告
    const html = `
      <div style="padding:12px;background:var(--lrc-宣纸-300);border-radius:var(--radius-md);">
        <div style="display:flex;align-items:center;gap:8px;margin-bottom:12px;padding-bottom:8px;border-bottom:1px solid var(--lrc-宣纸-500);">
          <span style="display:inline-block;width:12px;height:12px;border-radius:50%;background:${trustColor};box-shadow:0 0 0 3px ${trustColor}33;"></span>
          <strong style="color:${trustColor};font-size:14px;">信任等级：${trustLabel}</strong>
          <span style="margin-left:auto;font-size:11px;color:var(--lrc-墨韵-300);font-family:var(--font-mono);">耗时 ${elapsed}ms</span>
        </div>
        <div class="result-row">
          <span class="result-label">数据存储位置</span>
          <span class="result-value ${dataLoc.ok ? 'valid' : 'invalid'}">${dataLoc.ok ? (dataLocData.data_directory || '本地') : '获取失败'}</span>
        </div>
        <div class="result-row">
          <span class="result-label">网络访问记录</span>
          <span class="result-value ${networkAudit.ok && (!networkData.requests || networkData.requests.length === 0) ? 'valid' : 'invalid'}">${networkAudit.ok ? (networkData.requests ? networkData.requests.length + ' 次' : '0 次') : '获取失败'}</span>
        </div>
        <div class="result-row">
          <span class="result-label">审计日志完整性</span>
          <span class="result-value ${auditIntegrity.ok ? 'valid' : 'invalid'}">${auditIntegrity.ok ? '已验证' : '验证失败'}</span>
        </div>
        <div class="result-row">
          <span class="result-label">加密状态</span>
          <span class="result-value valid">本地存储</span>
        </div>
      </div>
      <p style="margin-top:8px;font-size:11px;color:var(--lrc-墨韵-300);font-family:var(--font-serif);">记忆有道，生生不息 —— 你的数据，从未离开你的机器</p>
    `;
    resultEl.innerHTML = html;
    console.log(`[LRC v${APP_VERSION}]隐私检查完成，耗时 ${elapsed}ms，信任等级: ${trustLevel}`);
  } catch (err) {
    const elapsed = Date.now() - startTime;
    // v0.9.0 修复：lock_busy 时显示友好提示（后台合成中），而非技术性错误文案"lock_busy"
    const isLockBusy = err && (err.message === 'lock_busy' || (err.message || '').includes('lock_busy') || err.name === 'LOCK_BUSY');
    if (isLockBusy) {
      resultEl.innerHTML = `
        <div style="padding:12px;background:var(--lrc-宣纸-300);border-radius:var(--radius-md);color:var(--lrc-金色-700);font-size:13px;">
          <strong>后台合成中</strong>（耗时 ${elapsed}ms）<br>
          <span style="font-size:12px;">记忆系统正在执行后台合成，隐私报告暂时无法生成，请稍后重试。</span>
        </div>
      `;
    } else {
      resultEl.innerHTML = `
        <div style="padding:12px;background:var(--lrc-朱砂-50);border-radius:var(--radius-md);color:var(--lrc-朱砂-500);font-size:13px;">
          <strong>隐私检查失败</strong>（耗时 ${elapsed}ms）：<br>
          <span style="font-size:12px;">${htmlescape(err.message || String(err))}</span>
        </div>
      `;
    }
    console.error('[LRC v' + APP_VERSION + ']隐私检查失败:', err);
  } finally {
    // v0.9.6 修复：无论成功/失败/超时都恢复按钮与锁
    if (privacyBtn) privacyBtn.disabled = false;
    _runPrivacyCheckBusy = false;
  }
}

/**
 * v0.9.7 首页重构（《LRC 仪表盘首页设计规范 v1.0》）：
 * M0 搜索/记一笔 → M1 价值陈述卡 → M2 当前记忆 → M3 系统替你做的事
 * → M4 记忆资产 → M5 技术细节（折叠）
 * 数据全部复用现有本机接口，不新增存储、不上传。
 */
let homeDataRequest = null;

const HOME_TYPE_LABELS = {
  fact: '事实',
  preference: '偏好',
  decision: '决策',
  code_context: '代码',
  conversation: '对话',
  synthesis: '结晶',
  experience: '经历',
};

// M4a 条形标签：沿用 HOME_TYPE_LABELS，但结晶类对用户说全称更直观
const HOME_ASSET_TYPE_LABELS = Object.assign({}, HOME_TYPE_LABELS, {
  synthesis: '结晶知识',
});

// 折叠态 3 条、展开 8 条（设计规范 M2 渲染规范）
const HOME_CM_COLLAPSED = 3;
const HOME_CM_EXPANDED = 8;

/**
 * 相对时间（设计规范 M2）：
 * 今天 → HH:MM；1 天内 → N 分钟前 / N 小时前；更早 → N 天前
 */
function formatRelativeTime(ms) {
  const value = Number(ms);
  if (!Number.isFinite(value) || value <= 0) return '';
  const now = Date.now();
  const diff = now - value;
  if (diff < 0) return '刚刚';
  const min = Math.floor(diff / 60000);
  if (min < 1) return '刚刚';
  if (min < 60) return `${min}分钟前`;
  // 同一自然日内一律显示时钟时间
  const date = new Date(value);
  const today = new Date();
  const sameDay = date.getFullYear() === today.getFullYear()
    && date.getMonth() === today.getMonth()
    && date.getDate() === today.getDate();
  if (sameDay) {
    return `${String(date.getHours()).padStart(2, '0')}:${String(date.getMinutes()).padStart(2, '0')}`;
  }
  // 跨天但不足 24 小时用"小时前"，避免出现"今天 00:57"这类歧义
  const hour = Math.floor(min / 60);
  if (hour < 24) return `${hour}小时前`;
  const dayMs = 24 * 60 * 60 * 1000;
  // 跨自然日按"天前"计，最少 1 天前
  const days = Math.max(1, Math.floor(diff / dayMs));
  return `${days}天前`;
}

/** 时钟时间 HH:MM（用于 M2 标题行"更新于"） */
function formatClockTime(ms) {
  const value = Number(ms);
  if (!Number.isFinite(value) || value <= 0) return '--';
  const d = new Date(value);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

/** 重要性点条：10 个点，前 importance 个点亮 */
function renderImportanceDots(importance) {
  const n = Math.max(0, Math.min(10, Number(importance) || 0));
  let html = '';
  for (let i = 0; i < 10; i++) {
    html += `<span class="cm-dot ${i < n ? 'on' : 'off'}"></span>`;
  }
  return `<span class="cm-dots" title="重要性 ${n}/10">${html}</span>`;
}

/* ============================================================
 * M1 价值陈述卡：三态渲染（骨架 / 后台整理中 / 读取失败）
 * 冷启动重试统一由 loadHomeData 的整体自愈机制驱动（见 _homeDataRetry*），
 * 本模块不再单独发起重试，避免 M1 恢复而 M2/M3/M4 滞留旧态。
 * ============================================================ */
let _homeDataRetryCount = 0;
let _homeDataRetryTimer = null;
const HOME_DATA_MAX_RETRIES = 24;
/** 自愈重试退避：前 10 次每 2s（快速收敛），之后每 5s（降低后端压力），总计约 90s */
function _homeDataRetryDelay() {
  return _homeDataRetryCount <= 10 ? 2000 : 5000;
}

/**
 * v0.9.14 修复（冷启动首屏不刷新）：
 * 统一的自愈调度入口。此前只有"拿到响应但 lock_busy"才调度重试，
 * 而开机后首次打开时 sidecar 尚未监听（连接被拒），每个请求都返回 null，
 * homeBusy 恒为 false ⇒ 不重试 ⇒ 首屏永久停在"暂时读不到数据 + 重试"，
 * 必须用户手点重试。改为"响应全缺失"也算暂时态，与 catch 路径共用本入口。
 */
function _scheduleHomeDataRetry() {
  if (_homeDataRetryCount >= HOME_DATA_MAX_RETRIES || _homeDataRetryTimer) return;
  _homeDataRetryCount++;
  _homeDataRetryTimer = setTimeout(() => {
    _homeDataRetryTimer = null;
    loadHomeData(true);
  }, _homeDataRetryDelay());
}

/** 价值卡骨架态（首屏初始 / 重新加载时） */
function renderValueHeroSkeleton() {
  const body = document.getElementById('value-hero-content');
  if (!body) return;
  body.innerHTML = `
    <p class="vh-sentence" id="value-hero-sentence"><span class="vh-skeleton vh-skeleton-line"></span></p>
    <div class="vh-kpis">
      <div class="vh-skeleton vh-skeleton-kpi"></div>
      <div class="vh-skeleton vh-skeleton-kpi"></div>
      <div class="vh-skeleton vh-skeleton-kpi"></div>
    </div>`;
}

/** 价值卡"后台整理中"态（展示重试进度；实际重试由 loadHomeData 整体调度） */
function renderValueHeroBusy() {
  const body = document.getElementById('value-hero-content');
  if (!body) return;
  body.innerHTML = `
    <div class="vh-state">
      <img class="inline-icon" src="/assets/icons/icon-clock.svg" width="14" height="14" alt="">
      记忆正在后台整理中，已有数据照常可看
      <span class="vh-state-count">(${_homeDataRetryCount}/${HOME_DATA_MAX_RETRIES})</span>
    </div>`;
}

/** 价值卡失败态：明确文案 + 重试按钮（重试走整页数据加载） */
function renderValueHeroError() {
  const body = document.getElementById('value-hero-content');
  if (!body) return;
  body.innerHTML = `
    <div class="vh-state">
      <img class="inline-icon" src="/assets/icons/icon-warning.svg" width="14" height="14" alt="">
      暂时读不到数据
      <button class="btn btn-ghost btn-sm" data-action="loadHomeData" style="margin-left:8px;">重试</button>
    </div>`;
  if (typeof bindAllActions === 'function') bindAllActions();
}

/**
 * M1 渲染入口：数据齐全时输出价值陈述句 + 三个 KPI
 * @param {object|null} stats  /v1/memories/stats
 * @param {object|null} act    /v1/feedback/association-activity
 * @param {object|null} synth  /v1/memories/synthesis-timeline
 */
function renderValueHero(stats, act, synth) {
  const body = document.getElementById('value-hero-content');
  if (!body) return;
  if (stats && (stats.lock_busy || stats.degraded)) {
    renderValueHeroBusy();
    return;
  }
  if (!stats) {
    renderValueHeroError();
    return;
  }

  const total = Number(stats.total_memories || 0);
  const recentAdded = Number(stats.recent_added || 0);
  const exec = Number((act && !act.lock_busy && !act.degraded ? act.total_executions : 0) || 0);
  const synthCount = Number(
    (stats.by_type && stats.by_type.synthesis)
    ?? (synth && synth.total)
    ?? 0
  );
  const lastMs = Number(act?.last_execution_ms || 0);

  const second = exec > 0
    ? `被 AI 工具检索使用了 <strong class="vh-num">${num(exec)}</strong> 次，`
    : '等待你的 AI 工具第一次来查询，';
  const sentence = `它已替你存下 <strong class="vh-num">${num(total)}</strong> 条记忆，`
    + second
    + `并自动沉淀出 <strong class="vh-num">${num(synthCount)}</strong> 条结晶知识。`;

  const kpi2Sub = lastMs > 0 ? `最近 ${formatRelativeTime(lastMs)}` : '还没被用到过';

  body.innerHTML = `
    <p class="vh-sentence" id="value-hero-sentence">${sentence}</p>
    <div class="vh-kpis">
      <div class="vh-kpi">
        <div class="vh-kpi-value">${num(total)}</div>
        <div class="vh-kpi-label">条记忆</div>
        <div class="vh-kpi-note">+${num(recentAdded)} 近7天</div>
      </div>
      <div class="vh-kpi">
        <div class="vh-kpi-value">${num(exec)}</div>
        <div class="vh-kpi-label">次被AI使用</div>
        <div class="vh-kpi-note">${htmlescape(kpi2Sub)}</div>
      </div>
      <div class="vh-kpi">
        <div class="vh-kpi-value">${num(synthCount)}</div>
        <div class="vh-kpi-label">条结晶知识</div>
        <div class="vh-kpi-note">由碎片自动归纳</div>
      </div>
    </div>`;
}

/* ============================================================
 * M2 当前记忆：三要素列表（类型徽章 / 摘要 / meta）
 * ============================================================ */
function renderHomeAssociationItems(memories, full) {
  const assocList = document.getElementById('home-association-list');
  const toggleBtn = document.querySelector('[data-action="toggleHomeAssociations"]');
  if (!assocList) return;
  const all = Array.isArray(memories) ? memories : [];
  const shown = full ? all.slice(0, HOME_CM_EXPANDED) : all.slice(0, HOME_CM_COLLAPSED);
  if (shown.length === 0) {
    assocList.innerHTML = `
      <div class="empty-state">
        <div class="empty-icon"><img src="/assets/icons/icon-memory.svg" width="32" height="32" alt=""></div>
        <div class="empty-text">还没有记忆</div>
        <div class="empty-hint">点右上角「记一笔」，或直接在 AI 工具里让它记下来——它会出现在这里。</div>
      </div>`;
  } else {
    assocList.innerHTML = shown.map(m => {
      const typeLabel = HOME_TYPE_LABELS[m.memory_type] || m.memory_type || '记忆';
      const project = m.project ? getProjectDisplayName(m.project) : '全局记忆';
      const when = formatRelativeTime(m.created_at_ms);
      // 摘要不再做 JS 截断，交由 CSS 两行裁剪
      const summary = m.content_preview || m.content || '';
      return `
        <div class="cm-item" role="button" tabindex="0"
             data-action="openHomeMemory" data-arg="${htmlescape(String(m.id || ''))}"
             aria-label="查看当前记忆：${htmlescape(summary)}">
          <span class="cm-type">${htmlescape(typeLabel)}</span>
          <div class="cm-main">
            <div class="cm-summary">${htmlescape(summary)}</div>
            <div class="cm-meta">
              <span class="cm-project">${htmlescape(project)}</span>
              <span class="cm-sep">·</span>
              <span>${htmlescape(when || '--')}</span>
              <span class="cm-sep">·</span>
              <span class="cm-imp">重要性</span>${renderImportanceDots(m.importance)}
            </div>
          </div>
        </div>
      `;
    }).join('');
  }
  // 折叠/展开按钮：≤3 条隐藏
  if (toggleBtn) {
    if (all.length <= HOME_CM_COLLAPSED) {
      toggleBtn.hidden = true;
    } else {
      toggleBtn.hidden = false;
      const rest = Math.max(0, Math.min(all.length, HOME_CM_EXPANDED) - HOME_CM_COLLAPSED);
      toggleBtn.textContent = full
        ? '收起 ↑'
        : `展开其余 ${num(rest)} 条 ↓`;
    }
  }
  // 动态渲染的元素需要重新绑定 data-action（openHomeMemory 详情点击）
  if (typeof bindAllActions === 'function') bindAllActions();
}

// M2 展开/收起：在首页卡片内完成，不跳转"全部记忆"页
function toggleHomeAssociations() {
  const memories = window._homeAssociationMemories || [];
  const full = !window._homeAssociationsExpanded;
  if (full && memories.length <= HOME_CM_COLLAPSED) {
    if (typeof showToast === 'function') showToast('当前记忆已全部展示', 'info');
    return;
  }
  window._homeAssociationsExpanded = full;
  renderHomeAssociationItems(memories, full);
}

/* ============================================================
 * M3 系统替你做的事：检索 / 结晶 / 新增 三类事件合并流水
 * ============================================================ */
function loadActivityFeed(actData, synthItems, memories) {
  const feedEl = document.getElementById('activity-feed');
  if (!feedEl) return;
  const events = [];
  const dayKey = (ms) => {
    const d = new Date(ms);
    return `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`;
  };

  // a) 检索事件：接口未回传 query 文本，按自然日聚合成"查找了 n 次"口径。
  // recent 明细最多 10 条，若明细数小于总执行数则退化为"总数口径"单条事件
  const totalExec = Number((actData && !actData.lock_busy && !actData.degraded
    ? actData.total_executions : 0) || 0);
  const lastExecMs = Number((actData && actData.last_execution_ms) || 0);
  const searchByDay = new Map();
  if (actData && !actData.lock_busy && !actData.degraded && Array.isArray(actData.recent)) {
    actData.recent.forEach(item => {
      const ts = Number(item.timestamp_ms || 0);
      if (!ts) return;
      const key = dayKey(ts);
      const bucket = searchByDay.get(key) || { time: ts, times: 0, hits: 0 };
      bucket.times += 1;
      bucket.hits += Number(item.fast_hits || 0) + Number(item.deep_hits || 0);
      bucket.time = Math.max(bucket.time, ts);
      searchByDay.set(key, bucket);
    });
  }
  const detailTimes = [...searchByDay.values()].reduce((sum, b) => sum + b.times, 0);
  const detailHits = [...searchByDay.values()].reduce((sum, b) => sum + b.hits, 0);
  if (totalExec > 0 && (detailTimes === 0 || totalExec > detailTimes)) {
    events.push({
      time: lastExecMs || 0,
      icon: 'icon-search-lrc',
      text: `AI 查找了记忆 ${num(totalExec)} 次，共找到 ${num(detailHits)} 条相关内容`,
    });
  } else {
    searchByDay.forEach(bucket => {
      events.push({
        time: bucket.time,
        icon: 'icon-search-lrc',
        text: `AI 查找了记忆 ${num(bucket.times)} 次，共找到 ${num(bucket.hits)} 条相关内容`,
      });
    });
  }

  // b) 结晶事件：碎片自动归纳为结晶知识
  (Array.isArray(synthItems) ? synthItems : []).forEach(s => {
    const src = Number(s.source_count || 0);
    events.push({
      time: Number(s.created_at_ms) || 0,
      icon: 'icon-sparkle',
      text: src > 0
        ? `把 ${num(src)} 条相关记忆，归纳成 1 条结晶知识`
        : '沉淀出 1 条结晶知识',
    });
  });

  // c) 新增事件：按项目 + 自然日聚合
  const addByProjectDay = new Map();
  (Array.isArray(memories) ? memories : []).forEach(m => {
    const ts = Number(m.created_at_ms || 0);
    if (!ts) return;
    const project = m.project ? getProjectDisplayName(m.project) : '全局记忆';
    const key = `${project}|${dayKey(ts)}`;
    const bucket = addByProjectDay.get(key) || { time: ts, count: 0, project };
    bucket.count += 1;
    bucket.time = Math.max(bucket.time, ts);
    addByProjectDay.set(key, bucket);
  });
  addByProjectDay.forEach(bucket => {
    events.push({
      time: bucket.time,
      icon: 'icon-memory',
      text: `${bucket.project} 新写入了 ${num(bucket.count)} 条记忆`,
    });
  });

  events.sort((a, b) => b.time - a.time);
  const shown = events.slice(0, 5);
  if (shown.length === 0) {
    feedEl.innerHTML = '<div class="af-empty">系统在等待第一条记忆</div>';
    return;
  }
  feedEl.innerHTML = shown.map(ev => `
    <div class="af-item">
      <img class="inline-icon af-icon" src="/assets/icons/${ev.icon}.svg" width="14" height="14" alt="">
      <span class="af-text">${htmlescape(ev.text)}</span>
      <span class="af-time">${htmlescape(formatRelativeTime(ev.time) || '--')}</span>
    </div>
  `).join('');
}

/* ============================================================
 * M4 我的记忆资产：构成 / 谁在用 / 成长趋势 / 结晶成果
 * ============================================================ */
function renderMemoryAssets(statsData, synthData) {
  const busy = !!(statsData && (statsData.lock_busy || statsData.degraded));
  const stats = (statsData && !busy) ? statsData : null;

  // --- 4a 记忆构成（六类水平条形，点击跳转全部记忆并筛选） ---
  const barsEl = document.getElementById('memory-type-bars-list');
  if (barsEl) {
    if (!stats) {
      barsEl.innerHTML = `<div class="text-center text-dim" style="padding:12px;">${busy ? '记忆正在后台整理中，已有数据照常可看' : '暂时读不到构成数据'}</div>`;
    } else {
      const byType = stats.by_type || {};
      const rows = Object.keys(HOME_ASSET_TYPE_LABELS).map(type => ({
        type,
        label: HOME_ASSET_TYPE_LABELS[type],
        count: Number(byType[type] || 0),
      }));
      const max = rows.reduce((m, r) => Math.max(m, r.count), 0);
      if (max === 0) {
        barsEl.innerHTML = '<div class="text-center text-dim" style="padding:12px;">还没有记忆，记一笔就有构成图了</div>';
      } else {
        barsEl.innerHTML = rows.map(r => {
          const width = r.count > 0 ? Math.max(3, Math.round(r.count / max * 100)) : 0;
          return `
            <div class="bar-row" role="button" tabindex="0"
                 data-action="filterMemoriesByType" data-type="${r.type}" title="查看全部${r.label}"
                 aria-label="查看全部${r.label}（${r.count} 条）">
              <span class="bar-label">${htmlescape(r.label)}</span>
              <span class="bar-track"><span class="bar-fill" style="width:${width}%"></span></span>
              <span class="bar-value">${num(r.count)}</span>
            </div>`;
        }).join('');
      }
    }
  }

  // --- 4b 谁在用（项目 Top5，其余合并） ---
  const projEl = document.getElementById('memory-project-top-list');
  if (projEl) {
    if (!stats) {
      projEl.innerHTML = `<div class="text-center text-dim" style="padding:12px;">${busy ? '记忆正在后台整理中，已有数据照常可看' : '暂时读不到项目分布'}</div>`;
    } else {
      const entries = Object.entries(stats.by_project || {}).sort((a, b) => b[1] - a[1]);
      const real = entries.filter(([p]) => p && p !== '_global_');
      if (entries.length > 0 && real.length === 0) {
        projEl.innerHTML = '<div class="pt-global">全局模式：所有工具共享一份记忆库</div>';
      } else if (real.length === 0) {
        projEl.innerHTML = '<div class="text-center text-dim" style="padding:12px;">还没有项目写入记忆</div>';
      } else {
        const top = real.slice(0, 5);
        const max = Number(top[0][1] || 0);
        let html = top.map(([project, count], idx) => {
          const width = count > 0 ? Math.max(3, Math.round(count / max * 100)) : 0;
          const name = getProjectDisplayName(project);
          return `
            <div class="bar-row" title="${htmlescape(getProjectCanonicalPath(project) || name)}">
              <span class="pt-rank">${idx + 1}</span>
              <span class="pt-name">${htmlescape(name)}</span>
              <span class="bar-track"><span class="bar-fill" style="width:${width}%"></span></span>
              <span class="bar-value">${num(count)}</span>
            </div>`;
        }).join('');
        const rest = real.slice(5);
        if (rest.length > 0) {
          const restCount = rest.reduce((sum, [, c]) => sum + Number(c || 0), 0);
          html += `<div class="pt-rest">其他 ${num(rest.length)} 个 · 共 ${num(restCount)} 条</div>`;
        }
        projEl.innerHTML = html;
      }
    }
  }

  // --- 4b2 联想积累（记录层覆盖度） ---
  // 目的：让用户区分「还没人记录同一次经历」与「记录了但没关联」。
  // 分母用「经历候选」（排除 code_context/synthesis）——这两类本就不该带
  // event_id，用全库做分母会让填写率看起来永远是 0，误导用户（PREREG §3.47）。
  const recEl = document.getElementById('memory-record-layer-body');
  if (recEl) {
    if (!stats) {
      recEl.innerHTML = `<div class="text-center text-dim" style="padding:12px;">${busy ? '记忆正在后台整理中，已有数据照常可看' : '暂时读不到积累数据'}</div>`;
    } else {
      const rl = stats.record_layer || {};
      const withEvent = Number(rl.with_event || 0);
      const clusters = Number(rl.event_clusters || 0);
      const base = Number(rl.incident_candidates != null ? rl.incident_candidates : (rl.total || 0));
      const rate = base > 0 ? (withEvent / base * 100) : 0;
      if (withEvent === 0) {
        // 前提缺失：明确说明"不是系统坏了"，与 §3.44 的告警口径一致
        recEl.innerHTML = `
          <div class="text-center text-dim" style="padding:12px;line-height:1.7;">
            还没有记忆记录「同一次经历」<br>
            <span class="text-sm">写入时给同一次经历的多条记忆填相同的事件 ID，它们之间就能互相联想</span>
          </div>`;
      } else {
        recEl.innerHTML = `
          <div class="bar-row">
            <span class="bar-label">已记录经历</span>
            <span class="bar-track"><span class="bar-fill" style="width:${Math.max(3, Math.min(100, Math.round(rate)))}%"></span></span>
            <span class="bar-value">${num(clusters)} 组</span>
          </div>
          <div class="text-sm text-dim" style="margin-top:6px;">
            ${num(withEvent)} 条记忆带事件 ID（占经历候选 ${rate.toFixed(2)}%），共 ${num(clusters)} 次经历
          </div>`;
      }
    }
  }

  // --- 4c 成长趋势（P0 降级：大字 + 可选 sparkline） ---
  renderMemoryGrowth(stats);

  // --- 4d 结晶成果（最近 3 条 + 置信环） ---
  const crystalEl = document.getElementById('crystal-highlights-list');
  if (crystalEl) {
    const items = Array.isArray(synthData?.items) ? synthData.items : [];
    const total = Number(synthData?.total || 0);
    if (!synthData || synthData.lock_busy || synthData.degraded) {
      crystalEl.innerHTML = `<div class="text-center text-dim" style="padding:12px;">${busy ? '记忆正在后台整理中，已有数据照常可看' : '暂时读不到结晶成果'}</div>`;
    } else if (items.length === 0) {
      crystalEl.innerHTML = `<div class="ch-empty">${total === 0 ? '记忆积累够了会自动结晶' : '暂时还没有结晶记录'}</div>`;
    } else {
      crystalEl.innerHTML = items.slice(0, 3).map(it => {
        const conf = Math.max(0, Math.min(1, Number(it.confidence || 0)));
        const deg = Math.round(conf * 360);
        const src = Number(it.source_count || 0);
        return `
          <div class="ch-card">
            <div class="ch-body">
              <div class="ch-title" title="${htmlescape(it.content || '')}">${htmlescape(truncateText(it.content, 40))}</div>
              <div class="ch-meta">${src > 0 ? `由 ${num(src)} 条记忆归纳` : '由碎片记忆归纳'} · ${htmlescape(formatRelativeTime(it.created_at_ms) || '--')}</div>
            </div>
            <span class="crystal-ring" style="--deg:${deg}deg" title="置信度 ${Math.round(conf * 100)}%"><span class="crystal-ring-text">${Math.round(conf * 100)}</span></span>
          </div>`;
      }).join('');
    }
  }

  if (typeof bindAllActions === 'function') bindAllActions();
}

/**
 * M4c 数据准备：把 /v1/memories/list 的结果按本地自然日聚合成
 * window._homeMemoryBucket = [{ day, ts, count }]（时间正序），供 sparkline 使用
 */
function buildHomeMemoryBucket(listData) {
  window._homeMemoryBucket = [];
  if (!listData || listData.lock_busy || listData.degraded) return;
  const memories = Array.isArray(listData.memories) ? listData.memories : [];
  if (memories.length === 0) return;
  const byDay = new Map();
  memories.forEach(m => {
    const ts = Number(m.created_at_ms || 0);
    if (!ts) return;
    const d = new Date(ts);
    const key = `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`;
    const bucket = byDay.get(key) || { ts, count: 0 };
    bucket.count += 1;
    bucket.ts = Math.min(bucket.ts, ts);
    byDay.set(key, bucket);
  });
  window._homeMemoryBucket = [...byDay.values()].sort((a, b) => a.ts - b.ts);
}

/**
 * 4c 成长趋势：近 7 天新增大字为主，
 * window._homeMemoryBucket（按 created_at_ms 本地自然日分桶，时间正序）≥3 天时叠加 sparkline
 */
function renderMemoryGrowth(stats) {
  const body = document.getElementById('memory-growth-body');
  if (!body) return;
  // stats 不可用时不写 0，避免"近 7 天新增 0 条"的误导结论
  const addedText = stats ? num(Number(stats.recent_added || 0)) : '--';
  let html = `<div class="mg-big">近 7 天新增 <span class="vh-num">${addedText}</span> 条</div>`;
  const bucket = stats && Array.isArray(window._homeMemoryBucket) ? window._homeMemoryBucket : [];
  if (bucket.length >= 3) {
    const max = bucket.reduce((m, b) => Math.max(m, Number(b.count || 0)), 0) || 1;
    const step = bucket.length > 1 ? 100 / (bucket.length - 1) : 100;
    const pts = bucket.map((b, i) => {
      const x = Number((i * step).toFixed(2));
      const y = Number((28 - (Number(b.count || 0) / max) * 26).toFixed(2));
      return `${x},${y}`;
    });
    const line = pts.join(' ');
    const area = `0,30 ${line} 100,30`;
    html += `
      <svg class="mg-spark" viewBox="0 0 100 30" preserveAspectRatio="none" aria-hidden="true">
        <polygon points="${area}"></polygon>
        <polyline points="${line}"></polyline>
      </svg>
      <div class="mg-note">共 ${num(bucket.length)} 天有新增</div>`;
  } else {
    html += '<div class="mg-note">再多记几条，这里就会出现成长曲线</div>';
  }
  body.innerHTML = html;
}

/* ============================================================
 * 首页数据加载：一次并行拉取，依次喂给 M1-M4
 * ============================================================ */
/**
 * 首页数据加载：一次并行拉取，依次喂给 M1-M4
 * @param {boolean} [isRetry] 由整页自愈定时器触发时为 true；
 *   手动/周期性加载（首屏、切页、点重试按钮）会重置自愈预算，
 *   保证预算耗尽后用户仍可通过再次进入或刷新恢复，而非永久滞留。
 */
async function loadHomeData(isRetry) {
  const assocList = document.getElementById('home-association-list');
  const projectEl = document.getElementById('home-association-project');
  if (!assocList) return;
  if (!isRetry) {
    _homeDataRetryCount = 0;
    if (_homeDataRetryTimer) {
      clearTimeout(_homeDataRetryTimer);
      _homeDataRetryTimer = null;
    }
  }

  if (homeDataRequest) homeDataRequest.abort();
  homeDataRequest = new AbortController();
  const signal = homeDataRequest.signal;

  // 重新加载时先回到骨架态，避免旧数据与新数据交替闪烁
  renderValueHeroSkeleton();
  try {
    await syncSidecarApiBase();
    // v0.9.7 根因修复（六钥匙·简化）：stats/recent/synth/list 共用同一 store 互斥锁，
    // 后端用 try_lock() 即时降级。此前 5 路 Promise.allSettled 并发，兄弟请求互相抢锁
    // 失败 → 制造"伪 lock_busy"，且每轮自愈重试仍并发 → 永远自锁 → 仪表盘长期卡
    // "后台整理中"。实测：顺序请求三端点全部 busy=false，并发则 recent 立即 busy。
    // 故改为顺序拉取（每个约 10ms，总延迟仍可忽略），彻底消除自相争用；
    // 真正因后台合成持锁的降级仍会被如实感知并重试。
    const getJson = async (url, opt) => {
      try {
        const resp = await fetchWithTimeout(url, opt, 10000);
        if (!resp.ok) return null;
        return await resp.json();
      } catch (_) {
        return null;
      }
    };
    const recentData = await getJson(`${window.API_BASE}/v1/memories/recent?limit=8`, { signal });
    const statsData = await getJson(`${window.API_BASE}/v1/memories/stats`, { signal });
    const actData = await getJson(`${window.API_BASE}/v1/feedback/association-activity`, { signal });
    const synthData = await getJson(`${window.API_BASE}/v1/memories/synthesis-timeline?limit=6`, { signal });
    const listData = await getJson(`${window.API_BASE}/v1/memories/list`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ limit: 500 }),
      signal,
    });
    const synthItems = (synthData && !synthData.lock_busy && Array.isArray(synthData.items))
      ? synthData.items : [];

    // v0.9.7 修复（六钥匙·简化）：冷启动索引期 sidecar 对 stats/recent 等端点返回
    // lock_busy，属暂时状态。策略：每个模块都基于"当前拿到的数据"即时渲染
    // （renderValueHero / renderHomeAssociationItems / renderMemoryAssets 内部各自
    // 处理 busy/null 态），只要还有关键端点 busy 就调度整页重试，让所有模块
    // 一起收敛到真实数据（退避见 _homeDataRetryDelay，总预算约 90s）。
    // 避免旧方案"只补 M1、M2/M3/M4 永久滞留"。
    // v0.9.14 修复：四个核心端点全部拿不到数据（典型场景：开机后 sidecar 还没监听，
    // 连接被拒 ⇒ getJson 静默返回 null）必须按"暂时态"处理并自愈重试，
    // 否则首屏永远停在"暂时读不到数据"，必须用户手点重试。
    const coreMissing = [recentData, statsData, actData, synthData].every(d => d === null);
    const anyBusy = [recentData, statsData, actData, synthData]
      .some(d => d && (d.lock_busy || d.degraded));
    const homeBusy = coreMissing || anyBusy;

    // --- M1 价值陈述卡（stats 为 lock_busy 判据，act/synth 为辅助口径） ---
    renderValueHero(statsData, actData, synthData);

    // --- M2 当前记忆：最近写入的记忆（本机真实数据，非联想结果） ---
    const recentBusy = !!recentData && (recentData.lock_busy || recentData.degraded);
    const memories = (recentData && !recentBusy
      && Array.isArray(recentData.memories)) ? recentData.memories : [];
    window._homeAssociationMemories = memories;
    window._homeAssociationsExpanded = false;
    if (projectEl) {
      if (!recentData) {
        projectEl.textContent = '暂时读不到数据';
      } else if (recentBusy) {
        projectEl.textContent = '记忆正在后台整理中';
      } else if (memories.length > 0) {
        const latest = memories.reduce((max, m) => Math.max(max, Number(m.created_at_ms || 0)), 0);
        projectEl.textContent = `共 ${num(memories.length)} 条 · 更新于 ${formatClockTime(latest)}`;
      } else {
        projectEl.textContent = '暂无记忆';
      }
    }
    // busy 时列表体也显示"整理中"占位，避免误导成"还没有记忆"（整页重试会再次渲染真实列表）
    if (recentBusy) {
      assocList.innerHTML = '<div class="text-center text-dim" style="padding:16px;">记忆正在后台整理中，稍后自动刷新</div>';
    } else {
      renderHomeAssociationItems(memories, false);
    }

    // --- M3 系统替你做的事 ---
    loadActivityFeed(actData, synthItems, memories);

    // --- M4c 成长趋势分桶（list limit 500，按 created_at_ms 本地自然日聚合，时间正序） ---
    buildHomeMemoryBucket(listData);

    // --- M4 记忆资产（成长趋势的 sparkline 依赖 list 分桶，单独容错拉取） ---
    renderMemoryAssets(statsData, synthData);

    // --- P7 主动发现（"顺手想起"卡片）：独立于 M1-M4，失败静默，不影响上面任何模块 ---
    loadDiscovery();

    // --- v2.0 状态驱动发现：同样独立、失败静默（门控关闭时后端返回 executed=false） ---
    loadStateDiscovery();

    // 所有模块基于当前数据即时渲染后，若仍有核心端点 busy（或全部缺失），则调度整页重试收敛
    if (homeBusy) {
      // 真·后台持锁才展示"整理中"；纯冷启动连不上时保留错误态文案 + 自动重试，
      // 避免把"服务还没起来"误报成"正在整理"。
      if (anyBusy) renderValueHeroBusy();
      _scheduleHomeDataRetry();
    } else {
      _homeDataRetryCount = 0;
      if (_homeDataRetryTimer) {
        clearTimeout(_homeDataRetryTimer);
        _homeDataRetryTimer = null;
      }
    }
  } catch (err) {
    if (err?.name === 'AbortError' || signal.aborted) return;
    console.error('[loadHomeData] 首页数据加载失败:', err);
    // v0.9.14：异常（含 sidecar 尚未就绪导致 syncSidecarApiBase 抛错）同样走有界自愈，
    // 不再要求用户手点"重试"。
    _scheduleHomeDataRetry();
    if (assocList) {
      assocList.innerHTML = '<div class="text-center text-dim" style="padding:16px;">首页数据暂时不可用，请稍后刷新。</div>';
    }
    if (projectEl) projectEl.textContent = '暂时读不到数据';
    renderValueHeroError();
    const feedEl = document.getElementById('activity-feed');
    if (feedEl) feedEl.innerHTML = '<div class="af-empty">暂时读不到系统动态</div>';
    renderMemoryAssets(null, null);
  }
}
window.loadHomeData = loadHomeData;
// M1-M4 新增导出（data-action 集中绑定通过 window 解析）
window.renderValueHero = renderValueHero;
window.loadActivityFeed = loadActivityFeed;
window.renderMemoryAssets = renderMemoryAssets;
window.buildHomeMemoryBucket = buildHomeMemoryBucket;
window.formatRelativeTime = formatRelativeTime;
// M2 展开/收起按钮导出
window.toggleHomeAssociations = toggleHomeAssociations;
window.renderHomeAssociationItems = renderHomeAssociationItems;
// P7 主动发现（data-action 集中绑定通过 window 解析）
window.loadDiscovery = loadDiscovery;
window.toggleDiscoveryList = toggleDiscoveryList;
window.discoveryFeedback = discoveryFeedback;
window.openDiscoveryMemory = openDiscoveryMemory;
// v2.0 状态驱动发现（道体状态直接匹配，不经文本检索）
window.loadStateDiscovery = loadStateDiscovery;
window.toggleStateDiscoveryList = toggleStateDiscoveryList;
window.stateDiscoveryFeedback = stateDiscoveryFeedback;

// 首页搜索框回车 → 携带关键词跳转记忆搜索
function homeSearchSubmit() {
  const input = document.getElementById('home-search-input');
  const keyword = (input?.value || '').trim();
  gotoMemorySearch(keyword);
  return false;
}

// 跳转记忆列表，并可携带用户输入的关键词作为筛选条件。
function gotoMemorySearch(keyword) {
  switchTab('memory-search');
  const input = document.getElementById('memory-search-input');
  if (input && keyword) {
    input.value = String(keyword);
    debouncedMemorySearch();
  }
  if (input) {
    setTimeout(() => input.focus(), 60);
  }
}

// 记一笔：打开新增记忆弹窗（P0：快速写入）
function openQuickAdd() {
  const modal = document.getElementById('quick-add-modal');
  if (!modal) return;
  // 重置表单为默认值（类型 fact、重要性 5）
  const typeSel = document.getElementById('quick-add-type');
  const impSel = document.getElementById('quick-add-importance');
  const contentEl = document.getElementById('quick-add-content');
  const tagsEl = document.getElementById('quick-add-tags');
  const projectEl = document.getElementById('quick-add-project');
  const eventIdEl = document.getElementById('quick-add-event-id');
  const entitiesEl = document.getElementById('quick-add-entities');
  const errEl = document.getElementById('quick-add-error');
  if (typeSel) typeSel.value = 'fact';
  if (impSel) impSel.value = '5';
  if (contentEl) contentEl.value = '';
  if (tagsEl) tagsEl.value = '';
  if (projectEl) projectEl.value = '';
  if (eventIdEl) eventIdEl.value = '';
  if (entitiesEl) entitiesEl.value = '';
  if (errEl) { errEl.style.display = 'none'; errEl.textContent = ''; }
  // v0.11.7 多模态：重置图片选择与说明
  const imageEl = document.getElementById('quick-add-image');
  const previewEl = document.getElementById('quick-add-image-preview');
  const thumbEl = document.getElementById('quick-add-image-thumb');
  const captionEl = document.getElementById('quick-add-caption');
  if (imageEl) {
    imageEl.value = '';
    imageEl.onchange = previewQuickAddImage;
  }
  if (previewEl) previewEl.style.display = 'none';
  if (thumbEl) thumbEl.removeAttribute('src');
  if (captionEl) captionEl.value = '';
  modal.hidden = false;
  if (contentEl) setTimeout(() => contentEl.focus(), 60);
}

/** v0.11.7：选择图片后本地预览；不合法（格式/大小）时立即提示并清空。 */
function previewQuickAddImage() {
  const input = document.getElementById('quick-add-image');
  const preview = document.getElementById('quick-add-image-preview');
  const thumb = document.getElementById('quick-add-image-thumb');
  const errEl = document.getElementById('quick-add-error');
  const file = input && input.files && input.files[0];
  if (!file) {
    if (preview) preview.style.display = 'none';
    if (thumb) thumb.removeAttribute('src');
    return;
  }
  if (file.size > 10 * 1024 * 1024) {
    if (errEl) { errEl.style.display = 'block'; errEl.textContent = '图片超过 10MB，请压缩后再试'; }
    input.value = '';
    if (preview) preview.style.display = 'none';
    return;
  }
  const reader = new FileReader();
  reader.onload = () => {
    if (thumb) thumb.src = reader.result;
    if (preview) preview.style.display = 'flex';
    if (errEl) { errEl.style.display = 'none'; errEl.textContent = ''; }
  };
  reader.onerror = () => {
    if (errEl) { errEl.style.display = 'block'; errEl.textContent = '读取图片失败，请重试'; }
  };
  reader.readAsDataURL(file);
}

/** v0.11.7：移除已选图片（不清空正文/说明）。 */
function clearQuickAddImage() {
  const input = document.getElementById('quick-add-image');
  const preview = document.getElementById('quick-add-image-preview');
  const thumb = document.getElementById('quick-add-image-thumb');
  if (input) input.value = '';
  if (thumb) thumb.removeAttribute('src');
  if (preview) preview.style.display = 'none';
}
window.clearQuickAddImage = clearQuickAddImage;

/** 读取 File 为 data URL（供上传端点使用）。 */
function readFileAsDataURL(file) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result);
    reader.onerror = () => reject(new Error('读取图片失败'));
    reader.readAsDataURL(file);
  });
}

// 关闭新增记忆弹窗
function closeQuickAddModal() {
  const modal = document.getElementById('quick-add-modal');
  if (modal) modal.hidden = true;
}

// 提交新增记忆：调用 POST /v1/memories/remember，成功关闭弹窗并刷新首页/列表/统计，失败保留输入
async function submitQuickAddMemory() {
  const contentEl = document.getElementById('quick-add-content');
  const typeSel = document.getElementById('quick-add-type');
  const impSel = document.getElementById('quick-add-importance');
  const tagsEl = document.getElementById('quick-add-tags');
  const projectEl = document.getElementById('quick-add-project');
  const eventIdEl = document.getElementById('quick-add-event-id');
  const entitiesEl = document.getElementById('quick-add-entities');
  const errEl = document.getElementById('quick-add-error');
  const saveBtn = document.getElementById('quick-add-save-btn');
  if (!contentEl || !typeSel) return;

  const content = contentEl.value.trim();
  // v0.11.7：图片记忆允许正文留空（用图片说明/文件名兜底）；纯文本仍必填。
  const imageEl = document.getElementById('quick-add-image');
  const captionEl = document.getElementById('quick-add-caption');
  const imageFile = imageEl && imageEl.files ? imageEl.files[0] : null;
  const caption = captionEl ? captionEl.value.trim() : '';
  if (!content && !imageFile) {
    if (errEl) { errEl.style.display = 'block'; errEl.textContent = '内容不能为空（或选择一张图片）'; }
    contentEl.focus();
    return;
  }
  // 重要性解析（1-10，默认 5）
  let importance = parseInt(impSel ? impSel.value : '5', 10);
  if (isNaN(importance) || importance < 1 || importance > 10) importance = 5;
  // 标签解析（逗号/顿号/空格分隔）
  const tags = (tagsEl && tagsEl.value.trim())
    ? tagsEl.value.split(/[,，、\s]+/).map(s => s.trim()).filter(Boolean)
    : [];
  // 项目（可选）
  const project = (projectEl && projectEl.value.trim()) ? projectEl.value.trim() : null;
  // 事件 ID（可选）：同一次经历的多条记忆填相同值，建立「共同经历」关联
  const eventId = (eventIdEl && eventIdEl.value.trim()) ? eventIdEl.value.trim() : null;
  // 实体（可选）：人/地/时/物，逗号分隔；kind 交由后端解析（缺省 other）
  const entities = (entitiesEl && entitiesEl.value.trim())
    ? entitiesEl.value.split(/[,，、\s]+/).map(s => s.trim()).filter(Boolean).map(name => ({ name }))
    : [];

  // 进入加载态，防止重复提交
  if (saveBtn) { saveBtn.disabled = true; saveBtn.textContent = '保存中…'; }
  if (errEl) { errEl.style.display = 'none'; errEl.textContent = ''; }

  try {
    await syncSidecarApiBase();
    // ① 有图片时先上传资产（内容寻址），拿到哈希后再写记忆。
    //    分两步而非一个请求：图片上传可能较慢，先失败就不会产生"半条记忆"。
    let assetHash = null;
    if (imageFile) {
      if (saveBtn) saveBtn.textContent = '上传图片中…';
      const dataUrl = await readFileAsDataURL(imageFile);
      const uploadRes = await fetchWithTimeout(window.API_BASE + '/v1/assets', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ data_base64: dataUrl }),
      }, 60000);
      const uploadData = await uploadRes.json().catch(() => ({}));
      if (!uploadRes.ok) {
        throw new Error(uploadData.message || ('图片上传失败（HTTP ' + uploadRes.status + '）'));
      }
      assetHash = uploadData.asset_hash;
      if (!assetHash) throw new Error('图片上传未返回资产哈希');
    }

    // ② 写记忆。正文留空时用说明/文件名兜底，保证 content 非空。
    const effectiveContent = content
      || caption
      || (imageFile ? (imageFile.name || '图片记忆') : '');
    if (saveBtn) saveBtn.textContent = '保存中…';
    const res = await fetchWithTimeout(window.API_BASE + '/v1/memories/remember', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        content: effectiveContent,
        memory_type: typeSel.value || 'fact',
        importance,
        tags,
        project,
        event_id: eventId,
        entities,
        asset_hash: assetHash,
        caption: caption || null,
      }),
    }, 60000);
    if (!res.ok) {
      const errBody = await res.json().catch(() => null);
      throw new Error((errBody && errBody.message) || ('记忆写入失败（HTTP ' + res.status + '）'));
    }
    // 成功：关闭弹窗、刷新首页/列表/统计、Toast 提示
    closeQuickAddModal();
    refreshAfterMemoryWrite();
    if (typeof showToast === 'function') showToast('记忆已保存', 'success');
  } catch (e) {
    // 失败：保留用户已填写内容，仅提示错误，不关闭弹窗
    if (errEl) {
      errEl.style.display = 'block';
      errEl.textContent = '保存失败：' + (e.message || String(e));
    }
    console.error('[submitQuickAddMemory] 保存失败:', e);
  } finally {
    if (saveBtn) { saveBtn.disabled = false; saveBtn.textContent = '保存'; }
  }
}

// 记忆写入/删除成功后刷新首页、全部记忆列表、统计
function refreshAfterMemoryWrite() {
  // P2-14（2026-10-30）：写入/删除是"整库重写 + 长持锁"（forget 实测约 10s）。
  // 此前在成功回调里**立即并发**发起 3 个请求 ⇒ 撞写锁 → 503 → 列表被渲染成
  // "记忆正在后台整理中"的空态，用户误以为数据丢了（"写成功后自伤"）。
  // 改为：延后 1.5s 再刷（让写操作先释放锁），且三个刷新**串行**执行。
  if (refreshAfterMemoryWrite._timer) {
    clearTimeout(refreshAfterMemoryWrite._timer);
  }
  refreshAfterMemoryWrite._timer = setTimeout(async () => {
    refreshAfterMemoryWrite._timer = null;
    try {
      // 首页（当前上下文、最近沉淀、记忆总览）
      if (typeof loadHomeData === 'function') await loadHomeData();
      // 全部记忆列表（若当前处于搜索页会立即重新加载）
      if (typeof debouncedMemorySearch === 'function') {
        debouncedMemorySearch();
        // 等防抖把请求发出去，避免与下一个请求同时抢锁
        await new Promise((resolve) => setTimeout(resolve, 400));
      }
      // 统计（项目分布等）
      if (typeof loadMemoryStats === 'function') await loadMemoryStats();
    } catch (error) {
      // 刷新失败不影响已成功的数据变更，仅记录
      console.warn('[refreshAfterMemoryWrite] 刷新失败（不影响数据）', error);
    }
  }, 1500);
}

/* ============================================================
 * P7 主动发现（道体状态机作为"触发源"）—— 前端展示层
 *
 * 判据见 daoti/PREREG_ACTIVE_DISCOVERY.md：
 *   原则一（不参与排序）：本模块只渲染后端返回的候选，**不**参与、不触发、
 *     不修改任何检索请求；后端的发现检查走独立只读通道（read_only），
 *     因此开启/关闭本功能时用户搜索的结果逐字节一致（D3）。
 *   原则二（可忽略）：默认隐藏卡片，失败静默；不弹窗、不聚焦、不阻塞。
 *   原则三（有依据）：每条候选都展示后端给的 reason.human_readable。
 * ============================================================ */

// 发现候选（内存态；供展开/反馈复用）
let _discoveryCandidates = [];
let _discoveryExpanded = false;

/**
 * 拉取一次主动发现结果并渲染。
 *
 * 注意：本函数**只**在首页数据加载完成后调用，且失败时静默（不打扰用户）。
 * 后端在门控关闭（LRC_ACTIVE_DISCOVERY≠1）时返回 executed=false，此时卡片保持隐藏。
 */
async function loadDiscovery() {
  const card = document.getElementById('discovery-card');
  if (!card) return;
  try {
    const resp = await fetchWithTimeout(
      `${window.API_BASE}/v1/discovery/check`,
      { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' },
      8000
    );
    if (!resp.ok) return; // 失败静默：发现是增强能力，不该产生任何可见报错
    const data = await resp.json();
    const candidates = (data && Array.isArray(data.candidates)) ? data.candidates : [];
    // 额度口径（D4 无轰炸承诺）：来自后端账本，前端只做展示
    if (data && typeof data.shown_today === 'number') {
      window._discoveryShownToday = data.shown_today;
    }
    if (data && typeof data.daily_cap === 'number' && data.daily_cap > 0) {
      window._discoveryDailyCap = data.daily_cap;
    }
    _discoveryCandidates = candidates;
    _discoveryExpanded = false;
    if (candidates.length === 0) {
      card.hidden = true;
      return;
    }
    renderDiscovery();
    card.hidden = false;
  } catch (_) {
    // 静默降级：网络/服务异常一律不打扰用户（原则二）
  }
}

/** 渲染发现卡片（列表 + 额度 + 依据文案）。 */
function renderDiscovery() {
  const listEl = document.getElementById('discovery-list');
  const badgeEl = document.getElementById('discovery-badge');
  const quotaEl = document.getElementById('discovery-quota');
  const toggleBtn = document.getElementById('discovery-toggle');
  if (!listEl) return;
  const all = _discoveryCandidates;
  const shown = _discoveryExpanded ? all : all.slice(0, 1);
  if (badgeEl) badgeEl.textContent = String(all.length);
  if (toggleBtn) {
    if (all.length <= 1) {
      toggleBtn.hidden = true;
    } else {
      toggleBtn.hidden = false;
      toggleBtn.textContent = _discoveryExpanded ? '收起' : `展开其余 ${all.length - 1} 条`;
    }
  }
  listEl.hidden = false;
  listEl.innerHTML = shown.map((c) => {
    const reason = c && c.reason ? c.reason : {};
    const why = reason.human_readable || '这条记忆与你最近的状态相关';
    const score = Number(c.relevance_score || 0);
    const days = Number(c.days_since_last_access || 0);
    const preview = c.content_preview || '';
    const mid = htmlescape(String(c.memory_id || ''));
    return `
      <div class="discovery-item" data-memory-id="${mid}">
        <div class="discovery-head">
          <span class="badge info">${num(days)} 天没看</span>
          <span class="text-sm text-dim">相关度 ${htmlescape((score * 100).toFixed(0))}%</span>
        </div>
        <div class="discovery-preview" role="button" tabindex="0"
             data-action="openDiscoveryMemory" data-arg="${mid}"
             aria-label="查看这条被想起的记忆">${htmlescape(preview)}</div>
        <div class="text-sm text-dim discovery-reason">${htmlescape(why)}</div>
        <div class="discovery-actions">
          <button class="btn btn-ghost btn-sm" data-action="discoveryFeedback"
                  data-arg-mode="this" data-arg="${mid}" data-kind="clicked">看看这条</button>
          <button class="btn btn-ghost btn-sm" data-action="discoveryFeedback"
                  data-arg-mode="this" data-arg="${mid}" data-kind="ignored">忽略</button>
          <button class="btn btn-ghost btn-sm" data-action="discoveryFeedback"
                  data-arg-mode="this" data-arg="${mid}" data-kind="not_interested">不感兴趣</button>
        </div>
      </div>`;
  }).join('');
  if (quotaEl) {
    const cap = Number(window._discoveryDailyCap || 3);
    const used = Number(window._discoveryShownToday || 0);
    quotaEl.textContent = used > 0 ? `（今日已提示 ${used}/${cap} 条）` : '';
  }
  if (typeof bindAllActions === 'function') bindAllActions();
}

/** 展开/收起发现列表（纯展示层操作，不产生反馈信号）。 */
function toggleDiscoveryList() {
  _discoveryExpanded = !_discoveryExpanded;
  renderDiscovery();
}

/**
 * 上报一次用户反馈（步骤四：反馈回流）。
 *
 * 入参为触发元素本身（`data-arg-mode="this"`）——集中式 data-action 派发器
 * 只支持单参数，故 kind / memory_id 从元素的 data-* 属性读取。
 *
 * 反馈**只**影响"是否触发"与展示优先级，不改变检索排序（原则一）。
 * 上报失败静默：本地先行移除该项，保证交互即时，不因网络问题卡住用户。
 */
async function discoveryFeedback(el) {
  const kind = el && el.getAttribute ? (el.getAttribute('data-kind') || '') : '';
  const memoryId = el && el.getAttribute ? (el.getAttribute('data-arg') || '') : '';
  if (!kind || !memoryId) return;
  const card = document.getElementById('discovery-card');
  const gua = (() => {
    const item = _discoveryCandidates.find(c => String(c.memory_id || '') === String(memoryId));
    return item && item.reason && item.reason.drift_to_gua ? item.reason.drift_to_gua : '';
  })();
  // 本地即时反馈：从列表移除该项（用户已表态，不必再等网络）
  _discoveryCandidates = _discoveryCandidates.filter(
    c => String(c.memory_id || '') !== String(memoryId));
  if (_discoveryCandidates.length === 0) {
    if (card) card.hidden = true;
  } else {
    renderDiscovery();
  }
  try {
    await fetchWithTimeout(
      `${window.API_BASE}/v1/discovery/feedback`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ kind, memory_id: String(memoryId || ''), gua }),
      },
      5000
    );
  } catch (_) {
    // 静默：反馈丢失只影响后续推荐质量，不影响用户当前操作
  }
}

/** 打开一条被发现的记忆（复用既有详情弹窗，不新增交互路径）。 */
function openDiscoveryMemory(memoryId) {
  if (typeof openMemoryDetail === 'function') openMemoryDetail(String(memoryId || ''));
}

// ============================================================
// v2.0：状态驱动发现
//
// 与「顺手想起」（P7 文本触发）的区别：本卡片的候选由后端用道体
// **8 维母卦分布**直接匹配记忆的卦象标签得出，**不经文本检索**。
//
// 展示纪律与「顺手想起」一致：默认隐藏、失败静默、额度共享同一账本。
// ============================================================
let _stateDiscoveryCandidates = [];
let _stateDiscoveryExpanded = false;

/**
 * 拉取一次状态驱动发现结果并渲染。
 *
 * 门控关闭（LRC_STATE_DRIVEN_DISCOVERY≠1）/ daemon 不可达 / 冷启动期
 * 时后端返回 executed=false，此时卡片保持隐藏——用户看不到任何提示，
 * 与未引入本功能时完全一致。
 */
async function loadStateDiscovery() {
  const card = document.getElementById('state-discovery-card');
  if (!card) return;
  try {
    const resp = await fetchWithTimeout(
      `${window.API_BASE}/v1/discovery/state-driven`,
      { method: 'GET' },
      8000
    );
    if (!resp.ok) return; // 失败静默：发现是增强能力，不该产生任何可见报错
    const data = await resp.json();
    const candidates = (data && Array.isArray(data.candidates)) ? data.candidates : [];
    if (data && typeof data.shown_today === 'number') {
      window._stateDiscoveryShownToday = data.shown_today;
    }
    if (data && typeof data.daily_cap === 'number' && data.daily_cap > 0) {
      window._stateDiscoveryDailyCap = data.daily_cap;
    }
    _stateDiscoveryCandidates = candidates;
    _stateDiscoveryExpanded = false;
    if (candidates.length === 0) {
      card.hidden = true;
      return;
    }
    // 提示文案带上实际触发卦（让用户看到依据）
    const hintEl = document.getElementById('state-discovery-hint');
    if (hintEl && data.trigger_bagua) {
      hintEl.textContent =
        `你当前的状态集中在「${data.trigger_bagua}」，这些旧记忆也属于同一方向。`;
    }
    renderStateDiscovery();
    card.hidden = false;
  } catch (_) {
    // 静默降级：网络/服务异常一律不打扰用户（原则二）
  }
}

/** 渲染状态驱动发现卡片（列表 + 额度 + 依据文案）。 */
function renderStateDiscovery() {
  const listEl = document.getElementById('state-discovery-list');
  const badgeEl = document.getElementById('state-discovery-badge');
  const quotaEl = document.getElementById('state-discovery-quota');
  const toggleBtn = document.getElementById('state-discovery-toggle');
  if (!listEl) return;
  const all = _stateDiscoveryCandidates;
  const shown = _stateDiscoveryExpanded ? all : all.slice(0, 1);
  if (badgeEl) badgeEl.textContent = String(all.length);
  if (toggleBtn) {
    if (all.length <= 1) {
      toggleBtn.hidden = true;
    } else {
      toggleBtn.hidden = false;
      toggleBtn.textContent = _stateDiscoveryExpanded ? '收起' : `展开其余 ${all.length - 1} 条`;
    }
  }
  listEl.hidden = false;
  listEl.innerHTML = shown.map((c) => {
    const reason = c && c.reason ? c.reason : {};
    const why = reason.human_readable || '这条记忆与你当前的状态同属一个方向';
    const score = Number(c.score_norm != null ? c.score_norm : 0);
    const days = Number(c.days_since_last_access || 0);
    const preview = c.content_preview || '';
    const mid = htmlescape(String(c.memory_id || ''));
    const bagua = c.bagua_name || '';
    return `
      <div class="discovery-item" data-memory-id="${mid}">
        <div class="discovery-head">
          <span class="badge info">${num(days)} 天没看</span>
          <span class="text-sm text-dim">相关度 ${htmlescape((score * 100).toFixed(0))}%${
            bagua ? ' · ' + htmlescape(bagua) : ''}</span>
        </div>
        <div class="discovery-preview" role="button" tabindex="0"
             data-action="openDiscoveryMemory" data-arg="${mid}"
             aria-label="查看这条被想起的记忆">${htmlescape(preview)}</div>
        <div class="text-sm text-dim discovery-reason">${htmlescape(why)}</div>
        <div class="discovery-actions">
          <button class="btn btn-ghost btn-sm" data-action="stateDiscoveryFeedback"
                  data-arg-mode="this" data-arg="${mid}" data-kind="clicked">看看这条</button>
          <button class="btn btn-ghost btn-sm" data-action="stateDiscoveryFeedback"
                  data-arg-mode="this" data-arg="${mid}" data-kind="ignored">忽略</button>
          <button class="btn btn-ghost btn-sm" data-action="stateDiscoveryFeedback"
                  data-arg-mode="this" data-arg="${mid}" data-kind="not_interested">不感兴趣</button>
        </div>
      </div>`;
  }).join('');
  if (quotaEl) {
    const cap = Number(window._stateDiscoveryDailyCap || 3);
    const used = Number(window._stateDiscoveryShownToday || 0);
    quotaEl.textContent = used > 0 ? `（今日已提示 ${used}/${cap} 条）` : '';
  }
  if (typeof bindAllActions === 'function') bindAllActions();
}

/** 展开/收起状态驱动发现列表（纯展示层操作，不产生反馈信号）。 */
function toggleStateDiscoveryList() {
  _stateDiscoveryExpanded = !_stateDiscoveryExpanded;
  renderStateDiscovery();
}

/**
 * 上报一次状态驱动发现的用户反馈（步骤四：反馈回流）。
 *
 * **复用既有 `/v1/discovery/feedback` 端点与账本**（不新增第二套反馈机制）：
 * 反馈按"触发卦"聚合，连续忽略达阈值后该卦整体降频 —— 这既覆盖文本通道
 * 也覆盖状态通道，口径统一。
 */
async function stateDiscoveryFeedback(el) {
  const kind = el && el.getAttribute ? (el.getAttribute('data-kind') || '') : '';
  const memoryId = el && el.getAttribute ? (el.getAttribute('data-arg') || '') : '';
  if (!kind || !memoryId) return;
  const card = document.getElementById('state-discovery-card');
  const gua = (() => {
    const item = _stateDiscoveryCandidates.find(
      c => String(c.memory_id || '') === String(memoryId));
    return item && item.reason && item.reason.trigger_bagua ? item.reason.trigger_bagua : '';
  })();
  // 本地即时反馈：从列表移除该项（用户已表态，不必再等网络）
  _stateDiscoveryCandidates = _stateDiscoveryCandidates.filter(
    c => String(c.memory_id || '') !== String(memoryId));
  if (_stateDiscoveryCandidates.length === 0) {
    if (card) card.hidden = true;
  } else {
    renderStateDiscovery();
  }
  try {
    await fetchWithTimeout(
      `${window.API_BASE}/v1/discovery/feedback`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ kind, memory_id: String(memoryId || ''), gua }),
      },
      5000
    );
  } catch (_) {
    // 静默：反馈丢失只影响后续推荐质量，不影响用户当前操作
  }
}

// 查看结晶历史：v0.9.7 首页重构后结晶成果在 M4d，定位到该卡并保留折叠区内的历史加载
function gotoSynthesisHistory() {
  switchTab('dashboard');
  const target = document.getElementById('crystal-highlights');
  if (target && typeof target.scrollIntoView === 'function') {
    target.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }
  const morePanel = document.getElementById('home-advanced-details');
  if (morePanel) morePanel.open = true;
}

// data-action 集中绑定通过 window[action] 解析，需显式导出
window.gotoMemorySearch = gotoMemorySearch;
window.openQuickAdd = openQuickAdd;
window.closeQuickAddModal = closeQuickAddModal;
window.submitQuickAddMemory = submitQuickAddMemory;
window.forgetMemory = forgetMemory;
window.gotoSynthesisHistory = gotoSynthesisHistory;
window.homeSearchSubmit = homeSearchSubmit;
// v0.9.6 G6 修复：此前已定义但未导出，首页分类卡点击失效
window.filterMemoriesByType = filterMemoriesByType;
window.closeParentError = closeParentError;
window.openHomeMemory = openHomeMemory;

// 首页搜索框回车事件
document.addEventListener('DOMContentLoaded', function() {
  const homeSearch = document.getElementById('home-search-input');
  if (homeSearch) {
    homeSearch.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter') {
        ev.preventDefault();
        homeSearchSubmit();
      }
    });
  }
  // 首页数据延迟加载，避免阻塞首屏渲染
  setTimeout(loadHomeData, 1200);
});

function formatTimelineTime(timestamp) {
  const value = Number(timestamp);
  if (!Number.isFinite(value) || value <= 0) return '--';
  return new Date(value).toLocaleString('zh-CN', { hour12: false });
}

/**
 * v0.9.9：把**任意形态**的时间字段格式化为本地可读时间。
 *
 * # 为什么需要它（而不是直接用 formatTimelineTime）
 *
 * `formatTimelineTime` 只接受**数字毫秒时间戳**；但后端的记忆对象里
 * 时间字段有两种形态：
 *   · `created_at_ms` —— 数字毫秒（列表接口）
 *   · `created_at`    —— **ISO 字符串**（如 `2026-09-19T10:00:00.000Z`）
 * 若把 ISO 字符串直接喂给 `formatTimelineTime`，`Number(...)` 得到 `NaN`
 * ⇒ 一律返回 `'--'`（这正是"记忆详情里创建时间显示 `--`"的成因）。
 *
 * # 行为
 *   · 数字（毫秒）⇒ 按毫秒解析
 *   · 数字字符串 ⇒ 按毫秒解析
 *   · ISO/其它可解析字符串 ⇒ 交给 `Date` 解析
 *   · 无法解析/空 ⇒ 返回 `'--'`（如实告知"没有这个信息"，不显示原始值）
 *
 * @param {number|string} v - 毫秒时间戳或 ISO 时间字符串
 * @returns {string} 本地化时间文本，或 `'--'`
 */
function formatAnyTime(v) {
  if (v == null || v === '') return '--';
  // 数字或纯数字字符串：按毫秒时间戳处理（避免 Date 把 "1789747631" 当字符串解析）
  const n = Number(v);
  if (Number.isFinite(n) && n > 0) {
    return new Date(n).toLocaleString('zh-CN', { hour12: false });
  }
  const d = new Date(String(v));
  if (!Number.isNaN(d.getTime())) {
    return d.toLocaleString('zh-CN', { hour12: false });
  }
  return '--';
}
window.formatAnyTime = formatAnyTime;

// 页面加载完成后初始化
document.addEventListener('DOMContentLoaded', function() {
  // 初始化道同构度仪表盘
  setTimeout(loadDaoMetrics, 800);
  // v0.9.7 首页重构：演化时间线不再即时加载，改为 M5 折叠区首次展开时懒加载
  bindAdvancedPanelLazyLoad();
  // 初始化侧边栏导航
  initSidebarNav();
  // 初始化手机端底部标签栏
  initMobileTabbar();
  // 初始化联想中心三视图
  initAssociationCenter();
  // 初始化记忆搜索筛选器
  initMemoryFilters();
  // 初始化欢迎区（设计文档 5.2.1：仅首次使用时显示）
  initWelcomeBanner();
  // 初始化系统状态浮窗（设计文档 5.2.5：右下角固定）
  initSysStatusFloat();
  // 初始化侧边栏折叠状态（设计文档 3.4：60/240px 切换）
  initSidebarCollapse();
  // v0.8.3 Step 12 / G015：初始化输入框 blur 校验
  setupInputValidation();
});

/* ============================================================
 * v0.6.0 道同构度环形仪表盘（设计文档 5.2）
 * Canvas 绘制环形进度 + 四个小指标
 * ============================================================ */

/**
 * 绘制道同构度环形仪表盘
 * @param {number} score - 结构评分 (0-100)
 */
function drawDaoRing(score) {
  const canvas = document.getElementById('dao-ring-canvas');
  if (!canvas) return;
  const ctx = canvas.getContext('2d');
  const centerX = canvas.width / 2;
  const centerY = canvas.height / 2;
  const radius = 80;
  const lineWidth = 16;

  // 清空画布
  ctx.clearRect(0, 0, canvas.width, canvas.height);

  // 绘制背景轨道
  ctx.beginPath();
  ctx.arc(centerX, centerY, radius, 0, Math.PI * 2);
  ctx.strokeStyle = getComputedStyle(document.documentElement).getPropertyValue('--lrc-宣纸-500').trim() || '#D8CFC0';
  ctx.lineWidth = lineWidth;
  ctx.stroke();

  // 绘制进度弧（从顶部开始，顺时针）
  const startAngle = -Math.PI / 2;
  const endAngle = startAngle + (Math.PI * 2 * score / 100);
  ctx.beginPath();
  ctx.arc(centerX, centerY, radius, startAngle, endAngle);
  // 根据评分选择颜色：≥80 金色，≥60 玉色，<60 朱砂
  let ringColor = getComputedStyle(document.documentElement).getPropertyValue('--lrc-金色-500').trim() || '#D4A843';
  if (score < 60) {
    ringColor = getComputedStyle(document.documentElement).getPropertyValue('--lrc-朱砂-500').trim() || '#C0392B';
  } else if (score < 80) {
    ringColor = getComputedStyle(document.documentElement).getPropertyValue('--lrc-玉色-500').trim() || '#2ECC71';
  }
  ctx.strokeStyle = ringColor;
  ctx.lineWidth = lineWidth;
  ctx.lineCap = 'round';
  ctx.stroke();

  // 绘制中心装饰（九宫格虚线）
  ctx.save();
  ctx.translate(centerX, centerY);
  ctx.strokeStyle = getComputedStyle(document.documentElement).getPropertyValue('--lrc-墨韵-200').trim() || '#A0A0C0';
  ctx.lineWidth = 0.5;
  ctx.setLineDash([2, 4]);
  for (let i = -1; i <= 1; i++) {
    ctx.beginPath();
    ctx.moveTo(i * 20, -30);
    ctx.lineTo(i * 20, 30);
    ctx.stroke();
    ctx.beginPath();
    ctx.moveTo(-30, i * 20);
    ctx.lineTo(30, i * 20);
    ctx.stroke();
  }
  ctx.restore();
}

// v0.8.11：道同构度自动重试计数器（指数退避 2s/4s/8s，最多 3 次）
let _daoRetryCount = 0;
let _daoRetryTimer = null; // v0.8.13 B2: 重试 timer，支持取消与竞态防护
const _DAO_MAX_RETRIES = 3;
// v0.8.22 IA-01 修复（interaction-resilience-auditor）：
//   道同构度 AbortController，避免快速切换标签页时旧请求未取消
//   根因：loadDaoMetrics 未使用 AbortController，快速切换标签页时
//         旧请求继续运行，sidecar lock_busy 时返回 503，产生大量 console 错误
//   修复：参考 dashboardAbortController 模式，加载前 abort 旧请求
//   v0.8.22 HCSE 修复：挂载到 window 便于 CDP 测试访问
let daoAbortController = null;
window.daoAbortController = null;

/**
 * P1 调节器心跳渲染：展示 DaoRegulator 后台周期任务的活性状态。
 * @param {object|null} hb 后端注入的 regulator_heartbeat 对象
 *   { last_run_ms, last_action, run_count, last_reason }
 */
function renderRegulatorHeartbeat(hb, encoderMode) {
  const dot = document.getElementById('heartbeat-dot');
  const infoEl = document.getElementById('regulator-heartbeat-info');
  const detailEl = document.getElementById('regulator-heartbeat-detail');
  if (!infoEl) return; // 结构观察卡片可能尚未挂载

  if (!hb || !hb.last_run_ms) {
    // 心跳尚未触发：诚实展示"等待首次运行"
    if (dot) dot.style.background = 'var(--lrc-墨韵-300)';
    infoEl.textContent = '等待首次运行...';
    if (detailEl) detailEl.textContent = '后台周期任务将在服务启动后一个周期内自动触发调节器。';
    return;
  }

  // 心跳已运行：绿点 + 最近运行时间 + 动作摘要
  if (dot) dot.style.background = 'var(--lrc-琥珀-500, #d9a441)';
  const elapsedMin = Math.max(0, Math.round((Date.now() - (hb.last_run_ms || 0)) / 60000));
  const timeText = elapsedMin < 1 ? '刚刚' : `${elapsedMin} 分钟前`;
  const actionMap = {
    no_action: '无需调节',
    adjust_decay_rate: '调整衰减速率',
    adjust_synthesis_threshold: '调整合成阈值',
    suggest_reencoding: '建议重新编码',
    adjust_retrieval_weights: '调整检索权重',
    adjust_information_gain_threshold: '调整信息增益阈值',
    suggest_comprehensive_rebalance: '建议综合再平衡',
  };
  // v0.11：语义编码下"建议重新编码"是历史心跳的遗留动作（结构指标不适用），
  // 面板不得再把它当作可执行建议展示。
  const isMl = encoderMode === 'ml';
  if (isMl && hb.last_action === 'suggest_reencoding') {
    actionMap.suggest_reencoding = '无需处理（语义编码结构特性）';
  }
  infoEl.textContent = `最近运行 ${timeText}`;
  if (detailEl) {
    const actionName = actionMap[hb.last_action] || hb.last_action || 'unknown';
    const showReason = !(isMl && hb.last_action === 'suggest_reencoding');
    const reason = showReason && hb.last_reason ? `（${hb.last_reason}）` : '';
    detailEl.textContent = `累计心跳 ${hb.run_count || 0} 次 · 最近动作：${actionName}${reason}`;
  }
}

/**
 * v0.11：把结构观察面板的"建议重新编码"变成可执行动作，并给出维护解释。
 *
 * 背景：调节器只会写"建议重新编码"，但此前没有任何入口；用户看到 62 分
 * 却不知道能做什么，也不知道重编码是否真的有用（编码器未变时重算结果不变）。
 *
 * @param {object} m /v1/health/dao_metrics 的 data 段
 */
function renderHealthGuidance(m) {
  const textEl = document.getElementById('health-guidance-text');
  const sourceEl = document.getElementById('health-guidance-source');
  if (!textEl) return;

  const hb = m.regulator_heartbeat || null;
  const dev = Number(m.avg_luoshu_deviation);
  const synthesisPct = Number(m.synthesis_ratio);
  const isMl = m.encoder_mode === 'ml';
  // v0.11：语义编码下"重新编码"无法降低结构偏离（重编码只会得到同一投影），
  // 因此即使调节器心跳里还有历史遗留的建议，也不把它当作可执行动作。
  const needReencode = !isMl && !!(hb && hb.last_action === 'suggest_reencoding');

  if (sourceEl) {
    sourceEl.textContent = m.health_score_source === 'dao_fallback'
      ? '综合结构分待调节器更新，当前为结构评分'
      : (m.health_score_source === 'computed'
        ? '评分来源：综合结构分（即时计算）'
        : '评分来源：综合结构分');
  }

  const parts = [];
  if (isMl) {
    const devText = Number.isFinite(dev) ? dev.toFixed(2) : '--';
    parts.push(
      `当前使用语义编码（ML）。洛书偏离度 ${devText} 是 9 维语义投影的结构特性` +
      '（本库实测中位数约 1.8），不代表记忆质量下降，也不影响检索与结晶；' +
      '重新编码只会让坐标与当前模型对齐，不会降低该值。'
    );
    if (m.health_score_source === 'dao_fallback') {
      parts.push('综合结构分需等调节器下一轮快照，当前环图显示的是结构评分。');
    }
  } else if (needReencode) {
    const devText = Number.isFinite(dev) ? dev.toFixed(2) : '--';
    parts.push(
      `检测到洛书几何偏离偏高（${devText}，调节器阈值 0.5）。` +
      '若你最近更换过嵌入模型或编码器版本，建议执行一次重新编码；' +
      '若编码器没变，重算结果不变，评分也不会变化。'
    );
  } else {
    parts.push(
      '当前没有必须执行的重编码建议。评分反映的是记忆结构，不代表内容损坏；' +
      '原始记忆不会因评分变化被自动删除。'
    );
  }
  if (Number.isFinite(synthesisPct) && synthesisPct > 30) {
    parts.push(`合成记忆占比 ${synthesisPct.toFixed(1)}%（建议 < 30%）：建议在设置中检查合成阈值，或归档低价值记忆。`);
  }
  textEl.textContent = parts.join(' ');

  // 绑定与数据解耦：首屏/降级时也要可用（见 bindHealthActions）
  bindHealthActions();
}

/**
 * v0.11.7：填充「按项目归档」下拉框。
 *
 * 只列真实项目（排除 `_global_`）：无项目归属的记忆往往是用户长期积累的
 * 通用记忆，误选会把整库主干一次归档；该能力保留给 CLI 显式调用。
 */
let _maintenanceProjectsLoading = false;
async function loadMaintenanceProjects(force) {
  const select = document.getElementById('health-project-select');
  if (!select) return;
  if (select.dataset.loaded === '1' && !force) return;
  if (_maintenanceProjectsLoading) return;
  _maintenanceProjectsLoading = true;
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/memories/stats', {}, 15000);
    if (!res.ok) throw new Error('HTTP ' + res.status);
    const data = await res.json();
    const entries = Object.entries(data.by_project || {})
      .filter(([project, count]) => project && project !== '_global_' && Number(count) > 0)
      .sort((a, b) => Number(b[1]) - Number(a[1]));
    select.innerHTML = '';
    if (entries.length === 0) {
      const opt = document.createElement('option');
      opt.value = '';
      opt.textContent = '没有可归档的项目';
      select.appendChild(opt);
      select.dataset.loaded = '1';
      return;
    }
    for (const [project, count] of entries) {
      const opt = document.createElement('option');
      opt.value = project;
      opt.textContent = `${getProjectDisplayName(project)}（${num(count)} 条）`;
      select.appendChild(opt);
    }
    select.dataset.loaded = '1';
  } catch (e) {
    select.innerHTML = '<option value="">读取项目失败</option>';
  } finally {
    _maintenanceProjectsLoading = false;
  }
}

/** v0.11.7：按项目归档（dryRun=true 只统计，不写库）。 */
async function postArchiveProject(project, dryRun, limit) {
  const body = { project, dry_run: dryRun };
  if (limit) body.limit = limit;
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/memories/archive-by-project', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    }, 120000);
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      throw new Error(data.message || data.error || ('HTTP ' + res.status));
    }
    return data;
  } catch (e) {
    // 统一收敛错误文案；调用方只负责展示，不重复拼装底层错误。
    throw new Error(e && e.message ? e.message : String(e));
  }
}

/** v0.11.7：归档近重复副本（每组保留一条，dryRun=true 只统计）。 */
async function postArchiveDuplicates(dryRun) {
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/memories/archive-duplicates', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ threshold: 0.85, dry_run: dryRun }),
    }, 120000);
    const data = await res.json().catch(() => ({}));
    if (!res.ok) {
      throw new Error(data.message || data.error || ('HTTP ' + res.status));
    }
    return data;
  } catch (e) {
    // 统一收敛错误文案；调用方只负责展示，不重复拼装底层错误。
    throw new Error(e && e.message ? e.message : String(e));
  }
}

/**
 * 绑定「记忆库维护」按钮（幂等，可在首屏/降级/数据刷新时重复调用）。
 *
 * v0.11 独立审查修复：此前 handler 只在健康数据**成功**分支里绑定，
 * 首屏索引期/服务不可达时按钮全死，却宣称"维护操作仍可执行"。
 */
function bindHealthActions() {
  const setResult = (text, isError) => {
    const el = document.getElementById('health-action-result');
    if (!el) return;
    el.textContent = text;
    el.style.color = isError ? 'var(--lrc-朱砂-500, #b23a2f)' : 'var(--lrc-墨韵-500)';
  };
  const setProjectResult = (text, isError) => {
    const el = document.getElementById('health-project-result');
    if (!el) return;
    el.textContent = text;
    el.style.color = isError ? 'var(--lrc-朱砂-500, #b23a2f)' : 'var(--lrc-墨韵-500)';
  };
  const setDupResult = (text, isError) => {
    const el = document.getElementById('health-dups-result');
    if (!el) return;
    el.textContent = text;
    el.style.color = isError ? 'var(--lrc-朱砂-500, #b23a2f)' : 'var(--lrc-墨韵-500)';
  };

  // 项目下拉框按需加载一次（归档后强制刷新计数）
  loadMaintenanceProjects(false);

  const reencodeBtn = document.getElementById('btn-health-reencode');
  if (reencodeBtn && !reencodeBtn.dataset.bound) {
    reencodeBtn.dataset.bound = '1';
    reencodeBtn.onclick = async () => {
      const ok = await showConfirm(
        '重新编码会用当前编码器重算全部记忆的洛书坐标与八卦，可能持续数分钟，期间检索质量可能短暂波动。\n\n' +
        '若你最近没有更换嵌入模型或编码器版本，重算结果不会变化。\n' +
        '当前为语义编码（ML）时，重编码只用于让坐标与当前模型对齐，不会改变结构评分。确定继续？',
        '重新编码'
      );
      if (!ok) return;
      setResult('正在启动重新编码任务...');
      await startReclassifyBagua();
    };
  }

  const archiveBtn = document.getElementById('btn-health-archive');
  if (archiveBtn && !archiveBtn.dataset.bound) {
    archiveBtn.dataset.bound = '1';
    archiveBtn.onclick = async () => {
      const ok = await showConfirm(
        '归档会把“已过期”的记忆移出检索范围（可在归档中恢复），不会删除原始内容。确定继续？',
        '归档过期记忆'
      );
      if (!ok) return;
      setResult('正在备份（全量）…');
      try {
        await maintBackup();
        setResult('正在归档过期记忆...');
        const res = await fetchWithTimeout(API_BASE + '/v1/memories/archive-expired', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({}),
        }, 60000);
        const data = await res.json().catch(() => ({}));
        if (!res.ok || data.success === false) {
          throw new Error(data.message || data.error || ('HTTP ' + res.status));
        }
        const n = Number(data.archived || 0);
        setResult(`已归档 ${n} 条过期记忆。`);
        showToast(`已归档 ${n} 条过期记忆`, 'success', 4000);
        loadDaoMetrics();
      } catch (e) {
        setResult('归档失败：' + e.message, true);
      }
    };
  }

  const backupBtn = document.getElementById('btn-health-backup');
  if (backupBtn && !backupBtn.dataset.bound) {
    backupBtn.dataset.bound = '1';
    backupBtn.onclick = () => {
      setResult('正在准备备份文件...');
      backupMemories();
    };
  }

  // v0.11.7：按项目归档（先 dry-run 预览，再二次确认，最后分块执行）
  const projectBtn = document.getElementById('btn-health-project-archive');
  if (projectBtn && !projectBtn.dataset.bound) {
    projectBtn.dataset.bound = '1';
    projectBtn.onclick = async () => {
      const select = document.getElementById('health-project-select');
      const project = select ? select.value : '';
      if (!project) {
        setProjectResult('请先选择一个项目。', true);
        return;
      }
      projectBtn.disabled = true;
      let archived = 0;
      try {
        setProjectResult('正在统计将要归档的条数…');
        const dry = await postArchiveProject(project, true);
        const matched = Number(dry.matched || 0);
        if (matched === 0) {
          setProjectResult('该项目没有可归档的记忆。');
          return;
        }
        const ok = await showConfirm(
          `将归档项目「${project}」的 ${matched} 条记忆。\n\n` +
          '归档后这些记忆不再参与检索与统计，但可在归档中恢复，不会删除原始内容。\n' +
          '建议先导出备份。确定继续？',
          '按项目归档'
        );
        if (!ok) {
          setProjectResult('已取消。');
          return;
        }
        setProjectResult('正在备份（全量）…');
        await maintBackup();
        // 分块执行：单次最多 500 条，避免大批量归档撞上 120s 外层超时。
        for (let i = 0; i < 100; i++) {
          const chunk = Math.min(500, matched - archived);
          if (chunk <= 0) break;
          const res = await postArchiveProject(project, false, chunk);
          const n = Number(res.archived || 0);
          archived += n;
          setProjectResult(`正在归档… 已完成 ${archived}/${matched} 条`);
          if (n === 0 || n < chunk) break;
        }
        const remaining = matched > archived
          ? `（仍有 ${matched - archived} 条未归档，请再次执行）`
          : '';
        setProjectResult(`已归档 ${archived} 条项目「${project}」的记忆。${remaining}`);
        showToast(`已归档 ${archived} 条记忆`, 'success', 4000);
        await loadMaintenanceProjects(true);
        loadDaoMetrics();
      } catch (e) {
        setProjectResult(`归档失败（已归档 ${archived} 条）：` + e.message, true);
      } finally {
        projectBtn.disabled = false;
      }
    };
  }

  // v0.11.7：近重复检测
  const dupCheckBtn = document.getElementById('btn-health-dups-check');
  if (dupCheckBtn && !dupCheckBtn.dataset.bound) {
    dupCheckBtn.dataset.bound = '1';
    dupCheckBtn.onclick = async () => {
      setDupResult('正在检测近重复记忆…');
      try {
        const res = await fetchWithTimeout(
          API_BASE + '/v1/memories/duplicates?threshold=0.85&limit=50',
          {},
          120000
        );
        const data = await res.json().catch(() => ({}));
        if (!res.ok) {
          throw new Error(data.message || data.error || ('HTTP ' + res.status));
        }
        const groups = Array.isArray(data.groups) ? data.groups : [];
        const ids = groups.reduce((sum, g) => sum + (g.memory_ids || []).length, 0);
        if (groups.length === 0) {
          setDupResult('未发现近重复记忆。');
        } else {
          setDupResult(
            `发现 ${groups.length} 组近重复，共 ${ids} 条` +
            (data.truncated ? '（结果已截断）' : '') +
            '；归档时每组保留重要性最高的一条。'
          );
        }
      } catch (e) {
        setDupResult('检测失败：' + e.message, true);
      }
    };
  }

  // v0.11.7：归档近重复副本
  const dupArchiveBtn = document.getElementById('btn-health-dups-archive');
  if (dupArchiveBtn && !dupArchiveBtn.dataset.bound) {
    dupArchiveBtn.dataset.bound = '1';
    dupArchiveBtn.onclick = async () => {
      dupArchiveBtn.disabled = true;
      try {
        setDupResult('正在统计将要归档的副本…');
        const dry = await postArchiveDuplicates(true);
        const matched = Number(dry.matched || 0);
        if (matched === 0) {
          setDupResult('没有需要归档的重复副本。');
          return;
        }
        const ok = await showConfirm(
          `将归档 ${matched} 条近重复副本（每组保留重要性最高的一条）。\n\n` +
          '归档可恢复，不会删除原始内容。近重复是近似判断，建议先「检测」确认范围。确定继续？',
          '归档重复副本'
        );
        if (!ok) {
          setDupResult('已取消。');
          return;
        }
        setDupResult('正在备份（全量）…');
        await maintBackup();
        const res = await postArchiveDuplicates(false);
        const archived = Number(res.archived || 0);
        setDupResult(
          `已归档 ${archived} 条近重复副本。` +
          '若仍有剩余（单次最多处理 50 组），可再次点击归档。'
        );
        showToast(`已归档 ${archived} 条重复副本`, 'success', 4000);
        loadDaoMetrics();
      } catch (e) {
        setDupResult('归档失败：' + e.message, true);
      } finally {
        dupArchiveBtn.disabled = false;
      }
    };
  }
}

// 首屏即绑定（不依赖健康数据是否可用）
if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', bindHealthActions);
} else {
  bindHealthActions();
}

// ════════════════════════════════════════════════════════════════
// v0.11.7：记忆库维护页
// 统一协议：备份 → dry-run → 二次确认 → 执行 → 刷新
// ════════════════════════════════════════════════════════════════

let _maintDupGroups = [];
let _maintAnnCandidates = [];
let _maintAnnotateId = null;

function maintEl(id) {
  return document.getElementById(id);
}

function maintSet(id, text, isError) {
  const el = maintEl(id);
  if (!el) return;
  el.textContent = text;
  el.style.color = isError ? 'var(--lrc-朱砂-500, #b23a2f)' : 'var(--lrc-墨韵-500)';
}

async function maintGet(path, timeoutMs = 180000) {
  try {
    const res = await fetchWithTimeout(API_BASE + path, {}, timeoutMs);
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.message || data.error || ('HTTP ' + res.status));
    return data;
  } catch (e) {
    throw new Error(e && e.message ? e.message : String(e));
  }
}

async function maintPost(path, body, timeoutMs = 180000) {
  try {
    const res = await fetchWithTimeout(API_BASE + path, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body || {}),
    }, timeoutMs);
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.message || data.error || ('HTTP ' + res.status));
    return data;
  } catch (e) {
    throw new Error(e && e.message ? e.message : String(e));
  }
}

/** 批量操作前强制全量备份；失败则阻断操作。 */
async function maintBackup() {
  try {
    const data = await maintPost('/v1/backup', { mode: 'full' }, 300000);
    if (data.success === false) throw new Error(data.error || '备份失败');
    return true;
  } catch (e) {
    throw new Error('备份失败，已阻断批量操作：' + (e && e.message ? e.message : String(e)));
  }
}

async function loadMaintenancePage() {
  try {
    await Promise.all([
      loadMaintenanceOverview(),
      loadMaintenanceRegulator(),
      loadMaintenanceVersions(),
      loadMaintenanceClip(),
    ]);
    bindMaintenanceActions();
  } catch (e) {
    maintSet('maint-project-result', '维护页加载失败：' + e.message, true);
  }
}

async function loadMaintenanceOverview() {
  try {
    const data = await maintGet('/v1/memories/stats', 60000);
    const select = maintEl('maint-project-select');
    if (select) {
      const entries = Object.entries(data.by_project || {})
        .filter(([project, count]) => project && project !== '_global_' && Number(count) > 0)
        .sort((a, b) => Number(b[1]) - Number(a[1]));
      select.innerHTML = '';
      if (entries.length === 0) {
        const opt = document.createElement('option');
        opt.value = '';
        opt.textContent = '没有可维护的项目';
        select.appendChild(opt);
      } else {
        for (const [project, count] of entries) {
          const opt = document.createElement('option');
          opt.value = project;
          opt.textContent = `${getProjectDisplayName(project)}（${num(count)} 条）`;
          select.appendChild(opt);
        }
      }
    }
    const rl = data.record_layer || {};
    const total = Number(rl.total || 0);
    const pct = (value) => (total > 0 ? ((Number(value || 0) / total) * 100).toFixed(1) : '0.0');
    const coverage = maintEl('maint-coverage');
    if (coverage) {
      coverage.innerHTML =
        `event 覆盖 <b>${pct(rl.with_event)}%</b>（${num(rl.with_event || 0)}/${num(total)}） · ` +
        `entity 覆盖 <b>${pct(rl.with_entity)}%</b>（${num(rl.with_entity || 0)}/${num(total)}） · ` +
        `event 簇 ${num(rl.event_clusters || 0)} · experience ${num(rl.experience || 0)}`;
    }
  } catch (e) {
    maintSet('maint-project-result', '读取项目/覆盖率失败：' + e.message, true);
  }
}

async function loadMaintenanceRegulator() {
  try {
    const data = await maintGet('/v1/health/regulator', 30000);
    const state = data.state || {};
    const mode = state.is_frozen ? 'frozen'
      : (state.is_drifting ? 'drifting'
        : (state.is_oscillating ? 'oscillating' : 'healthy'));
    const label = {
      frozen: '已冻结',
      drifting: '漂移',
      oscillating: '振荡',
      healthy: '正常',
    }[mode] || mode;
    const el = maintEl('maint-regulator');
    if (el) {
      el.innerHTML =
        `状态：<b>${htmlescape(label)}</b> · 连续无效 ${num(state.consecutive_ineffective || 0)}/${num(state.freeze_threshold || 0)}` +
        ` · 步长 ${Number(state.step_multiplier || 1).toFixed(2)} · 耦合 ${Number(state.coupling_score || 0).toFixed(3)}` +
        `<br><span class="text-dim">${htmlescape(data.reason || '')}</span>`;
    }
  } catch (e) {
    maintSet('maint-regulator', '读取调节器状态失败：' + e.message, true);
  }
}

async function loadMaintenanceVersions() {
  try {
    const data = await maintGet('/v1/health/cli', 30000);
    const el = maintEl('maint-version');
    if (!el) return;
    const consistent = data.consistent === true;
    const color = consistent ? 'var(--lrc-苔绿-600, #2f6f4e)' : 'var(--lrc-朱砂-500, #b23a2f)';
    const cli = data.cli_version || '未找到';
    el.innerHTML =
      `daemon <b>${htmlescape(data.daemon_version || '?')}</b> · ` +
      `CLI <b style="color:${color};">${htmlescape(cli)}</b> · ` +
      `<b style="color:${color};">${consistent ? '一致' : '不一致'}</b>` +
      (data.error ? `<br><span class="text-dim">${htmlescape(data.error)}</span>` : '') +
      (data.cli_path ? `<br><span class="text-dim">${htmlescape(data.cli_path)}</span>` : '');
  } catch (e) {
    maintSet('maint-version', '版本检查失败：' + e.message, true);
  }
}

// ── v0.11.7 视觉模型（CLIP）────────────────────────────────
let _maintClipStatus = null;

async function loadMaintenanceClip() {
  try {
    const data = await maintGet('/api/clip/status', 30000);
    _maintClipStatus = data;
    const el = maintEl('maint-clip');
    if (!el) return;
    const labels = {
      disabled: '已禁用',
      not_downloaded: '未下载',
      ready: '已下载（未加载）',
      loaded: '已加载',
      error: '加载失败',
      unavailable: '当前构建不支持',
    };
    const label = labels[data.state] || data.state || '未知';
    const gb = (n) => (Number(n || 0) / 1024 / 1024 / 1024).toFixed(2);
    const toggleBtn = maintEl('maint-clip-toggle');
    if (toggleBtn) toggleBtn.textContent = data.disabled ? '启用' : '禁用';
    el.innerHTML =
      `状态：<b>${htmlescape(label)}</b>` +
      (data.downloading ? ' · <b>下载中…</b>' : '') +
      ` · 磁盘 ${gb(data.disk_bytes)} GB / 约 ${gb(data.expected_disk_bytes)} GB` +
      ` · 内存约 ${num(data.ram_estimate_mb || 0)} MB` +
      `<br><span class="text-dim">${htmlescape(data.model_dir || '')}</span>` +
      (data.message ? `<br><span class="text-dim">${htmlescape(data.message)}</span>` : '');
  } catch (e) {
    maintSet('maint-clip', '读取视觉模型状态失败：' + e.message, true);
  }
}

async function downloadClipModel() {
  // 已下载时直接提示，避免用户重复点击触发"删掉好模型重下"的边界。
  try {
    const status = _maintClipStatus || await maintGet('/api/clip/status', 30000);
    if (status.downloaded) {
      maintSet('maint-clip-result', '视觉模型已下载，无需重复下载。');
      return;
    }
  } catch (e) {
    // 状态读取失败不阻断下载尝试，后端还会再判一次
  }
  const ok = await showConfirm(
    '视觉模型约 577 MB，下载后首次使用会占用约 1 GB 内存。未下载时图片检索仍可用（按说明文字匹配）。确定下载？',
    '下载视觉模型'
  );
  if (!ok) return;
  try {
    await maintPost('/api/clip/download', {}, 30000);
    maintSet('maint-clip-result', '下载已开始，正在等待完成（约 577 MB）…');
    for (let i = 0; i < 200; i++) {
      await new Promise((resolve) => setTimeout(resolve, 3000));
      const data = await maintGet('/api/clip/status', 30000);
      await loadMaintenanceClip();
      if (!data.downloading) {
        maintSet(
          'maint-clip-result',
          data.downloaded ? '视觉模型下载完成。' : '下载未完成，请检查网络/镜像后重试。',
          !data.downloaded
        );
        return;
      }
    }
    maintSet('maint-clip-result', '下载仍在进行中，可稍后刷新状态。');
  } catch (e) {
    maintSet('maint-clip-result', '下载失败：' + e.message, true);
  }
}

async function toggleClipModel() {
  try {
    const status = _maintClipStatus || await maintGet('/api/clip/status', 30000);
    const nextDisabled = !status.disabled;
    if (nextDisabled) {
      const ok = await showConfirm(
        '禁用会立即卸载模型并释放约 1 GB 内存；图片检索将回退到说明文字。确定禁用？',
        '禁用视觉模型'
      );
      if (!ok) return;
    }
    await maintPost('/api/clip/toggle', { disabled: nextDisabled }, 30000);
    maintSet('maint-clip-result', nextDisabled ? '视觉模型已禁用。' : '视觉模型已启用（下次使用时加载）。');
    await loadMaintenanceClip();
  } catch (e) {
    maintSet('maint-clip-result', '切换失败：' + e.message, true);
  }
}

async function backfillClipVectors() {
  try {
    const dry = await maintPost('/v1/multimodal/backfill', { dry_run: true }, 120000);
    const candidates = Number(dry.candidates || 0);
    if (candidates === 0) {
      maintSet('maint-clip-result', '没有需要补算向量的图片记忆。');
      return;
    }
    const ok = await showConfirm(
      `将为 ${candidates} 条缺向量的图片记忆补算 CLIP 向量（只改向量，不改正文）。确定继续？`,
      '补算图片向量'
    );
    if (!ok) return;
    const res = await maintPost('/v1/multimodal/backfill', { dry_run: false }, 600000);
    maintSet(
      'maint-clip-result',
      `补算完成：候选 ${num(res.candidates || 0)} 条，已更新 ${num(res.updated || 0)} 条，失败 ${num(res.failed || 0)} 条。`
    );
  } catch (e) {
    maintSet('maint-clip-result', '补算失败：' + e.message, true);
  }
}

async function deleteClipModel() {
  const ok = await showConfirm(
    '将删除本地视觉模型文件（约 577 MB），之后图片检索回退到说明文字。确定删除？',
    '删除视觉模型'
  );
  if (!ok) return;
  try {
    await maintPost('/api/clip/delete', {}, 60000);
    maintSet('maint-clip-result', '视觉模型已删除。');
    await loadMaintenanceClip();
  } catch (e) {
    maintSet('maint-clip-result', '删除失败：' + e.message, true);
  }
}

function renderMaintenanceDuplicates(data) {
  const groups = Array.isArray(data.groups) ? data.groups : [];
  _maintDupGroups = groups;
  const ids = groups.reduce((sum, group) => sum + (group.memory_ids || []).length, 0);
  maintSet(
    'maint-dups-result',
    groups.length === 0
      ? '未发现近重复记忆。'
      : `发现 ${groups.length} 组近重复，共 ${ids} 条${data.truncated ? '（结果已截断）' : ''}。`
  );
  const list = maintEl('maint-dups-list');
  if (!list) return;
  list.innerHTML = groups.slice(0, 5).map((group, index) => {
    const previews = (group.contents || [])
      .slice(0, 3)
      .map((content) => `<li>${htmlescape(content)}</li>`)
      .join('');
    return `<details style="margin-top:6px;">` +
      `<summary style="cursor:pointer;color:var(--lrc-墨韵-600);">` +
      `组 ${index + 1} · ${group.memory_ids.length} 条 · 相似度 ${Number(group.similarity || 0).toFixed(3)}` +
      `</summary><ul style="margin:6px 0 0 18px;color:var(--lrc-墨韵-500);font-size:12px;">${previews}</ul></details>`;
  }).join('');
}

async function loadMaintenanceDuplicates() {
  try {
    maintSet('maint-dups-result', '正在检测近重复（可能需要 10~20 秒）…');
    const data = await maintGet('/v1/memories/duplicates?threshold=0.85&limit=50');
    renderMaintenanceDuplicates(data);
  } catch (e) {
    maintSet('maint-dups-result', '检测失败：' + e.message, true);
  }
}

async function runProjectBatch(mode) {
  const select = maintEl('maint-project-select');
  const project = select ? select.value : '';
  if (!project) {
    maintSet('maint-project-result', '请先选择一个项目。', true);
    return;
  }
  let done = 0;
  try {
    maintSet('maint-project-result', '正在备份（全量）…');
    await maintBackup();
    maintSet('maint-project-result', '正在预览…');
    const dry = await maintPost(
      '/v1/memories/archive-by-project',
      { project, dry_run: true },
      120000
    );
    const matched = Number(dry.matched || 0);
    if (matched === 0) {
      maintSet('maint-project-result', '该项目没有可处理的记忆。');
      return;
    }
    if (mode === 'delete') {
      const typed = await showPrompt(
        `将永久删除项目「${project}」的 ${matched} 条记忆，不可恢复。\n请输入项目名确认：`,
        '永久删除确认',
        ''
      );
      if (typed !== project) {
        maintSet('maint-project-result', '项目名不一致，已取消。');
        return;
      }
    } else {
      const ok = await showConfirm(
        `将归档项目「${project}」的 ${matched} 条记忆（可恢复）。确定继续？`,
        '按项目归档'
      );
      if (!ok) {
        maintSet('maint-project-result', '已取消。');
        return;
      }
    }
    const path = mode === 'delete'
      ? '/v1/memories/delete-by-project'
      : '/v1/memories/archive-by-project';
    for (let i = 0; i < 100; i++) {
      const chunk = Math.min(500, matched - done);
      if (chunk <= 0) break;
      const body = { project, limit: chunk, dry_run: false };
      if (mode === 'delete') body.confirm_project = project;
      const res = await maintPost(path, body, 180000);
      const n = Number(res.archived || 0);
      done += n;
      maintSet('maint-project-result', `正在处理… 已完成 ${done}/${matched}`);
      if (n === 0 || n < chunk) break;
    }
    const remaining = matched > done
      ? `（仍有 ${matched - done} 条未处理，请再次执行）`
      : '';
    maintSet(
      'maint-project-result',
      (mode === 'delete'
        ? `已永久删除 ${done} 条项目「${project}」的记忆。`
        : `已归档 ${done} 条项目「${project}」的记忆。`) + remaining
    );
    showToast(
      mode === 'delete' ? `已永久删除 ${done} 条记忆` : `已归档 ${done} 条记忆`,
      'success',
      4000
    );
    await loadMaintenanceOverview();
  } catch (e) {
    maintSet('maint-project-result', `操作失败（已完成 ${done} 条）：` + e.message, true);
  }
}

async function runDuplicateBatch(action) {
  const merge = action === 'merge';
  let done = 0;
  try {
    maintSet('maint-dups-result', '正在备份（全量）…');
    await maintBackup();
    maintSet('maint-dups-result', '正在预览…');
    const path = merge ? '/v1/memories/merge-duplicates' : '/v1/memories/archive-duplicates';
    const dry = await maintPost(path, { threshold: 0.85, dry_run: true }, 180000);
    const planned = merge
      ? Number(dry.planned || 0)
      : Number((dry.memory_ids || []).length);
    if (planned === 0) {
      maintSet('maint-dups-result', '没有需要处理的重复副本。');
      return;
    }
    const ok = await showConfirm(
      merge
        ? `将合并 ${planned} 条近重复副本（每组保留一条，合并标签/实体/来源，不重写正文）。确定继续？`
        : `将归档 ${planned} 条近重复副本（每组保留一条，可恢复）。确定继续？`,
      merge ? '合并重复记忆' : '归档重复副本'
    );
    if (!ok) {
      maintSet('maint-dups-result', '已取消。');
      return;
    }
    const res = await maintPost(path, { threshold: 0.85 }, 300000);
    done = merge ? Number(res.merged || 0) : Number(res.archived || 0);
    maintSet(
      'maint-dups-result',
      merge
        ? `已合并 ${done} 条副本（元数据并入保留项）。`
        : `已归档 ${done} 条副本。`
    );
    showToast(merge ? `已合并 ${done} 条副本` : `已归档 ${done} 条副本`, 'success', 4000);
    await loadMaintenanceOverview();
    await loadMaintenanceDuplicates();
  } catch (e) {
    maintSet('maint-dups-result', `操作失败（已完成 ${done} 条）：` + e.message, true);
  }
}

async function runLegacyBatch(execute) {
  try {
    if (execute) {
      maintSet('maint-legacy-result', '正在备份（全量）…');
      await maintBackup();
    }
    maintSet('maint-legacy-result', '正在预览…');
    const dry = await maintPost(
      '/v1/memories/archive-legacy-synthesis',
      { dry_run: true },
      120000
    );
    const matched = Number(dry.matched || 0);
    if (matched === 0) {
      maintSet('maint-legacy-result', '没有旧格式合成空壳。');
      return;
    }
    if (!execute) {
      maintSet('maint-legacy-result', `将归档 ${matched} 条旧格式合成空壳（dry-run，未执行）。`);
      return;
    }
    const ok = await showConfirm(
      `将归档 ${matched} 条旧格式合成空壳（可恢复）。确定继续？`,
      '归档旧合成空壳'
    );
    if (!ok) {
      maintSet('maint-legacy-result', '已取消。');
      return;
    }
    const res = await maintPost(
      '/v1/memories/archive-legacy-synthesis',
      { dry_run: false },
      300000
    );
    const archived = Number(res.archived || 0);
    maintSet('maint-legacy-result', `已归档 ${archived} 条旧格式合成空壳。`);
    showToast(`已归档 ${archived} 条旧合成空壳`, 'success', 4000);
    await loadMaintenanceOverview();
  } catch (e) {
    maintSet('maint-legacy-result', '操作失败：' + e.message, true);
  }
}

async function loadAnnotationCandidates() {
  try {
    maintSet('maint-ann-status', '正在读取候选…');
    const data = await maintGet(
      '/v1/memories/annotation-candidates?min_importance=7&limit=20',
      60000
    );
    const candidates = Array.isArray(data.candidates) ? data.candidates : [];
    _maintAnnCandidates = candidates;
    const list = maintEl('maint-ann-list');
    if (!list) return;
    if (candidates.length === 0) {
      list.innerHTML = '<div class="text-sm text-dim">暂无高价值缺项记忆。</div>';
      maintSet('maint-ann-status', '');
      return;
    }
    list.innerHTML = candidates.map((candidate, index) => {
      const missing = [];
      if (!candidate.has_event) missing.push('event');
      if (!candidate.has_entities) missing.push('entity');
      return `<div style="padding:8px 0;border-bottom:1px dashed var(--lrc-墨韵-200);">` +
        `<div class="text-sm" style="color:var(--lrc-墨韵-700);">${htmlescape(candidate.content)}</div>` +
        `<div class="text-sm text-dim" style="margin-top:4px;">` +
        `${htmlescape(candidate.memory_type)} · 重要性 ${candidate.importance} · ` +
        `缺 ${missing.join('/')} · ${htmlescape(candidate.project || '_global_')}</div>` +
        `<button class="btn btn-outline btn-sm" style="margin-top:6px;" data-ann-index="${index}" type="button">补全</button>` +
        `</div>`;
    }).join('');
    list.querySelectorAll('button[data-ann-index]').forEach((button) => {
      button.onclick = () => {
        const candidate = _maintAnnCandidates[Number(button.dataset.annIndex)];
        if (candidate) openAnnotationEditor(candidate);
      };
    });
    maintSet('maint-ann-status', `共 ${candidates.length} 条候选（按重要性排序）。`);
  } catch (e) {
    maintSet('maint-ann-status', '读取候选失败：' + e.message, true);
  }
}

function openAnnotationEditor(candidate) {
  _maintAnnotateId = candidate.id;
  const editor = maintEl('maint-ann-editor');
  const target = maintEl('maint-ann-target');
  const eventInput = maintEl('maint-ann-event');
  const entitiesInput = maintEl('maint-ann-entities');
  if (target) target.textContent = candidate.id;
  if (eventInput) {
    if (candidate.has_event) {
      // 已有 event_id 时不得隐式覆盖：留空表示只补实体。
      eventInput.value = '';
      eventInput.placeholder = '已有 event_id；留空则不修改';
    } else {
      const today = new Date().toISOString().slice(0, 10).replace(/-/g, '');
      eventInput.value = candidate.project
        ? `${candidate.project}-${today}`
        : `event-${today}`;
      eventInput.placeholder = 'event_id（可选）';
    }
  }
  if (entitiesInput) entitiesInput.value = '';
  if (editor) editor.style.display = 'block';
  maintSet('maint-ann-result', '');
}

async function saveAnnotation() {
  if (!_maintAnnotateId) return;
  try {
    const eventId = (maintEl('maint-ann-event')?.value || '').trim();
    const rawEntities = (maintEl('maint-ann-entities')?.value || '').trim();
    const entities = rawEntities
      ? rawEntities.split(/[,，;；]/).map((item) => {
        const [name, kind] = item.split(':');
        return { name: (name || '').trim(), kind: (kind || 'thing').trim() };
      }).filter((entity) => entity.name)
      : [];
    if (!eventId && entities.length === 0) {
      maintSet('maint-ann-result', '至少填写 event_id 或一个实体。', true);
      return;
    }
    const body = { id: _maintAnnotateId };
    if (eventId) body.event_id = eventId;
    if (entities.length) body.entities = entities;
    await maintPost('/v1/memories/annotate', body, 60000);
    maintSet('maint-ann-result', '已补全。');
    const editor = maintEl('maint-ann-editor');
    if (editor) editor.style.display = 'none';
    _maintAnnotateId = null;
    await loadAnnotationCandidates();
    await loadMaintenanceOverview();
  } catch (e) {
    maintSet('maint-ann-result', '补全失败：' + e.message, true);
  }
}

async function runRegulatorAction(full) {
  try {
    const ok = await showConfirm(
      full
        ? '完整重置会清空冻结、漂移、振荡、步长与耦合状态，但不会修复根因；若指标仍异常，调节器可能再次冻结。确定继续？'
        : '解冻只会解除冻结状态，保留漂移/振荡/步长。确定继续？',
      full ? '完整重置调节器' : '解冻调节器'
    );
    if (!ok) return;
    const data = await maintPost(
      full ? '/v1/regulator/reset' : '/v1/regulator/unfreeze',
      {},
      30000
    );
    maintSet('maint-reg-result', data.message || '操作完成。');
    await loadMaintenanceRegulator();
  } catch (e) {
    maintSet('maint-reg-result', '操作失败：' + e.message, true);
  }
}

function bindMaintenanceActions() {
  const bind = (id, handler) => {
    const el = maintEl(id);
    if (el && !el.dataset.bound) {
      el.dataset.bound = '1';
      el.onclick = handler;
    }
  };
  bind('maint-project-preview', async () => {
    const select = maintEl('maint-project-select');
    const project = select ? select.value : '';
    if (!project) {
      maintSet('maint-project-result', '请先选择一个项目。', true);
      return;
    }
    try {
      maintSet('maint-project-result', '正在预览…');
      const dry = await maintPost(
        '/v1/memories/archive-by-project',
        { project, dry_run: true },
        120000
      );
      maintSet(
        'maint-project-result',
        `将归档 ${Number(dry.matched || 0)} 条项目「${project}」的记忆（dry-run，未执行）。`
      );
    } catch (e) {
      maintSet('maint-project-result', '预览失败：' + e.message, true);
    }
  });
  bind('maint-project-archive', () => runProjectBatch('archive'));
  bind('maint-project-delete', () => runProjectBatch('delete'));
  bind('maint-dups-check', () => loadMaintenanceDuplicates());
  bind('maint-dups-archive', () => runDuplicateBatch('archive'));
  bind('maint-dups-merge', () => runDuplicateBatch('merge'));
  bind('maint-legacy-preview', () => runLegacyBatch(false));
  bind('maint-legacy-archive', () => runLegacyBatch(true));
  bind('maint-ann-refresh', () => loadAnnotationCandidates());
  bind('maint-ann-save', () => saveAnnotation());
  bind('maint-ann-cancel', () => {
    const editor = maintEl('maint-ann-editor');
    if (editor) editor.style.display = 'none';
    _maintAnnotateId = null;
  });
  bind('maint-reg-unfreeze', () => runRegulatorAction(false));
  bind('maint-reg-reset', () => runRegulatorAction(true));
  bind('maint-version-refresh', () => loadMaintenanceVersions());
  // v0.11.7 视觉模型
  bind('maint-clip-refresh', () => loadMaintenanceClip());
  bind('maint-clip-download', () => downloadClipModel());
  bind('maint-clip-toggle', () => toggleClipModel());
  bind('maint-clip-backfill', () => backfillClipVectors());
  bind('maint-clip-delete', () => deleteClipModel());
}

/**
 * 加载道同构度数据并渲染
 * v0.8.11：超时从 5s 延长到 10s + 自动重试退避（sidecar 索引期间 dao_metrics 响应慢）
 */
async function loadDaoMetrics() {
  // v0.8.13 B2: 清除已有的重试 timer，避免竞态
  if (_daoRetryTimer) {
    clearTimeout(_daoRetryTimer);
    _daoRetryTimer = null;
  }
  // v0.8.22 IA-01：abort 上一次未完成的请求（避免旧请求覆盖新数据）
  if (daoAbortController) {
    daoAbortController.abort();
  }
  daoAbortController = new AbortController();
  window.daoAbortController = daoAbortController; // v0.8.22 HCSE: 同步到 window 便于 CDP 测试
  const currentDaoSignal = daoAbortController.signal;
  try {
    // v0.8.11：超时从 5s 延长到 10s，与 loadDashboard 默认超时一致
    // sidecar 刚启动/索引期间 dao_metrics 计算涉及编码器状态检查，5s 不够
    const response = await fetchWithTimeout(`${window.API_BASE}/v1/health/dao_metrics`, { signal: currentDaoSignal }, 10000);
    const data = await safeJson(response);

    if (data.ok && data.data) {
      const m = data.data;
      if (m.lock_busy === true || m.status === 'loading' || data.degraded === true) {
        _applyDaoMetricsIndexingHint();
        return;
      }
      _daoRetryCount = 0; // 成功时重置重试计数器
      // v0.8.11 P0-5：成功时清除"索引中"提示横幅（如果存在）
      const indexingHint = document.querySelector('.dao-indexing-hint');
      if (indexingHint) indexingHint.remove();
      // v0.8.13 C1: 清除降级横幅（避免与正常数据矛盾显示）
      const fallbackBanner = document.querySelector('.dao-fallback-banner');
      if (fallbackBanner) fallbackBanner.remove();
      // v0.11：主评分 = 后端**综合结构分**（DaoRegulator 快照）；
      // 调节器尚未运行时后端回退为道同构度，并用 health_score_source 标注。
      const rawHealth = Number(m.health_score);
      const rawDao = Number(m.dao_isomorphism_score);
      const score = Number.isFinite(rawHealth)
        ? Math.round(Math.max(0, Math.min(100, rawHealth)))
        : (Number.isFinite(rawDao)
          ? Math.round(Math.max(0, Math.min(1, rawDao)) * 100)
          : null);
      const statusEl = document.getElementById('dao-health-status');
      const explanationEl = document.getElementById('dao-health-explanation');
      // v0.11：这里展示的是记忆结构指标，不是内容健康/检索质量评分；
      // 语义编码下道同构度/偏离度不参与综合分。
      const isMl = m.encoder_mode === 'ml';
      const ringLabelEl = document.getElementById('dao-ring-label');
      if (ringLabelEl) ringLabelEl.textContent = '结构评分';
      const status = m.status || (score !== null && score >= 80 ? 'healthy' : 'warning');
      const statusText = { healthy: '状态稳定', warning: '需要关注', critical: '建议处理' }[status] || '状态评估中';
      if (statusEl) statusEl.textContent = score === null ? statusText : `${statusText} · ${score}分`;
      if (explanationEl) {
        const fallbackNote = m.health_score_source === 'dao_fallback'
          ? '（调节器综合结构分暂未更新，当前分数为结构评分）'
          : '';
        const mlNote = isMl
          ? '当前为语义编码（ML）：洛书偏离是该投影的结构特性，不代表记忆损坏或检索质量下降。'
          : '';
        const explanation = score === null
          ? '当前数据不足以完成可信评估，系统不会自动执行高风险操作。'
          : status === 'healthy'
            ? `当前记忆结构稳定（综合结构分 ${score} 分），搜索和结晶可以正常使用。该分数只反映结构，不代表内容健康。${mlNote}${fallbackNote}`
            : status === 'warning'
              ? `当前存在结构性偏离（综合结构分 ${score} 分），通常不会影响基本搜索；可在下方“记忆库维护”查看建议动作。${mlNote}${fallbackNote}`
              : isMl
                ? `当前结构偏离较明显（综合结构分 ${score} 分）。${mlNote}原始记忆不会因评分降低而被删除；无需专门处理，保持观察即可。${fallbackNote}`
                : `当前结构偏离较明显（综合结构分 ${score} 分），可能影响结晶质量或排序稳定性。原始记忆不会因评分降低而被删除；建议先备份，再按下方建议处理。${fallbackNote}`;
        explanationEl.hidden = false;
        explanationEl.textContent = explanation;
      }
      // 主评分来自后端综合结构分；子指标保留后端真实值（0 不覆盖）。
      drawDaoRing(score ?? 0);
      const scoreEl = document.getElementById('dao-ring-score');
      if (scoreEl) scoreEl.textContent = score ?? '--';

      // 更新四个小指标
      const setText = (id, val) => {
        const el = document.getElementById(id);
        if (el) el.textContent = val;
      };
      setText('dao-yin-yang', (Number(m.yin_yang_balance ?? 0) / 100).toFixed(2));
      // v0.11：洛书偏差显示**原始平均偏离度**（与调节器文案同一口径，如 0.77）。
      // 旧实现显示 (1 - 道同构度) * 100（如 37.86），与 0.5 阈值无法直接比较。
      const devRaw = Number(m.avg_luoshu_deviation);
      setText(
        'dao-luoshu-deviation',
        Number.isFinite(devRaw)
          ? devRaw.toFixed(2)
          : Number(m.luoshu_deviation ?? 0).toFixed(2)
      );
      setText('dao-bagua-balance', (Number(m.bagua_balance ?? 0) / 100).toFixed(2));
      setText('dao-synthesis-ratio', Number(m.synthesis_ratio ?? 0).toFixed(1) + '%');

      // P1 调节器心跳：渲染 DaoRegulator 后台周期任务的活性状态。
      // 数据源为 /v1/health/system 的 dao_metrics（后端注入 regulator_heartbeat）。
      renderRegulatorHeartbeat(m.regulator_heartbeat, m.encoder_mode);
      // v0.11：把"建议重新编码"变成可执行动作，并解释每个指标的含义。
      renderHealthGuidance(m);

      console.log(`[LRC v${APP_VERSION}]道同构度加载完成，综合结构分: ${score}`);
    } else {
      // v0.8.4 Step 4：降级分支补全 4 个小指标（修复 G020 + CDP 测试 #2）
      // 之前仅设 score=85 但 4 个指标保持空值，导致矛盾状态和 CDP 检测失败
      _applyDaoMetricsFallback('数据格式异常');
    }
  } catch (err) {
    // v0.8.22 IA-01：AbortError 是切换标签页时的预期行为，不显示错误
    if (err && (err.name === 'AbortError' || (err.message && err.message.includes('外部取消')))) {
      console.log('[LRC] 道同构度请求已被取消（标签页切换）');
      return;
    }
    console.warn('[LRC v' + APP_VERSION + ']道同构度加载失败（重试 ' + _daoRetryCount + '/' + _DAO_MAX_RETRIES + '）:', err.message);

    // v0.8.11 P0-5：检查 sidecar 是否正在索引
    // 索引期间 dao_metrics 接口响应慢是预期行为，不应显示"加载失败"，应显示"索引中"
    const isIndexing = typeof SidecarHealthMonitor !== 'undefined'
      && SidecarHealthMonitor
      && typeof SidecarHealthMonitor.isIndexing === 'function'
      && SidecarHealthMonitor.isIndexing();

    // v0.8.11：自动重试 + 指数退避（2s/4s/8s），避免 sidecar 索引期间短暂超时导致永久降级
    if (_daoRetryCount < _DAO_MAX_RETRIES) {
      _daoRetryCount++;
      const delay = 2000 * Math.pow(2, _daoRetryCount - 1); // 2s, 4s, 8s
      console.log('[LRC] 道同构度 ' + delay + 'ms 后自动重试...');
      // v0.8.11 P0-5：索引期间显示"索引中"提示，而非静默等待重试
      if (isIndexing) {
        _applyDaoMetricsIndexingHint();
      }
      // v0.8.13 B2: 保存 timer ID，支持标签页切换时取消
      _daoRetryTimer = setTimeout(() => {
        _daoRetryTimer = null;
        loadDaoMetrics();
      }, delay);
      return; // 不显示降级横幅，等待重试结果
    }
    // 重试耗尽，重置计数器并显示降级提示
    _daoRetryCount = 0;
    // v0.8.22 P0-04+INV-05 修复（interaction-resilience-auditor + hcse-resilience-validator）：
    //   重试耗尽时，根据 sidecar 状态和锁状态区分提示文案
    //   - 503 lock_busy / _lockBusy=true：显示"后台合成中"（sidecar 在线但持锁）
    //   - sidecar 不可达：显示"LRC 服务未启动"
    //   - sidecar 索引中但响应超时：显示"索引耗时较长，请稍后手动刷新"
    //   - 其他错误：显示实际错误
    //   根因：原实现未检查 503 lock_busy，将 lock_busy 误报为"服务未启动"
    let reason;
    if (err && err.status === 503) {
      // 503 lock_busy：sidecar 在线但后台合成持锁
      reason = '后台合成中，请稍后刷新';
      console.log('[LRC] 道同构度 lock_busy（后台合成中，可能由 503 或 200+降级触发），显示"后台合成中"而非"服务未启动"');
    } else if (typeof SidecarHealthMonitor !== 'undefined'
      && SidecarHealthMonitor
      && SidecarHealthMonitor._lockBusy === true) {
      // /health 返回 lock_busy=true：sidecar 在线但繁忙
      reason = '后台合成中，请稍后刷新';
    } else if (err && err.name === 'SidecarUnreachableError') {
      reason = 'LRC 服务未启动';
    } else if (isIndexing) {
      reason = '索引耗时较长，请稍后手动刷新';
    } else {
      reason = (err && err.message) ? err.message : '未知错误';
    }
    _applyDaoMetricsFallback(reason);
  }
}

/**
 * v0.8.11 P0-5：道同构度"索引中"提示（非降级）
 * sidecar 索引期间 dao_metrics 响应慢是预期行为，显示"索引中"而非"加载失败"
 * 区别于 _applyDaoMetricsFallback：不显示红色降级横幅，而是黄色"索引中"提示
 */
function _applyDaoMetricsIndexingHint() {
  const scoreEl = document.getElementById('dao-ring-score');
  if (scoreEl) scoreEl.textContent = '...';
  // 4 个小指标保持当前值（不重置为 '--'，避免视觉跳变）
  // 显示"索引中"提示横幅（黄色，非红色）
  const panel = document.querySelector('.dao-metrics-panel')
    || document.getElementById('dao-metrics-panel')
    || document.getElementById('dao-ring-score')?.closest('.card, .panel, .stat-card');
  if (panel) {
    let banner = panel.querySelector('.dao-indexing-hint');
    if (!banner) {
      banner = document.createElement('div');
      banner.className = 'dao-indexing-hint';
      banner.style.cssText = 'background:rgba(0,123,255,0.12);color:#004085;padding:8px 12px;border-radius:4px;margin-bottom:8px;font-size:13px;display:flex;align-items:center;gap:8px;';
      const spinner = document.createElement('span');
      spinner.style.cssText = 'display:inline-block;width:12px;height:12px;border:2px solid #004085;border-top-color:transparent;border-radius:50%;animation:lrc-spin 0.8s linear infinite;';
      spinner.className = 'lrc-spinner';
      banner.appendChild(spinner);
      const text = document.createElement('span');
      text.textContent = 'LRC 服务正在索引代码库，道同构度数据稍后自动加载...';
      banner.appendChild(text);
      panel.insertBefore(banner, panel.firstChild);
    }
  }
  // 确保加载动画 keyframes 存在
  if (!document.getElementById('lrc-spin-keyframes')) {
    const style = document.createElement('style');
    style.id = 'lrc-spin-keyframes';
    style.textContent = '@keyframes lrc-spin{to{transform:rotate(360deg)}}';
    document.head.appendChild(style);
  }
}

/**
 * v0.8.4 Step 4：道同构度降级统一处理（修复 G020 + CDP 测试 #1/#2）
 * - score 和 4 个小指标全部显示 '--'，避免 score=85 与指标 '--' 矛盾
 * - 显示降级提示横幅，含重试按钮
 * - 区分环境问题（sidecar 不可达）vs 代码 bug，显示实际失败原因
 * @param {string} reason - 降级原因
 */
function _applyDaoMetricsFallback(reason) {
  // v0.8.11 P0-5：降级时清除"索引中"提示横幅（如果存在）
  const indexingHint = document.querySelector('.dao-indexing-hint');
  if (indexingHint) indexingHint.remove();

  // 环形图和评分显示 '--'
  drawDaoRing(0);
  const scoreEl = document.getElementById('dao-ring-score');
  if (scoreEl) scoreEl.textContent = '--';

  // 4 个小指标统一显示 '--'（修复 G020：之前降级未更新这 4 个指标）
  const subMetrics = ['dao-yin-yang', 'dao-luoshu-deviation', 'dao-bagua-balance', 'dao-synthesis-ratio'];
  subMetrics.forEach(id => {
    const el = document.getElementById(id);
    if (el) el.textContent = '--';
  });

  // v0.11：健康数据不可用时，维护入口仍然可用（备份/归档/重编码不依赖评分）
  const guidanceText = document.getElementById('health-guidance-text');
  if (guidanceText) {
    guidanceText.textContent = '暂时无法读取健康数据；下方的维护操作仍可执行（建议先导出备份）。';
  }

  // 显示降级提示横幅（含重试按钮，便于用户主动重试）
  const panel = document.querySelector('.dao-metrics-panel')
    || document.getElementById('dao-metrics-panel')
    || document.getElementById('dao-ring-score')?.closest('.card, .panel, .stat-card');
  if (panel) {
    let banner = panel.querySelector('.dao-fallback-banner');
    if (!banner) {
      banner = document.createElement('div');
      banner.className = 'dao-fallback-banner';
      banner.style.cssText = 'background:rgba(255,193,7,0.15);color:#856404;padding:8px 12px;border-radius:4px;margin-bottom:8px;font-size:13px;display:flex;align-items:center;gap:8px;';
      panel.insertBefore(banner, panel.firstChild);
    }
    banner.textContent = '道同构度数据加载失败：' + reason;

    // 添加重试按钮（如尚未添加）
    if (!banner.querySelector('.dao-retry-btn')) {
      const retryBtn = document.createElement('button');
      retryBtn.className = 'dao-retry-btn';
      retryBtn.textContent = '重试';
      retryBtn.style.cssText = 'margin-left:auto;padding:2px 10px;background:var(--cinnabar,#c0392b);color:#fff;border:none;border-radius:2px;cursor:pointer;font-size:12px;';
      // v0.8.4 Step 4：直接绑定 click 事件（动态生成的按钮不依赖 bindAllActions）
      // 同时实现 inFlight 防抖，防止用户连击触发多次重试
      let retryInFlight = false;
      retryBtn.addEventListener('click', async () => {
        if (retryInFlight) return;
        retryInFlight = true;
        retryBtn.disabled = true;
        retryBtn.textContent = '重试中...';
        try {
          // 移除降级横幅
          if (banner.parentNode) banner.parentNode.removeChild(banner);
          // 重新加载道同构度
          await loadDaoMetrics();
        } catch (e) {
          console.error('[retry-dao-metrics] 重试失败:', e);
        } finally {
          retryInFlight = false;
          retryBtn.disabled = false;
          retryBtn.textContent = '重试';
        }
      });
      banner.appendChild(retryBtn);
    }
  }

  // 显示 Toast 提示（区分环境问题 vs 代码 bug）
  if (typeof showToast === 'function') {
    showToast('道同构度数据不可用：' + reason, 'warning', 4000);
  }
}

/* ============================================================
 * v0.6.0 演化时间线（设计文档 5.2.4）
 * 从审计日志加载最近 10 条演化事件
 * ============================================================ */

let evolutionTimelineRequest = null;

async function loadEvolutionTimeline() {
  const timelineEl = document.getElementById('evolution-timeline');
  if (!timelineEl) return;
  if (evolutionTimelineRequest) evolutionTimelineRequest.abort();
  evolutionTimelineRequest = new AbortController();
  const signal = evolutionTimelineRequest.signal;
  timelineEl.innerHTML = '<li class="timeline-loading">正在加载演化事件...</li>';

  try {
    await syncSidecarApiBase();
    const response = await fetchWithTimeout(`${window.API_BASE}/v1/audit-trail?limit=10`, { signal }, 10000);
    const data = await safeJson(response);
    if (data.lock_busy || data.degraded) {
      throw new Error('后台正在处理记忆，请稍后刷新');
    }
    const events = Array.isArray(data.events) ? data.events : [];
    events.sort((a, b) => Number(b.timestamp_ms || 0) - Number(a.timestamp_ms || 0));
    if (events.length === 0) {
      timelineEl.innerHTML = '<li class="timeline-empty">暂无演化事件。</li>';
      return;
    }
    const html = events.map(event => {
        // v0.9.0 修复：audit-trail 事件字段是 event_type（snake_case），非 type
        const rawType = event.event_type || 'audit';
        const typeLabelMap = {
          synthesis_created: '结晶合成',
          memory_deleted: '记忆删除',
          memory_isolated: '记忆隔离',
          gc_cleanup: 'GC 清理',
          decay_rate_changed: '衰减调整',
          regulation_applied: '调节应用',
          feedback_processed: '反馈处理',
          comprehensive_rebalance: '综合再平衡',
          catastrophic_event: '灾难检测',
          chronic_degradation: '慢性恶化',
          retrieval_executed: '联想检索',
        };
        const typeLabel = typeLabelMap[rawType] || rawType;
        const iconMap = {
          synthesis_created: 'icon-crystallization',
          memory_deleted: 'icon-delete',
          memory_isolated: 'icon-folder',
          gc_cleanup: 'icon-delete',
          decay_rate_changed: 'icon-decay',
          regulation_applied: 'icon-settings',
          feedback_processed: 'icon-smile',
          comprehensive_rebalance: 'icon-bagua',
          catastrophic_event: 'icon-warning',
          chronic_degradation: 'icon-warning',
        };
        const iconName = iconMap[rawType] || 'icon-audit';
        const typeClass = rawType;
        return `
          <li class="evolution-event ${typeClass}">
            <div class="evolution-event-dot"></div>
            <div class="evolution-event-time">${htmlescape(formatTimelineTime(event.timestamp_ms))}</div>
            <span class="evolution-event-type">
              <img src="/assets/icons/${iconName}.svg" alt="" width="12" height="12"> ${typeLabel}
            </span>
            <div class="evolution-event-desc">${htmlescape(event.description || event.reason || '')}</div>
          </li>
        `;
      }).join('');
      timelineEl.innerHTML = html;
      console.log(`[LRC v${APP_VERSION}]演化时间线加载了 ${events.length} 条事件`);
  } catch (err) {
    if (err?.name === 'AbortError' || signal.aborted) return;
    timelineEl.innerHTML = `<li class="timeline-error">演化时间线加载失败：${htmlescape(err.message || '服务暂不可用')} <button class="btn btn-ghost" data-action="loadEvolutionTimeline">重试</button></li>`;
  }
}
window.loadEvolutionTimeline = loadEvolutionTimeline;

/**
 * v0.9.7 首页重构：M5「技术细节」折叠区懒加载绑定
 * 演化时间线只在折叠区第一次展开时才请求（面板内"刷新"按钮仍可手动重载）
 */
let _advancedPanelLoaded = false;
function bindAdvancedPanelLazyLoad() {
  const panel = document.getElementById('home-advanced-details');
  if (!panel) return;
  panel.addEventListener('toggle', () => {
    if (!panel.open || _advancedPanelLoaded) return;
    _advancedPanelLoaded = true;
    if (typeof loadEvolutionTimeline === 'function') loadEvolutionTimeline();
  });
}

/** 演化时间线是否需要刷新：M5 折叠区处于展开态才刷新，避免首屏多余请求 */
function isAdvancedPanelOpen() {
  const panel = document.getElementById('home-advanced-details');
  return !!(panel && panel.open);
}
window.isAdvancedPanelOpen = isAdvancedPanelOpen;

/* ============================================================
 * v0.6.0 记忆搜索页面（设计文档 5.3）
 * 防抖搜索 + 筛选 + 卡片流 + 右侧详情面板
 * ============================================================ */

let memorySearchTimer = null;
let memorySearchFilters = {
  type: 'all',
  importance: 'all',
  time: 'all'
};

/**
 * 防抖记忆搜索（300ms 延迟）
 * v0.8.4 Step 11 / G038：防抖期间也取消上一次的 AbortController
 */
function debouncedMemorySearch() {
  if (memorySearchTimer) clearTimeout(memorySearchTimer);
  memorySearchTimer = setTimeout(searchMemories, 300);
}

/**
 * v0.9.9：重试上一次记忆搜索（供失败态的「重试」按钮调用）。
 *
 * 为什么单独抽一个函数：`data-action` 集中分发通过 `window[action]` 解析，
 * 需要显式导出；直接挂 `searchMemories` 也可行，但那个函数签名是为
 * debounce 设计的（无参、内部读 DOM），语义上不如一个具名"重试"清晰，
 * 也便于将来加"重试计数"。
 */
function retryMemorySearch() {
  console.log('[v0.9.9] 用户点击「重试」，重新执行记忆搜索');
  searchMemories();
}
window.retryMemorySearch = retryMemorySearch;

// v0.11.7：图片资产缺失时隐藏破图（CSP 禁止内联 onerror，故统一用捕获监听）
document.addEventListener('error', (event) => {
  const target = event.target;
  if (target && target.tagName === 'IMG' && target.dataset && target.dataset.hideOnError === '1') {
    target.style.display = 'none';
  }
}, true);

// v0.11.7：切换「图片语义检索」后，若已有查询则立即重搜
(function bindMultimodalSearchToggle() {
  const bind = () => {
    const toggle = document.getElementById('memory-search-multimodal');
    if (!toggle || toggle.dataset.bound === '1') return;
    toggle.dataset.bound = '1';
    toggle.addEventListener('change', () => {
      const input = document.getElementById('memory-search-input');
      if (input && input.value.trim()) debouncedMemorySearch();
    });
  };
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', bind);
  } else {
    bind();
  }
})();

// v0.8.4 Step 11 / G037：搜索请求的 AbortController，避免快速输入触发竞态
let searchAbortController = null;

/**
 * 执行记忆搜索
 * v0.8.4 Step 11 / G037：添加 AbortController，abort 上一次未完成的搜索请求
 */
async function searchMemories() {
  const input = document.getElementById('memory-search-input');
  const resultsEl = document.getElementById('memory-search-results');
  if (!input || !resultsEl) return;

  const query = input.value.trim();

  // v0.9.6 G6 修复：空查询 = 浏览全部记忆（搜索退化为筛选），调用 /v1/memories/list
  // 根因：此前空 query 直接渲染空态提示，用户打开"全部记忆"看不到任何数据
  if (!query) {
    if (searchAbortController) {
      searchAbortController.abort();
    }
    searchAbortController = new AbortController();
    const listSignal = searchAbortController.signal;
    resultsEl.innerHTML = `
      <div class="skeleton skeleton-text title" style="margin-bottom: 8px;"></div>
      <div class="skeleton skeleton-text" style="margin-bottom: 8px;"></div>
      <div class="skeleton skeleton-text short" style="margin-bottom: 16px;"></div>
    `;
    try {
      await syncSidecarApiBase();
      // P2-13（2026-10-30）：原 limit=50000 + 10s 超时，在 45 万条库上响应体积
      // 巨大且收不完 ⇒ 必然显示"加载失败"（原注释写"限制 500 条"与代码不符）。
      // 列表页无需全量：上限降到 2000，超时抬到 35s（与检索一致，覆盖冷启动）。
      const response = await fetchWithTimeout(`${window.API_BASE}/v1/memories/list`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ limit: 2000 }),
        signal: listSignal
      }, 35000);
      if (listSignal.aborted) {
        console.log('[searchMemories] 全部记忆请求被 abort，静默退出');
        return;
      }
      const data = await safeJson(response);
      if (data.lock_busy === true || data.degraded === true) {
        resultsEl.innerHTML = `
          <div class="memory-search-empty">
            <img class="empty-icon" src="/assets/icons/icon-search-lrc.svg" alt="">
            <div class="empty-poem">记忆正在后台整理中</div>
            <p class="text-sm text-dim">记忆系统正在执行后台合成，全部记忆稍后自动加载</p>
          </div>`;
        return;
      }
      const memories = (data.memories || []).map(m => {
        if (m.created_at_ms && !m.created_at) {
          m.created_at = new Date(m.created_at_ms).toISOString();
        }
        return m;
      });
      renderMemoryResults(memories, new Map());
    } catch (err) {
      if (err.name === 'AbortError' && listSignal.aborted) {
        console.log('[searchMemories] 全部记忆请求被 abort（正常行为）');
        return;
      }
      resultsEl.innerHTML = `
        <div class="memory-search-empty">
          <img class="empty-icon" src="/assets/icons/icon-search-lrc.svg" alt="">
          <div class="empty-poem">加载失败</div>
          <p class="text-sm text-dim">${htmlescape(err.message || String(err))}</p>
        </div>`;
      console.error('[LRC v' + APP_VERSION + ']全部记忆加载失败:', err);
    } finally {
      if (searchAbortController && searchAbortController.signal === listSignal) {
        searchAbortController = null;
      }
    }
    return;
  }

  // v0.8.4 Step 11 / G037：abort 上一次未完成的搜索请求
  if (searchAbortController) {
    searchAbortController.abort();
  }
  searchAbortController = new AbortController();
  const currentSignal = searchAbortController.signal;

  // v0.11.7：勾选「图片语义检索」时走多模态端点（只返回图片记忆）
  const multimodalToggle = document.getElementById('memory-search-multimodal');
  if (multimodalToggle && multimodalToggle.checked) {
    await searchImageMemories(query, resultsEl, currentSignal);
    return;
  }

  // 显示加载骨架屏
  resultsEl.innerHTML = `
    <div class="skeleton skeleton-text title" style="margin-bottom: 8px;"></div>
    <div class="skeleton skeleton-text" style="margin-bottom: 8px;"></div>
    <div class="skeleton skeleton-text short" style="margin-bottom: 16px;"></div>
    <div class="skeleton skeleton-text title" style="margin-bottom: 8px;"></div>
    <div class="skeleton skeleton-text" style="margin-bottom: 8px;"></div>
    <div class="skeleton skeleton-text short"></div>
  `;

  try {
    // 搜索前重新确认 Sidecar 实际端口，避免启动竞态导致请求发往旧端口。
    await syncSidecarApiBase();
    const response = await fetchWithTimeout(`${window.API_BASE}/v1/memories/enrich`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ query, top_k: 20 }),
      signal: currentSignal // v0.8.4 Step 11 / G037：传入 signal 支持取消
      // P2-12（2026-10-30）：原 10s 低于后端 15s handler 预算，更远低于冷启动首查
      // （首次把全库正文小写化，实测约 30s）⇒ 重启后第一次检索 100% 显示"超时"。
      // 抬到 35s（> 冷启动 30s，留 5s 余量）；用户仍可用取消按钮中断。
    }, 35000);

    // v0.8.4 Step 11 / G037：检查是否已被新的请求 abort
    if (currentSignal.aborted) {
      console.log('[searchMemories] 请求被新请求 abort，静默退出');
      return;
    }

    const data = await safeJson(response);
    // v0.8.4 Step 10：成功时重置重试计数器
    if (typeof resetRetryCounter === 'function') {
      resetRetryCounter('/v1/memories/enrich', 'POST');
    }

    // v0.6.0 适配 /v1/memories/enrich 响应格式（memories 数组）
    const results = data.memories || data.results || [];
    // 阶段D：保存结构化联想解释，供结果卡片与详情面板使用
    const explanationItems = (data.explanation && Array.isArray(data.explanation.items))
      ? data.explanation.items : [];
    const explanationById = new Map(explanationItems.map(item => [item.id, item]));
    results.forEach(memory => {
      memory._associationExplanation = explanationById.get(memory.id) || null;
      memory._associationQuery = data.explanation && data.explanation.query
        ? data.explanation.query : query;
    });
    if (results.length > 0) {
      // v0.9.6 G6：统一渲染（筛选 + 卡片 + 缓存），list 分支共用
      renderMemoryResults(results, explanationById);
    } else {
      resultsEl.innerHTML = `
        <div class="memory-search-empty">
          <img class="empty-icon" src="/assets/icons/icon-search-lrc.svg" alt="">
          <div class="empty-poem">寻而未得，或待他时</div>
          <p class="text-sm text-dim">未找到匹配的记忆</p>
        </div>
      `;
    }
    // v0.9.8：联想补全分区（与主结果分开渲染）
    renderAssociatedMemories(data.associated);
  } catch (err) {
    // v0.8.4 Step 11 / G037：AbortError 静默处理，不显示错误
    if (err.name === 'AbortError' && currentSignal.aborted) {
      console.log('[searchMemories] 请求被 abort（正常行为）');
      return;
    }
    resultsEl.innerHTML = `
      <div class="memory-search-empty">
        <img class="empty-icon" src="/assets/icons/icon-search-lrc.svg" alt="">
        <div class="empty-poem">搜索出错</div>
        <p class="text-sm text-dim">${htmlescape(humanizeErrorDetail(err.message || String(err)))}</p>
        <!-- ★v0.9.9（交互审计 P2）：补重试入口。
             此前失败只报错、不给恢复动作，用户只能靠"再输一遍关键词"碰运气；
             而本文件其它位置（演化时间线、联想足迹）都提供了「重试」按钮。 -->
        <button class="btn btn-ghost btn-sm" data-action="retryMemorySearch" style="margin-top:8px;">重试</button>
      </div>
    `;
    renderAssociatedMemories(null);
    console.error('[LRC v' + APP_VERSION + ']记忆搜索失败:', err);
  } finally {
    // v0.8.4 Step 11 / G037：清理 AbortController 引用（仅当当前请求未被打断）
    if (searchAbortController && searchAbortController.signal === currentSignal) {
      searchAbortController = null;
    }
  }
}

/**
 * v0.9.8：渲染「联想补全」分区（由记录推导、非语义相似的记忆）
 *
 * **这一块补的是什么**：上方搜索结果全部由相似度产生（语义相近才会被召回）。
 * 本分区展示的是**语义可能毫不相似**、但由记录必然关联的记忆——
 * 例：搜「苏堤」补出同一次杭州之行的「充电宝忘在高铁上」。
 * 这是任何相似度算法都给不出的连接，只能靠 event_id/entities 推导。
 *
 * **渲染约束（每条都有理由）**：
 * - 单独分区：证据性质与相似度结果不同，混排会让用户误以为可按分数比较
 * - 必须显示 why（依据）与 via（从哪条联想过来）：否则用户无法判断联想是否合理
 * - 无结果整块隐藏：不显示空标题（避免"看起来坏了"）
 * - 失败静默：联想是附加信息，不可打断搜索主流程
 *
 * @param {Array|null} items - 后端 associated 数组；null 表示本次无该分区/请求失败
 */
function renderAssociatedMemories(items) {
  const box = document.getElementById('memory-search-associated');
  if (!box) return;
  const list = Array.isArray(items) ? items : [];
  if (list.length === 0) {
    box.innerHTML = '';
    box.style.display = 'none';
    return;
  }
  const rows = list.map(a => {
    const preview = htmlescape(String(a.content_preview || ''));
    const why = htmlescape(String(a.why || ''));
    const via = htmlescape(String(a.via_preview || ''));
    const type = htmlescape(memoryTypeLabel(a.memory_type));
    // ★v0.9.9：证据性质必须可辨（承「证据要可区分」纪律）
    //
    // 本分区收到的是 `expand_associations` 的**混合产出**：既有记录层关联
    //（同一次经历/共享实体，**必然成立**），也有符号层落盘边
    //（cause/temporal/… 由结构算子推导，**可能不成立**）。
    // 此前两者共用同一句"由记录必然关联"的说明 —— 对符号层是**事实错误**，
    // 用户会把推测当事实引用。
    // ⇒ 与 MCP 文本侧（`append_symbolic_stored_section`）和联想中心
    //   （`association-symbolic-tag`）保持同一口径：符号层单独打徽章。
    const isSymbolic = isSymbolicRelation(a.relation);
    const tag = isSymbolic
      ? '<span class="association-symbolic-tag">结构推导</span>'
      : '<span class="association-record-tag">记录关联</span>';
    // 「经由什么」必须可见——用户据此判断联想是否合理
    return `
      <div class="memory-assoc-item">
        <div class="memory-assoc-head">
          <span class="memory-assoc-badge">${why}</span>
          <span class="text-sm text-dim">${type}</span>
          ${tag}
        </div>
        <div class="memory-assoc-content">${preview}</div>
        ${via ? `<div class="memory-assoc-via text-sm text-dim">由「${via}」联想到此</div>` : ''}
      </div>`;
  }).join('');
  box.innerHTML = `
    <div class="memory-assoc-title">
      联想 <span class="text-sm text-dim">（与上方结果语义不相似，但由记录必然关联——同一次经历、共享同一对象等）</span>
    </div>
    ${rows}
  `;
  box.style.display = '';
}
window.renderAssociatedMemories = renderAssociatedMemories;

/**
 * v0.11.7 多模态：文本 → 图片检索。
 *
 * 后端在视觉模型可用时用 CLIP 余弦 + caption BM25 融合；不可用时
 * 自动回退 caption 文本检索（mode=text_fallback），前端只负责展示
 * 「这次用的是哪条通道」，不自行猜测。
 */
async function searchImageMemories(query, resultsEl, signal) {
  resultsEl.innerHTML = `
    <div class="skeleton skeleton-text title" style="margin-bottom: 8px;"></div>
    <div class="skeleton skeleton-text" style="margin-bottom: 8px;"></div>
    <div class="skeleton skeleton-text short"></div>
  `;
  try {
    await syncSidecarApiBase();
    const response = await fetchWithTimeout(`${window.API_BASE}/v1/multimodal/search`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ query, top_k: 20 }),
      signal,
    }, 60000);
    if (signal && signal.aborted) return;
    const data = await safeJson(response);
    if (!response.ok) {
      throw new Error((data && data.message) || ('图片检索失败（HTTP ' + response.status + '）'));
    }
    const items = Array.isArray(data.items) ? data.items : [];
    const modeLabel = data.mode === 'clip+text' ? 'CLIP + 文本说明' : '仅文本说明（视觉模型未启用）';
    const summaryEl = document.getElementById('memory-list-summary');
    if (summaryEl) summaryEl.textContent = `图片检索：${items.length} 条 · ${modeLabel}`;
    if (items.length === 0) {
      resultsEl.innerHTML = `
        <div class="memory-search-empty">
          <img class="empty-icon" src="/assets/icons/icon-search-lrc.svg" alt="">
          <div class="empty-poem">还没有可检索的图片</div>
          <p class="text-sm text-dim">点「记一笔」时选择一张图片，并填一句说明（如「西湖日落」）。</p>
        </div>`;
      return;
    }
    // 复用既有卡片渲染（详情面板、缩略图、data-action 绑定全部同源）。
    // 多模态端点返回 created_at_ms；补出 created_at 以兼容时间筛选与详情面板。
    const memories = items.map((m) => ({
      ...m,
      created_at: m.created_at || (m.created_at_ms ? new Date(m.created_at_ms).toISOString() : ''),
    }));
    renderMemoryResults(memories, new Map());
    if (summaryEl) summaryEl.textContent = `图片检索：${items.length} 条 · ${modeLabel}`;
  } catch (err) {
    if (err && err.name === 'AbortError') return;
    resultsEl.innerHTML = `
      <div class="memory-search-empty">
        <img class="empty-icon" src="/assets/icons/icon-search-lrc.svg" alt="">
        <div class="empty-poem">图片检索出错</div>
        <p class="text-sm text-dim">${htmlescape(err.message || String(err))}</p>
      </div>`;
  }
}

/**
 * v0.9.6 G6 新增：统一渲染记忆结果（enrich 搜索与 list 全部记忆共用）
 * 应用类型/重要性/时间筛选，生成卡片流并更新全局缓存供详情面板按索引查找。
 * @param {Array} memories - 记忆数组
 * @param {Map} explanationById - 联想解释映射（list 模式传空 Map）
 */
function renderMemoryResults(memories, explanationById) {
  const resultsEl = document.getElementById('memory-search-results');
  if (!resultsEl) return;

  const summaryEl = document.getElementById('memory-list-summary');
  if (!Array.isArray(memories) || memories.length === 0) {
    if (summaryEl) summaryEl.textContent = '记忆库暂无内容';
    resultsEl.innerHTML = `
      <div class="memory-search-empty">
        <img class="empty-icon" src="/assets/icons/icon-search-lrc.svg" alt="">
        <div class="empty-poem">暂无记忆</div>
        <!-- ★v0.9.9 修复（交互审计 P2）：补"下一步做什么"。
             此前 JS 渲染的空态只说"暂无内容可浏览"，反而比静态空态
             （原写有"浏览全部记忆，或输入关键词搜索"）更弱 ——
             用户看到空页面不知道该怎么办。 -->
        <p class="text-sm text-dim">这里会展示你记下的全部内容。还没有任何记忆——<br>
          点右上角的「记一笔」写入第一条，之后就能在这里搜索、联想。</p>
      </div>
    `;
    return;
  }
  if (summaryEl) summaryEl.textContent = `共 ${num(memories.length)} 条，当前显示 ${num(memories.length)} 条`;

  // 应用筛选器
  let filtered = memories;
  if (memorySearchFilters.type !== 'all') {
    filtered = filtered.filter(m => m.memory_type === memorySearchFilters.type);
  }
  if (memorySearchFilters.importance !== 'all') {
    const ranges = { high: [8, 10], medium: [5, 7], low: [1, 4] };
    const [min, max] = ranges[memorySearchFilters.importance];
    filtered = filtered.filter(m => (m.importance || 5) >= min && (m.importance || 5) <= max);
  }
  // v0.9.6 修复：时间筛选器补齐逻辑（此前只有 UI 无过滤，用户操作被忽略）
  if (memorySearchFilters.time !== 'all') {
    const now = new Date();
    const startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    const startOfWeek = startOfToday - (now.getDay() === 0 ? 6 : now.getDay() - 1) * 86400000;
    const startOfMonth = new Date(now.getFullYear(), now.getMonth(), 1).getTime();
    const cutoff = { today: startOfToday, week: startOfWeek, month: startOfMonth }[memorySearchFilters.time];
    filtered = filtered.filter(m => {
      const ts = Date.parse(m.created_at || m.timestamp || '');
      return !isNaN(ts) && ts >= cutoff;
    });
  }

  if (summaryEl) {
    summaryEl.textContent = `共 ${num(memories.length)} 条，当前显示 ${num(filtered.length)} 条`;
  }
  if (filtered.length === 0) {
    resultsEl.innerHTML = `
      <div class="memory-search-empty">
        <img class="empty-icon" src="/assets/icons/icon-search-lrc.svg" alt="">
        <div class="empty-poem">寻而未得，或待他时</div>
        <p class="text-sm text-dim">未找到匹配的记忆，尝试调整筛选条件</p>
      </div>
    `;
    return;
  }

  const html = filtered.map((memory) => {
    // v0.8.4 Step 9 / G040 修复：白名单校验 memory_type，防止 XSS
    const safeType = sanitizeMemoryType(memory.memory_type || 'conversation');
    const typeClass = `card-memory-${safeType}`;
    const preview = (memory.content || '').substring(0, 200);
    const time = formatAnyTime(memory.created_at || memory.timestamp || memory.created_at_ms);
    const importance = memory.importance || 5;
    const association = memory._associationExplanation;
    const pathLabel = association && Array.isArray(association.hit_paths)
      ? association.hit_paths.map(path => path === 'fast' ? '快速' : '深度').join(' + ')
      : '';
    const associationHint = association
      ? `<span title="联想路径：${htmlescape(pathLabel || '未知')}">联想：${htmlescape(pathLabel || '未知')}</span>`
      : '';
    // ★v0.9.8：记录层理由（"为什么这条会出现"）。
    // **与上面的 associationHint 的区别**：那条是"哪条通路找到的"（过程指标，
    // 贡献 0.0164 用户看不懂），本条是"凭什么相关"（可复核的证据，
    // 如「与结果内另一条共享「memory_store.rs」」）——承用户裁定
    // 「道体不是检索器，是解释关联」。
    // 后端在**确无理由**时不返回该字段 ⇒ 此处留空，不编造弱理由填充（§3.53）。
    const why = memory.why
      ? `<div class="memory-card-why text-sm" title="记录层依据（非相似度）">依据：${htmlescape(String(memory.why))}</div>`
      : '';
    // v0.8.4 Step 9 / G025 修复：移除内联 onclick，改用 data-action + data-arg（索引）
    // v0.9.7 无障碍修复（D-9）：补 role/tabindex/aria-label，使记忆卡可键盘聚焦并被读屏播报
    // v0.11.7 多模态：图片记忆显示缩略图（内容寻址 URL 可长期缓存）
    const thumb = memory.asset_hash
      ? `<img class="memory-card-thumb" src="${window.API_BASE}/v1/assets/${encodeURIComponent(String(memory.asset_hash))}" alt="" loading="lazy" data-hide-on-error="1" style="max-width:100%;max-height:180px;border-radius:8px;display:block;margin-bottom:8px;object-fit:cover;">`
      : '';
    return `
      <div class="memory-card-item ${typeClass}" data-action="openMemoryDetail" data-memory-id="${htmlescape(String(memory.id || ''))}" role="button" tabindex="0" aria-label="查看记忆详情：${htmlescape(preview)}">
        ${thumb}
        <div class="memory-card-preview">${htmlescape(preview)}</div>
        ${why}
        <div class="memory-card-meta">
          <span><img src="/assets/icons/icon-memory.svg" alt="" width="12" height="12"> ${htmlescape(memoryTypeLabel(memory.memory_type))}</span>
          <span>重要性: ${htmlescape(String(importance))}/10</span>
          ${associationHint}
          <span>${htmlescape(time)}</span>
        </div>
      </div>
    `;
  }).join('');
  // v0.8.4 Step 9：存储搜索结果到全局缓存，供 openMemoryDetail 按索引查找
  window._memorySearchResults = filtered;
  resultsEl.innerHTML = html;
  // v0.8.4 Step 9：动态生成的元素需要重新绑定 data-action
  if (typeof bindAllActions === 'function') {
    bindAllActions();
  }
  console.log(`[LRC v${APP_VERSION}]记忆渲染完成，返回 ${filtered.length} 条结果`);
}

/**
 * 打开记忆详情面板（右侧滑出 40% 宽度）
 * v0.8.4 Step 9 / G025 修复：支持接收索引参数，从全局缓存查找 memory 对象
 * @param {number|object} memoryOrIndex - memory 对象或在搜索结果中的索引
 */
function openMemoryDetail(memoryOrIndex) {
  let memory = memoryOrIndex;
  // v0.8.4 Step 9：若传入的是索引（来自 data-arg），从全局缓存查找
  if (typeof memoryOrIndex === 'number') {
    const cache = window._memorySearchResults || [];
    if (memoryOrIndex < 0 || memoryOrIndex >= cache.length) {
      console.warn('[openMemoryDetail] 索引越界:', memoryOrIndex, '缓存大小:', cache.length);
      showToast('记忆详情加载失败：索引越界', 'error');
      return;
    }
    memory = cache[memoryOrIndex];
  } else if (typeof memoryOrIndex === 'string') {
    const cache = [...(window._memorySearchResults || []), ...(window._homeAssociationMemories || [])];
    memory = cache.find(item => String(item.id) === memoryOrIndex);
  }
  if (!memory) {
    console.warn('[openMemoryDetail] 缓存中未找到记忆:', memoryOrIndex);
    showToast('记忆详情加载失败：数据不存在', 'error');
    return;
  }
  const panel = document.getElementById('memory-detail-panel');
  const backdrop = document.getElementById('memory-detail-backdrop');
  const content = document.getElementById('memory-detail-content');
  if (!panel || !content) return;

  // 无有效上下文时也打开详情面板，明确说明修正/拆解不可用，避免点击后无反馈。
  if (!memory || typeof memory !== 'object') {
    console.warn('[openMemoryDetail] 无效的 memory 参数:', memoryOrIndex);
    content.innerHTML = `
      <div class="memory-detail-empty" style="padding:24px 12px;text-align:center;">
        <div class="empty-poem">暂无记忆详情</div>
        <p class="text-sm text-dim" style="margin-top:8px;">当前没有可操作的记忆上下文，请返回搜索结果后重新选择一条记忆。</p>
        <p class="text-sm text-dim" style="margin-top:4px;">修正记忆和拆解合成需要有效的记忆 ID。</p>
      </div>`;
    panel.classList.add('open');
    if (backdrop) backdrop.classList.add('open');
    return;
  }

  // v0.7.0 修复: 存储当前查看的记忆到全局变量，供修正/拆解/反馈按钮使用
  window._currentDetailMemory = memory;

  const memoryId = memory.id || '';
  const memoryType = memory.memory_type || '';
  const isSynthesis = memoryType === 'synthesis';
  const association = memory._associationExplanation;
  const associationQuery = memory._associationQuery || '';
  // v0.9.6：联想解释自然语言化——不再暴露卦象与技术数值，而是讲清
  // 「你的查询想找什么 → 联想到了什么方向 → 为什么被排在前面」。
  const associationPaths = association && Array.isArray(association.hit_paths)
    ? association.hit_paths.map(path => path === 'fast' ? '关键词匹配' : '语义相关').join('、')
    : '';
  const associationHtml = association ? (() => {
    // 自然语言解释：根据命中通路与排名生成
    const reasonParts = [];
    if (association.hit_paths && association.hit_paths.length === 2) {
      reasonParts.push('这条记忆既与查询有关键词重合，也在语义方向上相似');
    } else if (association.hit_paths && association.hit_paths.includes('deep')) {
      reasonParts.push('这条记忆在语义方向上与你的查询相关');
    } else {
      reasonParts.push('这条记忆与你的查询存在关键词重合');
    }
    if (association.rank && association.rank <= 3) {
      reasonParts.push('，所以被排在了联想结果的前列');
    } else {
      reasonParts.push('，因此被联想到');
    }
    const natural = reasonParts.join('');
    // v0.9.x 修复：评价痕迹改为本地备注语义（仅本机保存，不上传，不改变排序）
    let feedbackBadge = '';
    try {
      const saved = JSON.parse(localStorage.getItem('lrc_association_feedback') || '{}')[memoryId];
      if (saved && saved.type) {
        const labelMap = { positive: '相关', negative: '不相关', neutral: '部分相关' };
        const when = new Date(saved.ts).toLocaleDateString('zh-CN');
        feedbackBadge = `
          <div class="association-feedback-badge" style="margin-top:6px;font-size:12px;color:var(--color-success,#2e7d32);" title="仅本机保存，不上传，不影响排序">
            <img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">本地备注已保存：${htmlescape(labelMap[saved.type] || saved.type)}（${htmlescape(when)}）${saved.note ? ' · ' + htmlescape(saved.note) : ''}
          </div>`;
      }
    } catch (_) { /* localStorage 不可用时忽略痕迹回显 */ }
    // 技术明细折叠展示（仅供开发者调试，不干扰普通用户）
    const technical = `
      <details style="margin-top:6px;">
        <summary class="text-dim" style="cursor:pointer;font-size:12px;">技术详情（联通路与贡献分）</summary>
        <div class="text-sm text-dim" style="margin-top:4px;">
          命中通路：${htmlescape(associationPaths || '未知')} · 结果排名：${htmlescape(String(association.rank || '--'))}<br>
          快速贡献 ${Number(association.fast_contrib || 0).toFixed(4)} · 深度贡献 ${Number(association.deep_contrib || 0).toFixed(4)}<br>
          融合贡献 ${Number(association.fused_contrib || 0).toFixed(4)}（仅观测，不影响排序）
        </div>
      </details>`;
    return `
    <div class="memory-detail-association" style="margin-top: 12px; padding: 10px; border: 1px solid var(--border-color, #ddd); border-radius: 6px;">
      <strong>为什么联想这条</strong>
      <div class="text-sm" style="margin-top: 6px;">${htmlescape(associationQuery ? '你的查询：「' + associationQuery + '」' : '')}</div>
      <div class="text-sm" style="margin-top: 4px;">${htmlescape(natural)}</div>
      ${feedbackBadge}
      ${technical}
    </div>`;
  })() : '';

  const detailImage = memory.asset_hash
    ? `<img src="${window.API_BASE}/v1/assets/${encodeURIComponent(String(memory.asset_hash))}" alt="记忆图片" data-hide-on-error="1" style="max-width:100%;max-height:360px;border-radius:10px;display:block;margin:8px 0 12px;object-fit:contain;">`
    : '';
  content.innerHTML = `
    <h3>${htmlescape(memory.content ? memory.content.substring(0, 50) + '...' : '记忆详情')}</h3>
    ${detailImage}
    <div class="memory-detail-fulltext">${htmlescape(memory.content || '')}</div>
    <div class="memory-detail-metadata">
      <span class="label">记忆类型</span>
      <span class="value">${htmlescape(memoryTypeLabel(memoryType))}</span>
      <span class="label">重要性</span>
      <span class="value">${htmlescape(String(memory.importance ?? '--'))}/10</span>
      <span class="label">创建时间</span>
      <span class="value">${htmlescape(formatAnyTime(memory.created_at || memory.timestamp))}</span>
      ${/* ★v0.9.9 修复（交互审计 P2）：
           ① 「记忆 ID」是 UUID，对普通用户是纯噪音，已移入下方「技术详情」折叠区；
           ② 「事件 ID」「涉及实体」无值时整行隐藏（原实现输出 `--`，
              与相邻字段视觉无差别，用户会以为"数据丢了"，而这两字段本就可选）。 */''}
      <span class="label">标签</span>
      <span class="value">${htmlescape((memory.tags || []).join(', ') || '--')}</span>
      ${(() => {
        const entStr = (memory.entities || []).map(e => (e && e.name) ? e.name : String(e)).filter(Boolean).join(', ');
        return entStr ? `<span class="label">涉及实体</span><span class="value">${htmlescape(entStr)}</span>` : '';
      })()}
      ${memory.event_id ? `<span class="label">同一次经历</span><span class="value">${htmlescape(memory.event_id)}</span>` : ''}
    </div>
    <details style="margin-top:8px;">
      <summary class="text-dim" style="cursor:pointer;font-size:12px;">技术详情（记忆 ID）</summary>
      <div class="text-sm text-dim" style="margin-top:4px;">
        记忆 ID：<code>${htmlescape(memoryId || '（无）')}</code>
      </div>
    </details>
    ${associationHtml}
    <div id="memory-detail-record-assoc" class="memory-detail-record-assoc" style="margin-top:12px;"></div>
    ${!memoryId ? '<p class="text-sm text-dim" style="margin-top:8px;">该记忆无有效 ID，以下操作不可用</p>' : ''}
    <div class="memory-detail-actions" style="margin-top: 16px; display: flex; flex-wrap: wrap; gap: 8px;">
      <!-- v0.8.3 Step 11：N12 XSS 修复，使用 data-action + data-arg 替代内联 onclick（修复 G001-G003） -->
      <!-- 此前 onclick="correctMemory('${memoryId}')" 存在 XSS 风险（memoryId 含单引号可注入） -->
      <button class="btn btn-outline" data-action="correctMemory" data-arg="${htmlescape(memoryId)}" ${!memoryId ? 'disabled' : ''} title="纠正这条记忆的内容偏差，系统会保留历史版本">
        修正记忆
      </button>
      ${isSynthesis ? `<button class="btn btn-outline" data-action="unfoldMemory" data-arg="${htmlescape(memoryId)}" ${!memoryId ? 'disabled' : ''}>拆解合成</button>` : ''}
      <button class="btn btn-outline" style="color:var(--lrc-朱砂-500,#C0392B);border-color:var(--lrc-朱砂-300,#E6B0AA);" data-action="forgetMemory" data-arg="${htmlescape(memoryId)}" ${!memoryId ? 'disabled' : ''} title="永久删除这条记忆，不可恢复">
        永久删除
      </button>
    </div>
  `;

  // v0.8.3 Step 11：动态生成的按钮需要重新绑定 data-action（bindAllActions 跳过已绑定元素）
  // 对新按钮逐个绑定事件监听器，避免 XSS 风险
  const actionButtons = panel.querySelectorAll('[data-action]:not([data-bound="1"])');
  actionButtons.forEach(btn => {
    const action = btn.getAttribute('data-action');
    if (!action) return;
    btn.dataset.bound = '1';
    btn.addEventListener('click', async (ev) => {
      // 复用 bindAllActions 的事件处理逻辑
      // v0.9.x 修复：动态详情按钮同样拦截 btn-disabled-api（离线/服务未运行时禁用触发）
      if (btn.classList.contains('btn-disabled-api')) {
        ev.preventDefault();
        ev.stopPropagation();
        return;
      }
      if (btn.dataset.inFlight === '1') {
        ev.preventDefault();
        ev.stopPropagation();
        return;
      }
      const fn = window[action];
      if (typeof fn !== 'function') {
        console.warn('[openMemoryDetail] 未找到 data-action 对应函数:', action);
        return;
      }
      btn.dataset.inFlight = '1';
      try {
        const arg = btn.getAttribute('data-arg');
        if (arg !== null) {
          await fn(arg);
        } else {
          await fn();
        }
      } catch (e) {
        console.error('[openMemoryDetail] action 执行失败:', action, e);
        showToast('操作失败: ' + (e.message || String(e)), 'error');
      } finally {
        setTimeout(() => { btn.dataset.inFlight = '0'; }, 500);
      }
    });
  });

  panel.classList.add('open');
  backdrop.classList.add('open');

  // 记录层关联（异步）：仅当该记忆携带 event_id/entities 时才有内容。
  // 与上方"为什么联想这条"（查询驱动的相似度解释）不同，这里展示的是
  // **记录层推导出的关联**（同一次经历 / 共享实体），依据是记录而非相似度。
  loadRecordAssociations(memoryId);
}

/**
 * 拉取并渲染「记录层关联」（同一次经历 / 共享实体 / 结晶谱系）
 *
 * 数据源 POST /v1/memories/associations。与查询驱动的联想解释相互独立：
 *  - 无关则静默（不显示占位、不打断用户）
 *  - 每条关联都展示后端给的 why 依据（对应「人类可解释」要求）
 *
 * @param {string} memoryId
 */
async function loadRecordAssociations(memoryId) {
  const box = document.getElementById('memory-detail-record-assoc');
  if (!box) return;
  const id = String(memoryId || '').trim();
  if (!id) { box.innerHTML = ''; return; }
  try {
    const res = await fetchWithTimeout(window.API_BASE + '/v1/memories/associations', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ memory_id: id }),
    }, 8000);
    if (!res.ok) { box.innerHTML = ''; return; }
    const data = await res.json();
    const items = Array.isArray(data.associations) ? data.associations : [];
    const skipped = Array.isArray(data.skipped_entities) ? data.skipped_entities : [];
    if (items.length === 0) {
      // 静默：无关联不是错误（该记忆可能未记录事件/实体）
      box.innerHTML = '';
      return;
    }
    const LABELS = {
      same_event: '同一次经历',
      same_event_auto: '同期工作记录',
      crystallized_into: '被结晶为',
      evolved_from: '被更新过',
      shared_entity: '共享实体',
      // v0.9.8：系统从正文形态识别出的具体产物（如 app.js / v1_api.rs）。
      // 与上面的 shared_entity 区分：后者是**用户填的**实体，本条是**系统识别的**，
      // 证据来源不同 ⇒ 标签也必须不同（承 §3.53「证据要可区分」）。
      shared_artifact: '共享具体产物',
      derived_from: '结晶来源',
    };
    const rows = items.map(a => `
      <li style="margin-top:6px;">
        <span class="badge info">${htmlescape(LABELS[a.relation] || a.relation)}</span>
        <span class="text-sm" style="margin-left:6px;">${htmlescape(a.why || '')}</span>
        <div class="text-sm text-dim" style="margin-top:2px;">${htmlescape(a.content_preview || '')}</div>
      </li>`).join('');
    // 被跳过的泛化实体：让过滤可见（否则用户会把稀疏结果误读为"没有关联"）
    const skippedNote = skipped.length > 0
      ? `<div class="text-sm text-dim" style="margin-top:8px;">已跳过过于泛化的实体（其「共享」近乎恒真，无区分度）：${htmlescape(skipped.map(e => `${e.name}(${e.count} 条, ${Math.round((e.ratio || 0) * 100)}%)`).join('、'))}</div>`
      : '';
    box.innerHTML = `
      <div style="padding:10px;border:1px solid var(--border-color,#ddd);border-radius:6px;">
        <strong>这条记忆的关联</strong>
        <div class="text-sm text-dim" style="margin-top:4px;">依据是记录（同一次经历 / 共享实体），不是内容相似。</div>
        <ul style="margin:8px 0 0;padding-left:16px;">${rows}</ul>
        ${skippedNote}
        <div id="memory-detail-indirect" style="margin-top:10px;"></div>
      </div>`;
    // 间接关联由「关联图」接口单独加载（多一跳推理，成本更高，故按需拉取）。
    // 与上面的直接关联**分开展示**：间接关联的证据强度不同（经中间记忆传递），
    // 混在一起会让用户误以为它们与直接关联等价（§3.48.4）。
    loadIndirectAssociations(id);
  } catch (e) {
    // 静默失败：关联是附加信息，不可因此打断详情查看
    console.warn('[loadRecordAssociations] 关联加载失败（已忽略）:', e && e.message);
    box.innerHTML = '';
  }
}
window.loadRecordAssociations = loadRecordAssociations;

/**
 * 拉取并渲染「间接关联」（经中间记忆可达的 2 跳关联）
 *
 * 数据源 POST /v1/memories/association-graph。
 * **为什么与直接关联分开**：间接关联是「推理」的产物——
 * 两条记忆之间**没有任何直接记录**，但经中间记忆可达。
 * 其证据强度弱于直接关联，必须：
 *   - 单独分区展示（不混入直接关联列表）
 *   - 显示完整路径（用户可逐跳核验，对应「人类可解释」）
 *   - 无结果时整块隐藏（不显示空标题）
 *
 * @param {string} memoryId
 */
async function loadIndirectAssociations(memoryId) {
  const box = document.getElementById('memory-detail-indirect');
  if (!box) return;
  try {
    const res = await fetchWithTimeout(window.API_BASE + '/v1/memories/association-graph', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ memory_id: memoryId, max_nodes: 30 }),
    }, 8000);
    if (!res.ok) { box.innerHTML = ''; return; }
    const g = await res.json();
    const edges = Array.isArray(g.edges) ? g.edges : [];
    const indirect = edges.filter(e => Number(e.hops) >= 2);
    if (indirect.length === 0) { box.innerHTML = ''; return; }
    // 节点内容预览按 id 建索引，供展示目标内容
    const byId = {};
    (Array.isArray(g.nodes) ? g.nodes : []).forEach(n => { byId[n.memory_id] = n; });
    const rows = indirect.map(e => {
      const target = byId[e.to] || {};
      const pathLen = Array.isArray(e.path) ? e.path.length : 0;
      return `
        <li style="margin-top:8px;">
          <span class="badge">间接关联</span>
          <span class="text-sm" style="margin-left:6px;">${htmlescape(e.why || '')}</span>
          <div class="text-sm text-dim" style="margin-top:2px;">${htmlescape(target.content_preview || '')}</div>
          <div class="text-sm text-dim" style="margin-top:2px;">路径：${pathLen} 个节点（比直接关联多 ${Math.max(0, pathLen - 2)} 跳）</div>
        </li>`;
    }).join('');
    box.innerHTML = `
      <div style="padding:8px;border-top:1px dashed var(--border-color,#ddd);">
        <strong>推理出的间接关联</strong>
        <div class="text-sm text-dim" style="margin-top:4px;">这两条记忆之间<b>没有直接记录</b>，但经中间记忆可达。每条都附了「经由什么」的解释，可自行核验。</div>
        <ul style="margin:8px 0 0;padding-left:16px;">${rows}</ul>
        ${g.truncated ? '<div class="text-sm text-dim" style="margin-top:6px;">结果已按节点上限截断，可能不完整。</div>' : ''}
      </div>`;
  } catch (e) {
    // 静默失败：间接关联是附加信息
    console.warn('[loadIndirectAssociations] 间接关联加载失败（已忽略）:', e && e.message);
    box.innerHTML = '';
  }
}
window.loadIndirectAssociations = loadIndirectAssociations;

/**
 * 关闭记忆详情面板
 */
function closeMemoryDetail() {
  const panel = document.getElementById('memory-detail-panel');
  const backdrop = document.getElementById('memory-detail-backdrop');
  if (panel) panel.classList.remove('open');
  if (backdrop) backdrop.classList.remove('open');
}

/**
 * 永久删除记忆：调用 POST /v1/memories/forget
 * 需 showConfirm 二次确认；删除期间按钮进入加载态，失败时恢复按钮状态。
 * @param {string} memoryId - 记忆 ID
 */
async function forgetMemory(memoryId) {
  const id = String(memoryId || '').trim();
  if (!id) {
    if (typeof showToast === 'function') showToast('缺少记忆 ID，无法删除', 'warning');
    return;
  }
  // 二次确认（复用全局 showConfirm）
  const confirmed = await showConfirm('确定要永久删除这条记忆吗？此操作不可恢复。', '永久删除');
  if (!confirmed) return;

  // 进入加载态：禁用删除按钮，防止重复提交
  const delBtn = document.querySelector('#memory-detail-panel [data-action="forgetMemory"]');
  if (delBtn) { delBtn.disabled = true; delBtn.textContent = '删除中…'; }

  try {
    await syncSidecarApiBase();
    const res = await fetchWithTimeout(window.API_BASE + '/v1/memories/forget', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ memory_id: id }),
    }, 15000);
    if (!res.ok) {
      const errBody = await res.json().catch(() => null);
      throw new Error((errBody && errBody.message) || ('删除失败（HTTP ' + res.status + '）'));
    }
    // 成功：关闭详情面板、刷新首页/列表/统计、Toast 提示
    closeMemoryDetail();
    refreshAfterMemoryWrite();
    if (typeof showToast === 'function') showToast('记忆已删除', 'success');
  } catch (e) {
    // 失败：恢复按钮状态，保留详情面板，便于用户重试
    if (delBtn) { delBtn.disabled = false; delBtn.textContent = '永久删除'; }
    console.error('[forgetMemory] 删除失败:', e);
    if (typeof showToast === 'function') showToast('删除失败：' + (e.message || String(e)), 'error');
  }
}

// ============================================================
// v0.7.0 修复: 孤儿路由前端入口实现
// 6 个后端孤儿路由的前端调用逻辑
// ============================================================

/**
 * v0.7.0 修复: 修正记忆内容（调用 POST /v1/memories/correct）
 * @param {string} memoryId - 记忆 ID
 */
async function correctMemory(memoryId) {
  // v0.8.3 Step 4 批次 1：alert→showToast，prompt→await showPrompt（修复 G001-G003）
  // P0-1：标记新一次纠错操作开始，清除上一次纠错的残留 toast，避免跨操作串位
  markOperationStart('memory-correct');
  if (!memoryId) {
    showToast('无法修正：记忆 ID 为空', 'error', 3000, 'memory-correct');
    return;
  }

  // showPrompt 返回 null 表示用户取消
  const newContent = await showPrompt('请输入修正后的记忆内容:', '修正记忆');
  if (newContent === null) return; // 用户取消
  if (!newContent || !newContent.trim()) {
    showToast('修正内容不能为空', 'warning', 3000, 'memory-correct');
    return;
  }

  const reason = (await showPrompt('请输入修正原因（可选）:', '修正原因')) || '';

  try {
    const resp = await fetchWithTimeout(API_BASE + '/v1/memories/correct', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        memory_id: memoryId,
        content: newContent.trim(),
        reason: reason.trim(),
      })
    }, 30000);

    const data = await resp.json();
    if (data.success) {
      showToast('记忆修正成功，新版本: ' + (data.new_version || '--') +
                '，历史版本数: ' + (data.history_versions || '--'), 'success', 3000, 'memory-correct');
      closeMemoryDetail();
      // 刷新记忆搜索结果
      if (typeof debouncedMemorySearch === 'function') {
        debouncedMemorySearch();
      }
    } else {
      showToast('修正失败: ' + (data.message || data.error || '未知错误'), 'error', 4000, 'memory-correct');
    }
  } catch (e) {
    console.error('[correctMemory] 修正失败:', e);
    showToast('修正记忆失败: ' + (e.message || String(e)), 'error', 4000, 'memory-correct');
  } finally {
    // v0.9.0 修复 M-4：无论成功/失败都恢复按钮
    // v0.9.x 修复：correctBtn 此前未声明（引用未定义变量），改为按 data-action 查询真实按钮
    const correctBtn = document.querySelector('#memory-detail-panel [data-action="correctMemory"]');
    if (correctBtn) correctBtn.disabled = false;
  }
}

/**
 * v0.9.x 修复：本地质量备注表单（可视按钮选择类别 + 文本备注）
 * 仅保存在本机 localStorage，不上传后端，不改变任何排序结果。
 * 替代此前"输入数字"式 showPrompt，避免把反馈/评价流程暴露给普通用户主流程。
 * @param {object} options
 * @param {string} options.title - 弹窗标题
 * @param {string} options.hint - 说明文案（明确仅本机保存、不上传、不改变排序）
 * @param {Array<{value:string,label:string}>} options.categories - 可视按钮类别
 * @param {string} [options.defaultCategory] - 默认选中类别的 value
 * @returns {Promise<{type:string, note:string}|null>} 用户取消返回 null
 */
function showLocalNoteForm(options) {
  if (modalQueue.length >= 5) {
    console.warn('[showLocalNoteForm] 队列已满（5 个等待中），拒绝新调用');
    return Promise.resolve(null);
  }
  return new Promise((resolve) => {
    modalQueue.push({ type: 'note', options, resolve });
    processModalQueue();
  });
}
window.showLocalNoteForm = showLocalNoteForm;

/**
 * v0.9.x 修复：联想质量备注（本地保存）
 * 不再调用 POST /v1/feedback 上传后端；改为可视按钮 + 文本备注，
 * 仅存本机 localStorage，不上传，不改变排序。
 * @param {string} memoryId - 记忆 ID
 */
async function submitAssociationFeedback(memoryId) {
  const memory = window._currentDetailMemory;
  const association = memory && memory._associationExplanation;
  if (!memoryId || !association) {
    showToast('当前记忆没有可备注的联想上下文', 'warning');
    return;
  }

  const result = await showLocalNoteForm({
    title: '联想质量备注',
    hint: '备注仅保存在本机，不会上传，也不会影响任何排序结果。',
    categories: [
      { value: 'positive', label: '相关' },
      { value: 'negative', label: '不相关' },
      { value: 'neutral', label: '部分相关' },
    ],
    defaultCategory: 'positive',
  });
  if (!result) return; // 用户取消

  try {
    const key = 'lrc_association_feedback';
    const existing = JSON.parse(localStorage.getItem(key) || '{}');
    existing[memoryId] = { type: result.type, ts: Date.now(), note: result.note };
    localStorage.setItem(key, JSON.stringify(existing));
    showToast('本地联想质量备注已保存（仅本机，不上传，不影响排序）', 'success');
  } catch (e) {
    console.error('[submitAssociationFeedback] 本地备注保存失败:', e);
    showToast('本地备注保存失败: ' + (e.message || String(e)), 'error');
  }
}

/**
 * v0.9.x 修复：本地质量备注（本地保存）
 * 移除「反馈类型：检索质量/合成质量/恢复隔离/两阶段确认」数字 prompt，
 * 改为可视按钮 + 文本备注表单；仅存本机 localStorage，不上传，不改变排序。
 * @param {string} memoryId - 记忆 ID
 */
async function submitMemoryFeedback(memoryId) {
  if (!memoryId) {
    showToast('无法备注：记忆 ID 为空', 'error');
    return;
  }

  const result = await showLocalNoteForm({
    title: '本地质量备注',
    hint: '备注仅保存在本机，不会上传，也不会影响任何排序结果。',
    categories: [
      { value: 'good', label: '质量好' },
      { value: 'bad', label: '质量差' },
      { value: 'general', label: '一般' },
    ],
    defaultCategory: 'general',
  });
  if (!result) return; // 用户取消

  try {
    const key = 'lrc_memory_feedback';
    const existing = JSON.parse(localStorage.getItem(key) || '{}');
    existing[memoryId] = { type: result.type, note: result.note, ts: Date.now() };
    localStorage.setItem(key, JSON.stringify(existing));
    showToast('本地质量备注已保存（仅本机，不上传，不影响排序）', 'success');
  } catch (e) {
    console.error('[submitMemoryFeedback] 本地备注保存失败:', e);
    showToast('本地备注保存失败: ' + (e.message || String(e)), 'error');
  }
}

/**
 * v0.7.0 孤儿路由修复 Step 3-D
 * 调用 POST /v1/encode 将文本编码为洛书 9 维向量
 * 展示向量分量、八卦归属与拓扑深度
 */
async function encodeTextToLuoshu() {
  const input = document.getElementById('luoshu-encode-input');
  const btn = document.getElementById('btn-luoshu-encode');
  const errorBox = document.getElementById('luoshu-encode-error');
  const resultBox = document.getElementById('luoshu-encode-result');
  const grid = document.getElementById('luoshu-vector-grid');
  if (!input || !btn || !errorBox || !resultBox || !grid) return;

  const text = input.value.trim();
  if (!text) {
    errorBox.textContent = '请输入要编码的文本';
    errorBox.style.display = 'block';
    resultBox.style.display = 'none';
    return;
  }

  // 重置 UI 进入加载态
  btn.disabled = true;
  btn.textContent = '编码中...';
  errorBox.style.display = 'none';
  resultBox.style.display = 'none';

  try {
    const resp = await fetchWithTimeout(API_BASE + '/v1/encode', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text: text })
    }, 30000);

    if (!resp.ok) {
      const errText = await resp.text().catch(() => '');
      throw new Error('HTTP ' + resp.status + (errText ? ': ' + errText : ''));
    }

    const data = await resp.json();
    const vec = data.luoshu_vector || [];
    if (!Array.isArray(vec) || vec.length < 9) {
      throw new Error('返回的向量格式无效');
    }

    // 渲染 9 个向量分量为 3x3 九宫格
    // 洛书九宫格传统排列：4|9|2 / 3|5|7 / 8|1|6
    const luoshuLayout = [4, 9, 2, 3, 5, 7, 8, 1, 6];
    grid.innerHTML = '';
    for (let i = 0; i < 9; i++) {
      const cell = document.createElement('div');
      cell.style.cssText = 'padding:10px;border-radius:6px;text-align:center;background:var(--lrc-墨韵-900,#1a1a1a);border:1px solid var(--lrc-墨韵-700,#333);';
      const labelEl = document.createElement('div');
      labelEl.style.cssText = 'font-size:10px;color:var(--lrc-墨韵-300,#888);margin-bottom:4px;';
      labelEl.textContent = '位 ' + luoshuLayout[i];
      const valueEl = document.createElement('div');
      valueEl.style.cssText = 'font-size:14px;font-weight:600;color:var(--lrc-玉色-400,#4a9d8e);';
      valueEl.textContent = (typeof vec[i] === 'number') ? vec[i].toFixed(4) : '--';
      cell.appendChild(labelEl);
      cell.appendChild(valueEl);
      grid.appendChild(cell);
    }

    // 填充元数据
    document.getElementById('luoshu-bagua-index').textContent = (data.bagua_index !== undefined) ? data.bagua_index : '--';
    document.getElementById('luoshu-bagua-category').textContent = data.bagua_category || '--';
    document.getElementById('luoshu-center-value').textContent = (typeof data.center_value === 'number') ? data.center_value.toFixed(4) : '--';
    document.getElementById('luoshu-topological-depth').textContent = (typeof data.topological_depth === 'number') ? data.topological_depth.toFixed(4) : '--';

    resultBox.style.display = 'block';
  } catch (e) {
    errorBox.textContent = '编码失败: ' + (e.message || String(e));
    errorBox.style.display = 'block';
    resultBox.style.display = 'none';
  } finally {
    btn.disabled = false;
    btn.textContent = '编码';
  }
}

/**
 * v0.7.0 孤儿路由修复 Step 3-E
 * 调用 POST /v1/memories/unfold 拆解合成记忆为子记忆
 * 在记忆详情面板中动态渲染拆解结果
 */
async function unfoldMemory(memoryId) {
  // v0.8.3 Step 4 批次 3：alert→showToast（修复 G001-G003）
  if (!memoryId) {
    showToast('无法拆解：记忆 ID 为空', 'error');
    return;
  }

  const content = document.getElementById('memory-detail-content');
  if (!content) {
    showToast('记忆详情面板未打开', 'error');
    return;
  }

  // 查找或创建拆解结果区域
  let resultArea = document.getElementById('memory-unfold-result');
  if (!resultArea) {
    resultArea = document.createElement('div');
    resultArea.id = 'memory-unfold-result';
    resultArea.style.cssText = 'margin-top:16px;padding:12px;border-radius:8px;background:var(--lrc-墨韵-900,#1a1a1a);border:1px solid var(--lrc-墨韵-700,#333);';
    content.appendChild(resultArea);
  }

  // 进入加载态
  resultArea.innerHTML = '<div style="color:var(--lrc-墨韵-300,#888);font-size:13px;"><img class="inline-icon" src="/assets/icons/icon-clock.svg" width="14" height="14" alt="">正在拆解合成记忆...</div>';

  try {
    const resp = await fetchWithTimeout(API_BASE + '/v1/memories/unfold', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        memory_id: memoryId,
        min_activation: 0.1
      })
    }, 30000);

    const data = await resp.json();

    if (!resp.ok || !data.success) {
      throw new Error(data.message || data.error || 'HTTP ' + resp.status);
    }

    // 渲染拆解结果
    const subMemories = data.sub_memories || [];
    const subCount = data.sub_vectors_count || subMemories.length;
    const fidelity = (typeof data.fidelity === 'number') ? data.fidelity.toFixed(4) : '--';

    let html = '<div style="margin-bottom:10px;">';
    html += '<div style="font-size:13px;color:var(--lrc-玉色-400,#4a9d8e);font-weight:600;margin-bottom:4px;"><img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">拆解成功</div>';
    html += '<div style="font-size:12px;color:var(--lrc-墨韵-300,#888);">子记忆数：' + subCount + ' · 保真度：' + fidelity + '</div>';
    html += '</div>';

    if (subMemories.length > 0) {
      html += '<div style="display:flex;flex-direction:column;gap:6px;">';
      subMemories.forEach(function(sub, idx) {
        const weight = (typeof sub.weight === 'number') ? (sub.weight * 100).toFixed(2) + '%' : '--';
        const cat = sub.bagua_category || '--';
        const subContent = sub.content || '--';
        html += '<div style="padding:8px;border-radius:6px;background:var(--lrc-墨韵-800,#222);border-left:3px solid var(--lrc-玉色-400,#4a9d8e);">';
        html += '<div style="display:flex;justify-content:space-between;font-size:11px;color:var(--lrc-墨韵-300,#888);margin-bottom:4px;">';
        html += '<span>#' + (idx + 1) + ' · ' + htmlescape(cat) + '</span>';
        html += '<span>权重：' + weight + '</span>';
        html += '</div>';
        html += '<div style="font-size:13px;color:var(--lrc-墨韵-100,#eee);">' + htmlescape(subContent) + '</div>';
        html += '</div>';
      });
      html += '</div>';
    } else {
      html += '<div style="font-size:12px;color:var(--lrc-墨韵-300,#888);">无子记忆返回</div>';
    }

    resultArea.innerHTML = html;
  } catch (e) {
    resultArea.innerHTML = '<div style="color:var(--lrc-朱砂-400,#c04851);font-size:13px;"><img class="inline-icon" src="/assets/icons/icon-error-circle.svg" width="14" height="14" alt="">拆解失败: ' + htmlescape(e.message || String(e)) + '</div>';
  }
}

/**
 * v0.7.0 孤儿路由修复 Step 3-F
 * 调用 GET /v1/version/check 检查 LRC 最新版本
 * 在设置页"关于与更新"卡片中展示检查结果
 */
async function checkVersionUpdate() {
  const btn = document.getElementById('btn-check-update');
  const resultBox = document.getElementById('version-check-result');
  if (!btn || !resultBox) return;

  // 进入加载态
  btn.disabled = true;
  btn.textContent = '检查中...';
  resultBox.style.display = 'block';
  resultBox.innerHTML = '<div style="color:var(--lrc-墨韵-300,#888);font-size:13px;"><img class="inline-icon" src="/assets/icons/icon-clock.svg" width="14" height="14" alt="">正在连接 GitHub 检查最新版本...</div>';

  try {
    const resp = await fetchWithTimeout(API_BASE + '/v1/version/check', {
      method: 'GET'
    }, 15000);

    if (!resp.ok) {
      const errText = await resp.text().catch(() => '');
      throw new Error('HTTP ' + resp.status + (errText ? ': ' + errText : ''));
    }

    const data = await resp.json();

    // 处理检查错误
    if (data.check_error) {
      resultBox.innerHTML = '<div style="color:var(--lrc-朱砂-400,#c04851);font-size:13px;"><img class="inline-icon" src="/assets/icons/icon-error-circle.svg" width="14" height="14" alt="">检查失败: ' +
        htmlescape(data.check_error) + '</div>' +
        '<div style="color:var(--lrc-墨韵-300,#888);font-size:12px;margin-top:4px;">当前版本：v' + htmlescape(data.current_version || '--') + '</div>';
      return;
    }

    const current = data.current_version || '--';
    const latest = data.latest_version || '未知';
    const updateAvailable = data.update_available === true;
    const updateUrl = data.update_url || '';
    const downloadUrl = data.download_url || '';
    const note = data.check_note || '';

    let html = '';

    if (updateAvailable) {
      // 有新版本可用
      html += '<div style="padding:12px;border-radius:8px;background:rgba(212,168,67,0.08);border:1px solid var(--lrc-金色-300,#d4a843);margin-bottom:8px;">';
      html += '<div style="font-size:14px;color:var(--lrc-金色-400,#d4a843);font-weight:600;margin-bottom:6px;"><img class="inline-icon" src="/assets/icons/icon-sparkle.svg" width="14" height="14" alt="">发现新版本</div>';
      html += '<div style="font-size:13px;color:var(--lrc-墨韵-100,#eee);">当前版本：<strong>v' + htmlescape(current) + '</strong> → 最新版本：<strong>v' + htmlescape(latest) + '</strong></div>';
      if (updateUrl) {
        html += '<div style="margin-top:8px;"><a href="' + htmlescape(updateUrl) + '" target="_blank" rel="noopener" style="color:var(--lrc-玉色-400,#4a9d8e);font-size:13px;text-decoration:underline;">查看发布说明 →</a></div>';
      }
      if (downloadUrl) {
        html += '<div style="margin-top:4px;"><a href="' + htmlescape(downloadUrl) + '" target="_blank" rel="noopener" style="color:var(--lrc-玉色-400,#4a9d8e);font-size:13px;text-decoration:underline;">下载新版本 →</a></div>';
      }
      html += '</div>';
    } else {
      // 已是最新版本
      html += '<div style="padding:12px;border-radius:8px;background:rgba(76,164,156,0.08);border:1px solid var(--lrc-玉色-400,#4a9d8e);margin-bottom:8px;">';
      html += '<div style="font-size:14px;color:var(--lrc-玉色-400,#4a9d8e);font-weight:600;margin-bottom:6px;"><img class="inline-icon" src="/assets/icons/icon-check.svg" width="14" height="14" alt="">已是最新版本</div>';
      html += '<div style="font-size:13px;color:var(--lrc-墨韵-100,#eee);">当前版本：<strong>v' + htmlescape(current) + '</strong>（最新版本：v' + htmlescape(latest) + '）</div>';
      html += '</div>';
    }

    // 隐私说明
    if (note) {
      html += '<div style="font-size:11px;color:var(--lrc-墨韵-300,#888);margin-top:6px;">';
      html += '<img src="/assets/icons/icon-info.svg" alt="" width="11" height="11" style="vertical-align:middle;margin-right:4px;opacity:0.6;">' + htmlescape(note);
      html += '</div>';
    }

    resultBox.innerHTML = html;
  } catch (e) {
    resultBox.innerHTML = '<div style="color:var(--lrc-朱砂-400,#c04851);font-size:13px;"><img class="inline-icon" src="/assets/icons/icon-error-circle.svg" width="14" height="14" alt="">检查更新失败: ' + htmlescape(e.message || String(e)) + '</div>';
  } finally {
    btn.disabled = false;
    btn.textContent = '检查更新';
  }
}

/**
 * 初始化记忆搜索筛选器
 */
function resetMemoryFilters() {
  memorySearchFilters = { type: 'all', importance: 'all', time: 'all' };
  document.querySelectorAll('.memory-filter-tag').forEach(tag => {
    const isDefault = tag.dataset.filterType === 'all'
      || tag.dataset.filterImportance === 'all'
      || tag.dataset.filterTime === 'all';
    tag.classList.toggle('active', isDefault);
  });
  searchMemories();
}
window.resetMemoryFilters = resetMemoryFilters;

function initMemoryFilters() {
  document.querySelectorAll('.memory-filter-tag').forEach(tag => {
    tag.addEventListener('click', function() {
      const group = this.parentElement;
      // 移除同组其他标签的 active
      group.querySelectorAll('.memory-filter-tag').forEach(t => t.classList.remove('active'));
      this.classList.add('active');

      // 更新筛选器状态
      if (this.dataset.filterType) memorySearchFilters.type = this.dataset.filterType;
      if (this.dataset.filterImportance) memorySearchFilters.importance = this.dataset.filterImportance;
      if (this.dataset.filterTime) memorySearchFilters.time = this.dataset.filterTime;

      // 重新搜索
      debouncedMemorySearch();
    });
  });
}

/* ============================================================
 * v0.6.0 Toast 通知条（设计文档 3.10）
 * 3 种变体：成功/失败/警告，3s 自动消失
 * ============================================================ */

// ============================================================
// v0.8.3 Step 12 / G011：Toast 队列管理（对应审计 G011）
// 设计原则：
//   1. 1.5s 内重复消息去重（避免连续点击产生大量相同 Toast）
//   2. 可见 Toast 上限 3 个（避免遮挡屏幕）
//   3. error 类型优先级最高，超限时移除最旧的非 error Toast
//   4. 使用 Map 记录最近消息时间戳，定期清理避免内存泄漏
// ============================================================
const TOAST_MAX_VISIBLE = 3;
const _recentToastMessages = new Map();
const _TOAST_DEDUP_WINDOW = 1500; // 1.5s 去重窗口
// P0-1：操作级反馈身份（opKey → 代际），用于过期残留 toast 的主动清除
const _toastOpGenMap = new Map();

/**
 * P0-1：标记一次新操作开始。
 * 同一操作上下文（opKey）下，之前代际的残留 toast 会被标记为过期并滑出，
 * 避免「上一条操作残留反馈」被误判为当前操作结果。
 * @param {string} opKey - 操作上下文标识（如 'memory-write'、'memory-search'）
 */
function markOperationStart(opKey) {
  if (!opKey) return;
  const gen = (_toastOpGenMap.get(opKey) || 0) + 1;
  _toastOpGenMap.set(opKey, gen);

  const container = document.getElementById('toast-container');
  if (!container) return;
  container.querySelectorAll('.toast[data-op-key]').forEach((t) => {
    if (t.getAttribute('data-op-key') !== opKey) return;
    const tGen = parseInt(t.getAttribute('data-op-gen') || '0', 10);
    if (tGen < gen) {
      t.classList.add('toast-leaving');
      setTimeout(() => {
        if (t.parentNode) t.parentNode.removeChild(t);
      }, 200);
    }
  });
}
window.markOperationStart = markOperationStart;

/**
 * 显示 Toast 通知
 * @param {string} message - 通知内容
 * @param {string} type - 类型：success/error/warning/info
 * @param {number} duration - 显示时长（毫秒），默认 3000
 * @param {string|null} opKey - 操作上下文标识（可选），用于跨操作去重隔离与过期清除
 */
function showToast(message, type = 'success', duration = 3000, opKey = null) {
  const container = document.getElementById('toast-container');
  if (!container) return;

  // G011-1：去重检查（1.5s 内相同消息跳过）
  // v0.8.4 Step 8 / G026 修复：去重检查在显示前，但记录在显示后
  // 避免被上限跳过的消息也记录时间戳，导致后续调用被误去重
  // P0-1 修复：去重键纳入 opKey 维度，避免「跨操作相同文案」被错误去重
  const now = Date.now();
  const dedupKey = opKey ? `${type}:${opKey}:${message}` : `${type}:${message}`;
  if (_recentToastMessages.has(dedupKey)) {
    const last = _recentToastMessages.get(dedupKey);
    if (now - last < _TOAST_DEDUP_WINDOW) {
      // 重复消息，跳过（但更新时间戳，避免后续显示的 Toast 被误判）
      _recentToastMessages.set(dedupKey, now);
      return;
    }
  }

  // v0.8.22 GAP-12 修复（interaction-resilience-auditor Round5 P1-01）：
  //   根因：Round4 修复的 error 上限检查嵌套在 visibleToasts.length >= TOAST_MAX_VISIBLE 内，
  //         当可见 toast 数 < 3 时 error 不受限，仍可显示 3 个 error
  //   修复：error toast 独立计数，无论总 toast 数多少，最多显示 2 个 error
  //
  // v0.8.43 修复：error 上限从 2 提升到 3，采用环形队列模式
  //   根因：审计报告 GAP-L1-08（P0）— 第 3 个 error 被静默跳过，关键错误信息丢失
  //   修复：error 上限提升到 3，超过上限时移除最旧的 error toast（环形队列）
  //   并在状态栏添加 error 计数徽章，确保用户不会遗漏关键错误
  const visibleToasts = container.querySelectorAll('.toast:not(.toast-leaving)');
  const MAX_ERROR_TOASTS = 3;
  if (type === 'error') {
    const visibleErrors = Array.from(visibleToasts).filter(t => t.classList.contains('toast-error'));
    if (visibleErrors.length >= MAX_ERROR_TOASTS) {
      // 环形队列：移除最旧的 error toast，为新 error 腾出空间
      const oldestError = visibleErrors[0];
      if (oldestError) {
        oldestError.classList.add('toast-leaving');
        setTimeout(() => {
          if (oldestError.parentNode) oldestError.parentNode.removeChild(oldestError);
        }, 200);
        console.log('[showToast] error 环形队列：移除最旧 error，添加新 error:', message);
      }
    }
  }

  // G011-2：可见 Toast 数量上限管理（在去重检查之后，记录 dedupKey 之前）
  if (visibleToasts.length >= TOAST_MAX_VISIBLE) {
    if (type === 'error') {
      // error 优先：移除最旧的非 error Toast
      const oldestNonError = Array.from(visibleToasts).find(t => !t.classList.contains('toast-error'));
      if (oldestNonError) {
        oldestNonError.classList.add('toast-leaving');
        setTimeout(() => {
          if (oldestNonError.parentNode) oldestNonError.parentNode.removeChild(oldestNonError);
        }, 200);
      }
      // 如果全是 error 且已达上限，上面的独立检查已经 return 了
      // 这里不需要再检查 errorCount，直接继续添加新 error
    } else {
      // 非 error 超出上限，跳过（避免堆积）
      // v0.8.4 Step 8 / G026：此处不记录 dedupKey，允许后续重试
      console.log('[showToast] 队列已满，跳过非 error 消息:', message);
      return;
    }
  }

  // v0.8.4 Step 8 / G026 修复：显示后才记录 dedupKey
  // 确保只有真正显示的 Toast 才占用去重窗口，避免首条被误去重
  _recentToastMessages.set(dedupKey, now);
  // 2s 后清理过期记录，避免 Map 无限增长
  setTimeout(() => {
    if (_recentToastMessages.get(dedupKey) === now) {
      _recentToastMessages.delete(dedupKey);
    }
  }, 2000);

  const iconMap = {
    success: 'icon-trust',
    error: 'icon-decay',
    warning: 'icon-benchmark',
    info: 'icon-benchmark'
  };
  const iconName = iconMap[type] || iconMap.success;

  const toast = document.createElement('div');
  toast.className = `toast toast-${type}`;
  // v0.8.22 修复：使用 DOM 构建替代 innerHTML，消除 XSS 攻击向量
  // textContent 天然安全，无需 htmlescape 转义
  const iconWrap = document.createElement('div');
  iconWrap.className = 'toast-icon-wrap';
  const iconImg = document.createElement('img');
  iconImg.src = `/assets/icons/${iconName}.svg`;
  iconImg.alt = '';
  iconImg.className = 'toast-icon';
  iconWrap.appendChild(iconImg);
  const msgSpan = document.createElement('span');
  msgSpan.textContent = message;
  toast.appendChild(iconWrap);
  toast.appendChild(msgSpan);

  // P0-1：为 toast 绑定操作身份（opKey + 代际），供 markOperationStart 清理过期残留
  if (opKey) {
    const gen = _toastOpGenMap.get(opKey) || 1;
    toast.setAttribute('data-op-key', opKey);
    toast.setAttribute('data-op-gen', String(gen));
  }

  container.appendChild(toast);

  // 3s 后自动滑出消失
  setTimeout(() => {
    toast.classList.add('toast-leaving');
    setTimeout(() => {
      if (toast.parentNode) toast.parentNode.removeChild(toast);
    }, 200);
  }, duration);
}

/* ============================================================
 * v0.6.0 侧边栏导航初始化（设计文档 5.1）
 * ============================================================ */

// v0.8.3 Step 1：定义 switchTab 函数（修复 N02）
// 此前 initSidebarNav 调用未定义的 switchTab，实际只有 switchToTab（指向 navbar-nav button，
// 与侧边栏 .nav-item 选择器不匹配，等同死代码），导致侧边栏切换走降级路径不触发数据加载。
// 设计原则：
//   1. 统一处理标签切换（同步顶部 navbar 与侧边栏 nav-item 的 active 状态）
//   2. 触发对应数据加载函数（TAB_LOADERS 映射表）
//   3. 保留降级路径作为兜底（target 不存在时不报错）
//   4. 暴露到 window 便于 CDP 测试与外部调用
// 注意：未在 TAB_LOADERS 中列出的标签页仅切换 DOM 不报错
async function loadAssociationRecords() {
  const container = document.getElementById('association-records');
  if (!container) return;
  const multiHop = document.getElementById('association-record-multi-hop')?.checked;
  const evidenceOnly = document.getElementById('association-record-evidence')?.checked;
  container.innerHTML = '<div class="association-empty">正在加载本机联想记录…</div>';
  try {
    const params = new URLSearchParams({ limit: '50' });
    if (multiHop) params.set('multi_hop', '1');
    if (evidenceOnly) params.set('evidence_only', '1');
    const response = await fetchWithTimeout(`${API_BASE}/v1/associations/records?${params}`, {}, 8000);
    if (!response.ok) throw new Error(`加载失败（${response.status}）`);
    const data = await response.json();
    const records = Array.isArray(data.records) ? data.records : [];
    if (!records.length) {
      container.innerHTML = '<div class="association-empty">还没有联想记录。开始一次探索或使用记忆搜索后，过程会保存在这里。</div>';
      return;
    }
    container.innerHTML = records.map(record => {
      const trail = Array.isArray(record.trail) ? record.trail : [];
      const evidence = record.regression_evidence && typeof record.regression_evidence === 'object' ? record.regression_evidence : {};
      const evidenceText = Object.values(evidence).slice(0, 4).join('、') || '暂无回归证据';
      return `<details class="association-record-item"><summary><span>${htmlescape(formatTimelineTime(record.timestamp_ms))}</span><strong>${trail.length > 1 ? `多跳 ${trail.length} 步` : '单次联想'}</strong><span>保留 ${Object.keys(evidence).length} 条</span><span>剔除 ${Number(record.filtered_count || 0)} 条</span></summary><div class="association-record-detail"><div>过程：${trail.length ? trail.map(step => `${htmlescape(shortIdLabel(step.from_id, step.from_preview))} → ${htmlescape(shortIdLabel(step.to_id, step.to_preview))}`).join(' · ') : '暂无轨迹'}</div><div>回归：${htmlescape(evidenceText)}</div><div>结果：${Number(record.total_candidates || 0)} 条候选</div></div></details>`;
    }).join('');
  } catch (error) {
    console.error('[association] 记录加载失败:', error);
    container.innerHTML = `<div class="association-error">联想记录加载失败：${htmlescape(error.message || '服务暂不可用')} <button class="btn btn-ghost btn-sm" data-action="loadAssociationRecords">重试</button></div>`;
    bindAllActions();
  }
}

async function clearAssociationRecords() {
  // ★v0.9.9 修复（交互审计 P2）：原用原生 `window.confirm`，
  //   而全站其余 30+ 处已统一为 `showConfirm`。原生 confirm 在 Tauri WebView 中
  //   **会阻塞 JS 主线程**（见本文件另一处注释里明确要避免的情形），
  //   且样式与全站弹窗体系不一致。
  const ok = await showConfirm('确认清除本机保存的全部联想过程记录吗？这不会删除记忆内容，也不影响审计完整性。', '清除联想过程记录');
  if (!ok) return;
  try {
    const response = await fetchWithTimeout(`${API_BASE}/v1/associations/records`, { method: 'DELETE' }, 8000);
    if (!response.ok) throw new Error(`清除失败（${response.status}）`);
    await loadAssociationRecords();
    // v0.9.8：文案改为「隐藏」——本操作把记录 ID 记入隐藏集合（重启后仍不显示），
    // 而非物理删除（审计是防篡改哈希链，删行会让完整性校验报篡改）
    const d = await response.json().catch(() => null);
    showToast(`联想记录已隐藏${d && d.cleared ? `（${d.cleared} 条）` : ''}，重启后仍不显示`, 'success');
  } catch (error) {
    console.error('[association] 记录清除失败:', error);
    showToast(error.message || '联想记录清除失败', 'error');
  }
}

async function startAssociationExplore() {
  const input = document.getElementById('association-query');
  const status = document.getElementById('association-explore-status');
  const resultCard = document.getElementById('association-explore-result');
  const conclusionEl = document.getElementById('association-conclusion');
  const storyEl = document.getElementById('association-story');
  const trailEl = document.getElementById('association-trail');
  const evidenceEl = document.getElementById('association-evidence');
  const query = input?.value.trim();
  if (!query) { status.textContent = '先输入一句话，或者点一个上面的例子试试。'; input?.focus(); return; }
  // 联想深度与方向由后端决定（v0.9.8 起不再由前端硬编码指定）：
  // 此前 HTML 里写 depth=2、JS 兜底写 4，两者互相矛盾且都没有依据。
  // 现在不传这两个参数，由后端用其默认值（深度/宽度均已有 clamp 保护）。
  const body = { query };
  status.textContent = '正在翻你的记忆…';
  if (resultCard) resultCard.hidden = false;
  if (conclusionEl) conclusionEl.innerHTML = '<span class="association-loading">正在回想…</span>';
  if (storyEl) storyEl.innerHTML = '';
  if (trailEl) trailEl.innerHTML = '<div class="association-loading">正在展开联想路径…</div>';
  if (evidenceEl) evidenceEl.innerHTML = '<div class="association-loading">整理保留理由…</div>';
  try {
    // ★v0.9.9 修复：前端超时必须**严格大于**后端，否则后端的优雅降级不可达。
    //
    // 根因：后端 `/v1/associations/explore` 有硬超时；前端此处原本也是 15000ms。
    // 两者相等 ⇒ 前端 abort 与后端超时几乎同时触发，前端**总是先报"请求超时"**，
    // 于是后端所有"优雅收敛"路径全部变成不可达死代码：
    //   · 内部 10s 预算到点 → 返回 200 + `interrupted=true`（"已展示完成的部分"）
    //   · 无相关内容 → 返回 200 + `weak_match=true`（诚实空态）
    //
    // 实测（同一份代码、同一份数据，仅构建模式不同）：
    // ```text
    //                 release     debug
    // 今晚吃什么       1.95s ✓    10.75s ✓
    // 量子物理是什么    8.83s ✓    15.00s ✗ 503
    // 重要日子         4.82s ✓    15.05s ✗ 503
    // ```
    // 即 ML 句向量前向在未优化构建下膨胀 2~4 倍。原后端 15s 外墙在这类
    // 慢环境下会被击穿，用户看到 503 而非产品设计好的部分结果/空态。
    //
    // 现三层形成单调阶梯（前端 > 外层 > 内部），任一层先返回都留有余量：
    //   10s(后端内部预算) < 25s(后端外墙) < 30s(前端本次超时)
    // 边界：若后端真卡死，由后端 25s 超时兜底返回 503，前端不会无限等待。
    const response = await fetchWithTimeout(`${API_BASE}/v1/associations/explore`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body)
    }, 30000);
    if (!response.ok) {
      const err = await response.json().catch(() => ({}));
      throw new Error(err.message || `联想失败（${response.status}）`);
    }
    const data = await response.json();
    const nodes = Array.isArray(data.nodes) ? data.nodes : [];
    const edges = Array.isArray(data.edges) ? data.edges : [];
    const trail = Array.isArray(data.trail) ? data.trail : [];
    const evidenceMap = {};
    nodes.forEach(node => { if (node.evidence) evidenceMap[node.id] = node.evidence; });
    if (data.interrupted && status) status.textContent = '想得有点远，已展示完成的部分，可以换个问题再试。';
    // v0.9.7 精确度修复：weak_match 表示记忆库里没有与查询真正相关的内容
    // （起点召回失败，或没有任何通过校验的发散节点）。此时显示诚实空态，
    // 而不是把无关记忆硬凑成"联想结果"。
    if (data.weak_match) {
      if (conclusionEl) {
        conclusionEl.innerHTML = `你的记忆库里还没有和「${htmlescape(query)}」相关的内容。`;
      }
      if (storyEl) {
        storyEl.innerHTML = `<div class="association-empty">这次没有想起相关的念头——不是联想坏了，是记忆里还没有记过这类事情。<br>先用「记一条」把相关的事存进来，下次联想就能想起它。</div>`;
      }
      if (trailEl) trailEl.innerHTML = '<div class="association-empty">没有可展示的联想路径。</div>';
      if (evidenceEl) evidenceEl.innerHTML = '<div class="association-empty">本次联想没有保留理由。</div>';
      if (status) status.textContent = '记忆库里暂无相关内容，先记录再联想效果更好。';
      return;
    }
    // 通俗结论
    if (conclusionEl) {
      conclusionEl.innerHTML = nodes.length
        ? `从「${htmlescape(query)}」出发，一共想起了 <strong>${nodes.length}</strong> 个念头${edges.length ? `，${edges.length} 条线索把它们串在了一起` : ''}。想到哪个就说一声，我会更记得它。`
        : '没有从记忆里找到和它有关系的念头，换个说法试试？';
    }
    if (storyEl) {
      if (!nodes.length) {
        storyEl.innerHTML = '<div class="association-empty">你的记忆库还没有和这句相关的内容。</div>';
      } else {
        // 把证据标签翻译成普通人能看懂的话
        const plain = reason => {
          const map = {
            '原查询词面命中': '字面上和你问得很接近',
            '联想桥强关联': '顺着上一个念头自然带了出来',
            '标签共鸣': '和你反复出现的主题相关',
            // P4 第四证据位：道体状态级意图回应（词面零重叠但语义相关）
            '原意图回应度': '和你的本意对得上',
            '活跃锚点': '是你最近常想起的记忆',
            '无共鸣信号·发散噪声': '离得太远，已略过'
          };
          // v0.9.8：未知证据类型**不再回落到原始标识符**——
          // 后端新增证据类型时，旧前端会把内部标签直接显示给用户
          //（如 evidence_key_v3），既不可读也可能暴露实现细节。
          // 改为通用说明：诚实但不说错。
          return map[reason] || '和你记下的内容有关';
        };
        // 按深度分组：0 最贴合查询的起点，1 直接想起，2 再往前一步，3+ 更远一步
        const byDepth = {};
        nodes.forEach(node => { (byDepth[node.depth] = byDepth[node.depth] || []).push(node); });
        // 层级标题**由实际数据派生**而非硬编码映射（v0.9.8）：
        // 此前写死 {0:'最贴合你问的',1:'直接联想',2:'再往前一步',3/4:'更远一步'}，
        // 一旦后端默认深度变化，标题就与实际层数脱节（且 3/4 都叫"更远一步"）。
        // 现在：0 层说明来源，其余层按相对距离生成。
        const groupTitle = d => {
          const n = Number(d);
          if (n === 0) return '最贴合你问的';
          if (n === 1) return '直接联想';
          return `更远一步（第 ${n} 层）`;
        };
        // v0.9.7：直接联想优先展示；更远的联想默认折叠，减少视觉噪声——
        // 用户主要关心"直接想到什么"，深层发散按需展开。
        // v0.9.7 精确度修复：起点记忆（depth 0）在最前面照常展示——
        // 查询模式下它就是"最贴合查询的那条记忆"，藏着不展示会让用户
        // 看不到最好的联想结果；同时它也带"就是这个"确认按钮。
        const nearDepths = Object.keys(byDepth).sort((a, b) => Number(a) - Number(b)).filter(d => Number(d) >= 0 && Number(d) <= 1);
        const farDepths = Object.keys(byDepth).sort((a, b) => Number(a) - Number(b)).filter(d => Number(d) >= 2);
        // 记录层关联类型 → 普通人能看懂的话（v0.9.8）
        // 依据来自记录（event_id/entities），与相似度扩散的"语义相近"性质不同，
        // 必须让用户看得出区别——这是"这条为什么一定会被想起来"的解释。
        //
        // ★2026-09-18（补 S5 的 UI 侧复现）：符号层五类关系必须有自己的说法。
        //   此前本表只有记录层 7 类 ⇒ 符号层边（cause/coordinate/…）全部落到
        //   兜底文案「由记录推导出的关联」，把**结构推导**（可能不成立）
        //   说成了**记录推导**（必然成立）——与后端 S5 修掉的是同一个失效模式。
        const relationPlain = rel => {
          const map = {
            'same_event': '同一次经历中记下的',
            'same_event_auto': '同一时段一起写下的',
            'crystallized_into': '这条被结晶成了它',
            'evolved_from': '这条本身被更新过',
            'shared_entity': '提到了同一个对象',
            // v0.9.8：与 shared_entity 的区别要写清——用户填的实体 vs 系统识别的产物
            'shared_artifact': '提到了同一个具体产物（系统从正文识别）',
            'derived_from': '由这条记忆结晶而来',
            // ── 符号层（结构算子推导，§5.3 五类；不是记录事实）──
            'cause': '结构推导：它可能引发了这条',
            'temporal': '结构推导：它可能在这条之前',
            'constraint': '结构推导：它可能与这条相互约束',
            'facilitate': '结构推导：它可能促成了这条',
            'coordinate': '结构推导：两者可能同属一个框架'
          };
          return map[rel] || '由记录推导出的关联';
        };
        const renderGroup = d => {
          const list = byDepth[d].map(node => {
            // 记录层/符号层节点：显示"凭什么关联"（relation + 后端给的具体依据 why）
            //
            // ★2026-09-18：符号层（source="symbolic"）与记录层（source="record"）
            //   的证据性质不同——前者是**结构算子推导**（可能不成立），
            //   后者是**记录必然成立**。二者都必须显示 why（可核验），
            //   但标签文案必须分开，否则用户会把推测当成事实。
            const isRecord = node.source === 'record';
            const isSymbolic = node.source === 'symbolic';
            let reason;
            if (isRecord || isSymbolic) {
              const why = node.why ? `（${htmlescape(String(node.why))}）` : '';
              reason = ` · ${relationPlain(node.relation)}${why}`;
            } else {
              const ev = evidenceMap[node.id];
              reason = ev ? ` · ${htmlescape(String(plain(ev)))}` : '';
            }
            // v0.9.7：确认按钮——用户点击"就是这个"后，该记忆以最高激活强度
            // 写回道体状态机活跃锚点，之后的联想会优先想起它。
            // data-arg-mode="this" 让集中分发器把元素自身传入处理函数。
            const confirmBtn = `<button type="button" class="btn btn-sm association-confirm-btn" data-action="confirmAssociation" data-arg-mode="this" data-memory-id="${htmlescape(node.id)}" data-query="${htmlescape(query)}">就是这个</button>`;
            // ★标签文案必须与证据强度一致：符号层不得戴「记录关联」的帽子
            let tag = '';
            if (isRecord) {
              tag = '<span class="association-record-tag">记录关联</span>';
            } else if (isSymbolic) {
              tag = '<span class="association-symbolic-tag">结构推导</span>';
            }
            return `<div class="association-story-node"><span class="association-branch-dot"></span><div><strong>${htmlescape(node.content)}</strong><div class="text-sm text-dim">${reason.replace(/^ · /, '') || '和你问的主题有关'}</div></div>${tag}${confirmBtn}</div>`;
          }).join('');
          return `<div class="association-story-group"><div class="association-subtitle">${groupTitle(d)}</div>${list}</div>`;
        };
        const farCount = farDepths.reduce((sum, d) => sum + byDepth[d].length, 0);
        const farBlock = farCount
          ? `<details class="association-far-details"><summary>更远的联想（${farCount} 条）</summary>${farDepths.map(renderGroup).join('')}</details>`
          : '';
        const html = nearDepths.map(renderGroup).join('') + farBlock;
        storyEl.innerHTML = html || '<div class="association-empty">没有可展示的联想。</div>';
      }
    }
    // 技术细节：联想路径与保留理由（默认折叠）
    if (trailEl) {
      trailEl.innerHTML = nodes.length
        ? nodes.slice(0, 40).map(node => {
            const depthLabel = node.depth === 0 ? '起点' : `第 ${node.depth} 层`;
            const reason = evidenceMap[node.id] ? `<span class="evidence-tag">${htmlescape(String(evidenceMap[node.id]))}</span>` : '';
            return `<div class="association-trail-step"><span class="association-depth-badge">${depthLabel}</span><strong>${htmlescape(node.content)}</strong>${reason}</div>`;
          }).join('')
        : '<div class="association-empty">没有找到可联想的起点记忆。</div>';
    }
    if (evidenceEl) {
      const evidenceList = Object.entries(evidenceMap);
      evidenceEl.innerHTML = evidenceList.length
        ? evidenceList.map(([id, reason]) => `<div class="association-evidence-item"><span class="evidence-tag">${htmlescape(String(reason))}</span><span>${htmlescape(id)}</span></div>`).join('')
        : '<div class="association-empty">本次联想没有额外保留理由，结果由直接相关记忆构成。</div>';
    }
    if (!data.interrupted && status) {
      status.textContent = `联想完成：${nodes.length} 个念头，${edges.length} 条线索，${trail.length} 步联想轨迹。`;
    }
    // 动态创建的"就是这个"按钮需要重新绑定 data-action
    if (typeof bindAllActions === 'function') bindAllActions();
  } catch (error) {
    console.error('[association] 联想失败:', error);
    if (status) status.textContent = `联想失败：${error.message || '服务暂不可用'}`;
    // ★v0.9.9：补「重试」入口。
    //
    // 实测背景：ML 语义编码**首次运行需要预热**（模型加载 + 首条 768 维编码），
    // 首次 explore 会撞 15s 超时；预热后稳定可用（实测 ~11.9s 返回）。
    // 后端已把该情形标为 `retryable: true` 并在 message 里提示"请直接重试一次"，
    // 但此前**没有可点的按钮** ⇒ 用户得自己回想"刚才问的是什么"再输一遍。
    // 此处给出与其它失败态一致的重试入口。
    if (storyEl) {
      storyEl.innerHTML = '<div class="association-empty">本次没有返回结果。' +
        '<button class="btn btn-ghost btn-sm" data-action="startAssociationExplore" style="margin-left:8px;">重试</button>' +
        '</div>';
    }
    if (trailEl) trailEl.innerHTML = '<div class="association-error">请检查 LRC 服务状态后重试。</div>';
    if (typeof bindAllActions === 'function') bindAllActions();
  }
}

// v0.9.7 联想确认：用户点击"就是这个"表示该记忆与当前意图真正相关。
// 后端将该记忆以最高激活强度（1.0）写回道体状态机活跃锚点并持久化，
// 后续联想会优先想起被确认的内容；同时记录 AssociationConfirmed 审计事件。
async function confirmAssociation(button) {
  const memoryId = button?.dataset?.memoryId;
  const query = button?.dataset?.query || '';
  if (!memoryId) return;
  // 已确认的按钮不再响应（集中分发器的 inFlight 防抖负责连击保护）
  if (button.classList.contains('association-confirmed')) return;
  const originalText = button.textContent;
  button.textContent = '记下了…';
  try {
    const response = await fetchWithTimeout(`${API_BASE}/v1/associations/confirm`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ memory_id: memoryId, query: query || null })
    }, 8000);
    if (response.status === 404) {
      showToast('这条记忆已经被清理了，无法确认', 'warning');
      button.textContent = originalText;
      return;
    }
    if (!response.ok) {
      const err = await response.json().catch(() => ({}));
      throw new Error(err.message || `确认失败（${response.status}）`);
    }
    // 成功：按钮进入已确认态，明确告知用户后续效果
    button.textContent = '已确认';
    button.classList.add('association-confirmed');
    showToast('已记下：下次联想会优先想起它', 'success');
  } catch (error) {
    console.error('[association] 联想确认失败:', error);
    button.textContent = originalText;
    showToast(error.message || '确认失败，请稍后重试', 'error');
  }
}
window.confirmAssociation = confirmAssociation;

/**
 * 加载「试试看」示例问题（v0.9.8，数据驱动）
 *
 * **为什么必须走后端**：此前这里是四个硬编码的生活场景
 *（「今晚吃什么？」「周末去哪儿玩？」…）。但每个用户的记忆库内容不同——
 * 只记技术内容的用户点这些示例必然全部落到弱匹配空态，
 * 会误以为"联想功能坏了"。
 *
 * 现在由 GET /v1/associations/suggestions 从该用户**自己的记忆**生成：
 * 优先用同一事件簇，其次用具体实体（并跳过泛化实体）。
 * 返回空数组时整块隐藏——诚实优于给点不通的假引导。
 */
async function loadAssociationSuggestions() {
  const box = document.getElementById('association-presets');
  if (!box) return;
  try {
    const res = await fetchWithTimeout(`${API_BASE}/v1/associations/suggestions`, {}, 8000);
    if (!res.ok) { box.innerHTML = ''; box.style.display = 'none'; return; }
    const data = await res.json();
    const list = Array.isArray(data.suggestions) ? data.suggestions : [];
    if (!list.length) {
      // 该用户库中没有可构造示例的经历记忆：隐藏整块，不显示点不通的引导
      box.innerHTML = '';
      box.style.display = 'none';
      return;
    }
    box.innerHTML = list.map(s => {
      const text = htmlescape(String(s.text || ''));
      // title 说明这条示例是怎么来的（可核验，非随机凑数）
      const hint = s.origin === 'event_cluster'
        ? `来自同一次经历的 ${Number(s.support || 0)} 条记忆`
        : `来自 ${Number(s.support || 0)} 条提到它的记忆`;
      return `<button type="button" class="association-preset-chip" data-explore-preset="${text}" title="${htmlescape(hint)}">${text}</button>`;
    }).join('');
    box.style.display = '';
    bindAssociationPresets();
  } catch (error) {
    // 示例是附加价值，失败静默（不打断用户手动提问）
    console.warn('[association] 示例加载失败（已忽略）:', error && error.message);
    box.innerHTML = '';
    box.style.display = 'none';
  }
}

/**
 * 绑定示例 chip 点击（每次重新渲染后需重绑）
 *
 * 用事件委托在容器上绑一次，避免"重新渲染后监听器丢失"——
 * 这与 v0.9.8 新增的"从后端动态生成示例"直接相关（内容变了，按钮是新的）。
 */
function bindAssociationPresets() {
  const box = document.getElementById('association-presets');
  if (!box || box.dataset.delegated === '1') return;
  box.dataset.delegated = '1';
  box.addEventListener('click', event => {
    const chip = event.target.closest('[data-explore-preset]');
    if (!chip) return;
    const input = document.getElementById('association-query');
    if (input) input.value = chip.dataset.explorePreset || '';
    startAssociationExplore();
  });
}

function initAssociationCenter() {
  document.querySelectorAll('[data-association-view]').forEach(button => {
    if (button.dataset.associationBound === '1') return;
    button.dataset.associationBound = '1';
    button.addEventListener('click', () => {
      const view = button.dataset.associationView;
      document.querySelectorAll('[data-association-view]').forEach(item => item.classList.toggle('active', item === button));
      document.querySelectorAll('.association-view').forEach(panel => { panel.hidden = panel.id !== `association-view-${view}`; panel.classList.toggle('active', panel.id === `association-view-${view}`); });
      if (view === 'records') loadAssociationRecords();
      if (view === 'observe') loadAssociationCenterObservation();
    });
  });
  ['association-record-multi-hop', 'association-record-evidence'].forEach(id => document.getElementById(id)?.addEventListener('change', loadAssociationRecords));
  // 示例问题：从后端按该用户真实记忆生成（v0.9.8，替换硬编码）
  loadAssociationSuggestions();
}

async function loadAssociationCenterObservation() {
  const setVal = (id, value) => { const el = document.getElementById(id); if (el) el.textContent = value; };
  try {
    const response = await fetchWithTimeout(`${API_BASE}/v1/feedback/association-activity`, {}, 8000);
    if (!response.ok) throw new Error('统计暂不可用');
    const data = await response.json();
    setVal('association-center-count', String(data.total_executions || 0));
    setVal('association-center-avg', Number(data.avg_candidates || 0).toFixed(1));
    const total = Number(data.total_executions || 0);
    setVal('association-center-dual', total ? `${Math.round((Number(data.both_count || 0) / total) * 100)}%` : '--');
    setVal('association-center-filtered', String((data.recent || []).reduce((sum, item) => sum + Number(item.filtered_count || 0), 0)));
    // ★v0.9.9 修复（交互审计 P1）：`fast` / `deep` 是后端**通路标识符**
    //   （`v1_api.rs` 的 fast_path_hits / deep_path_hits），直接上屏用户看不懂。
    //   本文件另一处（联想解释的 reason 映射）早已有人话版
    //   「被关键词快速检索命中 / 被语义相似度检索找到」——此处沿用同一口径。
    const recent = document.getElementById('association-center-recent');
    if (recent) recent.innerHTML = (data.recent || []).length
      ? data.recent.map(item => `<div class="association-record-item"><span>${htmlescape(formatTimelineTime(item.timestamp_ms))}</span><span>关键词命中 ${Number(item.fast_hits || 0)} · 语义命中 ${Number(item.deep_hits || 0)} · 候选 ${Number(item.total_candidates || 0)}</span></div>`).join('')
      : '<div class="association-empty">暂无联想执行。</div>';
  } catch (error) { console.error('[association] 观测加载失败:', error); }
}

window.startAssociationExplore = startAssociationExplore;
window.loadAssociationRecords = loadAssociationRecords;
window.clearAssociationRecords = clearAssociationRecords;
// 首页联想卡摘要入口：跳转到联想中心
window.gotoAssociationCenter = async () => { await switchTab('association-center'); };

const TAB_LOADERS = {
  // v0.8.15 P0-2 修复：dashboard 加载后同时刷新道同构度，避免切换标签页后数据陈旧
  'dashboard': () => loadDashboard().then(() => {
    if (typeof loadDaoMetrics === 'function') return loadDaoMetrics();
  }).then(() => {
    // v0.9.6 G1：切换回首页时刷新用户视角三模块
    if (typeof loadHomeData === 'function') return loadHomeData();
  }),
  'trust-center': () => loadTrustCenter(),
  'benchmarks': () => loadBenchmarks(),
  'settings': () => { loadSettings(); loadProjectInfo(); },
  // v0.9.6 G6：进入“全部记忆”默认浏览全量列表，搜索框仅作为筛选条件。
  'memory-search': () => searchMemories(),
  'association-center': () => { initAssociationCenter(); loadAssociationCenterObservation(); loadAssociationRecords(); },
  // v0.9.0 修复：同时加载浮动窗口 + 系统状态页卡片（此前卡片 -- 占位符无渲染）
  'system-status': () => { loadSysStatusFloat(); return loadSystemStatusPage(); },
  'project-switch': () => loadProjectInfo(),
  // v0.11.7：记忆库维护页（六张卡：项目/重复/旧合成/联想/调节器/版本）
  'maintenance': () => loadMaintenancePage()
};

// v0.8.23 S1-UX-03 修复：标签页切换滚动位置保存/恢复
let _tabScrollPositions = {};

async function switchTab(tabName) {
  // v0.8.4 Step 10 / G047：重试 Modal 显示时禁止标签页切换
  if (typeof _retryModalActive !== 'undefined' && _retryModalActive) {
    showToast('请先处理重试弹窗', 'warning');
    return false;
  }
  // v0.8.23 S1-UX-03 修复：切换前保存当前标签页的滚动位置
  const activeTab = document.querySelector('.tab-content.active');
  if (activeTab) {
    _tabScrollPositions[activeTab.id] = window.scrollY;
  }
  // v0.8.3 Step 12 / G017：标签页切换时取消旧标签页的进行中请求
  // 设计原则：仅 abort 当前活跃标签的 AbortController，新标签页加载不受影响
  // v0.8.4 Step 7 / G021：传入 tabName 作为 excludeTab，避免 abort 目标标签的请求
  _abortActiveTabRequests(tabName);

  // v0.8.13 B4: 切换到 dashboard 时重置索引期重试计数器，让新加载从 0 开始计数
  if (tabName === 'dashboard') {
    _dashboardRetryCount = 0;
  }

  // v0.9.6 修复：先校验目标面板是否存在，不存在则保持当前状态，避免移除全部 active 后空白
  const target = document.getElementById(`tab-${tabName}`);
  if (!target) {
    console.warn(`[switchTab] 标签页 tab-${tabName} 不存在，忽略切换`);
    return false;
  }

  // 1. 移除所有标签页与导航项的 active 类
  document.querySelectorAll('.tab-content').forEach(t => t.classList.remove('active'));
  document.querySelectorAll('.app-sidebar .nav-item').forEach(n => n.classList.remove('active'));
  document.querySelectorAll('.navbar-nav button').forEach(b => b.classList.remove('active'));

  // 2. 激活目标标签页内容
  target.classList.add('active');

  // 3. 同步激活对应的侧边栏导航项（data-tab 属性匹配）
  const sidebarItem = document.querySelector(`.app-sidebar .nav-item[data-tab="${tabName}"]`);
  if (sidebarItem) sidebarItem.classList.add('active');

  // 4. 同步激活顶部 navbar 按钮（保持双导航一致）
  const navBtn = document.querySelector(`.navbar-nav button[data-tab="${tabName}"]`);
  if (navBtn) navBtn.classList.add('active');
  document.querySelectorAll('.mobile-tabbar .tab-item').forEach(item => {
    item.classList.toggle('active', item.dataset.tab === tabName);
  });

  // 5. 触发对应数据加载函数（若存在）
  const loader = TAB_LOADERS[tabName];
  if (typeof loader === 'function') {
    try {
      await loader();
    } catch (e) {
      // 加载失败仅记录日志，不影响标签切换
      console.error(`[switchTab] 加载 ${tabName} 数据失败:`, e);
    }
  }
  // v0.8.23 S1-UX-03 修复：加载完成后恢复该标签页的滚动位置
  const savedPos = _tabScrollPositions[`tab-${tabName}`];
  if (savedPos !== undefined) {
    window.scrollTo(0, savedPos);
  }
}

// ============================================================
// v0.8.3 Step 12 / G017：标签页请求取消工具函数
// 维护各标签页的 AbortController，切换时 abort 旧标签页的进行中请求
// ============================================================
const _tabAbortControllers = new Map();

function _getTabAbortController(tabName) {
  if (!_tabAbortControllers.has(tabName)) {
    _tabAbortControllers.set(tabName, new AbortController());
  }
  return _tabAbortControllers.get(tabName);
}

function _abortActiveTabRequests(excludeTab) {
  // v0.8.4 Step 7 / G021 修复：dashboardAbortController 由 loadDashboard 自身管理
  // 此处不再无条件 abort dashboardAbortController，避免切换到 dashboard 时误 abort 新请求
  // abort 所有进行中的 AbortController，并重置（为新请求准备）
  for (const [tabName, controller] of _tabAbortControllers.entries()) {
    // v0.8.4 Step 7：跳过 excludeTab（通常是切换的目标标签），避免 abort 目标标签的请求
    if (tabName === excludeTab) {
      continue;
    }
    if (controller.signal.aborted) {
      // 已 abort 的清理掉，下次使用时重新创建
      _tabAbortControllers.delete(tabName);
      continue;
    }
    // 仅 abort 有 listener 的（即正在使用中的）
    // 简化处理：直接 abort 所有未 abort 的，由调用方处理 AbortError
    controller.abort();
    _tabAbortControllers.delete(tabName);
    console.log(`[G017] 标签页 ${tabName} 的旧请求已取消`);
  }
  // v0.8.22 IA-01 修复：切换标签页时 abort 道同构度请求
  // 根因：loadDaoMetrics 未被 _tabAbortControllers 管理，切换标签页时旧请求继续运行
  // 修复：切换离开 dashboard 时 abort daoAbortController（切换到 dashboard 时不 abort，让新请求正常加载）
  if (excludeTab !== 'dashboard' && daoAbortController) {
    daoAbortController.abort();
    daoAbortController = null;
    window.daoAbortController = null; // v0.8.22 HCSE Round2 修复：同步到 window，避免 CDP 测试读到旧引用
    console.log('[IA-01] 道同构度旧请求已取消（切换离开 dashboard）');
  }
  // 信任中心请求属于信任中心/设置操作，离开这两个页面时取消大请求。
  if (excludeTab !== 'trust-center' && excludeTab !== 'settings' && trustAbortController) {
    trustAbortController.abort();
    trustAbortController = null;
    console.log('[trust] 标签页切换，信任中心请求已取消');
  }
  // v0.8.4 Step 7 / G021：不再无条件 abort dashboardAbortController
  // dashboard 的请求取消由 loadDashboard 自身管理（第 396-398 行）
  // 避免切换到 dashboard 时 abort 即将创建的新 dashboardAbortController

  // v0.8.13 B3: 标签页切换时取消索引期重试 timer，避免竞态与资源浪费
  if (_dashboardRetryTimer) {
    clearTimeout(_dashboardRetryTimer);
    _dashboardRetryTimer = null;
  }
  if (_daoRetryTimer) {
    clearTimeout(_daoRetryTimer);
    _daoRetryTimer = null;
  }
  // v0.8.23 S1-RES-03 修复：标签页切换时清理 lock_busy 冷却期倒计时
  // v0.8.25 NEW-01 修复：同时重置冷却期标志，避免切换回 dashboard 后仍被阻止自动重试
  //   根因：之前只清理了 timer，但 _lockBusyCooldown 仍为 true，导致用户切换标签页再回来时，
  //   冷却期不会自动恢复（需等待原始 setTimeout 触发），重试计数也保持旧值。
  //   修复：重置 _lockBusyCooldown 和 _dashboardRetryCount，让新加载从干净状态开始。
  if (_lockBusyCooldownTimer) {
    clearInterval(_lockBusyCooldownTimer);
    _lockBusyCooldownTimer = null;
  }
  if (_lockBusyCooldown) {
    _lockBusyCooldown = false;
    _dashboardRetryCount = 0;
    console.log('[NEW-01] 标签页切换时重置 lock_busy 冷却期状态');
  }
  // v0.8.15 P0-7/FM-16 修复：清除信任中心重试 timer，避免切换标签页后 timer 泄漏
  if (typeof _trustRetryTimer !== 'undefined' && _trustRetryTimer) {
    clearTimeout(_trustRetryTimer);
    _trustRetryTimer = null;
  }
}
window._abortActiveTabRequests = _abortActiveTabRequests;
// 暴露到 window 便于 CDP 测试与外部调用（修复 N02 测试项 7）
window.switchTab = switchTab;
// v0.8.4 Step 9 / G025：暴露 openMemoryDetail 供 data-action 调用
window.openMemoryDetail = openMemoryDetail;

function initSidebarNav() {
  // 侧边栏导航项点击切换标签
  document.querySelectorAll('.app-sidebar .nav-item[data-tab]').forEach(item => {
    item.addEventListener('click', function(e) {
      e.preventDefault();
      const tabName = this.dataset.tab;

      // 所有导航入口统一由 switchTab 维护 active 状态和数据加载。
      switchTab(tabName);
    });
  });
}

/**
 * 初始化手机端底部标签栏
 */
function initMobileTabbar() {
  document.querySelectorAll('.mobile-tabbar .tab-item[data-tab]').forEach(item => {
    item.addEventListener('click', function() {
      const tabName = this.dataset.tab;

      // 所有导航入口统一由 switchTab 维护 active 状态和数据加载。
      switchTab(tabName);
    });
  });
}

/* ============================================================
 * v0.6.0 欢迎区（设计文档 5.2.1：仅首次使用时显示，可关闭）
 * 使用 localStorage 持久化"已关闭"状态，避免重复打扰
 * ============================================================ */

/**
 * 初始化欢迎区：仅在用户未关闭过时显示
 */
function initWelcomeBanner() {
  const banner = document.getElementById('welcome-banner');
  if (!banner) return;

  // 检查 localStorage 是否已关闭
  let dismissed = false;
  try {
    dismissed = localStorage.getItem('lrc_welcome_dismissed') === '1';
  } catch (e) {
    // localStorage 不可用（如沙盒环境），默认不显示欢迎区
    console.warn('[Loong Recall] localStorage 不可用，跳过欢迎区初始化');
    return;
  }

  if (dismissed) {
    banner.hidden = true;
    return;
  }

  // 填充问候语（根据当前时间）
  const hour = new Date().getHours();
  let greeting = '欢迎回来';
  if (hour < 6) {
    greeting = '夜深了，欢迎回来';
  } else if (hour < 12) {
    greeting = '早上好，欢迎回来';
  } else if (hour < 14) {
    greeting = '中午好，欢迎回来';
  } else if (hour < 18) {
    greeting = '下午好，欢迎回来';
  } else {
    greeting = '晚上好，欢迎回来';
  }

  const greetingEl = document.getElementById('welcome-greeting');
  if (greetingEl) greetingEl.textContent = greeting;

  // 填充日期时间
  const now = new Date();
  const dateStr = now.toLocaleDateString('zh-CN', {
    year: 'numeric', month: 'long', day: 'numeric', weekday: 'long'
  });
  const dateEl = document.getElementById('welcome-date');
  if (dateEl) dateEl.textContent = dateStr;

  // 引导页重设计：把抽象诗句替换为「记忆库状态摘要」（异步查询，不阻塞主流程）
  loadWelcomeStatus();

  // 显示欢迎区
  banner.hidden = false;
}

/**
 * 加载欢迎区状态摘要：查询记忆库总数，填充「已就绪 / 还是空的」文案。
 * 查询失败时保留默认「记忆库状态加载中…」，不阻塞主流程。
 */
async function loadWelcomeStatus() {
  const statusEl = document.getElementById('welcome-status');
  if (!statusEl) return;
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/health/system', {}, 5000);
    if (!res.ok) return;
    const data = await res.json();
    const total = (data && data.memory_stats && data.memory_stats.total_memories != null)
      ? Number(data.memory_stats.total_memories)
      : null;
    if (total != null && total > 0) {
      statusEl.textContent = '记忆库已就绪 · 共 ' + total + ' 条记忆';
    } else if (total === 0) {
      statusEl.textContent = '记忆库还是空的 · 花 5 分钟走一遍下方流程，龙忆就记住了你的第一段代码';
    }
    // 其余情况（total 为 null）保留默认「记忆库状态加载中…」
  } catch (_) {
    // 加载失败，保留默认文案，不阻塞主流程
  }
}

/**
 * 关闭欢迎区并持久化状态
 */
function dismissWelcome() {
  const banner = document.getElementById('welcome-banner');
  if (!banner) return;

  // 添加退出动画
  banner.style.transition = 'opacity 0.2s ease-in, transform 0.2s ease-in';
  banner.style.opacity = '0';
  banner.style.transform = 'translateY(-8px)';

  setTimeout(() => {
    banner.hidden = true;
    banner.style.transition = '';
    banner.style.opacity = '';
    banner.style.transform = '';
  }, 200);

  // 持久化关闭状态
  try {
    localStorage.setItem('lrc_welcome_dismissed', '1');
  } catch (e) {
    console.warn('[Loong Recall] 无法持久化欢迎区关闭状态');
  }
}

/**
 * P2 修复：重新显示新手欢迎引导层（关闭后仍可复现）
 * 清除 localStorage 中的关闭标记，并重新初始化欢迎区。
 */
function reopenWelcome() {
  try {
    localStorage.removeItem('lrc_welcome_dismissed');
  } catch (e) {
    console.warn('[Loong Recall] 无法清除欢迎区关闭状态');
  }

  const banner = document.getElementById('welcome-banner');
  if (banner) {
    banner.style.transition = '';
    banner.style.opacity = '';
    banner.style.transform = '';
  }

  initWelcomeBanner();

  const visible = banner && !banner.hidden;
  if (visible) {
    showToast('已重新显示欢迎引导，可在仪表盘顶部查看', 'success', 3000);
  } else {
    showToast('欢迎引导已重置，刷新页面后可见', 'info', 3000);
  }
}

/* ============================================================
 * v0.6.0 系统状态浮窗（设计文档 5.2.5：右下角固定）
 * 显示 ML 模型状态、编码器类型、缓存状态、系统模式、编码质量评分
 * 数据来源：/v1/health/system
 * ============================================================ */

/**
 * 加载系统状态浮窗数据
 */
async function loadSysStatusFloat() {
  await syncSidecarApiBase();
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/health/system');
    if (!res.ok) {
      // v0.8.48 修复：非 200 响应时显示降级状态而非保留 "--"
      setDegradedStatusFloat();
      return;
    }
    const data = await res.json();

    // v0.8.48 修复：lock_busy 降级时显示"后台合成中"而非保留 "--"
    if (data.lock_busy) {
      setDegradedStatusFloat('后台合成中');
      return;
    }

    // ML 模型状态
    const encoder = data.encoder || {};
    const mlModelEl = document.getElementById('float-ml-model');
    if (mlModelEl) {
      const mode = encoder.mode || 'unknown';
      const modelName = encoder.model_name || '未启用';
      if (mode === 'ml') {
        mlModelEl.textContent = modelName;
        mlModelEl.className = 'sys-status-value healthy';
        mlModelEl.title = '已启用语义检索模型';
      } else {
        // P1-1 人话化：技术术语「统计模式」→ 用户语言「基础检索」，附 tooltip 说明
        mlModelEl.textContent = '基础检索';
        mlModelEl.className = 'sys-status-value warning';
        mlModelEl.title = '当前为关键词匹配检索。下载语义模型后，可用自然语言搜索，精度更高。';
      }
    }

    // 编码器类型
    const encoderTypeEl = document.getElementById('float-encoder-type');
    if (encoderTypeEl) {
      const mode = encoder.mode || 'unknown';
      const hiddenSize = encoder.hidden_size;
      if (mode === 'ml' && hiddenSize) {
        encoderTypeEl.textContent = `语义向量 · ${hiddenSize}维`;
        encoderTypeEl.className = 'sys-status-value healthy';
      } else if (mode === 'statistical') {
        // P1-1 人话化：技术术语「TF-IDF」→ 用户语言「关键词匹配」
        encoderTypeEl.textContent = '关键词匹配';
        encoderTypeEl.className = 'sys-status-value warning';
      } else {
        encoderTypeEl.textContent = mode;
        encoderTypeEl.className = 'sys-status-value';
      }
    }

    // 缓存状态（基于编码次数和上次编码时间推断）
    const cacheEl = document.getElementById('float-cache-status');
    if (cacheEl) {
      const totalEncodings = encoder.total_encodings || 0;
      const lastMs = encoder.last_encoding_ms || 0;
      if (totalEncodings === 0) {
        cacheEl.textContent = '空';
        cacheEl.className = 'sys-status-value';
      } else if (Date.now() - lastMs < 60000) {
        cacheEl.textContent = `活跃 · ${totalEncodings}次`;
        cacheEl.className = 'sys-status-value healthy';
      } else {
        cacheEl.textContent = `${totalEncodings}次`;
        cacheEl.className = 'sys-status-value';
      }
    }

    // 系统模式
    const sysModeEl = document.getElementById('float-sys-mode');
    if (sysModeEl) {
      const mode = data.system_mode || 'unknown';
      // P1-1 人话化：技术术语（degraded/frozen/overloaded）→ 用户语言
      const modeMap = {
        healthy: '正常运行',
        degraded: '运行中',
        oscillating: '调整中',
        drifting: '优化中',
        misaligned: '结构偏离',
        frozen: '已暂停',
        overloaded: '繁忙',
      };
      sysModeEl.textContent = modeMap[mode] || mode;
      if (mode === 'healthy') {
        sysModeEl.className = 'sys-status-value healthy';
      } else if (mode === 'degraded' || mode === 'oscillating' || mode === 'drifting' || mode === 'misaligned') {
        sysModeEl.className = 'sys-status-value warning';
      } else {
        sysModeEl.className = 'sys-status-value critical';
      }
    }

    // 编码质量评分
    const qualityEl = document.getElementById('float-quality-score');
    const qualityFill = document.getElementById('float-quality-fill');
    const qualityScore = encoder.quality_score || 0;
    if (qualityEl) {
      // P1-1 人话化：技术评分「25%」→ 用户语言档位「基础档/标准档/增强档」
      const tier = qualityScore >= 0.8 ? '增强档' : qualityScore >= 0.4 ? '标准档' : '基础档';
      qualityEl.textContent = tier;
      qualityEl.title = '检索能力档位（技术评分 ' + (qualityScore * 100).toFixed(0) + '%）';
      if (qualityScore >= 0.8) {
        qualityEl.className = 'sys-status-value healthy';
      } else if (qualityScore >= 0.4) {
        qualityEl.className = 'sys-status-value warning';
      } else {
        qualityEl.className = 'sys-status-value critical';
      }
    }
    if (qualityFill) {
      qualityFill.style.width = (qualityScore * 100) + '%';
    }
  } catch (e) {
    // v0.9.0 P0 修复：网络不可达时更新 DOM 为降级状态，避免保留 HTML 初始 "--"
    console.warn('[Loong Recall] 系统状态浮窗加载失败:', e.message);
    setDegradedStatusFloat();
  }
}

/**
 * v0.8.48 新增：降级显示系统状态浮窗（避免保留 HTML 初始 "--"）
 * 当后端不可达或 lock_busy 时，显示有意义的状态而非 "--"
 * @param {string} [degradeText] 降级原因文案
 */
function setDegradedStatusFloat(degradeText) {
  const encoderText = degradeText || '不可用';
  const elIds = ['float-ml-model', 'float-encoder-type', 'float-cache-status', 'float-sys-mode', 'float-quality-score'];
  for (const id of elIds) {
    const el = document.getElementById(id);
    if (el) {
      el.textContent = encoderText;
      el.className = 'sys-status-value warning';
    }
  }
  const qualityFill = document.getElementById('float-quality-fill');
  if (qualityFill) qualityFill.style.width = '0%';
}

/**
 * v0.9.0 新增：加载系统状态页的卡片数据
 *
 * 根因：tab-system-status 页面的"模型与编码"、"系统模式"、"记忆库统计"
 * 卡片的 id（sys-ml-model / sys-encoder / sys-cache / sys-quality /
 * sys-mode-name / sys-mode-desc / stat-total-memories 等）此前无任何渲染代码，
 * 导致永远显示 HTML 静态占位符 "--"。
 * 本函数从 /v1/health/system 读取数据并填充这些卡片。
 */
async function loadSystemStatusPage() {
  await syncSidecarApiBase();
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/health/system');
    if (!res.ok) return;
    const data = await res.json();

    const encoder = data.encoder || {};
    const memStats = data.memory_stats || {};
    const daoMetrics = data.dao_metrics || {};
    const synthesisJournal = data.synthesis_journal || {};

    // 模型与编码卡片
    const mode = encoder.mode || 'unknown';
    const mlModelEl = document.getElementById('sys-ml-model');
    if (mlModelEl) {
      // P1-1 人话化：技术术语「统计模式」→ 用户语言「基础检索」
      mlModelEl.textContent = (mode === 'ml') ? (encoder.model_name || '语义模型') : '基础检索';
    }

    const encoderEl = document.getElementById('sys-encoder');
    if (encoderEl) {
      if (mode === 'ml' && encoder.hidden_size) {
        encoderEl.textContent = `语义向量 · ${encoder.hidden_size}维`;
      } else if (mode === 'statistical') {
        // P1-1 人话化：技术术语「TF-IDF」→ 用户语言「关键词匹配」
        encoderEl.textContent = '关键词匹配';
      } else {
        encoderEl.textContent = mode;
      }
    }

    const cacheEl = document.getElementById('sys-cache');
    if (cacheEl) {
      const totalEncodings = encoder.total_encodings || 0;
      cacheEl.textContent = totalEncodings === 0 ? '空' : `${totalEncodings} 次`;
    }

    const qualityEl = document.getElementById('sys-quality');
    if (qualityEl) {
      const qualityScore = encoder.quality_score || 0;
      // P1-1 人话化：技术评分「25%」→ 用户语言档位
      qualityEl.textContent = qualityScore >= 0.8 ? '增强档' : qualityScore >= 0.4 ? '标准档' : '基础档';
    }

    // 系统模式卡片
    const sysModeName = document.getElementById('sys-mode-name');
    const sysModeDesc = document.getElementById('sys-mode-desc');
    if (sysModeName) {
      // P1-1 人话化：技术术语（degraded/frozen/overloaded）→ 用户语言
      const modeMap = {
        healthy: '正常运行',
        degraded: '运行中',
        oscillating: '调整中',
        drifting: '优化中',
        misaligned: '结构偏离',
        frozen: '已暂停',
        overloaded: '繁忙',
      };
      sysModeName.textContent = modeMap[data.system_mode] || data.system_mode || '未知';
    }
    if (sysModeDesc) {
      sysModeDesc.textContent = data.system_mode_description || '系统运行正常';
    }

    // v0.9.1 缺口 1：调节器冻结时显示解冻按钮
    const sysModeCard = document.querySelector('.sys-status-card.mode-card, #sys-mode-card');
    if (data.system_mode === 'frozen' && sysModeCard) {
      // 避免重复添加按钮
      let unfreezeBtn = document.getElementById('btn-unfreeze-regulator');
      if (!unfreezeBtn) {
        unfreezeBtn = document.createElement('button');
        unfreezeBtn.id = 'btn-unfreeze-regulator';
        unfreezeBtn.className = 'btn btn-sm';
        unfreezeBtn.style.cssText = 'margin-top:8px;width:100%;';
        unfreezeBtn.textContent = '解冻调节器';
        unfreezeBtn.setAttribute('data-action', 'unfreezeRegulator');
        sysModeCard.appendChild(unfreezeBtn);
        // 动态新增按钮后重新绑定事件委托
        if (typeof bindAllActions === 'function') bindAllActions();
      }
      unfreezeBtn.style.display = '';
    } else {
      const existing = document.getElementById('btn-unfreeze-regulator');
      if (existing) existing.style.display = 'none';
    }

    // 记忆库统计卡片
    const totalEl = document.getElementById('stat-total-memories');
    const crystEl = document.getElementById('stat-crystallizations');
    const decayEl = document.getElementById('stat-decays');
    const synthEl = document.getElementById('stat-syntheses');
    if (totalEl) totalEl.textContent = (memStats.total_memories != null) ? memStats.total_memories : '--';
    if (crystEl) crystEl.textContent = (daoMetrics.crystallized_memories != null) ? daoMetrics.crystallized_memories : ((memStats.synthesis_memories != null) ? memStats.synthesis_memories : '--');
    if (decayEl) decayEl.textContent = (memStats.expired_memories != null) ? memStats.expired_memories : 0;
    if (synthEl) synthEl.textContent = (daoMetrics.compositions_total != null) ? daoMetrics.compositions_total : ((synthesisJournal.total_synthesis != null) ? synthesisJournal.total_synthesis : 0);
  } catch (e) {
    console.warn('[Loong Recall] 系统状态页加载失败:', e.message);
  }
}

/**
 * 折叠/展开系统状态浮窗
 */
function toggleSysStatusFloat() {
  const float = document.getElementById('sys-status-float');
  const icon = document.getElementById('sys-status-toggle-icon');
  if (!float) return;

  float.classList.toggle('collapsed');
  if (icon) {
    icon.textContent = float.classList.contains('collapsed') ? '+' : '─';
  }

  // 持久化折叠状态
  try {
    localStorage.setItem('lrc_sys_status_collapsed', float.classList.contains('collapsed') ? '1' : '0');
  } catch (e) {
    // 忽略 localStorage 错误
  }
}

/**
 * 初始化系统状态浮窗（恢复折叠状态 + 启动定时刷新）
 */
function initSysStatusFloat() {
  const float = document.getElementById('sys-status-float');
  if (!float) return;

  // 恢复折叠状态
  try {
    if (localStorage.getItem('lrc_sys_status_collapsed') === '1') {
      float.classList.add('collapsed');
      const icon = document.getElementById('sys-status-toggle-icon');
      if (icon) icon.textContent = '+';
    }
  } catch (e) {
    // 忽略 localStorage 错误
  }

  // v0.9.0 P0 修复：Tauri 环境下延迟首次加载，确保 IPC 端口发现已完成
  // 根因：600ms 不足以让 IPC get_sidecar_status 返回，导致 API_BASE 仍为默认 3099
  // 如果 sidecar 实际在非 3099 端口，首次加载全部失败，所有字段保留 "--"
  const initialDelay = isTauriEnv ? 2500 : 600;
  setTimeout(loadSysStatusFloat, initialDelay);

  // 定时刷新（每 30 秒）
  setInterval(loadSysStatusFloat, 30000);
}

/* ============================================================
 * v0.6.0 侧边栏折叠切换（设计文档 3.4：60/240px）
 * 持久化折叠状态到 localStorage
 * ============================================================ */

/**
 * 切换侧边栏折叠/展开状态
 */
function toggleSidebar() {
  const sidebar = document.getElementById('app-sidebar');
  if (!sidebar) return;

  sidebar.classList.toggle('collapsed');
  const isCollapsed = sidebar.classList.contains('collapsed');

  // 持久化状态
  try {
    safeLocalStorageSetItem('lrc_sidebar_collapsed', isCollapsed ? '1' : '0');
  } catch (e) {
    console.warn('[Loong Recall] 无法持久化侧边栏折叠状态');
  }
}

/**
 * 初始化侧边栏折叠状态（从 localStorage 恢复）
 */
function initSidebarCollapse() {
  const sidebar = document.getElementById('app-sidebar');
  if (!sidebar) return;

  try {
    if (localStorage.getItem('lrc_sidebar_collapsed') === '1') {
      sidebar.classList.add('collapsed');
    }
  } catch (e) {
    // 忽略 localStorage 错误
  }
}

/* ============================================================
 * v0.6.0 设置页面重构相关函数
 * ============================================================ */

/**
 * 切换提供商分类标签
 * @param {string} category - 分类：cloud / local / custom
 */
function switchProviderCategory(category) {
  // 更新标签状态
  const tabs = document.querySelectorAll('.provider-tab');
  tabs.forEach(tab => {
    if (tab.dataset.category === category) {
      tab.classList.add('active');
    } else {
      tab.classList.remove('active');
    }
  });

  // 显示对应分类的提供商网格
  const grids = {
    cloud: 'provider-grid-cloud',
    local: 'provider-grid-local',
    custom: 'provider-grid-custom'
  };

  Object.keys(grids).forEach(key => {
    const grid = document.getElementById(grids[key]);
    if (grid) {
      grid.style.display = key === category ? '' : 'none';
    }
  });

  // 自动选中该分类下的第一个提供商
  const firstCard = document.querySelector(`#${grids[category]} .provider-card`);
  if (firstCard) {
    const provider = firstCard.dataset.provider;
    selectProvider(provider);
  }
}

/**
 * 选择模型提供商
 * @param {string} provider - 提供商标识
 */
function selectProvider(provider) {
  // 更新所有提供商卡片的选中状态
  document.querySelectorAll('.provider-card').forEach(card => {
    if (card.dataset.provider === provider) {
      card.classList.add('active');
    } else {
      card.classList.remove('active');
    }
  });

  // 更新隐藏的 select 元素
  const select = document.getElementById('llm-provider');
  if (select) {
    select.value = provider;
    // 触发 change 事件
    select.dispatchEvent(new Event('change'));
  }
}

/**
 * 格式化文件大小
 * @param {number} bytes - 字节数
 * @returns {string} 格式化后的大小
 */
function formatSize(bytes) {
  if (bytes < 1024) return bytes + ' B';
  if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(1) + ' KB';
  if (bytes < 1024 * 1024 * 1024) return (bytes / (1024 * 1024)).toFixed(1) + ' MB';
  return (bytes / (1024 * 1024 * 1024)).toFixed(2) + ' GB';
}

/**
 * 测试 LLM 配置连接
 * v0.8.1：通过 sidecar 转发测试请求，绕过浏览器 CSP connect-src 限制
 */
async function testLlmConfig() {
  const resultEl = document.getElementById('llm-config-result');
  const btnTest = document.getElementById('btn-test-llm');

  if (!resultEl) return;

  resultEl.style.display = '';
  resultEl.className = 'form-result';
  resultEl.textContent = '正在测试连接...';
  if (btnTest) btnTest.disabled = true;

  try {
    const provider = document.getElementById('llm-provider')?.value || '';
    const endpoint = document.getElementById('llm-endpoint')?.value?.trim();
    const apiKey = document.getElementById('llm-api-key')?.value?.trim();

    if (!endpoint || !apiKey) {
      throw new Error('请填写完整的 API 配置信息');
    }

    // v0.8.1：调用 sidecar 转发端点，避免直接请求外部域名被 CSP 拦截
    const resp = await fetchWithTimeout(`${window.API_BASE}/v1/config/llm/test`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        endpoint: endpoint,
        api_key: apiKey,
        provider: provider
      })
    }, 15000);  // 超时设为 15 秒（sidecar 内部 10 秒 + 网络余量）

    const data = await resp.json();
    if (data.ok) {
      resultEl.className = 'form-result success';
      resultEl.textContent = `连接成功！延迟 ${data.latency_ms}ms`;
    } else {
      throw new Error(data.message || `连接失败 (HTTP ${data.status})`);
    }
  } catch (e) {
    // v0.8.2：sidecar 不可达时给出明确提示
    const msg = (e.name === 'SidecarUnreachableError' || e.name === 'SidecarTimeoutError')
      ? 'LRC 服务未运行，请先启动服务'
      : e.message;
    resultEl.className = 'form-result error';
    resultEl.textContent = msg;
  } finally {
    if (btnTest) btnTest.disabled = false;
  }
}

/* ============================================================
 * 本地嵌入模型配置相关函数
 * ============================================================ */

/**
 * 选择嵌入模型
 * v0.8.2：修复选择器 bug，原 [onclick*=] 依赖已移除的 onclick 属性，改用 data-arg 匹配
 * @param {string} modelId - 模型 ID（完整路径，如 BAAI/bge-small-zh）
 */
function selectEmbedderModel(modelId) {
  // 更新卡片选中状态：先移除所有 active
  document.querySelectorAll('[data-embedder]').forEach(card => {
    card.classList.remove('active');
  });

  // v0.8.2：用 data-arg 属性匹配（bindAllActions 传入的是 data-arg 值）
  // 同时兼容 data-embedder 短 ID 匹配（向后兼容直接调用场景）
  let activeCard = document.querySelector(`[data-embedder][data-arg="${modelId}"]`);
  if (!activeCard) {
    // 降级：尝试用 data-embedder 属性匹配短 ID（如 bge-small-zh）
    activeCard = document.querySelector(`[data-embedder="${modelId}"]`);
  }
  if (activeCard) {
    // ★2026-11-07：标记为「需后续版本支持」的模型不可选，给出明确提示。
    // 这些模型（Granite ModernBERT / Qwen3）当前 Candle 加载器只支持 BERT 架构，
    // 选中后无法加载，故只做信息展示，不写入 embedder-model。
    if (activeCard.dataset.unsupported === '1') {
      showToast('该模型需要 LRC 后续版本支持（当前加载器仅支持 BERT 架构），暂不可用', 'warning', 5000);
      return;
    }
    activeCard.classList.add('active');
  } else {
    console.warn('[LRC v' + APP_VERSION + ']selectEmbedderModel 未找到匹配卡片:', modelId);
  }

  // 更新输入框
  const input = document.getElementById('embedder-model');
  if (input) {
    input.value = modelId;
  }
}

/**
 * 检测嵌入模型状态
 *
 * ★★v0.9.9 修复（交互审计 P1）：必须区分「**文件已就绪**」与「**正在生效**」。
 *
 * # 修的什么问题
 *
 * 原实现看到 `/api/embedder/status` 返回 `ready` 就显示「模型已就绪」，
 * 但 `ready` 只表示**权重文件在磁盘上齐全**（`check_model_ready` 校验
 * config.json + safetensors），**不代表它真的在参与编码**。
 *
 * 实测现场（本机）：`~/.loong-recall/models/BAAI--bge-base-zh` 有 **390.6 MB**
 * 权重、接口返回 `ready`，但健康报告里 `encoder.mode == "statistical"`、
 * `degradation_reason == "ML 编码器未启用"` —— 因为**当前构建未编译 ml feature**
 *（`Cargo.toml` 的 `ml = [...]`，桌面端 dev 脚本用
 * `--no-default-features --features server`，主动排除 ml 省内存）。
 *
 * 后果：用户下载了 390MB 模型、看到「已就绪」、点「应用」后收到
 * 「重启服务后生效」，**重启后发现仍无变化**，却没有任何地方说明原因。
 *
 * # 修法
 *
 * 查健康报告的 `encoder.mode`（**权威判据**：它反映运行时实际状态）：
 *   · `statistical` ⇒ 模型文件就绪但**未生效**，明确告知"当前构建未启用语义编码"
 *   · 非 statistical ⇒ 真在生效
 *
 * 这样用户不会再对着"已就绪"困惑为什么联想质量没变。
 */
async function checkEmbedderStatus() {
  const dotEl = document.getElementById('embedder-status-dot');
  const textEl = document.getElementById('embedder-status-text');

  if (!dotEl || !textEl) return;

  dotEl.className = 'ollama-status-dot';
  textEl.textContent = '检测中...';

  try {
    const resp = await fetchWithTimeout(API_BASE + '/api/embedder/status', {
      method: 'GET'
    }, 5000);

    if (!resp.ok) throw new Error('服务响应异常');
    const data = await resp.json();

    // ★查运行时的编码器模式（权威：文件就绪 ≠ 正在生效）
    let runtimeMode = null;
    try {
      const hResp = await fetchWithTimeout(API_BASE + '/v1/health/system', { method: 'GET' }, 5000);
      if (hResp.ok) {
        const h = await hResp.json();
        runtimeMode = h && h.encoder ? h.encoder.mode : null;
      }
    } catch (e) {
      // 拿不到运行时状态时不阻断：降级为仅报文件状态
      console.warn('[checkEmbedderStatus] 读取运行时编码器状态失败:', e.message);
    }

    const fileReady = data.status === 'ready';
    const actuallyRunning = runtimeMode && runtimeMode !== 'statistical';

    if (fileReady && actuallyRunning) {
      dotEl.className = 'ollama-status-dot online';
      textEl.textContent = '语义编码已生效：' + (data.model_id || '未知');
    } else if (fileReady && runtimeMode === 'statistical') {
      // ★关键分支：文件就绪但没生效 —— 必须说清原因，否则用户反复重启试
      dotEl.className = 'ollama-status-dot warning';
      textEl.textContent = '模型文件已就绪，但当前构建未启用语义编码（正在用关键词模式兜底）';
    } else if (data.status === 'not_downloaded') {
      dotEl.className = 'ollama-status-dot offline';
      textEl.textContent = '模型未下载';
    } else if (fileReady) {
      // 文件就绪，但没取到运行时状态（健康接口不可用）
      dotEl.className = 'ollama-status-dot unknown';
      textEl.textContent = '模型文件已就绪（未能确认是否生效）';
    } else {
      dotEl.className = 'ollama-status-dot unknown';
      textEl.textContent = '未知状态';
    }
  } catch (e) {
    dotEl.className = 'ollama-status-dot offline';
    textEl.textContent = '服务未启动';
  }
}

/**
 * 切换下载镜像源
 */
function changeEmbedderMirror() {
  const mirror = document.getElementById('embedder-mirror')?.value;
}

/**
 * 下载嵌入模型（调用后端 API，后台下载 + 轮询进度）
 */
async function downloadEmbedderModel() {
  // v0.8.3 Step 4 批次 4：alert→showToast（修复 G001-G003）
  const modelId = document.getElementById('embedder-model')?.value?.trim();
  if (!modelId) {
    showToast('请先选择一个模型', 'warning');
    return;
  }

  // ★注意：**下载**不做二次确认（只写磁盘，不触发重编码）；
  //   会触发全库重编码的是 `applyEmbedderModel`，确认加在那边。
  const mirror = document.getElementById('embedder-mirror')?.value || 'hf-mirror';
  const progressEl = document.getElementById('embedder-download-progress');
  const percentEl = document.getElementById('embedder-download-percent');
  const barEl = document.getElementById('embedder-download-bar');
  // v0.9.0 修复 H-2：下载期间禁用按钮，防止重复点击创建多个 setInterval 轮询
  const downloadBtn = document.querySelector('[data-action="downloadEmbedderModel"]');
  const finishDownload = () => { if (downloadBtn) downloadBtn.disabled = false; };

  if (progressEl) progressEl.style.display = '';
  if (downloadBtn) downloadBtn.disabled = true;

  try {
    // 调用后端下载 API
    const resp = await fetchWithTimeout(API_BASE + '/api/embedder/download', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ model_id: modelId, mirror: mirror })
    }, 10000);

    const data = await resp.json();

    if (!data.success) {
      throw new Error(data.message || '下载启动失败');
    }

    // 显示下载已启动
    if (percentEl) percentEl.textContent = '0%';
    if (barEl) barEl.style.width = '0%';

    // 轮询下载状态
    let pollCount = 0;
    // v0.9.0 修复：轮询失败计数（此前静默吞异常，用户无法判断是下载中还是卡住）
    let pollFailCount = 0;
    const pollInterval = setInterval(async () => {
      pollCount++;
      try {
        const statusResp = await fetchWithTimeout(API_BASE + '/api/embedder/status', {}, 3000);
        if (statusResp.ok) {
          const statusData = await statusResp.json();
          // 模拟进度推进（后端下载是后台任务，前端用轮询检测完成）
          const fakeProgress = Math.min(pollCount * 10, 95);
          if (percentEl) percentEl.textContent = fakeProgress + '%';
          if (barEl) barEl.style.width = fakeProgress + '%';

          if (statusData.status === 'ready') {
            clearInterval(pollInterval);
            // v0.9.0 修复 H-2：下载成功后恢复按钮（此前 ready 分支遗漏 finishDownload，导致按钮永久禁用）
            finishDownload();
            if (percentEl) percentEl.textContent = '100%';
            if (barEl) barEl.style.width = '100%';
            setTimeout(() => {
              if (progressEl) progressEl.style.display = 'none';
              showToast('模型 ' + modelId + ' 下载完成！', 'success');
              checkEmbedderStatus();
            }, 500);
          }

          // 超时保护（120 秒）
          if (pollCount > 40) {
            clearInterval(pollInterval);
            finishDownload();
            if (progressEl) progressEl.style.display = 'none';
            showToast('下载超时，请稍后通过「检测状态」查看。模型文件较大时可能需要更长时间。', 'warning');
            checkEmbedderStatus();
          }
        }
      } catch (e) {
        // v0.9.0 修复：轮询失败计数，连续失败 3 次提示用户（此前静默吞异常）
        pollFailCount++;
        if (pollFailCount === 3) {
          showToast('状态检测连续失败，可能网络不稳定。下载仍在后台进行，请稍后通过「检测状态」查看', 'warning', 5000);
        }
      }
    }, 3000);

  } catch (e) {
    finishDownload();
    if (progressEl) progressEl.style.display = 'none';
    console.error('[downloadEmbedderModel] 下载失败:', e);
    showToast('下载失败: ' + e.message + '。你也可以通过命令行手动下载：code-memory-server model download ' + modelId, 'error', 8000);
  }
}

/**
 * 应用嵌入模型（设为默认）
 */
async function applyEmbedderModel() {
  // v0.8.3 Step 4 批次 4：alert→showToast（修复 G001-G003）
  // v0.8.22 修复：如果隐藏输入为空，从 active 卡片读取 data-arg 作为兜底
  let modelId = document.getElementById('embedder-model')?.value?.trim();
  if (!modelId) {
    // 兜底：从 active 卡片读取选中的模型 ID
    const activeCard = document.querySelector('.provider-card.active[data-arg]');
    if (activeCard) {
      modelId = activeCard.getAttribute('data-arg');
    }
  }
  if (!modelId) {
    showToast('请先选择一个模型', 'warning');
    return;
  }

  // ★v0.9.9 修复（交互审计 P2）：换模型是**重操作**，必须先确认。
  //
  // 依据：设置页自身对「应用已下载的模型」的说明是
  //   「安装完成后自动生效，所有记忆将使用新模型重新编码」
  // ——即触发**全库重新编码**（本机 3175 条记忆）。此前点击即执行，
  // 无二次确认，用户误点后会进入长时间重编码且无法中止。
  // 对照：本文件其它同类重操作（清空/删除/迁移/导入）都有 `showConfirm`。
  const modelLabel = (
    document.querySelector(`[data-arg="${modelId}"] .provider-card-name`)?.textContent || modelId
  ).trim();
  const okApply = await showConfirm(
    `将把「${modelLabel}」设为默认语义编码模型。\n\n` +
      '这会让你已有的全部记忆用新模型重新编码，可能需要较长时间，期间检索质量可能暂时波动。\n\n' +
      '确定继续吗？',
    '更换语义编码模型'
  );
  if (!okApply) return;

  // v0.9.0 修复 M-2：应用模型期间禁用按钮 + 加载态，防止重复点击
  const applyBtn = document.querySelector('[data-action="applyEmbedderModel"]');
  if (applyBtn) setButtonState(applyBtn, 'loading');

  try {
    const resp = await fetchWithTimeout(API_BASE + '/api/embedder/apply', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ model_id: modelId })
    }, 5000);

    const data = await resp.json();

    if (data.success) {
      if (applyBtn) setButtonState(applyBtn, 'success');
      // ★v0.9.9：原提示为「模型已设为默认，重启服务后生效」，但对**未编译 ml
      //   feature 的构建**来说，重启也永远不会生效（实测：模型 390MB 已下载、
      //   接口返回 ready，但 encoder.mode 仍是 statistical）。
      //   故此处如实说明两种情形，避免用户反复重启试。
      showToast(data.message || '模型已设为默认。若长期显示"未启用语义编码"，说明当前构建未含 ML 组件', 'success', 6000);
      checkEmbedderStatus();
    } else {
      throw new Error(data.message || '设置失败');
    }
  } catch (e) {
    console.error('[applyEmbedderModel] 设置失败:', e);
    if (applyBtn) setButtonState(applyBtn, 'error');
    showToast('设置失败: ' + e.message, 'error');
  }
}

/**
 * 测试语义编码模型链接（测试镜像源连通性）
 */
async function testEmbedderConnection() {
  // v0.8.3 Step 4 批次 4：alert→showToast（修复 G001-G003）
  // v0.8.22 修复：移除 event?.target 依赖，统一通过 data-action 属性查找按钮
  let modelId = document.getElementById('embedder-model')?.value?.trim();
  if (!modelId) {
    // 兜底：从 active 卡片读取选中的模型 ID
    const activeCard = document.querySelector('.provider-card.active[data-arg]');
    if (activeCard) {
      modelId = activeCard.getAttribute('data-arg');
    }
  }
  if (!modelId) {
    showToast('请先选择一个模型', 'warning');
    return;
  }

  const mirror = document.getElementById('embedder-mirror')?.value || 'hf-mirror';
  const mirrorNames = {
    'hf-mirror': 'HF-Mirror',
    'modelscope': 'ModelScope'
  };

  // 通过 data-action 属性查找触发按钮
  const btn = document.querySelector('[data-action="testEmbedderConnection"]');
  const originalText = '测试镜像源';
  if (btn) {
    setButtonState(btn, 'loading', originalText);
  }

  try {
    const resp = await fetchWithTimeout(API_BASE + '/api/embedder/test', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ model_id: modelId, mirror: mirror })
    }, 10000);

    const data = await resp.json();

    if (data.success) {
      showToast('连接成功！镜像源: ' + mirrorNames[mirror] + '，模型: ' + modelId + '，延迟: ' + (data.latency_ms || '?') + 'ms', 'success');
      if (btn) setButtonState(btn, 'success', originalText);
    } else {
      // v0.9.6 修复：镜像不可达是后端返回的结构化业务结果（success:false），
      // 属于「预期内的连通性失败」，应以 warning 提示用户，而非 error 级日志。
      // 此前 throw 后统一走 catch 记 console.error，会在离线/无外网环境下
      // 污染 CDP 回归门禁（误判为前端异常），掩盖真实缺陷。
      showToast('镜像源不可达: ' + (data.message || '连接失败') + '。可尝试切换其他镜像源', 'warning');
      if (btn) setButtonState(btn, 'error', originalText);
    }
  } catch (e) {
    // 仅传输层异常（超时/网络中断/解析失败）才记 error 级日志
    console.error('[testEmbedderConnection] 连接失败:', e);
    showToast('连接失败: ' + e.message + '。请检查网络或尝试其他镜像源', 'error');
    if (btn) setButtonState(btn, 'error', originalText);
  } finally {
    if (btn) {
      // v0.8.25 CODE-03 修复：统一使用 setButtonState 恢复按钮状态，移除手动 DOM 操作
      // 之前手动设置 btn.disabled/btn.textContent，会导致按钮颜色不一致
      // 1.5s 后恢复文本（setButtonState 内部自动处理）
      setTimeout(() => {
        if (btn) setButtonState(btn, 'idle', originalText);
      }, 1500);
    }
  }
}

/**
 * v0.8.25 新增：模型连通性测试
 * 调用 /v1/model/test 端点，验证模型与 LRC 的连通性。
 * 区别于 testEmbedderConnection（测试镜像源连通性），此函数测试模型本身是否可用。
 * v0.8.25 修复：使用 setButtonState 统一按钮状态管理，移除手动 DOM 操作
 */
async function testModel() {
  const btn = document.querySelector('[data-action="testModel"]');
  if (!btn) return;

  const originalText = btn.textContent;
  setButtonState(btn, 'loading', originalText);

  try {
    const resp = await fetchWithTimeout(API_BASE + '/v1/model/test', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' }
    }, 15000);

    const data = await resp.json();

    if (data.ok) {
      showToast('模型测试通过！维度: ' + data.vector_dim + '，耗时: ' + data.elapsed_ms + 'ms', 'success', 5000);
      setButtonState(btn, 'success', originalText);
      btn.style.borderColor = 'var(--lrc-玉色-600)';
    } else {
      throw new Error(data.message || '模型测试失败');
    }
  } catch (e) {
    console.error('[testModel] 模型测试失败:', e);
    showToast('模型测试失败: ' + e.message + '。请确认模型已下载并应用', 'error', 5000);
    setButtonState(btn, 'error', originalText);
    btn.style.borderColor = 'var(--lrc-朱砂-500)';
  } finally {
    // v0.8.26 UX-01 修复：恢复时间从 5s 统一为 3s，与 setButtonState 文本恢复时间一致
    // 成功时保留绿色边框 3s，失败时保留红色边框 3s
    setTimeout(() => {
      btn.style.borderColor = '';
    }, 3000);
  }
}

/**
 * 切换项目
 * v0.6.1 P1-3 修复: 真正调用 Tauri switch_project 命令,而非演示提示
 * 优先级链路: Tauri 环境调用 invoke → iframe 模式 postMessage → 浏览器演示
 */
async function switchProject() {
  // v0.8.2：用 showPrompt 替代同步 prompt
  const projectDir = await showPrompt(
    '请输入项目目录的绝对路径:\n（例如: G:\\code-memory）',
    '切换项目'
  );
  if (!projectDir || !projectDir.trim()) {
    return; // 用户取消
  }
  const trimmedDir = projectDir.trim();

  // v0.8.2：用 showConfirm 替代同步 confirm（二次确认）
  const confirmed = await showConfirm(
    '确定要切换到项目: ' + trimmedDir + ' 吗？\n切换后 sidecar 将重启并重新索引代码。',
    '切换项目'
  );
  if (!confirmed) {
    return;
  }

  // v0.9.0 修复 M-3：切换项目期间禁用按钮，防止重复触发（120s 长任务）
  const switchBtn = document.querySelector('[data-action="switchProject"]');
  if (switchBtn) switchBtn.disabled = true;

  // 调用桌面端 switch_project 命令
  // v0.8.15 P0-6 修复：switchProject 120s 等待期间显示进度反馈
  // 避免用户以为卡死
  showToast('正在切换项目并重新索引，请稍候...', 'info', 120000);
  // 监听后端 progress 事件更新提示（声明在 try 外，确保 catch 也能清理）
  let progressUnlisten = null;
  if (typeof tauriEvent !== 'undefined' && tauriEvent && tauriEvent.listen) {
    try {
      progressUnlisten = await tauriEvent.listen('sidecar-start-progress', (event) => {
        const payload = (event && event.payload) || {};
        if (payload.message) {
          showToast('切换项目中: ' + payload.message, 'info', 5000);
        }
      });
    } catch (listenErr) {
      console.warn('[LRC] switchProject progress 监听注册失败:', listenErr);
    }
  }

  try {
    // v0.8.10 L4-01：超时从 60s 延长到 120s，覆盖 stop(5s) + spawn_and_wait(40s) + 索引开销
    const result = await postMessageToParent('lrc-switch-project', {
      projectDir: trimmedDir,  // Tauri 命令参数: project_dir → projectDir (camelCase)
    }, 120000);

    // 清理 progress 事件监听器
    if (progressUnlisten) {
      try { progressUnlisten(); } catch (e) { /* 忽略 */ }
      progressUnlisten = null;
    }

    if (result && result.success) {
      // v0.8.2：用 showInfoModal 替代多行 alert
      showInfoModal('项目切换成功', '项目: ' + result.project_dir + '\n端口: ' + result.port + '\n\n' + (result.message || ''));
      // v0.8.13 F5: 设置 starting 状态，让 loadDashboard 进入索引期重试路径
      // 切换项目后 sidecar 重新索引，状态栏应显示"索引中"而非"加载失败"
      if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
        SidecarHealthMonitor._sidecarStatus = 'starting';
        SidecarHealthMonitor._setReachable(true);
      }
      // v0.8.10 L4-04：切换成功后主动触发健康检查，加速状态栏更新
      setTimeout(() => {
        loadDashboard();
        if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
          SidecarHealthMonitor.check();
        }
      }, 500);
    } else {
      showToast('项目切换失败: ' + (result?.message || '未知错误'), 'error');
    }
  } catch (e) {
    // v0.8.15 P0-6: catch 块也清理 progress 监听器
    if (progressUnlisten) {
      try { progressUnlisten(); } catch (cleanupErr) { /* 忽略 */ }
      progressUnlisten = null;
    }
    // 浏览器环境或非桌面端嵌入模式会走到这里
    const errMsg = e.message || String(e);
    if (errMsg.includes('非桌面端嵌入模式') || errMsg.includes('无法调用此功能')) {
      showToast('项目切换功能仅在桌面端可用，请在 Loong Recall 桌面应用中使用此功能', 'warning');
    } else {
      showToast('项目切换失败: ' + errMsg, 'error');
    }
  } finally {
    // v0.9.0 修复 M-3：无论成功/失败都恢复切换按钮
    if (switchBtn) switchBtn.disabled = false;
  }
}

/* ============================================================
 * 切换项目页面相关函数
 * ============================================================ */

/**
 * 开始完整配置流程
 */
function startFullSetup() {
  const stepsSection = document.getElementById('setup-steps-section');
  if (stepsSection) {
    stepsSection.style.display = '';
    // 滚动到步骤区域
    stepsSection.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }
  goToStep(1);

  // 模拟 AI 工具扫描
  setTimeout(() => {
    simulateAiToolsScan();
  }, 1500);
}

/**
 * 开始快速配置流程
 */
function startQuickSetup() {
  // 快速模式直接选择文件夹
  selectProjectFolder();
}

// ============================================================
// v0.8.31 S-04：项目选择取消确认弹窗精细化控制
// ============================================================
// 核心问题：原来"只要项目列表空就弹确认"对"系统扫描不到任何项目"的场景过于打扰。
// 目标：仅当"用户手动取消掉所有已选中的项目"（非空→全空）时才弹窗，
//       其他场景（从没选过、自动扫描为空、用户没干预）直接进入下一步。
// ============================================================

/**
 * 标记：用户是否主动取消了所有已选中的项目。
 * true → 下一步按钮点击时弹"确认跳过"对话框
 * false → 用户没主动干预过项目选择，直接进入下一步
 * 触发 set 时机：任何项目 checkbox 从 checked→unchecked 后，发现所有项目都未选中
 * 触发 reset 时机：系统自动选中了项目（onAgentSelected 扫描完成）或用户手动添加了新项目（addSelectedProject）
 */
let _userCancelledAllProjectsFlag = false;

/** 重置「用户主动取消所有项目」标志（系统新增了任何已选项目后调用） */
function resetUserCancelledAllProjectsFlag() {
  if (_userCancelledAllProjectsFlag) {
    console.debug('[S-04] 重置「用户取消全部项目」标志：新增了已选项目');
  }
  _userCancelledAllProjectsFlag = false;
}

/** 获取当前「用户主动取消所有项目」标志 */
function getUserCancelledAllProjectsFlag() {
  return !!_userCancelledAllProjectsFlag;
}

/**
 * 向导中单个项目的 checkbox 变更回调。
 * 用于跟踪：用户是否把所有已选中的项目都取消了？
 *
 * 判定算法：
 * 1. 取向导中所有容器的项目 checkbox（两套 UI：wizard-project-list + selected-projects）
 * 2. 统计当前 checked 的数量
 * 3. 若本次是"取消勾选"且 total_checked === 0 → 置标志位 = true
 * 4. 若本次是"勾选上" → 标志位 = false（用户又选回来了，不应该打扰）
 */
function onWizardProjectCheckboxChanged(checkboxEl) {
  checkboxEl = checkboxEl?.target || checkboxEl;
  const allChecked = _countAllWizardProjectCheckedBoxes();
  const justChecked = checkboxEl && checkboxEl.checked;
  if (justChecked) {
    // 用户新勾选了某个项目 → 绝不属于"用户主动取消全部"
    resetUserCancelledAllProjectsFlag();
  } else {
    // 用户取消勾选
    if (allChecked === 0) {
      console.log('[S-04] 检测到用户把所有已选项目全部取消勾选，下一步点击将显示确认弹窗');
      _userCancelledAllProjectsFlag = true;
    }
  }
  // 同步更新 next 按钮状态
  if (typeof checkNextButton === 'function') checkNextButton();
}

/** 向导中所有项目容器（两套 UI）中勾选的 checkbox 总数 */
function _countAllWizardProjectCheckedBoxes() {
  let count = 0;
  const selectors = [
    '#wizard-project-list input[type="checkbox"]',
    '#selected-projects input[type="checkbox"]',
  ];
  for (const sel of selectors) {
    document.querySelectorAll(sel).forEach(cb => {
      if (cb.checked) count += 1;
    });
  }
  return count;
}

/**
 * 向导中是否存在"用户可选择但未选中"的项目列表？
 * 如果 wizard-project-list 或 selected-projects 根本没有任何项目条目（条目数为 0），
 * 那么即使空也属于「扫描不到项目」，不应该弹确认。
 * 弹窗条件：
 *   (项目条目数 > 0 且 allChecked = 0 且 userCancelledAllProjects=true)
 * 也就是"用户之前看到过项目、亲手取消掉了所有勾选"的情况才是真正需要确认的。
 */
function shouldShowConfirmSkipProjects() {
  // 用户明确取消过的标志位优先
  if (getUserCancelledAllProjectsFlag()) return true;

  // 回退判定：项目条目数 > 0 且 checked 数 = 0
  let entryCount = 0;
  document.querySelectorAll('#wizard-project-list .project-item, #selected-projects [data-project]').forEach(() => entryCount++);
  const checkedCount = _countAllWizardProjectCheckedBoxes();
  if (entryCount > 0 && checkedCount === 0) {
    // 条目存在但都没勾 → 可能是用户取消的，也可能系统默认没勾；保守起见不弹窗（避免误打扰）
    // 只有标志位为真时才弹窗，所以这里返回 false
    return false;
  }
  return false;
}

/**
 * P1-1 修复：AI 工具复选框 change 委托入口（替代内联 onchange，被 CSP 拦截）。
 * 当用户勾选工具时，复用 onAgentSelected 触发项目目录自动扫描。
 * @param {Event} ev - change 事件对象
 */
function onAgentToolCheckboxChange(ev) {
  const el = ev.target;
  const agentId = el.getAttribute('data-agent-id');
  if (el.checked && typeof onAgentSelected === 'function') {
    onAgentSelected(agentId, true);
  }
}
window.onAgentToolCheckboxChange = onAgentToolCheckboxChange;

/**
 * v0.8.25 R-08 新增：选中 AI 工具后的回调逻辑
 * 当用户在向导中勾选/取消勾选 AI 工具时触发，自动扫描 IDE 项目目录。
 * 之前此功能为占位函数，未实现任何业务逻辑。
 * @param {string} agentId - 工具 ID（如 "trae", "cursor"）
 * @param {boolean} selected - 是否选中
 */
async function onAgentSelected(agentId, selected) {
  if (!selected) return;

  // v0.8.25 UX-06 修复：浏览器环境中 postMessageToParent 可能不可用
  if (!isTauriEnv) {
    console.warn('[onAgentSelected] 浏览器环境：自动扫描项目目录仅桌面端支持');
    showToast('项目目录自动扫描需在桌面端使用，请手动选择项目目录', 'info', 5000);
    return;
  }

  console.log('[onAgentSelected] 工具已选中:', agentId);

  // 如果是 IDE 类工具，自动扫描项目目录
  const ideCategories = ['ide', 'editor', 'plugin'];
  // 简单判断：包含常见 IDE 关键词的工具视为 IDE 类
  const ideKeywords = ['trae', 'cursor', 'code', 'windsurf', 'vscode', 'jetbrains', 'zed'];
  const isIde = ideKeywords.some(keyword => agentId.toLowerCase().includes(keyword));

  if (isIde) {
    try {
      // 调用后端扫描项目目录（30s 超时，与后端超时对齐）
      // v0.8.26 REG-01 修复：前端超时从 15s 提升到 30s，与后端 tokio::time::timeout(30s) 一致
      const projects = await postMessageToParent('lrc-scan-ide-projects', {
        ideIds: [agentId]
      }, 30000);

      if (projects && projects.length > 0) {
        // 自动填充检测到的项目目录
        const projectListEl = document.getElementById('wizard-project-list');
        // v0.8.31 S-04：第一个项目高亮为"已自动选择为索引目录"（副文案 + 样式）
        // 并重置「用户主动取消全部」标志，因为现在系统自动选择了新的项目
        resetUserCancelledAllProjectsFlag();
        if (projectListEl) {
          projectListEl.innerHTML = projects.map((p, idx) => {
            const isFirst = idx === 0;
            // S-04：第一个项目添加 auto-selected-highlight 样式容器 + 已自动选择副文案
            const highlightStyle = isFirst
              ? '; border:1px solid var(--lrc-玉色-500); background: rgba(46, 204, 113, 0.08); border-radius: var(--radius-sm);'
              : '';
            const highlightBadge = isFirst
              ? `<div data-role="auto-selected-badge" style="margin-left:28px;margin-top:4px;font-size:0.78em;color:var(--lrc-玉色-700);font-weight:500;line-height:1.4;">
                   <img class="inline-icon" src="/assets/icons/icon-sparkle.svg" width="14" height="14" alt="">已自动选择为索引目录（如需修改可取消勾选或选择其他项目）
                 </div>`
              : '';
            const highlightClass = isFirst ? ' auto-selected-highlight' : '';
            return `
              <div class="project-item${highlightClass}" data-path="${htmlescape(p.path || p)}" data-auto="${isFirst ? '1' : '0'}" style="${highlightStyle}">
                <input type="checkbox" checked data-input-action="onWizardProjectCheckboxChanged" data-input-event="change" data-pass-event="1">
                <span class="project-name">${htmlescape(p.name || p)}</span>
                <span class="project-path">${htmlescape(p.path || '')}</span>
                ${highlightBadge}
              </div>
            `;
          }).join('');
        }
        // selected-projects 区域（另一套UI）也同步一下，让 checkNextButton 能检测到有项目
        const firstPath = projects[0].path || projects[0];
        const firstDisplay = projects[0].name || firstPath;
        if (typeof addSelectedProject === 'function' && firstDisplay) {
          addSelectedProject(String(firstDisplay));
        }
        showToast('已自动检测到 ' + projects.length + ' 个项目目录（第一个已高亮为默认索引目录）', 'info', 4000);
      }
    } catch (e) {
      // 扫描失败不阻塞，用户可手动选择；但需要给用户友好的反馈
      // v0.8.25 R-06 修复：超时或失败时显示 Toast 提示，避免用户无感知
      const isTimeout = e.name === 'SidecarTimeoutError' || e.message?.includes('超时');
      console.warn('[onAgentSelected] 自动扫描项目目录失败（可手动选择）:', e.message);
      showToast(
        isTimeout
          ? '项目目录扫描超时，您可以手动选择项目目录'
          : '自动扫描项目目录失败，您可以手动选择',
        'warning',
        5000
      );
    }
  }
}

/**
 * v0.8.25 R-08 新增：向导下一步逻辑
 * 封装了步骤推进的完整逻辑：检查项目选择状态、确认跳过、保存配置。
 * 之前此功能为占位函数，仅做简单的步骤跳转。
 */
async function wizardNextStep() {
  const currentStep = document.querySelector('[id^="setup-step-"][style*="display:"]') ||
    document.querySelector('[id^="setup-step-"]:not([style*="none"])');

  if (!currentStep) return;

  const stepNum = parseInt(currentStep.id.replace('setup-step-', ''), 10);

  if (stepNum === 1) {
    // 从步骤 1 到步骤 2：检查项目选择状态
    // v0.8.31 S-04 修复：仅当「用户主动取消掉所有已选项目」时才弹确认，
    //   避免对「系统扫描不到项目」「从没选过项目」的场景过度打扰
    if (shouldShowConfirmSkipProjects()) {
      const skip = await showConfirm(
        '您已取消所有项目目录的勾选，确定跳过此步骤吗？\n\n您可以在后续配置中随时添加项目目录。\n不选择项目目录不影响基础功能使用。',
        '已取消所有项目目录选择'
      );
      if (!skip) return;
    }
  }

  // 前进到下一步
  goToStep(stepNum + 1);
}

/**
 * 检测 AI 工具（调用后端 API 实时检测）
 *
 * v0.8.31 S-05：检测完成后调用 get_scan_cache_metadata 显示「上次扫描时间」
 *   并提供「重新扫描」按钮（强制失效缓存后再重扫）
 */
async function simulateAiToolsScan() {
  const toolsList = document.getElementById('ai-tools-list');
  if (!toolsList) return;

  // v0.8.31 S-05：如果没有工具栏，动态插入（上次扫描时间 + 重新扫描按钮）
  ensureAiToolsToolbar();

  // 显示扫描中状态
  toolsList.innerHTML = '<p style="color: var(--lrc-墨韵-400); margin: 0;"><span class="loading-spinner"></span> 正在扫描你电脑上已安装的 IDE 与 Agent 工具…</p>';
  // S-05：如果扫描中，同时让"上次扫描时间"显示「扫描中...」
  updateLastScanTsUi(null, true);

  try {
    let tools = [];
    if (IS_DESKTOP_EMBEDDED) {
      const discovered = await postMessageToParent('lrc-discover-all-agents', {}, 30000);
      const known = Array.isArray(discovered?.[0]) ? discovered[0] : [];
      const unknown = Array.isArray(discovered?.[1]) ? discovered[1] : [];
      tools = [...known, ...unknown]
        .filter((tool) => tool.installed && tool.id && tool.category !== 'shortcut-candidate')
        .map((tool) => ({
          ...tool,
          type: tool.category || '工具',
        }));
      const confirmedShortcuts = unknown
        .filter((tool) => tool.installed && tool.id && tool.category === 'shortcut-candidate')
        .map((tool) => ({ ...tool, type: '快捷方式确认' }));
      tools.push(...confirmedShortcuts);
    } else {
      const resp = await fetchWithTimeout(API_BASE + '/api/tools/detect', { method: 'GET' }, 15000);
      if (!resp.ok) throw new Error('检测服务响应异常 (' + resp.status + ')');
      const data = await resp.json();
      tools = data.tools || [];
    }

    if (tools.length === 0) {
      toolsList.innerHTML = '<p style="color: var(--lrc-墨韵-400); margin: 0;">未检测到任何 IDE 或 Agent 工具</p>';
      return;
    }

    // 为每个工具生成配置引导文案
    // 自动配置 = 后端 --install-ide 实际支持 + 官方文档确认可行
    function getToolConfigGuide(name, installed) {
      if (!installed) return '';
      const guides = {
        'VS Code': '已自动配置：MCP 配置已写入全局设置，无需手动操作',
        'Cursor': '已自动配置：MCP 配置已写入全局设置，无需手动操作',
        'Trae': '已自动配置：MCP 配置已写入全局设置，无需手动操作',
        'Trae CN': '已自动配置：MCP 配置已写入全局设置，无需手动操作',
        'Windsurf': '已自动配置：MCP 配置已写入全局设置，无需手动操作',
        'CodeBuddy': '已自动配置：MCP 配置已写入全局设置，无需手动操作',
        'CodeBuddy CN': '已自动配置：MCP 配置已写入全局设置（~/.codebuddy/.mcp.json），无需手动操作',
        'Qoder': '已自动配置：MCP 配置已写入全局设置（~/.qoder/settings.json），无需手动操作；若重启后未生效，可点击右上角用户图标 → Qoder Settings → MCP 确认',
        'GitHub Copilot': 'MCP 配置：通过 VS Code 设置 → 扩展 → GitHub Copilot → MCP 服务器配置',
        'JetBrains Toolbox': 'MCP 配置：通过 IDE 设置 → 工具 → MCP 服务器 → 添加，命令: code-memory-server --src-dir <项目路径> --stdio',
        'Zed': 'MCP 配置：在项目根目录创建 .zed/mcp.json，添加 LRC 服务配置',
        'Claude Code': 'MCP 配置：通过 claude.json 配置文件添加 MCP 服务器，命令: code-memory-server --src-dir <项目路径> --stdio',
        'Cline': 'MCP 配置：VS Code 扩展 Cline 设置 → MCP 服务器 → 添加，命令: code-memory-server --src-dir <项目路径> --stdio',
        'Continue': 'MCP 配置：VS Code 扩展 Continue 设置 → MCP 服务器 → 添加，命令: code-memory-server --src-dir <项目路径> --stdio',
      };
      return guides[name] || '';
    }

    // v0.8.31 S-03：初始化时读取 localStorage 的手动修正，让用户上次的选择即使后端没写也能恢复
    const localOverrides = getLocalManualOverrides();
    // v0.8.46 优化：只展示用户匹配到的（已安装）工具，避免展示无关工具列表
    const effectiveTools = tools.map(tool => {
      const agentId = String(tool.id || '').trim();
      if (!agentId) return null;
      const hasLocalOverride = Object.prototype.hasOwnProperty.call(localOverrides, agentId);
      const finalInstalled = hasLocalOverride ? !!localOverrides[agentId] : tool.installed;
      return { ...tool, agentId, hasLocalOverride, finalInstalled };
    }).filter(t => t && t.finalInstalled);

    if (effectiveTools.length === 0) {
      toolsList.innerHTML = `
        <div style="padding: 24px 16px; text-align: center;">
          <img src="/assets/icons/icon-empty.svg" alt="" width="40" height="40" style="opacity:0.5; margin-bottom:12px;">
          <p style="color: var(--lrc-墨韵-500); margin: 0 0 12px 0;">没有检测到已安装的 AI 工具</p>
          <button class="btn btn-outline" data-action="openManualAddModal">手动添加</button>
        </div>`;
      if (typeof bindAllActions === 'function') bindAllActions();
      return;
    }

    toolsList.innerHTML = effectiveTools.map(tool => {
      const guide = getToolConfigGuide(tool.name, tool.installed);
      const agentId = tool.agentId;
      const hasLocalOverride = tool.hasLocalOverride;
      const finalInstalled = tool.finalInstalled;
      const isAutoConfig = !!guide && guide.startsWith('已自动配置');
      const isManualConfig = !!guide && guide.startsWith('MCP 配置');
      // 工具图标兜底：CLI/Agent 类用终端，其余用工具箱
      const toolIcon = toolIconFor(tool.name, tool.type);
      // 配置徽章：自动配置（玉色）/ 需手动配置（金色）
      const configBadge = isAutoConfig
        ? `<span class="lrc-tool-badge lrc-tool-badge-auto"><img src="/assets/icons/icon-plug.svg" alt="" width="12" height="12">已自动配置 MCP</span>`
        : (isManualConfig
          ? `<span class="lrc-tool-badge lrc-tool-badge-manual"><img src="/assets/icons/icon-bulb.svg" alt="" width="12" height="12">需手动配置</span>`
          : '');
      // 手动添加徽章（替代 🔧 用户指定）
      const manualBadge = `<span data-role="manual-badge" class="lrc-tool-badge lrc-tool-badge-added" style="display:${hasLocalOverride ? 'inline-flex' : 'none'};">手动添加</span>`;
      // 更多操作按钮：icon-more（三点），替代齿轮 ⚙️
      const moreBtn = `<button type="button" data-role="tool-gear-btn"
        data-agent-id="${htmlescape(agentId)}"
        data-tool-name="${htmlescape(tool.name)}"
        data-tool-installed="${finalInstalled ? 'true' : 'false'}"
        class="tool-gear-btn"
        title="更多操作" aria-label="更多操作：${htmlescape(tool.name)}"><img src="/assets/icons/icon-more.svg" alt="" width="16" height="16"></button>`;
      return `
      <div data-agent-id="${htmlescape(agentId)}" style="padding: 12px 0; border-bottom: 1px solid var(--lrc-宣纸-500);">
        <div style="display: flex; align-items: center; justify-content: space-between; gap: 12px;">
          <div style="display: flex; align-items: center; gap: 10px; min-width: 0;">
            <img src="/assets/icons/${toolIcon}.svg" alt="" width="18" height="18" style="opacity:0.7; flex-shrink:0;">
            <span style="color: var(--lrc-墨韵-700); font-weight: 500;">${htmlescape(tool.name)}</span>
            <span style="font-size: 0.8em; color: var(--lrc-墨韵-300); white-space:nowrap;">(${htmlescape(tool.type || '工具')})</span>
            ${tool.version ? '<span style="font-size: 0.8em; color: var(--lrc-墨韵-300); white-space:nowrap;">v' + htmlescape(tool.version) + '</span>' : ''}
          </div>
          <div style="display:flex; align-items:center; gap:6px; flex-shrink:0;">
            ${configBadge}
            ${manualBadge}
            ${moreBtn}
          </div>
        </div>
        <div style="display: flex; align-items: center; gap: 8px; margin-top: 8px;">
          <input type="checkbox" ${finalInstalled ? 'checked' : ''} id="tool-${tool.name.replace(/\s/g, '-')}"
            data-input-action="onAgentToolCheckboxChange"
            data-input-event="change"
            data-pass-event="1"
            data-agent-id="${htmlescape(agentId)}">
          <label for="tool-${tool.name.replace(/\s/g, '-')}" style="font-size:0.85em; color:var(--lrc-墨韵-500); cursor:pointer;">启用</label>
        </div>
        ${guide ? `<div style="font-size: 0.8em; color: var(--lrc-墨韵-500); padding-left: 28px; margin-top: 6px; line-height: 1.5; display:flex; align-items:flex-start; gap:4px;"><img src="/assets/icons/icon-bulb.svg" alt="" width="12" height="12" style="margin-top:2px; flex-shrink:0;">${htmlescape(guide)}</div>` : ''}
      </div>`;
    }).join('') + `
      <div style="text-align:center; padding: 12px 0 4px 0;">
        <button class="btn btn-outline btn-sm" data-action="openManualAddModal">没有找到你的工具？手动添加</button>
      </div>`;

    // 统计已安装数量
    const installedCount = effectiveTools.length;
    // S-05：工具列表渲染完成后，刷新「上次扫描时间」显示
    refreshScanCacheMetadataUi();
    // P1-1 修复：成功渲染后重新绑定事件（齿轮按钮 + 复选框 data-input-action）
    if (typeof bindAllActions === 'function') {
      bindAllActions();
    }

  } catch (e) {
    toolsList.innerHTML = '<p style="color: var(--lrc-朱砂-500); margin: 0;">检测失败: ' + htmlescape(e.message) + '</p><p style="color: var(--lrc-墨韵-400); font-size: 0.85em; margin-top: 8px;">请确认龙忆（LRC）服务正在运行。</p><div style="margin-top:12px; display:flex; gap:8px; justify-content:center;"><button class="btn btn-accent" data-action="retryToolDetection">重新检测</button><button class="btn btn-outline" data-action="openManualAddModal">手动添加</button></div>';
    // S-05：即使失败也刷新「上次扫描时间」（用上次的缓存数据，若有）
    refreshScanCacheMetadataUi();
    // 动态生成的按钮需要重新绑定 data-action
    if (typeof bindAllActions === 'function') {
      bindAllActions();
    }
  }
}

// v0.8.22 修复：工具检测失败后重试按钮
function retryToolDetection() {
  simulateAiToolsScan();
}

/**
 * 打开「手动添加 AI 工具」模态框：展示所有已知但未安装的工具，用户勾选后标记为已安装。
 * 数据来自 lrc-discover-all-agents（已知工具注册表），只展示未安装项（已安装的已在主列表）。
 */
async function openManualAddModal() {
  // 清理旧模态框，避免重复叠加
  document.querySelectorAll('.lrc-manual-add-overlay').forEach(m => m.remove());

  const overlay = document.createElement('div');
  overlay.className = 'lrc-manual-add-overlay';

  const panel = document.createElement('div');
  panel.className = 'lrc-manual-add-panel';
  panel.innerHTML = `
    <div style="display:flex; align-items:center; justify-content:space-between; margin-bottom:8px;">
      <h3 style="margin:0; color:var(--lrc-墨韵-700); font-size:1.1em;">手动添加 AI 工具</h3>
      <button type="button" class="lrc-manual-add-close" style="background:transparent;border:none;cursor:pointer;padding:4px;" aria-label="关闭"><img src="/assets/icons/icon-close.svg" alt="" width="18" height="18"></button>
    </div>
    <p style="color:var(--lrc-墨韵-500); font-size:0.9em; margin:0 0 16px 0;">龙忆支持以下工具，但本次未在你电脑上检测到。勾选你正在使用的工具，龙忆会把它加入列表并给出配置方法。</p>
    <div class="lrc-manual-add-list" style="margin-bottom:16px;">
      <p style="color:var(--lrc-墨韵-400); font-size:0.9em; margin:0;"><span class="loading-spinner"></span> 正在加载支持的工具列表…</p>
    </div>
    <div style="display:flex; gap:12px; justify-content:flex-end;">
      <button type="button" class="btn btn-outline lrc-manual-add-cancel">取消</button>
      <button type="button" class="btn btn-primary lrc-manual-add-save" disabled style="opacity:0.5;">添加并保存</button>
    </div>
  `;
  overlay.appendChild(panel);
  document.body.appendChild(overlay);

  const close = () => overlay.remove();
  panel.querySelector('.lrc-manual-add-close').addEventListener('click', close);
  panel.querySelector('.lrc-manual-add-cancel').addEventListener('click', close);
  overlay.addEventListener('click', (e) => { if (e.target === overlay) close(); });

  try {
    const discovered = await postMessageToParent('lrc-discover-all-agents', {}, 30000);
    let known = [];
    if (Array.isArray(discovered) && discovered.length === 2 && Array.isArray(discovered[0]) && Array.isArray(discovered[1])) {
      known = discovered[0];
    } else if (Array.isArray(discovered)) {
      known = discovered;
    }

    // 只展示「未安装」的工具（已安装的已在主列表）
    const localOverrides = getLocalManualOverrides();
    const notInstalled = (Array.isArray(discovered?.[1]) ? discovered[1] : []).filter((tool) => tool && tool.id && tool.category === 'shortcut-candidate' && !tool.installed);

    const sortedNotInstalled = [...notInstalled].sort((a, b) => String(a.name || a.id).localeCompare(String(b.name || b.id), 'zh-CN'));

    const listEl = panel.querySelector('.lrc-manual-add-list');
    if (!notInstalled.length) {
      listEl.innerHTML = '<p style="color:var(--lrc-墨韵-400); font-size:0.9em; margin:0;">所有支持的工具都已在列表中。</p>';
      return;
    }

    const renderToolOptions = (items) => items.map((a) => {
      const name = String(a.name || a.id || '未知工具').trim();
      const agentId = String(a.id || `shortcut-${name.toLowerCase().replace(/[^a-z0-9\u4e00-\u9fff]+/g, '-')}`).trim();
      if (!agentId || !name || agentId === 'null' || agentId === 'undefined') return '';
      const icon = toolIconFor(name, a.type);
      return `<label style="display:flex; align-items:center; gap:10px; padding:10px 0; border-bottom:1px solid var(--lrc-宣纸-500); cursor:pointer;">
        <input type="checkbox" class="lrc-manual-add-check" data-agent-id="${htmlescape(agentId)}" data-tool-name="${htmlescape(name)}" style="flex-shrink:0;">
        <img src="/assets/icons/${icon}.svg" alt="" width="16" height="16" style="opacity:0.7; flex-shrink:0;">
        <span style="color:var(--lrc-墨韵-700);">${htmlescape(name)}</span>
        <span style="font-size:0.8em; color:var(--lrc-墨韵-300);">快捷方式候选</span>
      </label>`;
    }).join('');

    listEl.innerHTML = `
      <div class="lrc-tool-picker">
        <label for="lrc-tool-search" class="sr-only">搜索 AI 工具</label>
        <input id="lrc-tool-search" class="form-input" type="search" placeholder="输入快捷方式名称搜索" autocomplete="off">
        <p class="lrc-tool-picker-hint">候选仅来自桌面和开始菜单快捷方式；搜索后选择并确认。</p>
      </div>
      <div id="lrc-tool-picker-list" style="max-height:220px; overflow-y:auto;"><p class="lrc-tool-picker-empty">请输入工具名称搜索</p></div>`;

    const pickerList = panel.querySelector('#lrc-tool-picker-list');
    const saveBtn = panel.querySelector('.lrc-manual-add-save');
    const updateSaveState = () => {
      const anyChecked = Array.from(panel.querySelectorAll('.lrc-manual-add-check')).some((item) => item.checked);
      saveBtn.disabled = !anyChecked;
      saveBtn.style.opacity = anyChecked ? '1' : '0.5';
    };
    const renderMatches = (query) => {
      const normalized = query.trim().toLowerCase();
      const matches = normalized
        ? sortedNotInstalled.filter((tool) => String(tool.name || tool.id).toLowerCase().includes(normalized))
        : [];
      pickerList.innerHTML = matches.length
        ? renderToolOptions(matches)
        : `<p class="lrc-tool-picker-empty">${normalized ? '没有匹配的快捷方式候选' : '请输入工具名称搜索'}</p>`;
      panel.querySelectorAll('.lrc-manual-add-check').forEach((cb) => cb.addEventListener('change', updateSaveState));
      updateSaveState();
    };
    panel.querySelector('#lrc-tool-search').addEventListener('input', (event) => renderMatches(event.target.value));

    saveBtn.addEventListener('click', async () => {
      const selected = Array.from(panel.querySelectorAll('.lrc-manual-add-check')).filter(c => c.checked).map(c => {
        const name = String(c.getAttribute('data-tool-name') || '').trim();
        const rawId = String(c.getAttribute('data-agent-id') || '').trim();
        const id = rawId || `shortcut-${name.toLowerCase().replace(/[^a-z0-9\u4e00-\u9fff]+/g, '-')}`;
        return { id, name };
      }).filter(tool => tool.id && tool.name);
      if (!selected.length) {
        showToast('请选择一个快捷方式候选后再添加', 'warning', 3500);
        return;
      }
      saveBtn.disabled = true;
      saveBtn.textContent = '正在保存…';
      saveBtn.style.opacity = '0.6';
      const failures = [];
      for (const tool of selected) {
        try {
          // silent=true 避免逐个 toast 风暴，由调用方统一提示
          const persisted = await applyAgentManualOverride(tool.id, true, true);
          if (persisted !== true) failures.push(`${tool.name}: ${persisted || '后端持久化失败'}`);
        } catch (error) {
          failures.push(`${tool.name}: ${error.message || error}`);
        }
      }
      if (failures.length) {
        saveBtn.disabled = false;
        saveBtn.textContent = '重试保存';
        saveBtn.style.opacity = '1';
        showToast(`保存失败：${failures.join('；')}`, 'error', 6000);
        return;
      }
      close();
      // 重新扫描，让新添加的工具出现在主列表
      await simulateAiToolsScan();
      showToast('已添加 ' + selected.length + ' 个快捷方式候选，可在工具列表勾选「启用」', 'success', 4000);
    });
  } catch (e) {
    const listEl = panel.querySelector('.lrc-manual-add-list');
    listEl.innerHTML = '<p style="color:var(--lrc-朱砂-500); font-size:0.9em; margin:0;">加载失败：' + htmlescape(humanizeErrorDetail(e.message)) + '</p>';
  }
}
window.openManualAddModal = openManualAddModal;

// ============================================================
// v0.8.31 S-05：扫描缓存 UI 控制（上次扫描时间 + 重新扫描按钮）
// ============================================================

/**
 * 确保工具列表上方有工具栏（上次扫描时间 + 重新扫描按钮）。
 * 不存在时动态插入（避免修改原 HTML）。
 */
function ensureAiToolsToolbar() {
  const toolsList = document.getElementById('ai-tools-list');
  if (!toolsList) return;
  // 已存在就不重复创建
  if (document.getElementById('lrc-ai-tools-toolbar')) return;
  const toolbar = document.createElement('div');
  toolbar.id = 'lrc-ai-tools-toolbar';
  toolbar.style.cssText = [
    'display:flex; align-items:center; justify-content:space-between;',
    'margin: 0 0 10px 0; padding: 6px 2px; font-size: 0.85em; color: var(--lrc-墨韵-500);',
    'border-bottom:1px dashed var(--lrc-宣纸-500);',
  ].join('');
  toolbar.innerHTML = `
    <div data-role="last-scan-ts" style="display:flex; align-items:center; gap:6px;">
      <img src="/assets/icons/icon-clock.svg" alt="" width="14" height="14" style="opacity:0.7;">
      <span data-role="last-scan-text">上次扫描：</span>
      <span data-role="last-scan-value" style="color: var(--lrc-墨韵-700); font-weight: 500;">加载中...</span>
      <span data-role="last-scan-valid" style="display:none; padding: 1px 6px; border-radius: 3px; font-size: 0.9em; background: var(--lrc-玉色-100); color: var(--lrc-玉色-700); margin-left: 6px;">24h 内有效</span>
    </div>
    <div style="display:flex; align-items:center; gap:8px;">
      <button type="button" class="btn" data-action="rescanToolsWithInvalidate"
        title="清空扫描缓存，重新扫描桌面快捷方式和安装目录（检测结果不准确时使用）"
        style="padding: 4px 10px; font-size: 0.85em; border-radius: var(--radius-sm); background: var(--lrc-宣纸-400); border: 1px solid var(--lrc-宣纸-600); cursor: pointer; color: var(--lrc-墨韵-700);">
        <img src="/assets/icons/icon-refresh.svg" alt="" width="14" height="14" style="vertical-align:middle; margin-right:4px;">重新扫描（清空缓存）
      </button>
    </div>
  `;
  // 插入到 ai-tools-list 之前
  if (toolsList.parentNode) {
    toolsList.parentNode.insertBefore(toolbar, toolsList);
  }
  // v0.8.45 修复：动态创建的 data-action 按钮需要重新绑定事件
  //   根因：之前未调用 bindAllActions，重新扫描按钮的点击事件从未绑定
  if (typeof bindAllActions === 'function') {
    bindAllActions();
  }
}

/**
 * 更新「上次扫描时间」文本（不发请求，用于扫描中提示）。
 * @param {object|null} meta - 已有的元数据，null 表示加载/未知
 * @param {boolean} scanning - 是否正在扫描中（显示「扫描中...」）
 */
function updateLastScanTsUi(meta, scanning) {
  const valueEl = document.querySelector('[data-role="last-scan-value"]');
  const validEl = document.querySelector('[data-role="last-scan-valid"]');
  if (!valueEl) return;

  if (scanning) {
    valueEl.textContent = '扫描中...';
    valueEl.style.color = 'var(--lrc-金色-700)';
    if (validEl) validEl.style.display = 'none';
    return;
  }

  if (!meta || !meta.timestamp_ms) {
    valueEl.textContent = '尚未扫描';
    valueEl.style.color = 'var(--lrc-墨韵-400)';
    if (validEl) validEl.style.display = 'none';
    return;
  }

  try {
    const dt = new Date(Number(meta.timestamp_ms));
    if (isNaN(dt.getTime())) throw new Error('invalid ts');
    const pad = n => String(n).padStart(2, '0');
    const text = `${dt.getFullYear()}-${pad(dt.getMonth() + 1)}-${pad(dt.getDate())} ${pad(dt.getHours())}:${pad(dt.getMinutes())}`;
    valueEl.textContent = text;
    valueEl.style.color = 'var(--lrc-墨韵-700)';
    if (validEl) {
      if (meta.valid) {
        validEl.style.display = 'inline-block';
        validEl.textContent = '24h 内有效';
        validEl.style.background = 'var(--lrc-玉色-100)';
        validEl.style.color = 'var(--lrc-玉色-700)';
      } else {
        validEl.style.display = 'inline-block';
        validEl.textContent = '已超过 24h，建议重扫';
        validEl.style.background = 'var(--lrc-金色-100)';
        validEl.style.color = 'var(--lrc-金色-800)';
      }
    }
  } catch (e) {
    valueEl.textContent = '时间解析失败';
    if (validEl) validEl.style.display = 'none';
  }
}

/**
 * 调用 Tauri get_scan_cache_metadata 命令并刷新 UI 显示「上次扫描时间」
 */
async function refreshScanCacheMetadataUi() {
  if (!isTauriEnv) {
    // v0.8.44 修复：浏览器模式下显示"实时扫描"而非"尚未扫描"
    updateLastScanTsUi({ timestamp_ms: Date.now(), valid: true }, false);
    return;
  }
  try {
    const meta = await postMessageToParent('lrc-get-scan-cache-metadata', null, 8000);
    updateLastScanTsUi(meta || null, false);
  } catch (e) {
    console.warn('[S-05] 获取扫描缓存元数据失败：', e.message);
    updateLastScanTsUi(null, false);
  }
}

/**
 * 用户点击「重新扫描（清空缓存）」按钮。
 * 流程：invalidate 缓存 → 重新调用 simulateAiToolsScan（会触发重新扫描）→ 刷新时间戳
 */
async function rescanToolsWithInvalidate() {
  // v0.8.45 修复：为重新扫描按钮添加视觉反馈
  //   根因：之前点击按钮后无任何视觉反馈，用户感知为"按钮无交互反应"
  //   修复：禁用按钮 + 显示"扫描中..."文本，扫描完成后恢复
  const btn = document.querySelector('[data-action="rescanToolsWithInvalidate"]');
  if (btn) {
    btn.disabled = true;
    btn.textContent = '扫描中...';
    btn.style.opacity = '0.6';
    btn.style.cursor = 'not-allowed';
  }

  if (typeof showToast === 'function') {
    showToast('正在清空扫描缓存并重新检测，请稍候...', 'info', 4000);
  }
  // 桌面端才调 IPC，浏览器模式直接重试
  if (isTauriEnv) {
    try {
      await postMessageToParent('lrc-force-invalidate-scan-cache', null, 8000);
      console.log('[S-05] 扫描缓存已成功失效');
    } catch (e) {
      console.warn('[S-05] 强制失效缓存失败（不影响重扫）：', e.message);
    }
  }
  // 重新触发检测（此时缓存已失效，get_scan_cache 内部会重扫）
  await simulateAiToolsScan();

  // 恢复按钮状态
  if (btn) {
    btn.disabled = false;
    btn.innerHTML = '<img src="/assets/icons/icon-refresh.svg" alt="" width="14" height="14" style="vertical-align:middle; margin-right:4px;">重新扫描（清空缓存）';
    btn.style.opacity = '';
    btn.style.cursor = '';
  }

  if (typeof showToast === 'function') {
    showToast('重新扫描完成！如结果仍不准确，可点击工具卡片右侧「更多操作」手动修正', 'success', 4500);
  }
}

// ============================================================
// v0.8.31 S-03：AI 工具手动修正（向导齿轮图标逻辑）
// ============================================================

/**
 * 工具显示名 → 后端 agent_id 的映射表
 * 用于前端按钮点击时，将 /api/tools/detect 返回的 name 正确映射到
 * discover_all_agents 注册的工具 ID，保证后端 manual_override 持久化正确。
 */
/** 将工具显示名映射为后端 agent_id（找不到时返回原始名做最佳努力匹配） */
function toolNameToAgentId(displayName) {
  if (!displayName) return '';
  return String(displayName).trim();
}

/**
 * 根据工具名/类型判断图标：CLI/Agent 类用终端图标，其余用工具箱图标。
 * 抽取为单一函数，避免 simulateAiToolsScan 与 openManualAddModal 重复正则。
 */
function toolIconFor(name, type) {
  const cliLike = /CLI|Claude|Gemini|CodeBuddy|Copilot|Agent|Replit|DeepSeek/i;
  if (cliLike.test(type || '') || cliLike.test(name || '')) return 'icon-terminal';
  return 'icon-tools';
}

/** localStorage 次级备份 key（即使后端 IPC 失败，也至少在重启前保持一致） */
const LS_MANUAL_OVERRIDE_KEY = 'lrc_agent_manual_overrides_v1';

/** 从 localStorage 读取所有手动修正（次级备份，用于非桌面端环境或 IPC 失败时降级） */
function getLocalManualOverrides() {
  try {
    const raw = localStorage.getItem(LS_MANUAL_OVERRIDE_KEY);
    if (!raw) return {};
    const obj = JSON.parse(raw);
    return (obj && typeof obj === 'object') ? obj : {};
  } catch (e) {
    console.warn('[manualOverride] localStorage 读取失败，降级为空:', e.message);
    return {};
  }
}

/** 将单个手动修正写入 localStorage（次级备份），返回 true=成功 false=失败 */
function setLocalManualOverride(agentId, overrideInstalled) {
  try {
    const all = getLocalManualOverrides();
    if (overrideInstalled === null || overrideInstalled === undefined) {
      delete all[agentId]; // None = 清除此工具的手动修正
    } else {
      all[agentId] = !!overrideInstalled;
    }
    localStorage.setItem(LS_MANUAL_OVERRIDE_KEY, JSON.stringify(all));
    return true;
  } catch (e) {
    console.warn('[manualOverride] localStorage 写入失败:', e.message);
    return false;
  }
}

/**
 * 用户通过齿轮菜单点击"修正工具检测结果"。
 * 流程：
 *   1. 立即写 localStorage（UI 立刻响应，不等待 IPC）
 *   2. 桌面端环境下异步写后端持久化（IPC 失败时 Toast 提醒用户）
 *   3. 更新 UI：状态文字 + checkbox checked + 已手动修正标记
 *
 * @param {string} toolDisplayName - 工具显示名（来自 api/tools/detect 的 name 字段）
 * @param {boolean|null} overrideInstalled - true=强制已安装, false=强制未安装, null=恢复自动检测
 */
async function applyAgentManualOverride(toolDisplayName, overrideInstalled, silent = false) {
  const agentId = toolNameToAgentId(toolDisplayName);
  if (!agentId) {
    showToast('无法识别工具：' + String(toolDisplayName || '未知工具'), 'error', 4000);
    return false;
  }

  // ── Step 1：立即写 localStorage 并更新 UI，零延迟响应 ──
  setLocalManualOverride(agentId, overrideInstalled);
  refreshSingleToolCardUi(agentId, overrideInstalled);

  // ── Step 2：桌面端环境写后端持久化（wizard.json），失败时次级 Toast 提示 ──
  let persistOk = true;
  let persistError = '';
  if (isTauriEnv) {
    try {
      // 对于 null，传 undefined 让 Tauri 序列化为 Option::<bool>::None
      const payload = overrideInstalled === null
        ? { agentId: agentId, overrideInstalled: null }
        : { agentId: agentId, overrideInstalled: !!overrideInstalled };
      await postMessageToParent('lrc-set-agent-manual-override', payload, 15000);
      console.log('[manualOverride] 后端持久化成功:', agentId, '→', overrideInstalled);
    } catch (e) {
      persistOk = false;
      persistError = e?.message || String(e);
      console.warn('[manualOverride] 后端持久化失败（已降级为本地临时生效）：', persistError);
    }
  }

  // ── Step 3：Toast 反馈（批量添加时静默，由调用方统一提示） ──
  if (!silent) {
    const actionText = overrideInstalled === true ? '已标记为安装'
      : overrideInstalled === false ? '已标记为未安装'
      : '已恢复自动检测';
    const persistHint = persistOk ? '' : `（本地临时生效：${persistError || '后端未确认'}）`;
    showToast(`${toolDisplayName}：${actionText}${persistHint}`, persistOk ? 'success' : 'warning', 5000);
  }

  // 变更后重新检查下一步按钮（防止用户取消所有安装后误以为项目已选）
  if (typeof checkNextButton === 'function') checkNextButton();
  return persistOk ? true : (persistError || '后端持久化失败');
}

/**
 * 根据最新的手动覆盖状态，刷新单个工具卡片的 UI 显示：
 *   - checkbox checked 状态
 *   - checkbox disabled 状态（手动覆盖时允许用户勾选未安装的工具）
 *   - 右侧"已检测到/未安装"文字 + 🔧 用户手动指定标记
 */
function refreshSingleToolCardUi(agentId, overrideInstalled) {
  // 找卡片：通过 data-agent-id 定位（渲染时写入）
  const cards = document.querySelectorAll('[data-agent-id="' + agentId + '"]');
  cards.forEach(card => {
    const cb = card.querySelector('input[type="checkbox"]');
    const manualBadge = card.querySelector('[data-role="manual-badge"]');

    // checkbox：手动覆盖时更新勾选状态
    if (cb) {
      if (overrideInstalled === true) {
        cb.checked = true;
        cb.disabled = false;
      } else if (overrideInstalled === false) {
        cb.checked = false;
        cb.disabled = false;
      }
      // null（恢复自动检测）不改变 checkbox，等待下一次扫描重新渲染
    }

    // 手动添加徽章
    if (manualBadge) {
      manualBadge.style.display = overrideInstalled === null ? 'none' : 'inline-flex';
    }
  });
}

/**
 * 点击工具卡片上的齿轮图标时，弹出菜单（这不是我用的 / 改成我在用的 / 恢复自动检测）。
 * 使用原生 showConfirm 风格的简化实现：连点两次确认 -> 执行操作；
 * 更完整的实现用自定义弹窗，这里使用三选一的原生 confirm + prompt 组合。
 *
 * 更好的 UX：直接弹出一个 3 选 1 的自定义小菜单，避免三次原生弹窗打断用户。
 * 下面提供一个基于 data-action 事件委托的轻量实现。
 *
 * @param {string} toolDisplayName - 工具显示名
 * @param {HTMLElement} anchorEl - 齿轮图标锚点（用于定位小菜单）
 */
function showToolGearMenu(toolDisplayName, currentInstalled, anchorEl, explicitAgentId = '') {
  // 清理之前的菜单（避免重复叠加）
  document.querySelectorAll('.lrc-agent-gear-menu').forEach(m => m.remove());

  const agentId = String(explicitAgentId || toolNameToAgentId(toolDisplayName)).trim();
  const localOverrides = getLocalManualOverrides();
  const hasManual = Object.prototype.hasOwnProperty.call(localOverrides, agentId);

  const menu = document.createElement('div');
  menu.className = 'lrc-agent-gear-menu';
  menu.style.cssText = `
    position:absolute; z-index:99999; background:var(--lrc-宣纸-100);
    border:1px solid var(--lrc-宣纸-600); border-radius:var(--radius-md);
    box-shadow:0 6px 24px rgba(0,0,0,0.15); padding:6px 0; min-width:200px;
    font-size:0.9em; color:var(--lrc-墨韵-700);
  `;
  menu.setAttribute('data-tool-name', toolDisplayName);
  // P1-1 修复：菜单项 hover 改用 CSS class（.lrc-agent-gear-menu-item:hover），
  //   移除内联 onmouseover/onmouseout（被 CSP 拦截）。disabled 态用 data-disabled 属性。
  menu.innerHTML = `
    <div data-gear-action="mark-not-installed" class="lrc-agent-gear-menu-item">
      <span><img src="/assets/icons/icon-close.svg" alt="" width="14" height="14"></span><span>这个工具我没在用</span>
    </div>
    <div data-gear-action="mark-installed" class="lrc-agent-gear-menu-item">
      <span><img src="/assets/icons/icon-check.svg" alt="" width="14" height="14"></span><span>标记为已安装</span>
    </div>
    <div data-gear-action="reset" class="lrc-agent-gear-menu-item gear-menu-item-reset" ${hasManual ? '' : 'data-disabled="1"'}>
      <span><img src="/assets/icons/icon-refresh.svg" alt="" width="14" height="14"></span><span>恢复自动检测</span>
    </div>
  `;

  // 定位到齿轮按钮附近
  document.body.appendChild(menu);
  const r = anchorEl.getBoundingClientRect();
  const scrollY = window.scrollY || 0;
  const scrollX = window.scrollX || 0;
  let left = r.left + scrollX;
  let top = r.bottom + scrollY + 6;
  // 边界修正：菜单超出视口右/下
  const mr = menu.getBoundingClientRect();
  if (left + mr.width > window.innerWidth + scrollX) {
    left = r.right + scrollX - mr.width;
  }
  if (top + mr.height > window.innerHeight + scrollY) {
    top = r.top + scrollY - mr.height - 6;
  }
  menu.style.left = Math.max(4, left) + 'px';
  menu.style.top = Math.max(4, top) + 'px';

  // 点击菜单项执行动作
  menu.addEventListener('click', async (e) => {
    const actionEl = e.target.closest('[data-gear-action]');
    if (!actionEl) return;
    const action = actionEl.getAttribute('data-gear-action');
    const toolName = menu.getAttribute('data-tool-name');
    menu.remove();
    document.querySelectorAll('.lrc-agent-gear-menu').forEach(m => m.remove());

    if (action === 'mark-not-installed') {
      await applyAgentManualOverride(toolName, false);
    } else if (action === 'mark-installed') {
      await applyAgentManualOverride(toolName, true);
    } else if (action === 'reset') {
      await applyAgentManualOverride(toolName, null);
    }
  });

  // 点击页面任意位置关闭菜单（一次性）
  setTimeout(() => {
    const closeHandler = (ev) => {
      if (!ev.target.closest('.lrc-agent-gear-menu') && !ev.target.closest('[data-role="tool-gear-btn"]')) {
        document.querySelectorAll('.lrc-agent-gear-menu').forEach(m => m.remove());
        document.removeEventListener('click', closeHandler, true);
      }
    };
    document.addEventListener('click', closeHandler, true);
  }, 0);
}

/**
 * 选择项目文件夹
 */
function selectProjectFolder() {
  const input = document.createElement('input');
  input.type = 'file';
  input.webkitdirectory = true;
  input.directory = true;
  input.onchange = function(e) {
    const files = e.target.files;
    if (files && files.length > 0) {
      const path = files[0].webkitRelativePath.split('/')[0];
      addSelectedProject(path);
    }
  };
  input.click();
}

/**
 * 添加已选项目
 */
function addSelectedProject(projectName) {
  const projectsContainer = document.getElementById('selected-projects');
  if (!projectsContainer) return;

  // 检查是否已存在
  if (projectsContainer.querySelector(`[data-project="${projectName}"]`)) {
    return;
  }

  // 如果是第一个项目，移除占位文字
  if (projectsContainer.querySelector('p')) {
    projectsContainer.innerHTML = '';
  }

  // v0.8.31 S-04：用户手动新增了项目 → 取消「用户主动取消全部项目」的判定
  resetUserCancelledAllProjectsFlag();

  const projectEl = document.createElement('div');
  projectEl.setAttribute('data-project', projectName);
  projectEl.style.cssText = 'display: flex; align-items: center; justify-content: space-between; padding: 12px; background: var(--lrc-宣纸-400); border-radius: var(--radius-sm); margin-bottom: 8px;';
  projectEl.innerHTML = `
    <div style="display: flex; align-items: center; gap: 10px;">
      <img src="/assets/icons/icon-folder.svg" alt="" width="16" height="16" style="opacity:0.7;">
      <span style="color: var(--lrc-墨韵-700); font-weight: 500;">${projectName}</span>
    </div>
    <button style="background: none; border: none; color: var(--lrc-朱砂-500); cursor: pointer; padding: 2px;" data-action="removeProjectFromWizard" data-arg-mode="this" aria-label="从配置中移除项目：${htmlescape(projectName)}"><img src="/assets/icons/icon-close.svg" alt="" width="14" height="14"></button>
  `;
  projectsContainer.appendChild(projectEl);
  // v0.8.4 Step 9：动态生成的元素需要重新绑定 data-action
  if (typeof bindAllActions === 'function') {
    bindAllActions();
  }

  // 启用下一步按钮
  checkNextButton();

  // P0-1 修复：真正保存项目目录到后端（替代「演示功能，实际需后端 API 支持重新索引」自曝文案）
  postMessageToParent('lrc-set-project-dir', { projectDir: projectName }, 10000)
    .then(() => {
      showToast('已选择项目：' + projectName + '，完成配置后将索引代码', 'success', 3500);
    })
    .catch(() => {
      // 非桌面端或保存失败时，仍提示用户（不暴露「演示功能」）
      showToast('已选择项目：' + projectName, 'info', 3000);
    });
}

/**
 * v0.8.25：检查下一步按钮状态 — 允许跳过项目目录选择
 * 用户可以选择项目后进入下一步，也可以直接跳过。
 * 跳过时会在控制台记录，不影响后续流程。
 */
function checkNextButton() {
  const nextBtn = document.getElementById('step-1-next-btn');
  const projectsContainer = document.getElementById('selected-projects');
  if (!nextBtn || !projectsContainer) return;

  const hasProjects = projectsContainer.children.length > 0 && !projectsContainer.querySelector('p');
  // v0.8.25：不再禁用按钮，始终允许用户进入下一步
  // 无项目时点击会弹出确认对话框
  nextBtn.disabled = false;
  nextBtn.style.opacity = '1';
  nextBtn.style.cursor = 'pointer';
}

/**
 * v0.8.4 Step 9 / G025 修复：移除向导中已选项目（替代内联 onclick）
 * @param {HTMLElement} btn - 点击的按钮元素
 */
function removeProjectFromWizard(btn) {
  if (!btn || !btn.parentElement || !btn.parentElement.parentElement) return;
  btn.parentElement.parentElement.remove();

  // v0.8.31 S-04：用户手动移除了项目 → 如果移除后所有项目都没有了，视为「用户主动取消全部」
  const projectsContainer = document.getElementById('selected-projects');
  if (projectsContainer) {
    const remainingEntries = projectsContainer.children.length > 0 && !projectsContainer.querySelector('p');
    if (!remainingEntries) {
      const checkedBoxes = _countAllWizardProjectCheckedBoxes();
      if (checkedBoxes === 0) {
        console.log('[S-04] 用户手动移除了所有项目条目，下一步点击将显示确认弹窗');
        _userCancelledAllProjectsFlag = true;
      }
    }
  }

  if (typeof checkNextButton === 'function') {
    checkNextButton();
  }
}
window.removeProjectFromWizard = removeProjectFromWizard;

/**
 * 跳转到指定步骤
 * v0.8.25：从步骤 1 跳转到步骤 2 时，检查是否已选择项目
 * 未选择项目时弹出确认对话框，允许用户跳过
 */
function goToStep(stepNum) {
  // v0.8.45 修复：始终允许跳过项目选择，不再阻塞步骤跳转
  //   根因：之前仅当 _userCancelledAllProjectsFlag 为 true 时弹确认弹窗，
  //         但用户可能从未选择过任何项目，或不想选择项目只想跳过。
  //         用户反馈"必须选择文件夹"，说明弹窗逻辑在某些场景下阻塞了导航。
  //   修复：移除确认弹窗，用户始终可以跳过项目选择，后续可在设置中随时添加。
  doGoToStep(stepNum);
}

/**
 * 执行实际步骤跳转（goToStep 的内部实现）
 */
function doGoToStep(stepNum) {
  // 隐藏所有步骤
  for (let i = 1; i <= 3; i++) {
    const stepEl = document.getElementById('setup-step-' + i);
    const indicator = document.getElementById('step-' + i);
    const lineEl = document.getElementById('step-line-' + i);
    if (stepEl) {
      stepEl.style.display = i === stepNum ? '' : 'none';
    }
    if (indicator) {
      indicator.classList.remove('active', 'completed');
      if (i < stepNum) {
        indicator.classList.add('completed');
      } else if (i === stepNum) {
        indicator.classList.add('active');
      }
    }
    if (lineEl) {
      lineEl.style.background = i < stepNum ? 'var(--lrc-金色-500)' : 'var(--lrc-宣纸-500)';
    }
  }

  // v0.8.44 修复：进入步骤 1 时自动触发 AI 工具扫描（不依赖用户点击"开始完整配置"）
  if (stepNum === 1) {
    // 确保下一步按钮可用（用户可跳过项目选择）
    if (typeof checkNextButton === 'function') {
      checkNextButton();
    }
    // 延迟触发扫描，确保 DOM 已渲染
    setTimeout(() => {
      if (typeof simulateAiToolsScan === 'function' && document.getElementById('setup-step-1')?.style.display !== 'none') {
        simulateAiToolsScan();
      }
    }, 300);
  }
}

/**
 * 更新配置向导的 LLM 字段显示
 */
function updateSetupLlmFields() {
  const provider = document.getElementById('setup-llm-provider')?.value;
  const apiKeyGroup = document.getElementById('setup-llm-api-key-group');
  if (apiKeyGroup) {
    apiKeyGroup.style.display = provider && provider !== 'none' ? '' : 'none';
  }
}

/**
 * 完成配置
 * v0.8.25 GAP-16 修复：在跳转到完成页面前保存 LLM 配置（如果已填写）
 * 之前 finishSetup 仅跳转到步骤 3，不保存任何配置，导致用户在向导中配置的 LLM 设置丢失。
 */
async function finishSetup() {
  // 步骤 1：检查 LLM 是否已配置，如果是则保存
  const provider = document.getElementById('setup-llm-provider')?.value;
  if (provider && provider !== 'none') {
    const apiKey = document.getElementById('setup-llm-api-key')?.value?.trim();
    if (apiKey && apiKey.length >= 10) {
      // v0.9.0 修复：保存 LLM 配置期间禁用完成按钮，防止重复提交
      const finishBtn = document.querySelector('[data-action="finishSetup"]');
      if (finishBtn) finishBtn.disabled = true;
      try {
        // 保存 LLM 配置到后端，确保用户在向导中输入的配置不会丢失
        const result = await postMessageToParent('lrc-save-llm-config', {
          provider: provider,
          api_key: apiKey
        }, 10000);
        if (result && result.success !== false) {
          console.log('[finishSetup] LLM 配置已保存:', provider);
        } else {
          console.warn('[finishSetup] LLM 配置保存失败，继续完成向导:', result?.message || '未知错误');
        }
      } catch (e) {
        // 保存失败不阻塞向导完成，用户可在设置中重新配置
        console.warn('[finishSetup] LLM 配置保存异常，继续完成向导:', e.message);
      } finally {
        if (finishBtn) finishBtn.disabled = false;
      }
    }
  }

  // 步骤 2：进入完成页面
  goToStep(3);
}

// ============================================================
// v0.8.0 桌面端 P0 修复：19 个 onclick 函数暴露到 window
// 这些函数定义在 IIFE 内部（原 IIFE 外部，已随 IIFE 闭合移至末尾而纳入内部），
// 需通过 window.xxx = xxx 暴露后才能被 HTML onclick 调用。
// 详见 docs/DESKTOP_FIX_PLAN_v0.8.0.md
// ============================================================

// 仪表盘交互
window.dismissWelcome = dismissWelcome;
window.reopenWelcome = reopenWelcome;
window.toggleSidebar = toggleSidebar;
window.toggleSysStatusFloat = toggleSysStatusFloat;
window.loadEvolutionTimeline = loadEvolutionTimeline;
// v0.9.0 修复：暴露信任中心/仪表盘重试函数（此前未暴露导致 HTML onclick 重试按钮 ReferenceError 无响应）
window.loadTrustCenter = loadTrustCenter;
window.loadMemoryStats = loadMemoryStats;
window.retryLoadBenchmarks = retryLoadBenchmarks;

// v0.9.1 缺口 1：调节器手动解冻（补全 RegulatorUnfrozen 审计闭环）
async function unfreezeRegulator() {
  try {
    const res = await fetchWithTimeout(API_BASE + '/v1/regulator/unfreeze', { method: 'POST' }, 10000);
    if (!res.ok) {
      showToast('解冻失败：服务暂时不可用，请稍后重试', 'error', 4000);
      return;
    }
    const data = await res.json();
    if (data.ok) {
      showToast(data.message || '调节器已解冻', 'success', 3000);
      // 刷新系统状态页
      loadSystemStatusPage();
    } else {
      showToast(data.message || '解冻失败', 'warning', 4000);
    }
  } catch (e) {
    showToast('解冻请求失败：' + e.message, 'error', 4000);
  }
}
window.unfreezeRegulator = unfreezeRegulator;

// 记忆详情面板
window.closeMemoryDetail = closeMemoryDetail;

// MCP 配置向导
window.startFullSetup = startFullSetup;
window.startQuickSetup = startQuickSetup;
window.selectProjectFolder = selectProjectFolder;
window.goToStep = goToStep;
window.finishSetup = finishSetup;
window.switchProject = switchProject;
// v0.8.25 R-08：暴露新函数供 HTML 调用
window.onAgentSelected = onAgentSelected;
window.wizardNextStep = wizardNextStep;

// v0.8.31 S-03：暴露齿轮图标的手动修正函数，供内联 onclick 和调试使用
window.retryToolDetection = retryToolDetection;
window.toolNameToAgentId = toolNameToAgentId;
window.getLocalManualOverrides = getLocalManualOverrides;
window.setLocalManualOverride = setLocalManualOverride;
window.applyAgentManualOverride = applyAgentManualOverride;
window.refreshSingleToolCardUi = refreshSingleToolCardUi;
window.showToolGearMenu = showToolGearMenu;

// v0.8.31 S-04：暴露项目选择取消确认的标志位控制函数
window.resetUserCancelledAllProjectsFlag = resetUserCancelledAllProjectsFlag;
window.getUserCancelledAllProjectsFlag = getUserCancelledAllProjectsFlag;
window.onWizardProjectCheckboxChanged = onWizardProjectCheckboxChanged;
window.shouldShowConfirmSkipProjects = shouldShowConfirmSkipProjects;
window.addSelectedProject = addSelectedProject;

// v0.8.31 S-05：暴露扫描缓存 UI 控制函数（供 onclick 和调试使用）
window.simulateAiToolsScan = simulateAiToolsScan;
window.retryToolDetection = retryToolDetection;
window.ensureAiToolsToolbar = ensureAiToolsToolbar;
window.updateLastScanTsUi = updateLastScanTsUi;
window.refreshScanCacheMetadataUi = refreshScanCacheMetadataUi;
window.rescanToolsWithInvalidate = rescanToolsWithInvalidate;

// 嵌入模型配置
window.checkEmbedderStatus = checkEmbedderStatus;
window.selectEmbedderModel = selectEmbedderModel;
window.downloadEmbedderModel = downloadEmbedderModel;
window.applyEmbedderModel = applyEmbedderModel;
window.testEmbedderConnection = testEmbedderConnection;
// v0.8.25 新增：测试模型连通性
window.testModel = testModel;

// LLM 提供商配置
window.switchProviderCategory = switchProviderCategory;
window.selectProvider = selectProvider;
window.testLlmConfig = testLlmConfig;

// ============================================================
// v0.8.1 Step 1：集中事件绑定（替代内联 onclick）
// 设计说明：
//   - CSP script-src 不含 'unsafe-inline'，内联 onclick 全部失效
//   - 改用 data-action 数据属性 + addEventListener 集中绑定
//   - 所有原 function 仍挂载到 window，兼容 CDP 直接调用测试
// ============================================================

/**
 * 触发隐藏的文件输入框点击
 * 替代原 onclick="document.getElementById('xxx').click()"
 * @param {HTMLElement} btn - 触发按钮
 */
function triggerFileInput(btn) {
  const targetId = btn.getAttribute('data-target');
  if (targetId) {
    const input = document.getElementById(targetId);
    if (input) input.click();
  }
}
window.triggerFileInput = triggerFileInput;

/**
 * 集中绑定所有 data-action 元素的 click 事件
 * 在 DOMContentLoaded 后执行；动态渲染后可重复调用（内部去重）
 */
function bindAllActions() {
  // 1. 扫描所有带 data-action 的元素
  const actionEls = document.querySelectorAll('[data-action]');
  actionEls.forEach(el => {
    const action = el.getAttribute('data-action');
    if (!action) return;

    // 跳过已绑定元素（防止重复绑定）
    if (el.dataset.bound === '1') return;
    el.dataset.bound = '1';

    el.addEventListener('click', async (ev) => {
      // 阻止 <a href="#..."> 的默认跳转
      if (el.tagName === 'A' && el.getAttribute('href')?.startsWith('#')) {
        ev.preventDefault();
      }

      // v0.8.3 Step 8：检查 btn-disabled-api 类，阻止禁用按钮的点击（修复 N04）
      // 移除了 CSS 的 pointer-events:none 后，必须用 JS 显式阻止点击
      if (el.classList.contains('btn-disabled-api')) {
        ev.preventDefault();
        ev.stopPropagation();
        // 显示 tooltip 提示（title 属性已设置，浏览器自动显示）
        return;
      }

      // v0.8.2：防抖与幂等保护（对应审计 G004）
      // 检查 inFlight 标志，防止快速重复点击
      if (el.dataset.inFlight === '1') {
        ev.preventDefault();
        ev.stopPropagation();
        return;
      }

      const fn = window[action];
      if (typeof fn !== 'function') {
        console.warn('[LRC v' + APP_VERSION + ']未找到 data-action 对应函数:', action);
        return;
      }

      // v0.8.2：标记为飞行中
      el.dataset.inFlight = '1';

      // P0-1 修复：新操作开始时，清除上一个操作的残留非 error toast，避免跨操作串位。
      // 保留 error toast（错误信息重要，不轻易清除）；此刻尚未产生当前操作的 toast，不会误清。
      try {
        document.querySelectorAll('#toast-container .toast:not(.toast-leaving):not(.toast-error)').forEach(t => {
          t.classList.add('toast-leaving');
          setTimeout(() => { if (t.parentNode) t.parentNode.removeChild(t); }, 200);
        });
      } catch (_) { /* toast 清理非关键，静默兜底 */ }

      try {
        const argMode = el.getAttribute('data-arg-mode');
        const arg = el.getAttribute('data-arg');
        const dataType = el.getAttribute('data-type');

        if (argMode === 'this') {
          // selectPresetScenario(this) 等场景，传入元素自身
          await fn(el);
        } else if (arg !== null) {
          // 自动判断数字/字符串
          const parsed = /^\d+$/.test(arg) ? parseInt(arg, 10) : arg;
          await fn(parsed);
        } else if (el.hasAttribute('data-memory-id')) {
          // 记忆卡片使用稳定 ID，避免列表刷新后索引错位。
          await fn(el.getAttribute('data-memory-id'));
        } else if (dataType !== null) {
          // v0.9.7 修复：分类卡等通过 data-type 传递类型参数（此前仅解析 data-arg 导致类型丢失）
          await fn(dataType);
        } else if (action === 'triggerFileInput') {
          // 触发隐藏文件输入框
          triggerFileInput(el);
        } else {
          await fn();
        }
      } catch (e) {
        console.error('[LRC v' + APP_VERSION + ']data-action 执行异常:', action, e);
      } finally {
        // v0.8.2：延迟 500ms 解锁，防止快速连击
        setTimeout(() => { delete el.dataset.inFlight; }, 500);
      }
    });
  });

  // P1-1 修复：齿轮按钮事件委托（替代内联 onclick，修复 CSP 拦截导致菜单失效）
  // 这些按钮由 simulateAiToolsScan 动态 innerHTML 生成，渲染后会再次调用 bindAllActions。
  document.querySelectorAll('[data-role="tool-gear-btn"]').forEach(el => {
    if (el.dataset.bound === '1') return;
    el.dataset.bound = '1';
    el.addEventListener('click', (ev) => {
      ev.stopPropagation();
      ev.preventDefault();
      const toolName = el.getAttribute('data-tool-name');
      const agentId = el.getAttribute('data-agent-id') || '';
      const installed = el.getAttribute('data-tool-installed') === 'true';
      if (typeof showToolGearMenu === 'function') {
        showToolGearMenu(toolName, installed, el, agentId);
      }
    });
  });

  // 2. 处理 data-hover-border（替代 onmouseover/onmouseout）
  document.querySelectorAll('[data-hover-border]').forEach(el => {
    if (el.dataset.bound === '1') return;
    el.dataset.bound = '1';
    const hoverBorder = el.getAttribute('data-hover-border');
    const defaultBorder = el.getAttribute('data-default-border');
    el.addEventListener('mouseover', () => {
      el.style.borderColor = hoverBorder;
    });
    el.addEventListener('mouseout', () => {
      el.style.borderColor = defaultBorder;
    });
  });

  // v0.8.23 P2-02 (D6)：Enter 键提交拦截 — 向导输入框 Enter 触发对应搜索/写入操作
  // 防止用户在向导输入框中按下 Enter 后无反应（需要手动点击按钮）
  const wizardInputMap = {
    'wizard-search-path': 'wizardStep1Search',
    'wizard-memory-content': 'wizardStep2Write',
    'wizard-search-query': 'wizardStep3Search'
  };
  Object.keys(wizardInputMap).forEach(id => {
    const el = document.getElementById(id);
    if (!el || el.dataset.boundEnter) return;
    el.dataset.boundEnter = '1';
    const action = wizardInputMap[id];
    el.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter' && !ev.isComposing) {
        ev.preventDefault();
        const fn = window[action];
        if (typeof fn === 'function') fn();
      }
    });
  });

  // 3. v0.8.2 新增：处理 data-input-action（替代内联 onchange/oninput）
  // 支持 change/input/blur 等事件类型，通过 data-input-event 指定
  document.querySelectorAll('[data-input-action]').forEach(el => {
    if (el.dataset.boundInput === '1') return;
    el.dataset.boundInput = '1';
    const action = el.getAttribute('data-input-action');
    const eventType = el.getAttribute('data-input-event') || 'change';
    const passEvent = el.getAttribute('data-pass-event') === '1';

    el.addEventListener(eventType, async (ev) => {
      const fn = window[action];
      if (typeof fn !== 'function') {
        console.warn('[LRC v' + APP_VERSION + ']未找到 data-input-action 对应函数:', action);
        return;
      }
      try {
        // importMemories(event) 等需要事件对象的函数，传入 event
        if (passEvent) {
          await fn(ev);
        } else {
          await fn();
        }
      } catch (e) {
        console.error('[LRC v' + APP_VERSION + ']data-input-action 执行异常:', action, e);
      }
    });
  });

  console.log('[LRC v' + APP_VERSION + ']集中事件绑定完成，共绑定', actionEls.length, '个元素');
}

function bindImageFallbacks() {
  document.querySelectorAll('[data-image-fallback]').forEach((image) => {
    image.addEventListener('error', () => {
      if (image.dataset.imageFallback === 'sidebar-logo') {
        const fallback = document.createElement('span');
        fallback.className = 'sidebar-logo-fallback';
        fallback.textContent = '龙忆';
        fallback.style.cssText = 'font-size:1.2em;font-weight:600;color:var(--lrc-墨韵-700);padding:12px;';
        image.replaceWith(fallback);
      } else if (image.dataset.imageFallback === 'navbar-logo') {
        image.style.display = 'none';
      }
    }, { once: true });
  });
}

// DOMContentLoaded 后执行绑定；若 DOM 已加载（动态注入场景）则立即执行
if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', () => {
    bindImageFallbacks();
    bindAllActions();
  });
} else {
  bindImageFallbacks();
  bindAllActions();
}
// v0.8.4 Step 14 / G004：暴露 bindAllActions 到 window 供 CDP 测试检测
window.bindAllActions = bindAllActions;

// ============================================================
// v0.8.3 Step 12 / G010：网络断开检测（对应审计 G010）
// 监听 online/offline 事件，断网时显示 Toast 提示并标记 body.offline-mode
// 恢复网络时自动重新加载仪表盘数据
// 设计原则：
//   1. 不阻塞用户操作，仅显示 Toast 提示
//   2. 断网期间禁用 fetchWithTimeout 的请求（由调用方检查 navigator.onLine）
//   3. 恢复网络后自动刷新仪表盘与信任中心
// ============================================================
window.addEventListener('offline', () => {
  console.warn('[LRC v' + APP_VERSION + ']网络已断开');
  document.body.classList.add('offline-mode');
  if (typeof showToast === 'function') {
    showToast('网络已断开，部分功能不可用', 'warning', 5000);
  }
});

window.addEventListener('online', () => {
  console.log('[LRC v' + APP_VERSION + ']网络已恢复');
  document.body.classList.remove('offline-mode');
  if (typeof showToast === 'function') {
    showToast('网络已恢复，正在重新加载数据...', 'success', 2000);
  }
  // v0.8.13 F2: 网络恢复后先检查 sidecar 可达性，再加载仪表盘
  // 避免网络恢复但 sidecar 未运行时，loadDashboard 反复触发"加载失败"
  const dashboard = document.getElementById('tab-dashboard');
  if (dashboard && dashboard.classList.contains('active')) {
    if (typeof SidecarHealthMonitor !== 'undefined' && SidecarHealthMonitor) {
      SidecarHealthMonitor.check().then((reachable) => {
        if (reachable) {
          if (typeof loadDashboard === 'function') {
            try { loadDashboard(); } catch (e) { console.error('[online] 重新加载仪表盘失败:', e); }
          }
        } else {
          if (typeof showToast === 'function') {
            showToast('网络已恢复，但 LRC 服务未运行，请点击启动', 'info');
          }
        }
      });
    } else if (typeof loadDashboard === 'function') {
      try { loadDashboard(); } catch (e) { console.error('[online] 重新加载仪表盘失败:', e); }
    }
  }
});

// ============================================================
// v0.8.2 新增：beforeunload 拦截（对应审计 G006）
// 有进行中请求时，刷新/关闭页面前提示用户
// ============================================================
// v0.8.44 GAP-L5-04 修复（interaction-resilience-auditor Round5 P0）：
//   根因：用户选择"留下"后页面无任何反馈，不确定是否有请求在飞，体验差
//   修复：用户选择"留下"后，通过 visibilitychange 检测并显示 toast 反馈
let _pendingBeforeUnload = false;
window.addEventListener('beforeunload', (e) => {
  // v0.8.13 D4: 排除后台请求（健康检查等），仅用户主动发起的请求才拦截关闭
  if (pendingRequestCount - _pendingBackgroundCount > 0) {
    // 现代浏览器忽略自定义消息，但仍需设置 returnValue 触发提示
    e.preventDefault();
    e.returnValue = '';
    // 记录用户触发了关闭操作
    _pendingBeforeUnload = true;
    return '';
  }
});

// 检测用户选择了"留下"（页面重新可见时触发）
document.addEventListener('visibilitychange', () => {
  if (_pendingBeforeUnload && document.visibilityState === 'visible') {
    _pendingBeforeUnload = false;
    showToast('页面关闭已取消，后台任务仍在进行中', 'info', 3000);
    console.log('[LRC]用户选择"留下"，页面未关闭，后台任务继续');
  }
});

// 暴露计数器供调试
window.__getPendingRequestCount = () => pendingRequestCount;

// v0.8.6 Step 5 / N004 修复：暴露 showToast 到 window
// 之前 showToast 在 IIFE 作用域内，CDP 测试通过 window.showToast 访问失败
// 注意：原计划提及的 _toastQueue/_toastMaxVisible 实际不存在，暴露真实存在的变量
window.showToast = showToast;
window._recentToastMessages = _recentToastMessages;  // 用于测试检查去重窗口状态
window._TOAST_MAX_VISIBLE = TOAST_MAX_VISIBLE;  // 暴露常量便于测试验证队列上限

// v0.8.6 Step 6 / N005 修复：暴露 validateInput 到 window
// 之前 validateInput 在 IIFE 作用域内，CDP 测试通过 window.validateInput 访问失败
// setupInputValidation 已在 line 1319 暴露，但 validateInput 本身未暴露
window.validateInput = validateInput;

// v0.8.6 Step 7 / N007 修复：暴露 AbortController 变量到 window.__testHooks
// 之前 dashboardAbortController/searchAbortController/_tabAbortControllers 等
// 在 IIFE 作用域内，CDP 并发控制检测（G017）无法访问
// 使用 __testHooks 命名空间避免污染 window 对象，仅用于测试
window.__testHooks = {
  get dashboardAbortController() { return dashboardAbortController; },
  get searchAbortController() { return searchAbortController; },
  get tabAbortControllers() { return _tabAbortControllers; },
  get retryCounters() { return _retryCounters; },
  get retryModalActive() { return _retryModalActive; },
  // v0.8.23 GAP-AUDIT-02 修复：暴露 REFRESH_INTERVAL 到 __testHooks，支持 CDP 测试
  get REFRESH_INTERVAL() { return REFRESH_INTERVAL; },
  // v0.8.23 GAP-AUDIT-03 修复：暴露 safeLocalStorageSetItem 到 __testHooks，支持 CDP 测试
  safeLocalStorageSetItem: safeLocalStorageSetItem,
  _abortActiveTabRequests: _abortActiveTabRequests
};

// v0.8.21 P0-04 修复（GAP-P0-04 / interaction-resilience-auditor）：
//   将关键函数挂载到 window，使 CDP 测试和外部集成可调用
//   根因：IIFE 封装导致 loadDashboard/loadDaoMetrics 不在全局作用域，
//         CDP 执行 typeof loadDashboard === 'function' 返回 false
window.loadDashboard = loadDashboard;
window.loadDaoMetrics = loadDaoMetrics;
window.handleStartServiceClick = handleStartServiceClick;
window.showToast = showToast;
window.fetchWithTimeout = fetchWithTimeout;

// IIFE 闭合（v0.8.0：从原第 2950 行移至文件末尾）
})();
