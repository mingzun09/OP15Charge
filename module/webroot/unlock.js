/* ============================================================================
   一加15充电 · OP15Charge 独立「电池解容」页面控制器（module/webroot/unlock.js）
   ---------------------------------------------------------------------------
   移植自 aapplle/op13-battery-unlock (uvctl v13.0.0) 并专为一加 15 (PLK110) 定制：
     - Mode A1（改关机电压，免 .ko / 零写芯片）
     - Mode A2（锁定 DTBO 0 循环出厂档，免 .ko）
     - Mode B（深度解耦校准，一加 15 ADSP QBG 专属，按需加载独立 6 门禁 uvctl.ko，切出即卸载）
     - 全程仅使用 textContent 与 DOM API 构建节点，复用 OP15Bridge 鉴权通道与原生 <dialog>
   ========================================================================== */
'use strict';

(() => {
  const $ = (s) => document.querySelector(s);
  const $$ = (s) => Array.from(document.querySelectorAll(s));

  const MOCK_UNLOCK = {
    ok: true,
    version: 'v1.2.0',
    device: {
      model: 'PLK110',
      device_code: 'OP60FFL1',
      display_name: '一加 15',
      system_version: 'PLK110_17.0.2.301(CN01)',
      osrelease: '6.12.69-android16-6-g5fd39602326e-ab16372235-4k',
      is_op15: true,
      supported: true,
      blocked_reason: '',
      conflict_module: '',
      allow_mode_b: true,
      derive_base_mv: 2900,
      ko_exists: true,
      uv_thr_mv: 2750,
      fresh_vbat0_mv: 2750,
      fresh_vbat1_mv: 2900,
      slider_min_mv: 2750,
      slider_max_mv: 3050,
      default_target_mv: 2750,
      dt_temp_bands: 6,
      dt_top_level: true,
      quick_presets: [2750, 2850, 2900, 3050]
    },
    config: { enabled: false, mode: 'a1', target_mv: 2750, derived_term_mv: 2600, no_super_ps: false, real_soc: false },
    state: {
      active_mode: 'factory',
      degraded_reason: '',
      ko_loaded: false,
      hw_dirty: false,
      hw_orig_mv: 0,
      hw_written_mv: 0,
      hw_term_live_mv: null,
      last_result: '',
      last_error: '',
      last_ts: 0,
      policy_applied: false,
      real_soc_bound: false,
      real_soc_layers: 0,
      log_lines: 4
    },
    battery: {
      vbat_uv_mv: 2900,
      effective_shutdown_mv: 2900,
      effective_shutdown_client: 'SUPER_ENDURANCE_MODE_VOTER',
      super_endurance_mv: 2900,
      vbat_now_mv: 4215,
      temp_01c: 312,
      ui_soc: 82,
      chip_soc: 78,
      rm_mah: 4510,
      fcc_mah: 5738,
      fcc_src: 'bs',
      cc: 306,
      ddrc_counts: 52,
      ddrc_cali: 0,
      battery_type: 'silicon_1',
      orig_vbat0_mv: 2750,
      orig_vbat1_mv: 2900
    },
    votables: [
      { name: 'GAUGE_SHUTDOWN_VOLTAGE', exists: true, force_active: false, force_val: 0, effective_client: 'SUPER_ENDURANCE_MODE_VOTER', effective_val: 2900, deep_count_val: 2750, spec_val: 2750, super_endurance_val: 2900 },
      { name: 'TARGET_SHUTDOWN_VOLTAGE', exists: true, force_active: false, force_val: 0, effective_client: 'DEEP_COUNT_VOTER', effective_val: 2750, deep_count_val: 2750, spec_val: null, super_endurance_val: null },
      { name: 'GAUGE_TERM_VOLTAGE', exists: true, force_active: false, force_val: 0, effective_client: 'DEEP_COUNT_VOTER', effective_val: 2900, deep_count_val: 2900, spec_val: null, super_endurance_val: null },
      { name: 'TARGET_TERM_VOLTAGE', exists: true, force_active: false, force_val: 0, effective_client: 'DEEP_COUNT_VOTER', effective_val: 2900, deep_count_val: 2900, spec_val: null, super_endurance_val: null }
    ]
  };

  let ulData = null;
  let ulBusy = false;
  let ulReqSeq = 0;
  let ulDraftMode = 'a1';
  let ulDraftMv = 2750;
  let ulRestoreForceNext = false;
  let ulSliderDragging = false;
  let ulDialogKind = '';

  function B() {
    return window.OP15Bridge || null;
  }

  function setText(el, v) {
    if (el) el.textContent = v;
  }

  function deriveTerm(vs, base) {
    const raw = (base > 0 && vs < base) ? (2 * vs - base) : vs;
    return Math.max(2400, Math.min(4500, raw));
  }

  function parseJsonSafe(raw) {
    if (!raw || typeof raw !== 'string') return null;
    try {
      return JSON.parse(raw.trim());
    } catch (_) {
      return null;
    }
  }

  function showFeedback(kind, title, msg) {
    const box = $('#ulFeedback');
    if (!box) return;
    if (!msg) {
      box.classList.add('hidden');
      return;
    }
    box.classList.remove('hidden', 'ok', 'err');
    if (kind === 'ok' || kind === 'err') box.classList.add(kind);
    setText($('#ulFeedbackTitle'), title);
    setText($('#ulFeedbackMsg'), msg);
  }

  function setBusy(on) {
    ulBusy = on;
    ['#btnUlPrimary', '#btnUlRefresh', '#btnUlApply', '#btnUlRestore', '#btnUlRecon', '#btnUlLogs'].forEach((sel) => {
      const el = $(sel);
      if (el) el.disabled = on;
    });
  }

  function syncModeBMeta() {
    const box = $('#ulModeBMeta');
    if (!box) return;
    const isB = ulDraftMode === 'b';
    box.classList.toggle('hidden', !isB);
    if (!isB) return;
    const dev = (ulData && ulData.device) || {};
    const st = (ulData && ulData.state) || {};
    const base = dev.derive_base_mv || 2900;
    const t = deriveTerm(ulDraftMv, base);
    setText($('#ulDerivedTerm'), `${t} mV`);
    const liveStr = st.hw_term_live_mv != null ? `${st.hw_term_live_mv} mV` : (st.ko_loaded ? '待捕获' : '未加载');
    const origStr = st.hw_orig_mv >= 2400 ? `${st.hw_orig_mv} mV` : `${dev.fresh_vbat1_mv || 2900} mV`;
    setText($('#ulHwLive'), `${liveStr} / ${origStr}`);
    setText($('#ulModeBHint'), `按一加 15 基准 ${base} mV 派生 T = 2×${ulDraftMv} − ${base} = ${t} mV（硬下限 2400 mV）；仅写高通 PMIC SDAM，切回 A1/A2 或恢复原厂时自动回写原厂并当场卸载 uvctl.ko。`);
  }

  function syncModeUI(mode) {
    const dev = (ulData && ulData.device) || {};
    const allowB = dev.allow_mode_b !== false;
    let norm = mode === 'a2' ? 'a2' : (mode === 'b' && allowB ? 'b' : 'a1');
    ulDraftMode = norm;
    const seg = $('#ulModeSeg');
    const btns = $$('#ulModeSeg button');
    let idx = 0;
    btns.forEach((b, i) => {
      const on = b.dataset.ulMode === ulDraftMode;
      b.classList.toggle('on', on);
      if (on) idx = i;
    });
    if (B() && seg) B().setSegIdx(seg, idx);

    const sliderBox = $('#ulSliderBox');
    const a2Box = $('#ulA2Box');
    if (sliderBox) sliderBox.classList.toggle('hidden', ulDraftMode === 'a2');
    if (a2Box) a2Box.classList.toggle('hidden', ulDraftMode !== 'a2');
    syncModeBMeta();

    let note = '';
    if (ulDraftMode === 'a1') {
      note = 'Mode A1 仅覆写关机投票器（零写芯片 / 免 .ko），立即解除一加 15 的 SUPER_ENDURANCE (2900mV) 抬压与老化锁容。';
    } else if (ulDraftMode === 'a2') {
      note = 'Mode A2 锁定全部 4 路电压投票器至本机 DTBO 0 循环出厂档，屏蔽循环/深放导致的 DDRC 渐进锁容（免 .ko）。';
    } else {
      note = 'Mode B 按需加载独立 6 门禁内核模块 uvctl.ko，通过高通 ADSP QBG 深度解耦校准关机门槛与电量计学习锚点；切出或还原自动回写原厂并卸载 .ko。';
    }
    setText($('#ulModeNote'), note);
  }

  function syncSliderDisplay(mv) {
    const sl = $('#ulVoltSlider');
    ulDraftMv = mv;
    if (sl) {
      sl.value = String(mv);
      sl.setAttribute('aria-valuetext', `${mv} 毫伏`);
      if (B()) B().syncSliderTrack(sl);
    }
    setText($('#ulVoltVal'), `${mv} mV`);
    $$('#ulPresets .preset-chip').forEach((chip) => {
      chip.classList.toggle('on', Number(chip.dataset.mv) === mv);
    });
    syncModeBMeta();
  }

  function renderPresets(presets) {
    const row = $('#ulPresets');
    const bridge = B();
    if (!row || !bridge) return;
    const frag = document.createDocumentFragment();
    (presets || [2750, 2850, 2900, 3050]).forEach((mv) => {
      const btn = bridge.dom('button', 'preset-chip' + (mv === ulDraftMv ? ' on' : ''), `${mv} mV`);
      btn.type = 'button';
      btn.dataset.mv = String(mv);
      btn.addEventListener('click', () => syncSliderDisplay(mv));
      frag.appendChild(btn);
    });
    bridge.replaceDom(row, frag);
  }

  function renderVotables(vots) {
    const box = $('#ulVotList');
    const bridge = B();
    if (!box || !bridge) return;
    const frag = document.createDocumentFragment();
    if (!Array.isArray(vots) || !vots.length) {
      frag.appendChild(bridge.dom('div', 'empty', '未读取到投票器节点'));
      bridge.replaceDom(box, frag);
      return;
    }
    vots.forEach((v) => {
      const row = bridge.dom('div', 'vot-row');
      const left = bridge.dom('div', 'row-copy');
      left.appendChild(bridge.dom('span', 'vot-name', v.name));
      const parts = [];
      if (!v.exists) {
        parts.push('节点缺失');
      } else {
        parts.push(`生效: ${v.effective_client || '—'}${v.effective_val != null ? ` (${v.effective_val}mV)` : ''}`);
        if (v.super_endurance_val != null) parts.push(`SE=${v.super_endurance_val}mV`);
        if (v.deep_count_val != null) parts.push(`DEEP=${v.deep_count_val}mV`);
        if (v.spec_val != null) parts.push(`SPEC=${v.spec_val}mV`);
      }
      left.appendChild(bridge.dom('span', 'vot-meta', parts.join(' · ')));

      const right = bridge.dom('div', 'vot-val-col');
      const isKmodOv = v.effective_client === 'UVCTL';
      const badgeText = !v.exists ? '缺失' : (v.force_active ? `强控 ${v.force_val}mV` : (isKmodOv ? 'uvctl.ko' : '原厂'));
      const badgeCls = 'badge' + (!v.exists ? '' : ((v.force_active || isKmodOv) ? ' on' : ' ok'));
      right.appendChild(bridge.dom('span', badgeCls, badgeText));
      const shown = v.force_active && v.force_val > 0 ? v.force_val : v.effective_val;
      right.appendChild(bridge.dom('span', 'vot-val', shown != null ? `${shown} mV` : '—'));

      row.appendChild(left);
      row.appendChild(right);
      frag.appendChild(row);
    });
    bridge.replaceDom(box, frag);
  }

  function renderUnlock(d) {
    if (!d || !d.ok) return;
    ulData = d;
    const dev = d.device || {};
    const cfg = d.config || {};
    const st = d.state || {};
    const bat = d.battery || {};

    // 预警 / 阻塞横幅
    const banner = $('#ulWarnBanner');
    if (banner) {
      banner.classList.remove('danger');
      if (!dev.supported && dev.blocked_reason) {
        banner.classList.remove('hidden');
        banner.classList.add('danger');
        setText($('#ulWarnTitle'), dev.conflict_module ? '检测到外部解容模块冲突' : '当前设备已拦截解容写入');
        setText($('#ulWarnDesc'), dev.blocked_reason);
      } else if (st.degraded_reason) {
        banner.classList.remove('hidden');
        setText($('#ulWarnTitle'), 'Mode B 已安全降级为 Mode A1');
        setText($('#ulWarnDesc'), `原因：${st.degraded_reason}。已自动使用纯用户态保护关机门槛。`);
      } else if (!dev.is_op15) {
        banner.classList.remove('hidden');
        setText($('#ulWarnTitle'), '非一加 15 设备（仅开放 Mode A1/A2）');
        setText($('#ulWarnDesc'), `已按本机设备树推导出安全范围 ${dev.slider_min_mv}–${dev.slider_max_mv} mV，Mode B 仅对一加 15 ADSP QBG 开放。`);
      } else {
        banner.classList.add('hidden');
      }
    }

    // 主卡状态
    const active = st.active_mode || 'factory';
    const hero = $('#ulHero');
    if (hero) hero.dataset.mode = active === 'b' ? 'a1' : active;
    const effMv = bat.effective_shutdown_mv != null ? bat.effective_shutdown_mv : bat.vbat_uv_mv;
    setText($('#ulVbatUvBig'), effMv != null ? String(effMv) : '—');
    setText($('#ulDevTag'), dev.is_op15 ? `${dev.model || 'PLK110'} · 专属` : (dev.model || '未知'));

    const koPill = $('#ulKoPill');
    if (koPill) {
      koPill.className = 'badge' + (st.ko_loaded ? ' on' : '');
      setText(koPill, st.ko_loaded ? 'uvctl.ko 已加载' : (dev.ko_exists ? 'uvctl.ko 就绪' : 'uvctl.ko 缺失'));
    }

    const modeBBtn = $('#btnUlModeB');
    if (modeBBtn) modeBBtn.disabled = !dev.allow_mode_b;

    const pill = $('#ulModePill');
    let sub = '';
    if (active === 'b') {
      setText(pill, 'Mode B 生效');
      if (pill) pill.className = 'proto-pill fast';
      const termTxt = st.hw_written_mv >= 2400 ? st.hw_written_mv : cfg.derived_term_mv;
      sub = `uvctl.ko 深度校准：关机 ${cfg.target_mv} mV · ADSP 终止 ${termTxt} mV${st.hw_dirty ? '（原厂备份已保存）' : ''}`;
    } else if (active === 'a1') {
      setText(pill, 'Mode A1 生效');
      if (pill) pill.className = 'proto-pill fast';
      sub = `纯用户态覆写关机门槛 ${cfg.target_mv} mV（零写芯片 · 免 .ko）`;
    } else if (active === 'a2') {
      setText(pill, 'Mode A2 生效');
      if (pill) pill.className = 'proto-pill fast';
      sub = `已锁定 0 循环出厂基准 ${dev.fresh_vbat0_mv}/${dev.fresh_vbat1_mv} mV`;
    } else if (!dev.supported || active === 'blocked') {
      setText(pill, '已阻塞');
      if (pill) pill.className = 'proto-pill slow';
      sub = dev.blocked_reason || '未满足一加 15 安全门禁';
    } else {
      setText(pill, '原厂默认');
      if (pill) pill.className = 'proto-pill idle';
      sub = bat.super_endurance_mv && bat.super_endurance_mv > dev.uv_thr_mv
        ? `原厂 SUPER_ENDURANCE_MODE_VOTER 将关机门槛抬高至 ${bat.super_endurance_mv} mV（可安全降至 ${dev.uv_thr_mv} mV）`
        : '当前未干预关机电压，完全由原厂投票器托管';
    }
    setText($('#ulHeroSub'), sub);

    const primaryBtn = $('#btnUlPrimary');
    if (primaryBtn) {
      const engaged = active === 'a1' || active === 'a2' || active === 'b';
      primaryBtn.disabled = !dev.supported || ulBusy;
      primaryBtn.classList.toggle('danger', engaged);
      primaryBtn.classList.toggle('primary', !engaged);
      setText(primaryBtn, engaged ? '恢复原厂解容' : '一键启用解容');
    }

    if (st.last_error) {
      showFeedback('err', '上次执行告警 / 失败原因', st.last_error);
    } else if (st.last_result) {
      showFeedback('ok', '最新执行结果', st.last_result);
    } else {
      showFeedback('', '', '');
    }

    // 4 格 KPI
    const effCli = bat.effective_shutdown_client || '—';
    setText($('#ulKpiEffSrc'), effCli === 'FORCE_OVERRIDE' ? 'OP15Charge 强控' : (effCli === 'UVCTL' ? 'uvctl.ko 内核覆写' : effCli));
    setText(
      $('#ulKpiSeNote'),
      bat.super_endurance_mv != null
        ? `SUPER_ENDURANCE=${bat.super_endurance_mv}mV · 下限 ${dev.uv_thr_mv}mV`
        : `电芯安全下限 ${dev.uv_thr_mv || 2750}mV`
    );

    const vtxt = bat.vbat_now_mv != null ? `${bat.vbat_now_mv} mV` : '—';
    const ttxt = bat.temp_01c != null ? `${(bat.temp_01c / 10).toFixed(1)}℃` : '—';
    setText($('#ulKpiVolt'), `${vtxt} · ${ttxt}`);
    setText($('#ulKpiSoc'), `UI ${bat.ui_soc != null ? bat.ui_soc + '%' : '—'} · 芯片 ${bat.chip_soc != null ? bat.chip_soc + '%' : '—'}${st.real_soc_bound ? '（已绑定）' : ''}`);

    setText($('#ulKpiFcc'), `${bat.rm_mah != null ? bat.rm_mah : '—'} / ${bat.fcc_mah != null ? bat.fcc_mah : '—'} mAh`);
    const srcCn = { bs: 'dmesg 真实学习 FCC', mms: 'oplus_mms 真实 FCC', display: 'sysfs 表显 FCC', none: '不可用' };
    setText($('#ulKpiFccSrc'), `来源：${srcCn[bat.fcc_src] || bat.fcc_src || '—'}`);

    setText($('#ulKpiCycle'), `${bat.cc != null ? bat.cc : '—'} 循环 · 深放 ${bat.ddrc_counts != null ? bat.ddrc_counts : '—'}`);
    const origStr = bat.orig_vbat0_mv != null && bat.orig_vbat1_mv != null
      ? `原厂实时 ${bat.orig_vbat0_mv}/${bat.orig_vbat1_mv}mV`
      : '原厂实时档 —';
    const dtInfo = dev.dt_temp_bands ? `${dev.dt_temp_bands}温区${dev.dt_top_level ? '顶层' : '子节点'}` : 'DTBO未就绪';
    setText($('#ulKpiOrigDdrc'), `${origStr} · ${dtInfo}`);

    // 配置表单同步
    const sl = $('#ulVoltSlider');
    const smin = dev.slider_min_mv || 2750;
    const smax = dev.slider_max_mv || 3050;
    if (sl && !ulSliderDragging) {
      sl.min = String(smin);
      sl.max = String(smax);
      const curMv = Math.max(smin, Math.min(smax, Number(cfg.target_mv || dev.default_target_mv || 2750)));
      syncSliderDisplay(curMv);
    }
    setText($('#ulRangeNote'), `${dev.display_name || '一加 15'} 安全区间 ${smin}–${smax} mV（步进 10 mV）`);
    setText($('#ulMarkMin'), `${smin} mV`);
    setText($('#ulMarkMid'), `标称下限 ${dev.uv_thr_mv || smin} mV`);
    setText($('#ulMarkMax'), `${smax} mV`);
    renderPresets(dev.quick_presets);

    setText($('#ulA2V0'), `${dev.fresh_vbat0_mv || 2750} mV`);
    setText($('#ulA2V1'), `${dev.fresh_vbat1_mv || 2900} mV`);
    syncModeUI(cfg.mode || 'a1');

    const swPs = $('#ulSwPolicy');
    if (swPs) swPs.checked = !!cfg.no_super_ps;
    setText($('#ulPolicySub'), st.policy_applied
      ? '已激活禁止 1% 超级省电（原 XML 已安全备份，还原/卸载自动恢复）'
      : '通过 oplusdevicepolicy 阻止低电量强制切入超级省电（自动备份 XML，还原零残留）');

    const swRs = $('#ulSwRealSoc');
    if (swRs) swRs.checked = !!cfg.real_soc;
    setText($('#ulRealSocSub'), st.real_soc_bound
      ? `已挂载 chip_soc → capacity（${st.real_soc_layers} 层）；Mode A 下请注意 0% 提前关机风险`
      : 'Mode A 下建议保持关闭，防止芯片 SOC 先到 0% 触发 Android 提前关机；Mode B 下可按需开启');

    setText($('#ulLogCountSub'), `已记录 ${st.log_lines || 0} 行解容操作、状态与告警日志`);
    renderVotables(d.votables);
  }

  async function refreshUnlock(silent = false) {
    const bridge = B();
    if (!bridge) return null;
    if (bridge.isDemo()) {
      renderUnlock(ulData || MOCK_UNLOCK);
      return ulData;
    }
    const seq = ++ulReqSeq;
    const raw = await bridge.api('unlock status');
    if (seq !== ulReqSeq) return null;
    const parsed = parseJsonSafe(raw);
    if (!parsed || !parsed.ok) {
      const msg = (parsed && parsed.error) || (raw && raw.trim()) || '无法读取解容状态，请确认守护进程已运行';
      if (!silent) showFeedback('err', '读取解容状态失败', msg);
      return null;
    }
    renderUnlock(parsed);
    return parsed;
  }

  async function runUnlockMutation(cmd, okToast) {
    const bridge = B();
    if (!bridge || ulBusy) return null;
    if (bridge.isDemo()) {
      const next = JSON.parse(JSON.stringify(ulData || MOCK_UNLOCK));
      if (cmd.startsWith('unlock restore')) {
        next.config.enabled = false;
        next.config.real_soc = false;
        next.state.active_mode = 'factory';
        next.state.ko_loaded = false;
        next.state.hw_dirty = false;
        next.state.hw_written_mv = 0;
        next.state.hw_term_live_mv = null;
        next.state.policy_applied = false;
        next.state.last_error = '';
        next.state.last_result = '演示模式：已回写原厂并卸载 uvctl.ko';
        next.battery.effective_shutdown_mv = 2900;
        next.battery.effective_shutdown_client = 'SUPER_ENDURANCE_MODE_VOTER';
        next.votables.forEach((v) => { v.force_active = false; v.force_val = 0; });
        next.votables[0].effective_client = 'SUPER_ENDURANCE_MODE_VOTER';
        next.votables[0].effective_val = 2900;
      } else if (cmd.startsWith('unlock save ')) {
        const [, , m, mv, ps, rs] = cmd.split(/\s+/);
        next.config.enabled = true;
        next.config.mode = (m === 'a2' || m === 'b') ? m : 'a1';
        if (m !== 'a2' && mv !== '-') next.config.target_mv = Number(mv);
        next.config.no_super_ps = ps === '1';
        next.config.real_soc = rs === '1';
        next.state.active_mode = next.config.mode;
        next.state.policy_applied = next.config.no_super_ps;
        next.state.real_soc_bound = next.config.real_soc;
        const appliedMv = next.config.mode === 'a2' ? next.device.fresh_vbat0_mv : next.config.target_mv;
        next.battery.effective_shutdown_mv = appliedMv;
        next.state.last_error = '';
        if (next.config.mode === 'b') {
          const term = deriveTerm(appliedMv, next.device.derive_base_mv || 2900);
          next.config.derived_term_mv = term;
          next.state.ko_loaded = true;
          next.state.hw_dirty = true;
          next.state.hw_orig_mv = 2900;
          next.state.hw_written_mv = term;
          next.state.hw_term_live_mv = term;
          next.battery.effective_shutdown_client = 'UVCTL';
          next.state.last_result = `演示模式：Mode B 已生效（uvctl.ko · ${appliedMv}/${term} mV）`;
          next.votables.forEach((v) => { v.force_active = false; v.force_val = 0; v.effective_client = 'UVCTL'; });
          next.votables[0].effective_val = appliedMv;
          next.votables[1].effective_val = appliedMv;
          next.votables[2].effective_val = appliedMv;
          next.votables[3].effective_val = term;
        } else {
          next.state.ko_loaded = false;
          next.state.hw_dirty = false;
          next.state.hw_written_mv = 0;
          next.state.hw_term_live_mv = null;
          next.battery.effective_shutdown_client = 'FORCE_OVERRIDE';
          next.state.last_result = `演示模式：${next.config.mode.toUpperCase()} 已生效（${appliedMv} mV）`;
          next.votables[0].force_active = true;
          next.votables[0].force_val = appliedMv;
          next.votables[1].force_active = true;
          next.votables[1].force_val = appliedMv;
          next.votables[2].force_active = next.config.mode === 'a2';
          next.votables[2].force_val = next.config.mode === 'a2' ? next.device.fresh_vbat1_mv : 0;
          next.votables[3].force_active = next.config.mode === 'a2';
          next.votables[3].force_val = next.config.mode === 'a2' ? next.device.fresh_vbat1_mv : 0;
        }
      }
      renderUnlock(next);
      bridge.toast(okToast);
      return next;
    }

    setBusy(true);
    try {
      const raw = await bridge.api(cmd);
      const parsed = parseJsonSafe(raw);
      if (parsed && parsed.ok) {
        renderUnlock(parsed);
        bridge.toast(okToast);
        if (bridge.refreshMain) setTimeout(() => bridge.refreshMain(), 350);
        return parsed;
      }
      const errMsg = (parsed && parsed.error) || (raw && raw.trim()) || '命令通道不可用';
      showFeedback('err', '执行失败', errMsg);
      bridge.toast('操作未完成：' + errMsg.slice(0, 42));
      if (parsed && parsed.code === 'restore_blocked' && errMsg.includes('低于')) {
        ulRestoreForceNext = true;
        setText($('#ulRestoreTitle'), '低电压安全拦截');
        setText($('#ulRestoreMsg'), errMsg);
        setText($('#btnUlRestoreConfirm'), '知晓风险，强制恢复原厂');
        bridge.openModal($('#ulRestoreDialog'));
      }
      return null;
    } finally {
      setBusy(false);
    }
  }

  function openNormalRestoreDialog() {
    const bridge = B();
    if (!bridge) return;
    ulRestoreForceNext = false;
    const isB = ulData && ulData.state && (ulData.state.active_mode === 'b' || ulData.state.hw_dirty || ulData.state.ko_loaded);
    setText($('#ulRestoreTitle'), isB ? '安全回写原厂并卸载 uvctl.ko' : '恢复原厂解容参数');
    setText($('#ulRestoreMsg'), isB
      ? '将先校验电芯电压安全、通过 uvctl.ko 回写原厂 ADSP 终止电压并当场卸载 uvctl.ko，随后清空 4 路投票器与辅助选项（不影响快充闭环）。'
      : '将释放 4 路电压投票器覆写、解绑真实电量并还原 1% 超级省电策略（不会影响快充温控闭环）。');
    setText($('#btnUlRestoreConfirm'), '确认恢复原厂');
    bridge.openModal($('#ulRestoreDialog'));
  }

  async function doApplyDraftConfig() {
    const ps = $('#ulSwPolicy')?.checked ? '1' : '0';
    const rs = $('#ulSwRealSoc')?.checked ? '1' : '0';
    const mv = ulDraftMode === 'a2' ? '-' : String(ulDraftMv);
    await runUnlockMutation(`unlock save ${ulDraftMode} ${mv} ${ps} ${rs}`, '解容配置已生效');
  }

  async function applyDraftConfig() {
    const bridge = B();
    const alreadyB = ulData && ulData.state && ulData.state.active_mode === 'b';
    if (ulDraftMode === 'b' && !alreadyB && bridge && $('#ulModeBDialog')) {
      const base = (ulData && ulData.device && ulData.device.derive_base_mv) || 2900;
      const t = deriveTerm(ulDraftMv, base);
      setText($('#ulModeBMsg'), `将按需加载独立 6 门禁内核模块 uvctl.ko，设置关机门槛 ${ulDraftMv} mV 并向一加 15 高通 ADSP QBG（PMIC SDAM）写入派生终止电压 ${t} mV（基准 ${base} mV）。切回 Mode A、恢复原厂或卸载模块时会自动回写原厂并当场 rmmod uvctl。`);
      bridge.openModal($('#ulModeBDialog'));
      return;
    }
    await doApplyDraftConfig();
  }

  async function openTextDialog(kind) {
    const bridge = B();
    if (!bridge) return;
    ulDialogKind = kind;
    const isLogs = kind === 'logs';
    setText($('#ulTextDialogTitle'), isLogs ? '解容运行日志' : '硬件侦察报告（只读脱敏）');
    const clearBtn = $('#btnUlDialogClear');
    if (clearBtn) clearBtn.classList.toggle('hidden', !isLogs);
    setText($('#ulTextDialogPre'), '正在读取…');
    bridge.openModal($('#ulTextDialog'));

    if (bridge.isDemo()) {
      setText($('#ulTextDialogPre'), isLogs
        ? '[演示] unlock: Mode B 已生效（uvctl.ko）：关机 2750 mV / ADSP 终止 2600 mV'
        : '=== OP15Charge unlock recon (v1.2.0, demo) ===\nmodel=PLK110 device=OP60FFL1 is_op15=true supported=true\nrange=2750..3050 allow_mode_b=true derive_base=2900 uvctl_ko_exists=true');
      return;
    }
    const raw = await bridge.api(isLogs ? 'unlock logs 120' : 'unlock recon');
    const parsed = parseJsonSafe(raw);
    if (parsed && parsed.ok) {
      setText($('#ulTextDialogPre'), (parsed.text || '').trim() || '（暂无记录）');
    } else {
      setText($('#ulTextDialogPre'), (parsed && parsed.error) || (raw && raw.trim()) || '读取失败');
    }
  }

  $$('#ulModeSeg button').forEach((btn) => {
    btn.addEventListener('click', () => {
      if (btn.disabled) {
        B()?.toast('仅一加 15 高通 ADSP QBG 机型开放 Mode B');
        return;
      }
      syncModeUI(btn.dataset.ulMode || 'a1');
    });
  });

  const sl = $('#ulVoltSlider');
  if (sl) {
    sl.addEventListener('pointerdown', () => { ulSliderDragging = true; }, { passive: true });
    sl.addEventListener('pointerup', () => { ulSliderDragging = false; }, { passive: true });
    sl.addEventListener('pointercancel', () => { ulSliderDragging = false; }, { passive: true });
    sl.addEventListener('blur', () => { ulSliderDragging = false; });
    sl.addEventListener('input', () => {
      ulSliderDragging = true;
      syncSliderDisplay(parseInt(sl.value, 10) || 2750);
    });
    sl.addEventListener('change', () => {
      ulSliderDragging = false;
      syncSliderDisplay(parseInt(sl.value, 10) || 2750);
    });
  }

  $('#btnUlRefresh')?.addEventListener('click', async () => {
    await refreshUnlock(false);
    B()?.toast('已刷新解容状态');
  });

  $('#btnUlPrimary')?.addEventListener('click', async () => {
    const active = ulData && ulData.state ? ulData.state.active_mode : 'factory';
    if (active === 'a1' || active === 'a2' || active === 'b') {
      openNormalRestoreDialog();
    } else {
      await applyDraftConfig();
    }
  });

  $('#btnUlApply')?.addEventListener('click', applyDraftConfig);
  $('#btnUlRestore')?.addEventListener('click', openNormalRestoreDialog);

  $('#ulModeBDialog')?.addEventListener('close', async () => {
    const dlg = $('#ulModeBDialog');
    const val = dlg ? dlg.returnValue : '';
    if (dlg) dlg.returnValue = '';
    if (val !== 'confirm') return;
    await doApplyDraftConfig();
  });

  $('#ulRestoreDialog')?.addEventListener('close', async () => {
    const dlg = $('#ulRestoreDialog');
    const val = dlg ? dlg.returnValue : '';
    if (dlg) dlg.returnValue = '';
    if (val !== 'confirm') return;
    const cmd = ulRestoreForceNext ? 'unlock restore force' : 'unlock restore';
    ulRestoreForceNext = false;
    await runUnlockMutation(cmd, '已恢复原厂解容参数');
  });

  $('#btnUlRecon')?.addEventListener('click', () => openTextDialog('recon'));
  $('#btnUlLogs')?.addEventListener('click', () => openTextDialog('logs'));
  $('#btnUlDialogClear')?.addEventListener('click', async () => {
    const bridge = B();
    if (!bridge || ulDialogKind !== 'logs') return;
    if (!bridge.isDemo()) {
      await bridge.api('unlock clear-logs');
    }
    setText($('#ulTextDialogPre'), '（日志已清空）');
    bridge.toast('已清空解容日志');
    await refreshUnlock(true);
  });

  window.OP15Unlock = {
    onEnter: () => refreshUnlock(false),
    refresh: () => refreshUnlock(true),
    getData: () => ulData,
    deriveTerm,
    renderUnlock
  };
})();
