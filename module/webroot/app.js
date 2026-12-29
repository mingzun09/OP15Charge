/* ============================================================================
   一加15充电 · OP15Charge ColorOS 17 Living Flow WebUI  (v1.0.0)
   ---------------------------------------------------------------------------
   通道策略：
     1. 浏览器托管同源 HTTP（action.sh 带 #token=...，端口 7892）
     2. 官方 KSU v2 ksu.io().FileInputStream() 零 shell 读取令牌直连回环 HTTP
     3. 通用 KSU / SukiSU / APatch 单次合并 ksu.exec 首屏 + 异步升级高速 HTTP
   现代 Web 实践：
     - 原生 <dialog> 模态交互 + closedby="any" 指针外点降级兼容
     - content-visibility: auto + contentvisibilityautostatechange（含 IO 降级）
     - 双缓冲 High-DPI <canvas> + rAF 合并绘制，120Hz 滑查零掉帧
     - 全程仅用 textContent 与 DOM API 构建节点，严格匹配 CSP 与 XSS 防护
   ========================================================================== */
'use strict';

const MODID = 'op15_charge';
const CTL = `/data/adb/modules/${MODID}/bin/ctl.sh`;
const BIN = `/data/adb/modules/${MODID}/bin/op15chg`;
const TOKEN_FILE = '/data/adb/op15_charge/webui.token';
const TOKEN_HEADER = 'X-OP15Chg-Token';
const BOOT_MARK = '__OP15C_TOK__=';
let HTTP_BASE = 'http://127.0.0.1:7892';
const DEMO = new URLSearchParams(location.search).get('mock') === '1';

const MOCK_STATE = {
  profile: 'active', screen: '1', battery: '58', temp: '38', temp01: '384',
  runner: 'running', market: 'OnePlus 15', model: 'PLK110', android: '17',
  uevent: '1', inotify: '1', journal: '4',
  cfg_enable: '1', cfg_charge_ctrl: '0',
  cfg_cvchg_enable: '1', cfg_cvchg_kmod_enable: '1', cfg_cvchg_thermal_target: '450',
  cfg_cvchg_timer_reset: '1', cfg_cvchg_peak_boost: '0', cfg_cvchg_shell_inject: '0',
  cfg_cvchg_ufcs_enable: '1', cfg_cvchg_vooc_enable: '1', cfg_cvchg_pps_enable: '1',
  cfg_cvchg_bypass_buck: '0', cfg_cvchg_ladder_hook: '1', cfg_cvchg_full_hook: '0',
  cfg_cvchg_warm_hook: '1', cfg_cvchg_pdo_hook: '1',
  cvchg_phase: 'engaged', cvchg_engaged: '1', cvchg_proto: 'UFCS',
  cvchg_target_ma: '10900', cvchg_ceiling_ma: '10900', cvchg_cap_ma: '10900', cvchg_setpoint_mv: '4530',
  cvchg_tv_derate_mv: '0', cvchg_vbat_diff_mv: '4', cvchg_shell_on: '0', cvchg_tr_count: '0',
  cvchg_peak_boost_cnt: '0', cvchg_peak_active: '0',
  cvchg_th_pred: '412', cvchg_kmod: '1', cvchg_nodes_ok: '1', cvchg_hooks: '1011',
  plugged: '1', charging: '1', cells: '2', chg_status: 'Charging',
  chg_mv: '4280', chg_ma: '8600', chg_w: '736', chg_in_w: '812', chg_dischg_w: '0', chg_net_dischg: '0',
  chg_proto: 'UFCS', chg_peak: '934', chg_peak_on: '736', chg_peak_off: '934', chg_node: 'v2-current-now',
  chglog_active: 'chg_20261228_020000.csv', chglog_rows: '60'
};

let TRANSPORT = ''; // 'exec' | 'http' | 'demo'
let KSU_HTTP = false;
let initialStatusTxt = '';
let hasLoadedOnce = false;
let consecutiveFails = 0;
let refreshInFlight = false;
let refreshQueued = false;
let mutateGen = 0;
let lastProbeReason = '';
const sliderDragging = { cvThermal: false };

/* ------------------------------------------------------------------ 通道 1 */
let execCallbackCounter = 0;
function hasKsuExec() {
  return !!(window.ksu && typeof window.ksu.exec === 'function');
}
function isValidToken(t) {
  return typeof t === 'string' && /^[a-f0-9]{64}$/i.test(t);
}
function isValidStatus(txt) {
  return typeof txt === 'string'
    && txt.length > 0
    && !/^err=/m.test(txt)
    && /^(?:runner|profile|chg_status)=/m.test(txt);
}
function isReadOnlyCmd(cmd) {
  return cmd === 'status' || cmd === 'doctor' || cmd === 'charge' || cmd === 'power'
    || cmd === 'journal' || cmd === 'version'
    || cmd === 'unlock status' || cmd === 'unlock recon' || cmd.startsWith('unlock logs')
    || cmd.startsWith('log') || cmd === 'chglog list' || cmd.startsWith('chglog read');
}
function shellQuote(value) {
  return "'" + String(value).replace(/'/g, "'\"'\"'") + "'";
}
function ctlCommand(cmd) {
  const parts = String(cmd).trim().split(/\s+/).filter(Boolean);
  const first = parts[0] || '';
  if (first === 'start' || first === 'stop' || first === 'restart') {
    return ['sh', CTL, ...parts].map(shellQuote).join(' ');
  }
  return [BIN, ...parts].map(shellQuote).join(' ');
}
function ksuExecOnce(command, timeoutMs = 8000) {
  return new Promise((resolve) => {
    if (!hasKsuExec()) return resolve(null);
    let done = false;
    const name = '__op15c_exec_' + Date.now() + '_' + execCallbackCounter++;
    const finish = (result) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      delete window[name];
      resolve(result);
    };
    const timer = setTimeout(() => finish(null), timeoutMs);
    window[name] = (errno, stdout, stderr) => finish(Number(errno) === 0
      ? (typeof stdout === 'string' ? stdout : '')
      : 'err=exec_failed\n' + (stderr || 'shell exit ' + errno));
    try {
      window.ksu.exec(command, '{}', name);
    } catch (e) { finish(null); }
  });
}

function readTokenViaKsuIo() {
  try {
    const k = window.ksu;
    if (!k || typeof k.io !== 'function') return '';
    const io = k.io();
    if (!io || typeof io.FileInputStream !== 'function') return '';
    const fis = io.FileInputStream();
    if (!fis || typeof fis.open !== 'function') return '';
    const id = fis.open(TOKEN_FILE);
    if (!id) return '';
    try {
      const b64 = fis.read(id, 128);
      if (!b64) return '';
      const raw = (typeof atob === 'function' ? atob(b64) : '').trim();
      return isValidToken(raw) ? raw : '';
    } finally {
      try { fis.close(id); } catch (e) {}
    }
  } catch (e) {
    return '';
  }
}

async function execApi(cmd) {
  return ksuExecOnce(ctlCommand(cmd));
}

/* ------------------------------------------------------------------ 通道 2 */
const TOKEN_STORAGE = 'op15c-webui-token';
let WEB_TOKEN = (() => {
  const fragment = new URLSearchParams(location.hash.slice(1));
  let token = '';
  const supplied = fragment.has('token');
  if (supplied) {
    token = fragment.get('token') || '';
    fragment.delete('token');
    const rest = fragment.toString();
    try { history.replaceState(history.state, '', location.href.split('#')[0] + (rest ? '#' + rest : '')); } catch (e) {}
  } else {
    try { token = sessionStorage.getItem(TOKEN_STORAGE) || ''; } catch (e) {}
  }
  if (!isValidToken(token)) token = '';
  try {
    if (token) sessionStorage.setItem(TOKEN_STORAGE, token);
    else if (supplied) sessionStorage.removeItem(TOKEN_STORAGE);
  } catch (e) {}
  return token;
})();

function httpNeedsToken(path) {
  return !['/', '/index.html', '/style.css', '/app.js', '/unlock.js', '/favicon.ico', '/version'].includes(path.split('?')[0]);
}
async function httpGetOn(base, path, ms = 1600) {
  if (httpNeedsToken(path) && !WEB_TOKEN) return 'err=missing_token\n';
  const ac = new AbortController();
  const timer = setTimeout(() => ac.abort(), ms);
  try {
    const headers = WEB_TOKEN ? { [TOKEN_HEADER]: WEB_TOKEN } : {};
    const r = await fetch(base + path, { signal: ac.signal, cache: 'no-store', headers });
    const text = await r.text();
    return r.ok ? text : (/^err=/m.test(text) ? text : 'err=http_' + r.status + '\n');
  } catch (e) { return null; }
  finally { clearTimeout(timer); }
}
async function httpGet(path, ms = 1600) {
  return httpGetOn(HTTP_BASE, path, ms);
}

function httpMap(cmd) {
  const q = encodeURIComponent;
  if (cmd === 'status') return '/status';
  if (cmd === 'doctor') return '/doctor';
  if (cmd === 'charge') return '/charge';
  if (cmd === 'power') return '/power';
  if (cmd === 'journal') return '/journal';
  if (cmd === 'apply') return '/apply';
  if (cmd === 'restore') return '/restore';
  if (cmd === 'chglog list') return '/chglog';
  if (cmd.startsWith('chglog read ')) return '/chglog/read?f=' + q(cmd.slice(12).trim());
  if (cmd.startsWith('chglog del ')) return '/chglog/del?f=' + q(cmd.slice(11).trim());
  if (cmd.startsWith('log')) return '/log?n=' + (cmd.split(/\s+/)[1] || 60);
  if (cmd.startsWith('set ')) {
    const [, k, v] = cmd.split(/\s+/);
    return `/set?k=${q(k)}&v=${q(v || '')}`;
  }
  if (cmd === 'unlock status') return '/unlock/status';
  if (cmd === 'unlock recon') return '/unlock/recon';
  if (cmd === 'unlock clear-logs') return '/unlock/clear-logs';
  if (cmd === 'unlock restore') return '/unlock/restore';
  if (cmd === 'unlock restore force') return '/unlock/restore?force=1';
  if (cmd.startsWith('unlock logs')) return '/unlock/logs?n=' + (cmd.split(/\s+/)[2] || 120);
  if (cmd.startsWith('unlock toggle ')) {
    const parts = cmd.split(/\s+/);
    return `/unlock/toggle?k=${q(parts[2] || '')}&v=${q(parts[3] || '')}`;
  }
  if (cmd.startsWith('unlock save ')) {
    const parts = cmd.split(/\s+/);
    return `/unlock/save?mode=${q(parts[2] || '-')}&mv=${q(parts[3] || '-')}&ps=${q(parts[4] || '-')}&rs=${q(parts[5] || '-')}`;
  }
  return null;
}

/* ------------------------------------------------------------------ 统一  */
async function api(cmd) {
  if (TRANSPORT === 'demo') return null;
  if (TRANSPORT === 'exec') return execApi(cmd);
  if (TRANSPORT === 'http') {
    const m = httpMap(cmd);
    if (!m) return hasKsuExec() ? execApi(cmd) : null;
    const slow = m.startsWith('/doctor') || m.startsWith('/log') || m.startsWith('/chglog') || m.startsWith('/unlock');
    const r = await httpGet(m, slow ? 8000 : 1600);
    if ((r === null || /^err=(unauthorized|http_403)/m.test(r)) && hasKsuExec() && isReadOnlyCmd(cmd)) {
      if (r && /^err=(unauthorized|http_403)/m.test(r)) { WEB_TOKEN = ''; KSU_HTTP = false; }
      const e = await execApi(cmd);
      if (e !== null && !/^err=/m.test(e)) {
        TRANSPORT = 'exec';
        KSU_HTTP = false;
        return e;
      }
    }
    return r;
  }
  return null;
}

function operationFailed(result) {
  const reason = /err=(missing_token|unauthorized)/.test(result || '')
    ? '缺少或无效的 WebUI 令牌，请从模块操作按钮重新打开授权入口。'
    : '操作失败：' + ((result || '命令通道不可用').trim());
  toast(reason);
  const output = document.querySelector('#output');
  if (output) {
    document.querySelector('#outputBox').hidden = false;
    output.textContent = reason;
  }
  return false;
}
async function mutate(cmd) {
  mutateGen++;
  const result = await api(cmd);
  if (result === null || !result || /^err=/m.test(result)) return operationFailed(result);
  return true;
}

let probePromise = null;
function parseBootstrapOutput(raw) {
  if (typeof raw !== 'string' || !raw || /^err=/m.test(raw)) return { token: '', status: '' };
  let token = '';
  const lines = [];
  raw.split('\n').forEach((line) => {
    if (line.startsWith(BOOT_MARK)) {
      const cand = line.slice(BOOT_MARK.length).trim();
      if (isValidToken(cand)) token = cand;
    } else {
      lines.push(line);
    }
  });
  const status = lines.join('\n').trim();
  return { token, status: isValidStatus(status) ? status : '' };
}
function tryUpgradeToHttp() {
  if (!isValidToken(WEB_TOKEN) || TRANSPORT !== 'exec') return;
  httpGetOn(HTTP_BASE, '/status', 1200).then((h) => {
    if (isValidStatus(h) && TRANSPORT === 'exec') {
      TRANSPORT = 'http';
      KSU_HTTP = true;
      state = parseKV(h);
      hasLoadedOnce = true;
      consecutiveFails = 0;
      render();
    }
  }).catch(() => {});
}
async function bootstrapKsuExec() {
  const cmd = `t=$(cat ${shellQuote(TOKEN_FILE)} 2>/dev/null); printf '${BOOT_MARK}%s\\n' "$t"; ${shellQuote(BIN)} 'status'`;
  for (let attempt = 0; attempt < 2; attempt++) {
    const raw = await ksuExecOnce(cmd, attempt === 0 ? 4500 : 6000);
    const parsed = parseBootstrapOutput(raw);
    if (parsed.status) return parsed;
    if (raw && /^err=exec_failed/m.test(raw)) {
      lastProbeReason = '管理器拒绝了 WebUI shell 调用（请到 设置 → 超级用户 允许 WebUI 高级 API）。';
      return { token: '', status: '' };
    }
    if (attempt === 0) await new Promise((r) => setTimeout(r, 250));
  }
  return { token: '', status: '' };
}
function clearInvalidStoredToken() {
  WEB_TOKEN = '';
  try { sessionStorage.removeItem(TOKEN_STORAGE); } catch (e) {}
}

function probe() {
  if (probePromise) return probePromise;
  probePromise = (async () => {
    lastProbeReason = '';
    KSU_HTTP = false;

    if (location.protocol === 'http:' && isValidToken(WEB_TOKEN)) {
      const s0 = await httpGetOn('', '/status', 1600);
      if (isValidStatus(s0)) {
        HTTP_BASE = '';
        TRANSPORT = 'http';
        initialStatusTxt = s0;
        return TRANSPORT;
      }
      if (s0 && /^err=(unauthorized|http_403)/m.test(s0)) {
        clearInvalidStoredToken();
        lastProbeReason = 'WebUI 授权令牌已失效，请点击模块「操作」按钮重新打开授权入口。';
      }
    }

    if (hasKsuExec()) {
      const ioTok = isValidToken(WEB_TOKEN) ? WEB_TOKEN : readTokenViaKsuIo();
      if (ioTok) {
        WEB_TOKEN = ioTok;
        const h0 = await httpGetOn(HTTP_BASE, '/status', 1200);
        if (isValidStatus(h0)) {
          TRANSPORT = 'http';
          KSU_HTTP = true;
          initialStatusTxt = h0;
          return TRANSPORT;
        }
        if (h0 && /^err=(unauthorized|http_403)/m.test(h0)) clearInvalidStoredToken();
      }
      const boot = await bootstrapKsuExec();
      if (boot.status) {
        initialStatusTxt = boot.status;
        TRANSPORT = 'exec';
        if (boot.token) {
          WEB_TOKEN = boot.token;
          tryUpgradeToHttp();
        }
        return TRANSPORT;
      }
    }

    if (isValidToken(WEB_TOKEN)) {
      const h = await httpGetOn(HTTP_BASE, '/status', 1600);
      if (isValidStatus(h)) {
        TRANSPORT = 'http';
        KSU_HTTP = hasKsuExec();
        initialStatusTxt = h;
        return TRANSPORT;
      }
      if (h && /^err=(unauthorized|http_403)/m.test(h)) {
        clearInvalidStoredToken();
        lastProbeReason = 'WebUI 授权令牌已失效，请点击模块「操作」按钮重新打开授权入口。';
      }
    } else if (!hasKsuExec() && !lastProbeReason) {
      const v = await httpGetOn(location.protocol === 'http:' ? '' : HTTP_BASE, '/version', 1200);
      if (v && /v\d/.test(v)) {
        lastProbeReason = '已检测到守护进程，但缺少 WebUI 授权令牌。请点击模块「操作」按钮打开带令牌的入口。';
      }
    }

    TRANSPORT = DEMO ? 'demo' : '';
    if (!TRANSPORT) probePromise = null;
    return TRANSPORT;
  })();
  return probePromise;
}

/* -------------------------------------------------------------------- 工具 */
function parseKV(txt) {
  const out = {};
  if (!txt) return out;
  txt.split('\n').forEach((line) => {
    const i = line.indexOf('=');
    if (i > 0) out[line.slice(0, i).trim()] = line.slice(i + 1).trim();
  });
  return out;
}
const $ = (s) => document.querySelector(s);
const $$ = (s) => Array.from(document.querySelectorAll(s));
function dom(tag, cls, text) {
  const n = document.createElement(tag);
  if (cls) n.className = cls;
  if (text !== undefined) n.textContent = text;
  return n;
}
function replaceDom(host, frag) {
  if (!host) return;
  if (typeof host.replaceChildren === 'function') host.replaceChildren(frag);
  else { host.textContent = ''; host.appendChild(frag); }
}
function setText(el, val) {
  if (!el) return;
  const s = String(val);
  if (el.textContent !== s) el.textContent = s;
}
function setWidth(el, pct) {
  if (!el || !el.style) return;
  const w = Math.max(0, Math.min(100, pct)).toFixed(1) + '%';
  if (el.style.width !== w) el.style.width = w;
}
function setSegIdx(segEl, idx) {
  if (!segEl || !segEl.style || typeof segEl.style.setProperty !== 'function') return;
  segEl.style.setProperty('--seg-idx', String(Math.max(0, idx)));
}
const pad2 = (n) => (n < 10 ? '0' + n : String(n));
function fmtDuration(sec) {
  const s = Math.max(0, Math.round(Number(sec) || 0));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  if (h > 0) return `${h}h ${pad2(m)}m`;
  if (m > 0) return `${m}m ${pad2(r)}s`;
  return `${r}s`;
}
function fmtClock(tsSec, withDate) {
  const t = Number(tsSec);
  if (!isFinite(t) || t <= 0) return '—';
  if (t < 1000000000) return fmtDuration(Math.round(t));
  const d = new Date(t * 1000);
  if (isNaN(d.getTime())) return '—';
  const hm = `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
  return withDate ? `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${hm}` : hm;
}
function fmtCsvFileLabel(bn) {
  const m = /^chg_(\d{4})(\d{2})(\d{2})_(\d{2})(\d{2})(\d{2})/.exec(bn || '');
  if (!m) return bn || '未知会话';
  return `${m[2]}-${m[3]} ${m[4]}:${m[5]}`;
}
const PROTO_MAP = {
  '0': '标准充电', '1': 'USB', '2': 'DCP', '3': 'CDP', '4': 'ACA', '5': 'Type-C',
  '6': 'PD', '7': 'PD-DRP', '8': 'PPS', '9': 'PD-SDP', '10': 'OCP',
  '11': 'QC2', '12': 'QC3', '13': 'VOOC', '14': 'SVOOC', '15': 'UFCS',
  UFCS: 'UFCS', PPS: 'PPS', SVOOC: 'SVOOC', VOOC: 'VOOC', PD: 'PD', QC2: 'QC2', QC3: 'QC3', DCP: 'DCP', SDP: 'SDP', USB: 'USB'
};
const TRANSPORT_CN = { exec: '内核接口', http: '本机端口', 'ksu-http': '内核直连', demo: '演示', '': '未连接' };
function transportLabel() {
  if (TRANSPORT === 'http' && KSU_HTTP) return TRANSPORT_CN['ksu-http'];
  return TRANSPORT_CN[TRANSPORT] || TRANSPORT || '未连接';
}

let state = {};
let activeTab = 'monitor';
let chgSessions = [];
let chgCurrentFile = '';
let chgDetail = null;
let chgLoaded = false;
let chgLoading = false;
let chgFileReqSeq = 0;
let chgLastRowSeen = 0;
let chgLastLivePull = 0;
let chgScrubIdx = null;
let chgScrubbing = false;
let chgPlot = null;
let chgBaseCanvas = null;
let chgBaseDirty = true;
let chgRafId = 0;
let chgChartVisible = true;
const chgSeriesOn = { power: true, current: true, temp: true, soc: false, vbat: false };

/* -------------------------------------------------------------------- 主题 */
const THEME_STORAGE = 'op15c-color-scheme';
function applyTheme(mode, persist = true) {
  const norm = (mode === 'light' || mode === 'dark') ? mode : 'auto';
  document.documentElement.setAttribute('data-theme', norm);
  const meta = document.querySelector('meta[name="color-scheme"]');
  if (meta) meta.setAttribute('content', norm === 'auto' ? 'light dark' : norm);
  if (persist) {
    try {
      if (norm === 'auto') localStorage.removeItem(THEME_STORAGE);
      else localStorage.setItem(THEME_STORAGE, norm);
    } catch (e) {}
  }
  const btns = $$('#themeSeg button');
  let idx = 0;
  btns.forEach((b, i) => {
    const on = b.dataset.themeOpt === norm;
    b.classList.toggle('on', on);
    if (on) idx = i;
  });
  setSegIdx($('#themeSeg'), idx);
  if (chgDetail && chgDetail.points.length) {
    chgBaseDirty = true;
    scheduleChartDraw();
  }
}
(() => {
  let saved = 'auto';
  try { saved = localStorage.getItem(THEME_STORAGE) || 'auto'; } catch (e) {}
  applyTheme(saved, false);
})();
if (typeof window.addEventListener === 'function') {
  window.addEventListener('storage', (e) => {
    if (e && e.key === THEME_STORAGE) applyTheme(e.newValue || 'auto', false);
  });
}

function syncSliderTrack(el) {
  if (!el || !el.style || typeof el.style.setProperty !== 'function') return;
  const min = parseFloat(el.min || '0');
  const max = parseFloat(el.max || '100');
  const val = parseFloat(el.value || '0');
  const pct = max > min ? Math.max(0, Math.min(100, (val - min) / (max - min) * 100)) : 0;
  el.style.setProperty('--p', pct.toFixed(1) + '%');
}

/* ------------------------------------------------------------------ 提示条 */
let toastEl = null;
let toastFadeTimer = null;
let toastHideTimer = null;
function toast(msg) {
  if (hasKsuExec() && window.ksu && window.ksu.toast) { window.ksu.toast(msg); return; }
  clearTimeout(toastFadeTimer);
  clearTimeout(toastHideTimer);
  if (!toastEl || !toastEl.isConnected) {
    toastEl = document.createElement('div');
    toastEl.style.cssText = 'position:fixed;left:50%;bottom:96px;transform:translateX(-50%);' +
      'background:rgba(20,22,27,.92);color:#fff;padding:9px 16px;border-radius:999px;' +
      'font-size:13px;font-weight:500;z-index:99;pointer-events:none;transition:opacity .25s';
    document.body.appendChild(toastEl);
  }
  toastEl.textContent = msg;
  toastEl.style.opacity = '1';
  toastFadeTimer = setTimeout(() => { if (toastEl) toastEl.style.opacity = '0'; }, 1400);
  toastHideTimer = setTimeout(() => { if (toastEl) { toastEl.remove(); toastEl = null; } }, 1750);
}

/* ---------------------------------------------------------------- 状态刷新 */
function showBlocker(on, msg) {
  const b = $('#blocker');
  if (!b) return;
  b.classList.toggle('hidden', !on);
  if (on) {
    setText($('#blockerMsg'), msg || '未检测到可用的命令通道。');
    setText($('#statusline'), '连接失败');
  }
}

async function refresh() {
  if (refreshInFlight) { refreshQueued = true; return; }
  refreshInFlight = true;
  try {
    if (TRANSPORT === 'demo') {
      state = { ...MOCK_STATE };
      hasLoadedOnce = true;
      render();
      if (!chgLoaded) loadDemoChargeCurve();
      return;
    }
    if (!TRANSPORT) {
      const t = await probe();
      if (!t) {
        showBlocker(true, lastProbeReason || 'WebUI 拿不到执行通道：管理器的 shell 接口未授权或守护进程未启动。');
        return;
      }
      showBlocker(false);
    }

    const myMutGen = mutateGen;
    let txt = '';
    if (initialStatusTxt) {
      txt = initialStatusTxt;
      initialStatusTxt = '';
    } else {
      txt = await api('status');
    }

    if (!isValidStatus(txt)) {
      if (TRANSPORT === 'exec' && isValidToken(WEB_TOKEN)) {
        const h = await httpGet('/status', 1600);
        if (isValidStatus(h)) {
          TRANSPORT = 'http';
          KSU_HTTP = hasKsuExec();
          txt = h;
        }
      } else if (TRANSPORT === 'http' && hasKsuExec()) {
        const boot = await bootstrapKsuExec();
        if (boot.status) {
          TRANSPORT = 'exec';
          KSU_HTTP = false;
          if (boot.token) { WEB_TOKEN = boot.token; tryUpgradeToHttp(); }
          txt = boot.status;
        }
      }
    }

    if (!isValidStatus(txt)) {
      consecutiveFails++;
      if (hasLoadedOnce && consecutiveFails < 3) return;
      probePromise = null;
      TRANSPORT = '';
      KSU_HTTP = false;
      const errMsg = /err=(missing_token|unauthorized)/.test(txt || '')
        ? '缺少或无效的 WebUI 令牌，请从模块操作按钮重新打开授权入口。'
        : '命令已发出但未获得有效状态。请确认已授予 WebUI shell 权限或重启守护进程。';
      showBlocker(true, errMsg);
      return;
    }

    if (myMutGen !== mutateGen) {
      refreshQueued = true;
      return;
    }

    consecutiveFails = 0;
    hasLoadedOnce = true;
    showBlocker(false);
    state = parseKV(txt);
    render();
    maybeRefreshLiveCurve();
  } finally {
    refreshInFlight = false;
    if (refreshQueued) {
      refreshQueued = false;
      setTimeout(refresh, 80);
    }
  }
}

function render() {
  const disabled = state.cfg_enable === '0' || state.profile === 'off';
  const running = (state.runner || 'running') === 'running';
  const rchip = $('#resumeChip');
  if (rchip) {
    rchip.classList.toggle('hidden', !(running && disabled));
    setText($('#resumeChipText'), '控充模块已停用 · 点此一键恢复启用');
  }

  setText($('#restartTitle'), disabled ? '恢复启用并重启' : '重启守护进程');
  setText($('#restartSub'), disabled
    ? '模块当前已停用，点击立即恢复启用并重启守护进程'
    : '异常或停用后一键重启并恢复启用');

  const model = state.market || state.model || state.device || 'OnePlus 15';
  const andr = state.android || '';
  const cells = parseInt(state.cells || '2', 10);
  setText($('#subtitle'), `${model}${andr ? ' · Android ' + andr : ''} · ${cells}S 电芯`);
  setText($('#statusline'), `${!running ? '已停止' : (disabled ? '已停用' : '运行中')} · ${transportLabel()}`);

  const w10 = parseInt(state.chg_w || '0', 10);
  const inW10 = parseInt(state.chg_in_w || '0', 10);
  const dw10 = parseInt(state.chg_dischg_w || '0', 10);
  const wStr = (w10 / 10).toFixed(1);
  const dwStr = (dw10 / 10).toFixed(1);
  const isPlugged = state.plugged === '1' || state.charging === '1' || state.cvchg_engaged === '1';
  const isChg = state.charging === '1' || state.cvchg_engaged === '1';
  const isNetDischg = isPlugged && state.chg_net_dischg === '1';
  const liveProto = (state.cvchg_proto && state.cvchg_proto !== '-')
    ? state.cvchg_proto
    : (state.chg_proto || (isChg ? '充电中' : (isPlugged ? '已插线' : '')));

  const battNum = parseInt(state.battery || '0', 10);
  const rawMv = parseInt(state.chg_mv || '0', 10);
  const mv = rawMv > 20000 ? Math.round(rawMv / 1000) : rawMv;
  const rawMa = parseInt(state.chg_ma || '0', 10);
  const ma = Math.abs(rawMa) > 20000 ? Math.round(rawMa / 1000) : rawMa;
  const peakAct = state.cvchg_peak_active === '1';
  const diffMv = parseInt(state.cvchg_vbat_diff_mv || '0', 10);
  const ceilMa = parseInt(state.cvchg_ceiling_ma || '0', 10);

  const chgHero = $('#chgHero');
  const isSlowMode = isChg && (isNetDischg || w10 < 50);
  if (chgHero && chgHero.dataset) {
    chgHero.dataset.active = isChg ? '1' : '0';
    chgHero.dataset.mode = !isChg ? 'idle' : (isSlowMode ? 'slow' : 'fast');
  }
  setText($('#chgHeroEyebrow'), isNetDischg ? '已连接供电 · 慢充净消耗' : '实时充电功率（电池包）');
  setText($('#chgPowerBig'), isChg && !isNetDischg ? wStr : '0.0');
  setText($('#chgModeHint'), isChg
    ? (isNetDischg
      ? `外接 ${PROTO_MAP[liveProto] || liveProto || 'USB'} 已连 · 当前整机耗电高于输入${dw10 > 0 ? '（净耗 ' + dwStr + 'W）' : ''}${inW10 > 0 ? ' · 端口 ' + (inW10 / 10).toFixed(1) + 'W' : ''}，不记入充电功率曲线`
      : `${PROTO_MAP[liveProto] || liveProto || '标准'} ${peakAct ? '120W 满载冲刺' : '正在充入'}${inW10 >= w10 && inW10 > 0 ? ' · 端口输入 ' + (inW10 / 10).toFixed(1) + 'W' : ''} · ${state.uevent === '1' ? '内核 uevent 实时监听' : 'sysfs 实时监听'}`)
    : (isPlugged
      ? (state.chg_status === 'Full' ? '已插线 · 电池已充满' : '已插线 · 暂停充电或旁路供电中')
      : '未连接外接电源'));
  const socSrcTag = state.soc_src === 'chip_soc' ? '（真实 chip_soc）' : '';
  setText($('#chgSocLabel'), state.battery ? `电量 ${state.battery}%${socSrcTag}` : '电量 —');
  setText($('#chgCellsMeta'), diffMv >= 10 ? `${cells}S 电芯 · 芯差 ${diffMv}mV` : `${cells}S 电芯`);
  setWidth($('#chgSocRail'), battNum);
  setText($('#chgVolt'), mv > 0 ? (mv / 1000).toFixed(3) + 'V' : '—');
  setText($('#chgAmp'), isChg && !isNetDischg && ma !== 0 ? Math.abs(ma) + 'mA' : (isNetDischg ? '净放电' : '—'));
  const t01 = parseInt(state.temp01 || '0', 10);
  setText($('#chgTempLive'), t01 > 0 ? (t01 / 10).toFixed(1) + '℃' : (state.temp ? state.temp + '℃' : '—'));
  setText($('#chgCeilLive'), ceilMa > 0 ? ceilMa + 'mA' : `${cells}S`);

  const protoEl = $('#chgProtoPill');
  const protoLabel = isChg
    ? (isNetDischg ? `${PROTO_MAP[liveProto] || liveProto || 'USB'} 慢充` : (PROTO_MAP[liveProto] || liveProto || '充电中'))
    : (isPlugged ? (state.chg_status === 'Full' ? '已充满' : `${PROTO_MAP[liveProto] || '已插线'}`) : '未插线');
  setText(protoEl, protoLabel);
  if (protoEl) {
    protoEl.classList.toggle('slow', isSlowMode);
    protoEl.classList.toggle('idle', !isChg);
  }

  // 守护状态三胶囊
  const rEl = $('#stRunner');
  if (rEl) { setText(rEl, running ? (disabled ? '已停用' : '运行中') : '已停止'); rEl.classList.toggle('ok', running && !disabled); }
  const kmEl = $('#stKmod');
  if (kmEl) {
    const kOn = state.cvchg_kmod === '1';
    setText(kmEl, kOn ? `就绪 ${state.cvchg_hooks || '0000'}` : (state.cfg_cvchg_enable === '1' ? '纯用户态' : '按需待命'));
    kmEl.classList.toggle('on', kOn);
  }
  const tcEl = $('#stTransport');
  if (tcEl) { setText(tcEl, transportLabel()); tcEl.classList.toggle('on', !!TRANSPORT && TRANSPORT !== 'demo'); }

  // 全部开关同步
  const map = {
    charge_ctrl: state.cfg_charge_ctrl,
    cvchg_enable: state.cfg_cvchg_enable,
    cvchg_kmod_enable: state.cfg_cvchg_kmod_enable,
    cvchg_timer_reset: state.cfg_cvchg_timer_reset,
    cvchg_peak_boost: state.cfg_cvchg_peak_boost,
    cvchg_shell_inject: state.cfg_cvchg_shell_inject,
    cvchg_ufcs_enable: state.cfg_cvchg_ufcs_enable,
    cvchg_vooc_enable: state.cfg_cvchg_vooc_enable,
    cvchg_pps_enable: state.cfg_cvchg_pps_enable,
    cvchg_bypass_buck: state.cfg_cvchg_bypass_buck,
    cvchg_ladder_hook: state.cfg_cvchg_ladder_hook,
    cvchg_full_hook: state.cfg_cvchg_full_hook,
    cvchg_warm_hook: state.cfg_cvchg_warm_hook,
    cvchg_pdo_hook: state.cfg_cvchg_pdo_hook
  };
  $$('.cos-switch input').forEach((el) => {
    const k = el.dataset.key;
    if (k in map && map[k] !== undefined) {
      const v = map[k] === '1';
      if (el.checked !== v) el.checked = v;
    }
  });

  // 闭环控充状态文案
  const CV_PHASE_CN = {
    off: '已关闭', unplugged: '未插线', idle: '待命', engaged: '闭环接管',
    cv_only: '恒压段', bypass: '旁路让渡', high_temp: '高温交还',
    failsafe: '过压锁存', done_full: '满充交还', drop_latched: '掉压熔断',
    unsupported: '不支持'
  };
  const ph = state.cvchg_phase || (state.cfg_cvchg_enable === '1' ? 'idle' : 'off');
  const cvEn = state.cfg_cvchg_enable === '1';
  const cvEl = $('#cvState');
  if (cvEl) {
    setText(cvEl, CV_PHASE_CN[ph] || ph);
    cvEl.classList.toggle('on', ph === 'engaged' || ph === 'cv_only');
  }
  const thTgt = parseInt(state.cfg_cvchg_thermal_target || '450', 10);
  const cvSlider = $('#cvThermal');
  if (cvSlider && !sliderDragging.cvThermal && document.activeElement !== cvSlider) {
    cvSlider.value = thTgt;
    syncSliderTrack(cvSlider);
    setText($('#cvThVal'), (thTgt / 10).toFixed(1) + '℃');
  }
  const kmodOn = state.cvchg_kmod === '1';
  const kmodEn = state.cfg_cvchg_kmod_enable === '1';
  const nodesOk = state.cvchg_nodes_ok !== '0';
  const kmodErr = (state.cvchg_kmod_err || '').trim();
  setText($('#cvKmodSub'), kmodOn
    ? `cvchg.ko 已就绪 · 钩子 ${state.cvchg_hooks || '0000'} (阶/满/温/PDO)${cvEn ? '' : ' · 闭环未开，拔线后卸载'}`
    : !kmodEn ? '内核协同已关闭（纯用户态模式，PPS 上限 ≤4480mV）'
    : !nodesOk ? '当前固件缺少一加充电节点，未加载'
    : kmodErr ? `cvchg.ko 加载失败（已退纯用户态）：${kmodErr}`
    : cvEn ? 'cvchg.ko 未加载（等待按需加载或已退纯用户态）'
    : '开启闭环控充时按需加载（4 钩子默认全 0 + 看门狗保活）');

  const trOn = state.cfg_cvchg_timer_reset !== '0';
  const trCnt = parseInt(state.cvchg_tr_count || '0', 10);
  setText($('#cvTrSub'), trOn
    ? `仅在 <43.5℃ 且电压安全时针对真掉档/退档至 QC2 重握手${trCnt > 0 ? ' · 本次已触发 ' + trCnt + ' 次' : ''}`
    : '已关闭（全程不主动断开重协商，杜绝任何重握手脉冲）');

  const pkCfg = state.cfg_cvchg_peak_boost === '1';
  const pkCnt = parseInt(state.cvchg_peak_boost_cnt || '0', 10);
  setText($('#cvPeakSub'), !pkCfg
    ? '默认关闭；仅 120W UFCS 熄屏、<41.5℃、<60% 电量、<4.39V 且双芯均衡时续接峰值（限 3 次，过热自动收束）'
    : !trOn
      ? '已开启，但需同时打开「UFCS 掉档自动重协商」才可续接峰值'
      : `已开启 · 120W 熄屏短时维持（<41.5℃ / <60% / <4.39V，本轮 ${pkCnt}/3 次${peakAct ? ' · 满载冲刺中' : ''}）`);

  const shCfg = state.cfg_cvchg_shell_inject === '1';
  const shLive = state.cvchg_shell_on === '1';
  setText($('#cvShellSub'), shLive
    ? 'shell_back 壳温注入生效中（受控期防 45℃ 壳温限流，≥50℃/拔线自动归零）'
    : shCfg
      ? '已开启，将在 UFCS/PPS 接管且电池 <50℃ 时按需介入（真实电芯温度绝不伪造）'
      : '默认关闭；目标 >45℃ 时可选开启，防止机身壳温触发原厂限流（≥50℃/拔线/退出自动归零）');

  const tgtMa = parseInt(state.cvchg_target_ma || '0', 10);
  const predT = parseInt(state.cvchg_th_pred || '0', 10);
  const spMv = parseInt(state.cvchg_setpoint_mv || '0', 10);
  const tvDer = parseInt(state.cvchg_tv_derate_mv || '0', 10);
  setText($('#cvSub'), !cvEn
    ? 'UFCS/PPS 恒压加速 + 速度型 PI 闭环控温（SVOOC 与旁路自动交还原厂，≥50℃ 强退）'
    : (ph === 'engaged' || ph === 'cv_only')
      ? `${state.cvchg_proto || '快充'} 目标 ${tgtMa}mA · 温限 ${ceilMa}mA · 恒压 ${spMv}mV${tvDer > 0 ? ' (-' + tvDer + 'mV 温压保护)' : ''}${diffMv >= 15 ? ' · 芯差 ' + diffMv + 'mV' : ''}${predT > 0 ? ' · 预测 ' + (predT / 10).toFixed(1) + '℃' : ''}`
      : ph === 'bypass' ? '当前为原厂 SVOOC / PD 或旁路充电，已自动让渡原厂'
      : ph === 'high_temp' ? '温度 ≥50℃ 已安全交还原厂，降至 ≤48℃ 自动恢复'
      : ph === 'failsafe' ? '电芯电压触红线，已锁存 CHG_DISABLE=1 保护直至拔线/回落'
      : ph === 'unsupported' ? '当前设备缺少 oplus-votable 节点，无法接管'
      : '已启用，插上 UFCS / PPS 充电器自动接管闭环');

  // 兼容限流状态
  const chgEn = state.cfg_charge_ctrl === '1';
  const cvEng = state.cvchg_engaged === '1';
  const susp = state.chg_suspend === '1';
  const pct = parseInt(state.chg_last_pct || '-1', 10);
  const node = state.chg_node || 'none';
  const chgEl = $('#chgState');
  if (chgEl) {
    setText(chgEl, cvEng ? '已让渡闭环' : !chgEn ? '已关闭' : susp ? '高温暂停' : pct > 0 && pct < 100 ? `限流 ${pct}%` : '不限流');
    chgEl.classList.toggle('on', chgEn && !cvEng && (susp || (pct > 0 && pct < 100)));
  }
  setText($('#chgSub'), cvEng ? '多协议恒压闭环接管中，兼容限流自动让渡'
    : !chgEn ? '只降不升，默认关闭；多协议闭环接管时自动让渡'
    : node === 'none' ? '未找到可写限流节点（仅温控保护有效）'
    : susp ? '电池过热已暂停输入，降温后自动恢复'
    : '满速段不干预；达自定义温控墙降流，回落至恢复温度即恢复 100%');
  const pk = parseInt(state.chg_peak || '0', 10);
  const pkOn = parseInt(state.chg_peak_on || '0', 10);
  const pkOff = parseInt(state.chg_peak_off || '0', 10);
  const pkTxt = pk > 0 ? ` · 峰值 ${(pk / 10).toFixed(1)}W（亮 ${(pkOn / 10).toFixed(1)} / 熄 ${(pkOff / 10).toFixed(1)}）` : '';
  setText($('#chgPower'), isChg ? `${wStr}W` : '—');
  setText($('#chgPowerSub'), isChg
    ? `${(mv / 1000).toFixed(2)}V×${cells}S · ${(Math.abs(ma) / 1000).toFixed(2)}A${pkTxt}`
    : (mv > 0 ? `${(mv / 1000).toFixed(2)}V×${cells}S · 未充电` : '未在充电'));
}

/* ------------------------------------------------------ 120Hz 充电曲线中心 */
const CHG_SERIES_META = [
  { key: 'power', label: '功率', unit: 'W', css: '--accent', fallback: '#0066ff', dec: 1 },
  { key: 'current', label: '电流', unit: 'mA', css: '--cyan', fallback: '#00a8c6', dec: 0 },
  { key: 'temp', label: '温度', unit: '℃', css: '--orange', fallback: '#ff8a00', dec: 1 },
  { key: 'soc', label: 'SOC', unit: '%', css: '--violet', fallback: '#7c3aed', dec: 0 },
  { key: 'vbat', label: '电压', unit: 'V', css: '--green', fallback: '#00b36b', dec: 3 }
];
const NOTE_EVENT_MAP = {
  BUS_DROP: '掉 5V 释放',
  HARD_RED: '硬红线柔降',
  EMERG: '过压平滑制动',
  FAILSAFE_SOFT: '过压分级柔降',
  FAILSAFE: '过压锁存保护',
  AUX_THERM: '热点护栏限流',
  CV_ONLY: '进入恒压段',
  HIGH_TEMP_RELEASE: '高温交还原厂',
  TIMER_DONE: '重协商完成',
  PEAK_HOLD: '120W 峰值续接',
  ENGAGE: '闭环接管',
  'RE-ENGAGE': '重新接管',
  TERMINATE: '满充交还',
  STOCK_CHG: '原厂快充',
  SOC_CHIP: '切真实电量',
  SOC_UI: '切UI电量'
};

function readCssColor(varName, fallback) {
  try {
    if (typeof getComputedStyle === 'function') {
      const v = getComputedStyle(document.documentElement).getPropertyValue(varName).trim();
      if (v) return v;
    }
  } catch (e) {}
  return fallback;
}
function withAlpha(color, alpha) {
  const s = String(color || '').trim();
  const hex = /^#([0-9a-f]{6})$/i.exec(s);
  if (hex) {
    const n = parseInt(hex[1], 16);
    return `rgba(${(n >> 16) & 255},${(n >> 8) & 255},${n & 255},${alpha})`;
  }
  const rgb = /^rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)/i.exec(s);
  if (rgb) return `rgba(${rgb[1]},${rgb[2]},${rgb[3]},${alpha})`;
  return `rgba(0,102,255,${alpha})`;
}
function niceCeil(v, steps) {
  for (let i = 0; i < steps.length; i++) if (v <= steps[i]) return steps[i];
  const m = steps[steps.length - 1];
  return Math.ceil(v / m) * m;
}
function getPointVal(pt, key) {
  if (key === 'power') return pt.power;
  if (key === 'current') return pt.ibat;
  if (key === 'temp') return pt.temp;
  if (key === 'soc') return pt.soc;
  return pt.vbat / 1000;
}
function tempBucketDomain(points) {
  let lo = Infinity, hi = -Infinity;
  for (let i = 0; i < points.length; i++) {
    const v = points[i].temp;
    if (v < lo) lo = v;
    if (v > hi) hi = v;
  }
  if (!isFinite(lo) || !isFinite(hi)) return { lo: 20, hi: 60 };
  const a = Math.floor(lo / 10) * 10;
  let b = Math.ceil(hi / 10) * 10;
  if (b - a < 20) b = a + 20;
  return { lo: a, hi: b };
}
function parseChgCsvPayload(raw) {
  const parts = String(raw || '').split(/\r?\n---BEGIN---(?:\r?\n|$)/);
  const kv = parseKV(parts[0] || '');
  const body = (parts[1] || '').trim();
  const cells = Math.max(1, parseInt(kv.CELL_SERIES || state.cells || '2', 10) || 2);
  const points = [];
  if (body) {
    const lines = body.split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const c = lines[i].split(',');
      if (c.length < 9) continue;
      const ts = parseFloat(c[0]);
      const soc = parseInt(c[1], 10);
      const vb = parseInt(c[2], 10);
      if (!isFinite(ts) || !isFinite(soc) || !(vb > 0)) continue;
      const ib = Math.abs(parseInt(c[3], 10) || 0);
      points.push({
        ts, soc, vbat: vb, ibat: ib,
        temp: (parseFloat(c[4]) || 0) / 10,
        vbus: parseInt(c[5], 10) || 0,
        chgtype: (c[6] || '').trim(),
        target: parseInt(c[7], 10) || 0,
        note: c.slice(8).join(',').trim(),
        power: (cells * vb * ib) / 1000000
      });
    }
  }
  return { kv, points };
}
function parseChgList(raw) {
  const out = [];
  String(raw || '').split(/\r?\n/).forEach((ln) => {
    if (!ln.startsWith('CSV=')) return;
    const [file, rows, active] = ln.slice(4).split('|');
    if (file) out.push({ file: file.trim(), rows: parseInt(rows || '0', 10) || 0, active: active === '1' });
  });
  return out;
}

function loadDemoChargeCurve() {
  const nowS = Math.floor(Date.now() / 1000);
  const pts = [];
  for (let i = 0; i < 60; i++) {
    const p = i / 59;
    const soc = Math.round(18 + p * 70);
    const temp = 31.2 + Math.sin(p * Math.PI * 0.85) * 12.0 + (p > 0.7 ? -2.2 * (p - 0.7) / 0.3 : 0);
    const vbat = Math.round(3920 + p * 600);
    const ibat = Math.round(p < 0.3 ? 10900 - p * 1800 : p < 0.72 ? 8800 - (p - 0.3) * 8200 : 4800 - (p - 0.72) * 11000);
    const power = (2 * vbat * ibat) / 1000000;
    const note = i === 0 ? 'ENGAGE' : i === 12 ? 'PEAK_HOLD' : i === 45 ? 'CV_ONLY' : 'PID';
    pts.push({ ts: nowS - (59 - i) * 26, soc, vbat, ibat, temp, vbus: 10800, chgtype: '15', target: ibat + 100, note, power });
  }
  chgSessions = [{ file: 'chg_20261228_020000.csv', rows: 60, active: true }];
  chgCurrentFile = chgSessions[0].file;
  chgDetail = {
    file: chgCurrentFile,
    kv: {
      RESULT: 'ok', FILE: chgCurrentFile, ACTIVE: '1', CELL_SERIES: '2', ROWS: '60',
      DURATION_S: '1534', START_SOC: '18', END_SOC: '88',
      PEAK_W: '93.4', MIN_W: '16.5', PEAK_MA: '10900', MIN_MA: '1820',
      PEAK_T: '43.2', MIN_T: '31.2', MIN_VBAT_MV: '3920', MAX_VBAT_MV: '4520', PEAK_VBUS_MV: '10800',
      CHARGE_AH: '5.110', CHARGE_WH: '43.62', EST_FCC_AH: '7.30',
      PROTECT_HITS: '0', CV_ONLY_SOC: '72', TIMER_DONE: '1', PROTO: '15', BAD_ROWS: '0'
    },
    points: pts
  };
  chgLoaded = true;
  chgScrubIdx = null;
  chgBaseDirty = true;
  renderChgMeta();
  scheduleChartDraw();
}

async function loadChgSessions(autoLoadFirst = true) {
  if (TRANSPORT === 'demo') { loadDemoChargeCurve(); return; }
  if (chgLoading) return;
  chgLoading = true;
  try {
    const raw = await api('chglog list');
    if (!raw || /^err=/m.test(raw)) {
      if (!chgDetail) renderChgEmpty('读取充电记录列表失败，点击刷新重试');
      return;
    }
    chgSessions = parseChgList(raw);
    if (!chgSessions.length) {
      chgCurrentFile = '';
      chgDetail = null;
      chgLoaded = true;
      renderChgEmpty();
      return;
    }
    if (!chgSessions.some((s) => s.file === chgCurrentFile)) chgCurrentFile = chgSessions[0].file;
    if (autoLoadFirst && chgCurrentFile) await loadChgFile(chgCurrentFile);
    else renderChgSessionBtn();
    chgLoaded = true;
  } finally {
    chgLoading = false;
  }
}

async function loadChgFile(filename) {
  if (!filename) { renderChgEmpty(); return; }
  const seq = ++chgFileReqSeq;
  const raw = await api(`chglog read ${filename}`);
  if (seq !== chgFileReqSeq) return;
  if (!raw || /^err=/m.test(raw)) {
    renderChgEmpty('读取充电记录失败');
    return;
  }
  const { kv, points } = parseChgCsvPayload(raw);
  if (kv.RESULT === 'empty') { renderChgEmpty(); return; }
  chgCurrentFile = kv.FILE || filename;
  chgDetail = { file: chgCurrentFile, kv, points };
  chgLastRowSeen = parseInt(state.chglog_rows || '0', 10);
  chgLastLivePull = Date.now();
  if (chgScrubIdx !== null && chgScrubIdx >= points.length) chgScrubIdx = null;
  chgBaseDirty = true;
  renderChgMeta();
  scheduleChartDraw();
}

function maybeRefreshLiveCurve() {
  if (activeTab !== 'monitor' || chgScrubbing || chgLoading || TRANSPORT === 'demo') return;
  const actFile = state.chglog_active || '';
  const rows = parseInt(state.chglog_rows || '0', 10);
  if (!chgLoaded) { loadChgSessions(true); return; }
  if (!actFile || rows <= 0) return;
  const hasActInList = chgSessions.some((s) => s.file === actFile);
  const isViewingLive = !chgCurrentFile || chgCurrentFile === actFile;
  if (!hasActInList) loadChgSessions(isViewingLive);
  else if (isViewingLive && rows !== chgLastRowSeen && Date.now() - chgLastLivePull >= 4500) loadChgSessions(true);
}

function renderChgSessionBtn() {
  const rec = chgSessions.find((s) => s.file === chgCurrentFile);
  if (!rec) {
    setText($('#chgSessionLabel'), '暂无记录');
    if ($('#btnChgDelete')) $('#btnChgDelete').disabled = true;
    return;
  }
  setText($('#chgSessionLabel'), `${rec.active ? '实时 · ' : ''}${fmtCsvFileLabel(rec.file)} (${rec.rows})`);
  if ($('#btnChgDelete')) $('#btnChgDelete').disabled = !!rec.active;
}

function renderChgEmpty(msg) {
  chgPlot = null;
  chgScrubIdx = null;
  renderChgSessionBtn();
  const emptyEl = $('#chgCanvasEmpty');
  if (emptyEl) {
    setText(emptyEl, msg || '插上充电器后将自动记录实时充电曲线');
    emptyEl.classList.remove('hidden');
  }
  const canvas = $('#chgCanvas');
  if (canvas && typeof canvas.getContext === 'function') {
    const ctx = canvas.getContext('2d');
    if (ctx) ctx.clearRect(0, 0, canvas.width, canvas.height);
  }
  const stats = $('#csvStats');
  if (stats) replaceDom(stats, dom('span', '', '暂无采样记录'));
  const grid = $('#csvDetailGrid');
  if (grid) grid.textContent = '';
  renderScrubReadout();
}

function createKpiCell(label, value, sub) {
  const cell = dom('div', 'kpi-cell');
  cell.appendChild(dom('span', '', label));
  cell.appendChild(dom('b', '', value));
  if (sub) cell.appendChild(dom('small', '', sub));
  return cell;
}

function renderChgMeta() {
  renderChgSessionBtn();
  const detail = chgDetail;
  if (!detail || !detail.points.length) { renderChgEmpty('当前会话正在等待首个采样点…'); return; }
  const kv = detail.kv || {};
  const pts = detail.points;
  const proto = PROTO_MAP[kv.PROTO] || (kv.PROTO || '标准充电');

  const stats = $('#csvStats');
  if (stats) {
    const frag = document.createDocumentFragment();
    [
      `样本 ${kv.ROWS || pts.length} 点`,
      `峰值 ${kv.PEAK_W || '0.0'}W`,
      `峰温 ${kv.PEAK_T || '0.0'}℃`,
      `${proto}${parseInt(kv.TIMER_DONE || '0', 10) > 0 ? ' · TR ' + kv.TIMER_DONE : ''}`
    ].forEach((t) => frag.appendChild(dom('span', '', t)));
    replaceDom(stats, frag);
  }

  const grid = $('#csvDetailGrid');
  if (grid) {
    const durS = parseInt(kv.DURATION_S || '0', 10) || 0;
    const sSoc = parseInt(kv.START_SOC ?? pts[0].soc, 10) || 0;
    const eSoc = parseInt(kv.END_SOC ?? pts[pts.length - 1].soc, 10) || 0;
    const dSoc = eSoc - sSoc;
    const minV = ((parseInt(kv.MIN_VBAT_MV || '0', 10) || 0) / 1000).toFixed(3);
    const maxV = ((parseInt(kv.MAX_VBAT_MV || '0', 10) || 0) / 1000).toFixed(3);
    const pkVbus = ((parseInt(kv.PEAK_VBUS_MV || '0', 10) || 0) / 1000).toFixed(1);
    const fccRaw = kv.EST_FCC_AH || 'NA';
    const fccVal = fccRaw !== 'NA' ? `~${fccRaw} Ah` : '样本不足';
    const cvSoc = kv.CV_ONLY_SOC && kv.CV_ONLY_SOC !== 'NA' ? `${kv.CV_ONLY_SOC}%` : '未触发';
    const frag = document.createDocumentFragment();
    frag.appendChild(createKpiCell('充电耗时 · 协议', `${fmtDuration(durS)} · ${proto}`, `有效样本 ${kv.ROWS || pts.length} 点`));
    frag.appendChild(createKpiCell('电量变化', `${sSoc}% → ${eSoc}%`, `净充入 ${dSoc >= 0 ? '+' : ''}${dSoc}%`));
    frag.appendChild(createKpiCell('估算充入电量', `${kv.CHARGE_AH || '0.000'} Ah`, `${kv.CHARGE_WH || '0.00'} Wh（梯形积分）`));
    frag.appendChild(createKpiCell('峰值功率 / 电流', `${kv.PEAK_W || '0.0'}W · ${kv.PEAK_MA || 0}mA`, `最低 ${kv.MIN_W || '0.0'}W · ${kv.MIN_MA || 0}mA`));
    frag.appendChild(createKpiCell('温区与单芯电压', `${kv.MIN_T || '0.0'}~${kv.PEAK_T || '0.0'}℃`, `${minV}~${maxV}V · VBUS≤${pkVbus}V`));
    frag.appendChild(createKpiCell('等效容量与事件', fccVal, `保护 ${kv.PROTECT_HITS || 0} · TR ${kv.TIMER_DONE || 0} · CV ${cvSoc}`));
    replaceDom(grid, frag);
  }
  renderScrubReadout();
}

function renderScrubReadout() {
  const box = $('#csvDetailReadout');
  const noteEl = $('#roNote');
  if (!chgDetail || !chgDetail.points.length || chgScrubIdx === null || chgScrubIdx < 0 || chgScrubIdx >= chgDetail.points.length) {
    if (box) box.classList.remove('active');
    setText($('#roTime'), '按住图表左右滑动查看任意时刻数据');
    if (noteEl) noteEl.classList.add('hidden');
    ['#roPower', '#roIbat', '#roVbat', '#roTemp', '#roVbus', '#roTarget'].forEach((id) => setText($(id), '—'));
    return;
  }
  const pt = chgDetail.points[chgScrubIdx];
  if (box) box.classList.add('active');
  const pName = PROTO_MAP[pt.chgtype] || (pt.chgtype || '标准');
  setText($('#roTime'), `${fmtClock(pt.ts, false)} · SOC ${pt.soc}% · ${pName}`);
  const friendly = pt.note && pt.note !== 'PID' ? (NOTE_EVENT_MAP[pt.note] || pt.note) : '';
  if (noteEl) {
    noteEl.classList.toggle('hidden', !friendly);
    if (friendly) setText(noteEl, friendly);
  }
  setText($('#roPower'), pt.power.toFixed(1) + 'W');
  setText($('#roIbat'), pt.ibat + 'mA');
  setText($('#roVbat'), (pt.vbat / 1000).toFixed(3) + 'V');
  setText($('#roTemp'), pt.temp.toFixed(1) + '℃');
  setText($('#roVbus'), (pt.vbus / 1000).toFixed(2) + 'V');
  setText($('#roTarget'), pt.target > 0 ? pt.target + 'mA' : '原厂');
}

function rebuildChartBase(cssW, cssH, dpr) {
  const detail = chgDetail;
  if (!detail || !detail.points.length) { chgPlot = null; return; }
  const points = detail.points;
  const kv = detail.kv || {};
  const active = CHG_SERIES_META.filter((m) => chgSeriesOn[m.key]).map((m) => ({
    ...m, color: readCssColor(m.css, m.fallback)
  }));
  if (!active.length) {
    const m0 = CHG_SERIES_META[0];
    active.push({ ...m0, color: readCssColor(m0.css, m0.fallback) });
  }
  const padL = 32, padR = 12, padT = 24, padB = 22;
  const plotW = Math.max(40, cssW - padL - padR);
  const plotH = Math.max(40, cssH - padT - padB);

  let maxP = 0, maxI = 0;
  for (let i = 0; i < points.length; i++) {
    if (points[i].power > maxP) maxP = points[i].power;
    if (points[i].ibat > maxI) maxI = points[i].ibat;
  }
  maxP = Math.max(maxP, parseFloat(kv.PEAK_W || '0') || 0, 10);
  const axP = niceCeil(maxP * 1.08, [20, 30, 40, 60, 80, 100, 120, 150, 200]);
  const domains = {
    power: { lo: 0, hi: axP },
    temp: tempBucketDomain(points),
    soc: { lo: 0, hi: 100 },
    vbat: { lo: 2.8, hi: 5.0 },
    current: { lo: 0, hi: niceCeil(Math.max(1000, maxI * 1.06), [2000, 4000, 6000, 8000, 10000, 12000, 14000]) }
  };

  const t0 = points[0].ts, t1 = points[points.length - 1].ts;
  const useTs = points.length > 1 && t1 > t0 && t0 > 0;
  const px = new Array(points.length);
  const ys = {};
  active.forEach((m) => { ys[m.key] = new Array(points.length); });

  for (let i = 0; i < points.length; i++) {
    const pt = points[i];
    const rx = points.length === 1 ? 0.5 : (useTs ? (pt.ts - t0) / (t1 - t0) : i / (points.length - 1));
    px[i] = padL + Math.max(0, Math.min(1, rx)) * plotW;
    for (let j = 0; j < active.length; j++) {
      const m = active[j];
      const d = domains[m.key];
      const ry = Math.max(0, Math.min(1, (getPointVal(pt, m.key) - d.lo) / (d.hi - d.lo || 1)));
      ys[m.key][i] = cssH - padB - ry * plotH;
    }
  }
  chgPlot = { W: cssW, H: cssH, padL, padR, padT, padB, active, px, ys, rect: null };

  if (!chgBaseCanvas) chgBaseCanvas = document.createElement('canvas');
  chgBaseCanvas.width = Math.round(cssW * dpr);
  chgBaseCanvas.height = Math.round(cssH * dpr);
  const ctx = chgBaseCanvas.getContext('2d');
  if (!ctx) return;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, cssW, cssH);

  const lineCol = readCssColor('--line', 'rgba(128,128,128,0.16)');
  const muteCol = readCssColor('--mute', '#8e96a8');
  const leftAxis = active[0];
  const leftDom = domains[leftAxis.key];
  const fmtAxisTick = (v) => {
    if (leftAxis.key === 'current') return v >= 1000 ? (v / 1000).toFixed(v % 1000 === 0 ? 0 : 1) + 'k' : String(Math.round(v));
    if (leftAxis.key === 'vbat') return v.toFixed(1);
    return String(Math.round(v));
  };
  ctx.strokeStyle = lineCol;
  ctx.lineWidth = 1;
  ctx.font = '600 9.5px system-ui, -apple-system, sans-serif';
  ctx.fillStyle = muteCol;
  for (let g = 0; g <= 4; g++) {
    const gy = Math.round(padT + (g / 4) * plotH) + 0.5;
    ctx.beginPath();
    ctx.moveTo(padL, gy);
    ctx.lineTo(cssW - padR, gy);
    ctx.stroke();
    const tickVal = leftDom.lo + (leftDom.hi - leftDom.lo) * (4 - g) / 4;
    ctx.textAlign = 'right';
    ctx.textBaseline = 'middle';
    ctx.fillText(fmtAxisTick(tickVal), padL - 5, gy);
  }
  ctx.textAlign = 'left';
  ctx.textBaseline = 'top';
  ctx.fillText(`${leftAxis.label} ${leftAxis.unit}`, 6, 6);

  if (chgSeriesOn.power && ys.power && points.length > 1) {
    const pCol = active.find((a) => a.key === 'power')?.color || '#0066ff';
    const grad = ctx.createLinearGradient(0, padT, 0, cssH - padB);
    grad.addColorStop(0, withAlpha(pCol, 0.22));
    grad.addColorStop(1, withAlpha(pCol, 0.01));
    ctx.beginPath();
    ctx.moveTo(px[0], cssH - padB);
    for (let i = 0; i < points.length; i++) ctx.lineTo(px[i], ys.power[i]);
    ctx.lineTo(px[points.length - 1], cssH - padB);
    ctx.closePath();
    ctx.fillStyle = grad;
    ctx.fill();
  }

  ctx.lineJoin = 'round';
  ctx.lineCap = 'round';
  active.forEach((m) => {
    const arr = ys[m.key];
    if (points.length === 1) {
      ctx.beginPath();
      ctx.arc(px[0], arr[0], 3.5, 0, Math.PI * 2);
      ctx.fillStyle = m.color;
      ctx.fill();
      return;
    }
    ctx.beginPath();
    ctx.strokeStyle = m.color;
    ctx.lineWidth = m.key === 'power' ? 2.1 : 1.45;
    for (let i = 0; i < points.length; i++) {
      if (i === 0) ctx.moveTo(px[i], arr[i]);
      else ctx.lineTo(px[i], arr[i]);
    }
    ctx.stroke();
  });

  const placed = [];
  ctx.font = '700 8.5px system-ui, -apple-system, sans-serif';
  active.forEach((m) => {
    let hiIdx = -1, loIdx = -1, hiV = -Infinity, loV = Infinity;
    for (let i = 0; i < points.length; i++) {
      const v = getPointVal(points[i], m.key);
      if (v > hiV) { hiV = v; hiIdx = i; }
      if (v < loV) { loV = v; loIdx = i; }
    }
    const drawTag = (idx, isMax) => {
      if (idx < 0) return;
      const xx = px[idx], yy = ys[m.key][idx];
      const v = getPointVal(points[idx], m.key);
      const txt = m.key === 'power' ? v.toFixed(1) + 'W'
        : m.key === 'current' ? Math.round(v) + 'mA'
        : m.key === 'temp' ? v.toFixed(1) + '℃'
        : m.key === 'soc' ? Math.round(v) + '%'
        : v.toFixed(3) + 'V';
      ctx.beginPath();
      ctx.arc(xx, yy, 2.7, 0, Math.PI * 2);
      ctx.fillStyle = m.color;
      ctx.fill();
      const tx = Math.max(padL + 22, Math.min(cssW - padR - 22, xx));
      let ty = isMax ? yy - 9 : yy + 10;
      for (let a = 0; a < 4; a++) {
        if (!placed.some((p) => Math.abs(p.y - ty) < 10 && Math.abs(p.x - tx) < 46)) break;
        ty += isMax ? -10 : 10;
      }
      ty = Math.max(padT + 5, Math.min(cssH - padB - 4, ty));
      placed.push({ x: tx, y: ty });
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillText(txt, tx, ty);
    };
    drawTag(hiIdx, true);
    if (loIdx !== hiIdx && points.length > 3) drawTag(loIdx, false);
  });

  const xShort = (t1 - t0) < 120;
  const fmtX = (ts) => {
    const s = fmtClock(ts, false);
    if (Number(ts) < 1000000000) return s;
    return xShort ? s : s.slice(0, 5);
  };
  ctx.fillStyle = muteCol;
  ctx.font = '500 9.5px system-ui, -apple-system, sans-serif';
  ctx.textBaseline = 'bottom';
  if (points.length === 1) {
    ctx.textAlign = 'center';
    ctx.fillText(fmtX(t0), padL + plotW / 2, cssH - 4);
  } else {
    ctx.textAlign = 'left';
    ctx.fillText(fmtX(t0), padL, cssH - 4);
    if (points.length > 2) {
      const midTs = useTs ? (t0 + (t1 - t0) * 0.5) : points[Math.floor(points.length / 2)].ts;
      ctx.textAlign = 'center';
      ctx.fillText(fmtX(midTs), padL + plotW / 2, cssH - 4);
    }
    ctx.textAlign = 'right';
    ctx.fillText(fmtX(t1), cssW - padR, cssH - 4);
  }

  const noteParts = [];
  const prefix = (k, txt) => (leftAxis.key === k ? '左轴 ' + txt : txt);
  if (chgSeriesOn.power) noteParts.push(prefix('power', `功率 0–${axP}W`));
  if (chgSeriesOn.current) noteParts.push(prefix('current', `电流 0–${Math.round(domains.current.hi)}mA`));
  if (chgSeriesOn.temp) noteParts.push(prefix('temp', `温度 ${domains.temp.lo}–${domains.temp.hi}℃`));
  if (chgSeriesOn.soc) noteParts.push(prefix('soc', 'SOC 0–100%'));
  if (chgSeriesOn.vbat) noteParts.push(prefix('vbat', '单芯电压 2.8–5.0V'));
  setText($('#csvAxisNote'), '量程：' + noteParts.join(' · '));
  chgBaseDirty = false;
}

function drawChartNow() {
  chgRafId = 0;
  if (!chgChartVisible || activeTab !== 'monitor') return;
  const canvas = $('#chgCanvas');
  const wrap = $('#chgCanvasWrap');
  const emptyEl = $('#chgCanvasEmpty');
  if (!canvas || !wrap || typeof canvas.getContext !== 'function') return;
  if (!chgDetail || !chgDetail.points.length) {
    if (emptyEl) emptyEl.classList.remove('hidden');
    return;
  }
  if (emptyEl) emptyEl.classList.add('hidden');

  const cssW = Math.max(240, wrap.clientWidth || 340);
  const cssH = Math.max(160, wrap.clientHeight || 214);
  const dpr = Math.min(3, (typeof window !== 'undefined' && window.devicePixelRatio) || 1);
  const targetW = Math.round(cssW * dpr);
  const targetH = Math.round(cssH * dpr);
  if (canvas.width !== targetW || canvas.height !== targetH) {
    canvas.width = targetW;
    canvas.height = targetH;
    chgBaseDirty = true;
  }
  if (chgBaseDirty || !chgBaseCanvas || !chgPlot) rebuildChartBase(cssW, cssH, dpr);
  const ctx = canvas.getContext('2d');
  if (!ctx || !chgBaseCanvas) return;
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, cssW, cssH);
  ctx.drawImage(chgBaseCanvas, 0, 0, cssW, cssH);

  if (chgPlot && chgScrubIdx !== null && chgScrubIdx >= 0 && chgScrubIdx < chgPlot.px.length) {
    const xv = chgPlot.px[chgScrubIdx];
    ctx.save();
    ctx.strokeStyle = readCssColor('--sub', '#667085');
    ctx.lineWidth = 1.2;
    ctx.setLineDash([3, 3]);
    ctx.beginPath();
    ctx.moveTo(xv, chgPlot.padT);
    ctx.lineTo(xv, chgPlot.H - chgPlot.padB);
    ctx.stroke();
    ctx.setLineDash([]);
    const surf = readCssColor('--surface', '#ffffff');
    chgPlot.active.forEach((m) => {
      const yv = chgPlot.ys[m.key][chgScrubIdx];
      if (yv === undefined) return;
      ctx.beginPath();
      ctx.arc(xv, yv, 4.3, 0, Math.PI * 2);
      ctx.fillStyle = m.color;
      ctx.fill();
      ctx.lineWidth = 1.8;
      ctx.strokeStyle = surf;
      ctx.stroke();
    });
    ctx.restore();
  }
}

function scheduleChartDraw() {
  if (chgRafId) return;
  if (typeof requestAnimationFrame === 'function') chgRafId = requestAnimationFrame(drawChartNow);
  else drawChartNow();
}

function scrubAtClientX(clientX) {
  if (!chgPlot || !chgPlot.px.length) return;
  const canvas = $('#chgCanvas');
  if (!canvas || typeof canvas.getBoundingClientRect !== 'function') return;
  const rect = chgPlot.rect || (chgPlot.rect = canvas.getBoundingClientRect());
  if (!rect.width) return;
  const x = ((clientX - rect.left) / rect.width) * chgPlot.W;
  const arr = chgPlot.px;
  let lo = 0, hi = arr.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (arr[mid] < x) lo = mid + 1;
    else hi = mid;
  }
  const best = (lo > 0 && Math.abs(arr[lo - 1] - x) < Math.abs(arr[lo] - x)) ? lo - 1 : lo;
  if (chgScrubIdx !== best) {
    chgScrubIdx = best;
    renderScrubReadout();
    scheduleChartDraw();
  }
}

/* ---------------------------------------------------------------- 原生 Dialog */
function openModal(dlg) {
  if (!dlg) return;
  if (typeof dlg.showModal === 'function') {
    if (!dlg.open) dlg.showModal();
  } else {
    dlg.open = true;
    dlg.classList.remove('hidden');
  }
}
function closeModal(dlg, val) {
  if (!dlg) return;
  if (typeof dlg.close === 'function') {
    if (dlg.open) dlg.close(val);
  } else {
    dlg.open = false;
    dlg.returnValue = val || '';
    dlg.classList.add('hidden');
  }
}

// Progressive enhancement fallback for closedby="any" on older WebViews
if (typeof HTMLDialogElement !== 'undefined' && !('closedBy' in HTMLDialogElement.prototype)) {
  const outside = (e, dialog) => {
    const card = dialog.querySelector('.sheet-card') || dialog;
    const r = card.getBoundingClientRect();
    return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
  };
  $$('dialog[closedby="any"]').forEach((dialog) => {
    let pressedOutside = false;
    dialog.addEventListener('pointerdown', (e) => { pressedOutside = outside(e, dialog); });
    dialog.addEventListener('pointerup', (e) => { if (pressedOutside && outside(e, dialog)) closeModal(dialog, 'cancel'); });
  });
}

/* -------------------------------------------------------------------- 交互 */
const DOCK_ORDER = ['monitor', 'control', 'unlock', 'settings'];
function showTab(name) {
  const idx = DOCK_ORDER.indexOf(name);
  if (idx < 0) return;
  activeTab = name;
  DOCK_ORDER.forEach((t) => {
    const el = $('#tab-' + t);
    if (el) el.classList.toggle('hidden', t !== name);
  });
  $$('.dock-btn').forEach((b) => {
    const on = b.dataset.tab === name;
    b.classList.toggle('on', on);
    if (on) b.setAttribute('aria-current', 'page');
    else b.removeAttribute('aria-current');
  });
  const dock = $('#dock');
  if (dock && dock.style && typeof dock.style.setProperty === 'function') {
    dock.style.setProperty('--dock-idx', String(idx));
  }
  if (name === 'monitor') {
    chgChartVisible = true;
    chgBaseDirty = true;
    if (!chgLoaded) loadChgSessions(true);
    else scheduleChartDraw();
  } else if (name === 'unlock' && window.OP15Unlock && typeof window.OP15Unlock.onEnter === 'function') {
    window.OP15Unlock.onEnter();
  }
}

window.OP15Bridge = {
  api,
  toast,
  openModal,
  closeModal,
  dom,
  setText,
  replaceDom,
  syncSliderTrack,
  setSegIdx,
  showTab,
  getTransport: () => TRANSPORT,
  isDemo: () => TRANSPORT === 'demo',
  refreshMain: () => refresh()
};

$$('.dock-btn').forEach((b) => b.addEventListener('click', () => showTab(b.dataset.tab)));
$$('#themeSeg button').forEach((b) => b.addEventListener('click', () => {
  applyTheme(b.dataset.themeOpt || 'auto', true);
  toast('外观：' + b.textContent);
}));

// Modern Web Guidance efficient-background-processing（含 IntersectionObserver 降级）
const curveCardEl = $('#curveCard');
if (curveCardEl) {
  const supportsCV = !!(document.documentElement && document.documentElement.style && 'contentVisibility' in document.documentElement.style);
  if (supportsCV) {
    curveCardEl.addEventListener('contentvisibilityautostatechange', (e) => {
      chgChartVisible = !e.skipped;
      if (chgChartVisible && activeTab === 'monitor') scheduleChartDraw();
    });
  } else if (typeof IntersectionObserver === 'function') {
    new IntersectionObserver((entries) => {
      entries.forEach((entry) => {
        chgChartVisible = entry.isIntersecting;
        if (chgChartVisible && activeTab === 'monitor') scheduleChartDraw();
      });
    }, { rootMargin: '200px' }).observe(curveCardEl);
  }
}
if (typeof ResizeObserver === 'function' && $('#chgCanvasWrap')) {
  new ResizeObserver(() => {
    if (chgPlot) chgPlot.rect = null;
    chgBaseDirty = true;
    if (activeTab === 'monitor') scheduleChartDraw();
  }).observe($('#chgCanvasWrap'));
}

$('#csvSeriesBar')?.addEventListener('click', (e) => {
  const btn = e.target.closest('.series-chip');
  if (!btn) return;
  const k = btn.dataset.series;
  if (!k) return;
  const activeCnt = Object.keys(chgSeriesOn).filter((x) => chgSeriesOn[x]).length;
  if (chgSeriesOn[k] && activeCnt <= 1) { toast('至少保留一项曲线指标'); return; }
  chgSeriesOn[k] = !chgSeriesOn[k];
  btn.classList.toggle('on', chgSeriesOn[k]);
  chgBaseDirty = true;
  scheduleChartDraw();
});

const chgCanvas = $('#chgCanvas');
if (chgCanvas) {
  chgCanvas.addEventListener('pointerdown', (e) => {
    if (!chgDetail || !chgDetail.points.length) return;
    chgScrubbing = true;
    try { if (typeof chgCanvas.setPointerCapture === 'function') chgCanvas.setPointerCapture(e.pointerId); } catch (_) {}
    if (chgPlot) chgPlot.rect = null;
    scrubAtClientX(e.clientX);
  }, { passive: true });
  chgCanvas.addEventListener('pointermove', (e) => {
    if (!chgScrubbing) return;
    scrubAtClientX(e.clientX);
  }, { passive: true });
  const endScrub = (e) => {
    if (!chgScrubbing) return;
    chgScrubbing = false;
    try {
      if (e && e.pointerId !== undefined && typeof chgCanvas.releasePointerCapture === 'function') {
        chgCanvas.releasePointerCapture(e.pointerId);
      }
    } catch (_) {}
  };
  chgCanvas.addEventListener('pointerup', endScrub, { passive: true });
  chgCanvas.addEventListener('pointercancel', endScrub, { passive: true });
  chgCanvas.addEventListener('lostpointercapture', endScrub, { passive: true });
  if (typeof window.addEventListener === 'function') {
    window.addEventListener('pointerup', endScrub, { passive: true });
    window.addEventListener('pointercancel', endScrub, { passive: true });
    window.addEventListener('blur', endScrub);
  }
}

// 历史会话选择与删除（原生 <dialog>）
function openSessionDialog() {
  const list = $('#sessionList');
  if (!list) return;
  const frag = document.createDocumentFragment();
  if (!chgSessions.length) {
    frag.appendChild(dom('div', 'empty', '暂无已保存的充电记录'));
  } else {
    chgSessions.forEach((s) => {
      const btn = dom('button', 'session-item' + (s.file === chgCurrentFile ? ' on' : ''));
      btn.type = 'button';
      const left = dom('div');
      left.appendChild(dom('b', '', `${s.active ? '● 实时记录 · ' : ''}${fmtCsvFileLabel(s.file)}`));
      left.appendChild(dom('small', '', `${s.file} · ${s.rows} 个采样点`));
      btn.appendChild(left);
      btn.appendChild(dom('span', 'badge' + (s.active ? ' ok' : ''), s.active ? '记录中' : '历史'));
      btn.addEventListener('click', async () => {
        closeModal($('#sessionDialog'), 'picked');
        chgScrubIdx = null;
        await loadChgFile(s.file);
      });
      frag.appendChild(btn);
    });
  }
  replaceDom(list, frag);
  openModal($('#sessionDialog'));
}
$('#chgSessionBtn')?.addEventListener('click', openSessionDialog);
$('#btnChgRefresh')?.addEventListener('click', async () => {
  await loadChgSessions(true);
  toast('已刷新充电曲线');
});
$('#btnChgDelete')?.addEventListener('click', () => {
  const rec = chgSessions.find((s) => s.file === chgCurrentFile);
  if (!rec) { toast('暂无可删除记录'); return; }
  if (rec.active) { toast('正在实时记录的会话不可删除'); return; }
  setText($('#deleteDialogMsg'), `确认永久删除 ${fmtCsvFileLabel(rec.file)}（${rec.file}，${rec.rows} 个样本）？此操作不可撤销。`);
  openModal($('#deleteDialog'));
});
$('#deleteDialog')?.addEventListener('close', async () => {
  const dlg = $('#deleteDialog');
  const val = dlg ? dlg.returnValue : '';
  if (dlg) dlg.returnValue = '';
  if (val !== 'confirm' || !chgCurrentFile) return;
  if (!await mutate(`chglog del ${chgCurrentFile}`)) return;
  toast('已删除该条充电记录');
  chgCurrentFile = '';
  chgScrubIdx = null;
  await loadChgSessions(true);
});

// 开关与温度滑条绑定
$$('.cos-switch input').forEach((el) => {
  el.addEventListener('change', async () => {
    const k = el.dataset.key;
    if (!k) return;
    if (!await mutate(`set ${k} ${el.checked ? 1 : 0}`)) { el.checked = !el.checked; return; }
    toast('已更新');
    setTimeout(refresh, 450);
  });
});

const cvThEl = $('#cvThermal');
if (cvThEl) {
  syncSliderTrack(cvThEl);
  const startDrag = () => { sliderDragging.cvThermal = true; };
  const endDrag = () => { sliderDragging.cvThermal = false; };
  cvThEl.addEventListener('pointerdown', startDrag, { passive: true });
  cvThEl.addEventListener('pointerup', endDrag, { passive: true });
  cvThEl.addEventListener('pointercancel', endDrag, { passive: true });
  cvThEl.addEventListener('blur', endDrag);
  cvThEl.addEventListener('input', () => {
    sliderDragging.cvThermal = true;
    syncSliderTrack(cvThEl);
    setText($('#cvThVal'), (parseInt(cvThEl.value, 10) / 10).toFixed(1) + '℃');
  });
  cvThEl.addEventListener('change', async () => {
    sliderDragging.cvThermal = false;
    if (!await mutate('set cvchg_thermal_target ' + cvThEl.value)) {
      const oldTh = parseInt(state.cfg_cvchg_thermal_target || '450', 10);
      cvThEl.value = oldTh;
      syncSliderTrack(cvThEl);
      setText($('#cvThVal'), (oldTh / 10).toFixed(1) + '℃');
      return;
    }
    toast('闭环目标温度已设为 ' + (parseInt(cvThEl.value, 10) / 10).toFixed(1) + '℃');
    setTimeout(refresh, 500);
  });
}

/* ---------------------------------------------------------------- 设置与诊断 */
function showOutput(title, txt) {
  const box = $('#outputBox');
  if (!box) return;
  box.hidden = false;
  setText($('#output'), `# ${title}\n` + txt);
  box.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
}

$('#btnCharge')?.addEventListener('click', async () => {
  showOutput('读取中…', '…');
  const r = await api('charge');
  showOutput('控充与钩子遥测', r || '（通道不可用）');
});
$('#btnPower')?.addEventListener('click', async () => {
  showOutput('读取中…', '…');
  const r = await api('power');
  showOutput('电源节点快照', r || '（通道不可用）');
});
$('#btnDoctor')?.addEventListener('click', async () => {
  showOutput('读取中…', '…');
  const r = await api('doctor');
  showOutput('环境诊断', r || '（通道不可用）');
});
$('#btnLog')?.addEventListener('click', async () => {
  showOutput('读取中…', '…');
  const r = await api('log 60');
  showOutput('最近 60 行日志', r || '（通道不可用）');
});

async function resumeEnabled() {
  if (!await mutate('set enable 1')) return;
  toast('已恢复启用控充模块');
  setTimeout(refresh, 500);
}
$('#resumeChip')?.addEventListener('click', resumeEnabled);

$('#btnRestart')?.addEventListener('click', async () => {
  if (!hasKsuExec()) {
    if (state.cfg_enable === '0' || state.profile === 'off') {
      await resumeEnabled();
      return;
    }
    toast('纯浏览器端口模式下不支持重启，请用命令行');
    return;
  }
  const r = await execApi('restart');
  if (r === null || /^err=/m.test(r)) { operationFailed(r); return; }
  WEB_TOKEN = '';
  KSU_HTTP = false;
  TRANSPORT = '';
  probePromise = null;
  initialStatusTxt = '';
  toast('守护进程已重启并恢复启用');
  setTimeout(refresh, 1500);
});

function openRestoreDialog() {
  const dlg = $('#restoreDialog');
  if (!dlg) return false;
  const titleEl = $('#restoreDialogTitle');
  const msgEl = $('#restoreDialogMsg');
  if (state.cvchg_phase === 'failsafe') {
    setText(titleEl, '当前正处于过压 FAILSAFE 保护');
    setText(msgEl, '将释放调流与内核钩子，但强制保留 CHG_DISABLE=1 保护直至拔线或电芯回落至安全电压，绝不裸奔。');
  } else if (state.cvchg_engaged === '1' || state.charging === '1') {
    const w10 = parseInt(state.chg_w || '0', 10);
    const proto = state.cvchg_proto && state.cvchg_proto !== '-' ? state.cvchg_proto + ' ' : '';
    const pwr = w10 > 0 ? `${(w10 / 10).toFixed(1)}W` : '充电中';
    setText(titleEl, '当前正在充电中，确认软移交？');
    setText(msgEl, `检测到当前处于充电会话（${proto}${pwr}）。确认后将先平滑交还电流/电压给原厂再归零钩子，cvchg.ko 延后至拔线后卸载。`);
  } else {
    setText(titleEl, '确认安全还原并停用控充？');
    setText(msgEl, '将释放所有 votable 与内核钩子并暂停模块；后续可在顶部胶囊一键恢复启用。');
  }
  openModal(dlg);
  return true;
}

$('#btnRestore')?.addEventListener('click', async () => {
  if (openRestoreDialog()) return;
  if (!await mutate('restore')) return;
  toast('已安全还原并停用控充');
  setTimeout(refresh, 800);
});
$('#restoreDialog')?.addEventListener('close', async () => {
  const dlg = $('#restoreDialog');
  const val = dlg ? dlg.returnValue : '';
  if (dlg) dlg.returnValue = '';
  if (val !== 'confirm') return;
  if (!await mutate('restore')) return;
  toast('已安全软移交原厂并停用');
  setTimeout(refresh, 800);
});
$('#btnRetry')?.addEventListener('click', () => {
  probePromise = null;
  TRANSPORT = '';
  consecutiveFails = 0;
  refresh();
});

/* ---------------------------------------------------------------- 周期刷新 */
let pollTimer = null;
function startPoll() {
  stopPoll();
  pollTimer = setInterval(() => {
    if (!document.hidden && !sliderDragging.cvThermal && !chgScrubbing) refresh();
  }, 3000);
}
function stopPoll() {
  if (pollTimer) { clearInterval(pollTimer); pollTimer = null; }
}
document.addEventListener('visibilitychange', () => {
  if (document.hidden) stopPoll();
  else { refresh(); startPoll(); }
});

(async () => {
  if (DEMO) { TRANSPORT = 'demo'; showBlocker(false); }
  const hashTab = String(location.hash || '').replace(/^#/, '').split('&')[0];
  if (DOCK_ORDER.includes(hashTab)) showTab(hashTab);
  await refresh();
  if (activeTab === 'unlock' && window.OP15Unlock && typeof window.OP15Unlock.refresh === 'function') {
    window.OP15Unlock.refresh();
  }
  startPoll();
})();
