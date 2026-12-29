#!/usr/bin/env python3
"""Isolated Linux/WSL regression tests for OP15Charge HTTP/UNIX and ColorOS 17 WebUI bridges."""
import http.client
import json
import os
from pathlib import Path
import shutil
import socket
import stat
import subprocess
import tempfile
import threading
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]


def write_text(path: Path, text: str):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding='utf-8')


class WebBridgeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if os.name != 'posix' or not hasattr(socket, 'AF_UNIX'):
            raise unittest.SkipTest('Run daemon tests under Linux/WSL')
        cls.temp = tempfile.TemporaryDirectory(prefix='op15c-web-')
        cls.addClassCleanup(cls.temp.cleanup)
        cls.base = Path(cls.temp.name)
        cls.data = cls.base / 'data'
        cls.fake = cls.base / 'fake'
        cls.data.mkdir()
        shutil.copyfile(ROOT / 'module/etc/config.ini', cls.data / 'config.ini')

        # Minimal fake sysfs/procfs battery, boot_id & OnePlus 15 unlock votables + DTBO
        sys_d = cls.fake / 'sys'
        proc_d = cls.fake / 'proc'
        write_text(sys_d / 'class/backlight/panel0-backlight/brightness', '500\n')
        write_text(sys_d / 'class/power_supply/battery/capacity', '68\n')
        write_text(sys_d / 'class/power_supply/battery/temp', '330\n')
        write_text(sys_d / 'class/power_supply/battery/status', 'Discharging\n')
        write_text(sys_d / 'class/power_supply/battery/voltage_now', '4120000\n')
        write_text(sys_d / 'class/power_supply/battery/voltage_max', '9060000\n')
        write_text(sys_d / 'class/power_supply/battery/current_now', '250000\n')
        write_text(sys_d / 'class/power_supply/usb/online', '0\n')
        write_text(proc_d / 'sys/kernel/random/boot_id', 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee\n')
        write_text(sys_d / 'class/oplus_chg/battery/battery_type', 'silicon_1\n')
        write_text(sys_d / 'class/oplus_chg/battery/vbat_uv', '2900\n')
        write_text(sys_d / 'class/oplus_chg/battery/chip_soc', '65\n')
        write_text(sys_d / 'class/oplus_chg/battery/battery_rm', '4200\n')
        write_text(sys_d / 'class/oplus_chg/battery/battery_fcc', '6200\n')
        write_text(sys_d / 'class/oplus_chg/battery/battery_cc', '306\n')
        write_text(sys_d / 'devices/virtual/oplus_chg/common/deep_dischg_counts', '52\n')
        write_text(sys_d / 'devices/virtual/oplus_chg/common/deep_dischg_count_cali', '0\n')
        for vname, st_txt in (
            ('GAUGE_SHUTDOWN_VOLTAGE',
             'GAUGE_SHUTDOWN_VOLTAGE: SPEC_VOTER: en=1 v=2750\n'
             'GAUGE_SHUTDOWN_VOLTAGE: DEEP_COUNT_VOTER: en=1 v=2750\n'
             'GAUGE_SHUTDOWN_VOLTAGE: SUPER_ENDURANCE_MODE_VOTER: en=1 v=2900\n'
             'GAUGE_SHUTDOWN_VOLTAGE: effective=SUPER_ENDURANCE_MODE_VOTER type=Max v=2900\n'),
            ('TARGET_SHUTDOWN_VOLTAGE', 'TARGET_SHUTDOWN_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=2750\n'),
            ('GAUGE_TERM_VOLTAGE', 'GAUGE_TERM_VOLTAGE: DEEP_COUNT_VOTER: en=1 v=2900\nGAUGE_TERM_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=2900\n'),
            ('TARGET_TERM_VOLTAGE', 'TARGET_TERM_VOLTAGE: effective=DEEP_COUNT_VOTER type=Max v=2900\n'),
        ):
            vd = proc_d / 'oplus-votable' / vname
            write_text(vd / 'force_val', '0\n')
            write_text(vd / 'force_active', '0\n')
            os.chmod(vd / 'force_active', 0o444)
            write_text(vd / 'status', st_txt)
        import struct as _st
        ddrc_d = sys_d / 'firmware/devicetree/base/soc/oplus,mms_gauge/ddrc_strategy'
        (ddrc_d / 'strategy_ratio_range_min').mkdir(parents=True, exist_ok=True)
        (ddrc_d.parent / 'deep_spec,uv_thr').write_bytes(_st.pack('>I', 2750))
        (ddrc_d / 'oplus,ratio_range').write_bytes(b''.join(_st.pack('>I', x) for x in (20, 30, 50, 70, 90)))
        (ddrc_d / 'oplus,temp_range').write_bytes(b''.join(_st.pack('>i', x) for x in (-100, 0, 100, 200, 350)))
        (ddrc_d / 'strategy_ratio_range_min/strategy_temp_4').write_bytes(_st.pack('>4I', 0, 2750, 2900, 0))
        (sys_d / 'firmware/devicetree/base/soc/pmic-glink/battery-charger/oplus,adsp_gauge').mkdir(parents=True, exist_ok=True)
        uk = sys_d / 'module/uvctl/parameters'
        for pname, pval in (('uv_base_mv', '2900\n'), ('uv_target_mv', '2750\n'), ('uv_term_mv', '2600\n'),
                            ('resume', '0\n'), ('uv_apply', '1\n'), ('adsp_read', '2900\n'), ('adsp_write', '0\n')):
            write_text(uk / pname, pval)

        fakebin = cls.base / 'bin'
        fakebin.mkdir()
        for name in ('getprop',):
            script = fakebin / name
            script.write_text('#!/bin/sh\nexit 0\n', encoding='utf-8')
            script.chmod(0o755)

        cls.binary = Path(os.environ.get('OP15CHG_TEST_BIN', cls.base / 'op15chg'))
        if not os.environ.get('OP15CHG_TEST_BIN'):
            rustc = shutil.which('rustc') or str(Path.home() / '.cargo/bin/rustc')
            subprocess.run([rustc, '--edition', '2021', '-O', str(ROOT / 'rust/main.rs'), '-o', str(cls.binary)], check=True)
        with socket.socket() as listener:
            listener.bind(('127.0.0.1', 0))
            cls.port = listener.getsockname()[1]
        cls.env = dict(
            os.environ,
            OP15CHG_DATA=str(cls.data),
            OP15CHG_SYS_ROOT=str(sys_d),
            OP15CHG_PROC_ROOT=str(proc_d),
            OP15CHG_DEV_ROOT=str(cls.fake / 'dev'),
            OP15CHG_WEBROOT=str(ROOT / 'module/webroot'),
            OP15CHG_HTTP_PORT=str(cls.port),
            OP15CHG_UNLOCK_MODEL='PLK110',
            OP15CHG_UNLOCK_DRY_RUN='1',
            OP15CHG_POLICY_XML=str(cls.base / 'policy.xml'),
            OP15CHG_MODULES_ROOT=str(cls.base / 'modules'),
            PATH=str(fakebin) + ':' + os.environ.get('PATH', ''),
        )
        cls.process = None
        cls.addClassCleanup(cls.stop_daemon)
        cls.start_daemon()
        cls.token = (cls.data / 'webui.token').read_text(encoding='utf-8').strip()

    @classmethod
    def start_daemon(cls):
        cls.process = subprocess.Popen(
            [str(cls.binary), 'run'], env=cls.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if cls.process.poll() is not None:
                raise AssertionError('daemon exited during startup')
            try:
                if cls.request('/version')[0] == 200:
                    return
            except (OSError, http.client.HTTPException):
                pass
            time.sleep(0.05)
        raise AssertionError('daemon did not listen')

    @classmethod
    def stop_daemon(cls):
        if cls.process and cls.process.poll() is None:
            cls.process.terminate()
            try:
                cls.process.wait(timeout=8)
            except subprocess.TimeoutExpired:
                cls.process.kill()
                cls.process.wait(timeout=3)

    @classmethod
    def request(cls, path, headers=None, method='GET'):
        conn = http.client.HTTPConnection('127.0.0.1', cls.port, timeout=8)
        try:
            conn.request(method, path, headers=headers or {})
            resp = conn.getresponse()
            return resp.status, dict(resp.getheaders()), resp.read().decode(errors='replace')
        finally:
            conn.close()

    @classmethod
    def raw_request(cls, request):
        with socket.create_connection(('127.0.0.1', cls.port), timeout=6) as conn:
            conn.sendall(request)
            chunks = []
            while True:
                data = conn.recv(65536)
                if not data:
                    return b''.join(chunks)
                chunks.append(data)

    def test_01_token_and_socket_are_private(self):
        self.assertRegex(self.token, r'^[0-9a-f]{64}$')
        for name in ('webui.token', 'control.sock'):
            self.assertEqual(stat.S_IMODE((self.data / name).stat().st_mode), 0o600, name)
        with socket.socket(socket.AF_UNIX) as conn:
            conn.settimeout(5)
            conn.connect(str(self.data / 'control.sock'))
            conn.sendall(b'version\n')
            self.assertIn(b'v1.2.1', conn.recv(1024))

    def test_02_static_and_auth_boundaries(self):
        for path in ('/version', '/', '/app.js', '/unlock.js', '/style.css'):
            status, headers, body = self.request(path)
            self.assertEqual(status, 200, path)
            self.assertNotEqual(headers.get('Access-Control-Allow-Origin'), '*')
            self.assertEqual(headers.get('X-Frame-Options'), 'DENY', path)
            if path == '/':
                self.assertIn("frame-ancestors 'none'", headers.get('Content-Security-Policy', ''))
            self.assertNotIn(self.token, body)
        for path in ('/status', '/charge', '/power', '/doctor', '/log', '/journal', '/chglog',
                     '/chglog/read?f=latest', '/chglog/del?f=chg_20260101_000000.csv',
                     '/set?k=cvchg_thermal_target&v=440', '/apply', '/restore',
                     '/unlock/status', '/unlock/recon', '/unlock/logs', '/unlock/clear-logs',
                     '/unlock/save?mode=a1&mv=2750&ps=0&rs=0', '/unlock/toggle?k=enabled&v=1', '/unlock/restore'):
            for hdrs in ({}, {'X-OP15Chg-Token': '0' * 64}):
                status, _, body = self.request(path, hdrs)
                self.assertEqual(status, 403, path)
                self.assertIn('err=unauthorized', body)

    def test_03_authenticated_routes_and_input_validation(self):
        hdrs = {'X-OP15Chg-Token': self.token}
        for path in ('/status', '/charge', '/power', '/doctor', '/log', '/journal', '/chglog',
                     '/set?k=cvchg_thermal_target&v=445', '/apply'):
            status, _, body = self.request(path, hdrs)
            self.assertEqual(status, 200, (path, body))
            self.assertNotRegex(body, r'(?m)^err=', path)
        self.assertRegex((self.data / 'config.ini').read_text(encoding='utf-8'), r'(?m)^cvchg_thermal_target=445$')

        # Invalid keys, out-of-range values, and path traversal rejected
        for path in ('/set?k=mode&v=game', '/set?k=cvchg_thermal_target&v=999', '/chglog/read?f=../config.ini'):
            status, _, body = self.request(path, hdrs)
            self.assertIn('err=', body, path)
        status, _, body = self.request('/chglog/del?f=../config.ini', hdrs)
        self.assertEqual(status, 400)
        self.assertIn('err=bad_file', body)

        # Restore disables enable=0 and resumes cleanly
        status, _, body = self.request('/restore', hdrs)
        self.assertEqual(status, 200)
        self.assertIn('ok=restored', body)
        status, _, st_off = self.request('/status', hdrs)
        self.assertIn('profile=off', st_off)
        status, _, _ = self.request('/set?k=enable&v=1', hdrs)
        self.assertEqual(status, 200)
        status, _, st_on = self.request('/status', hdrs)
        self.assertIn('profile=active', st_on)

        # Dedicated OnePlus 15 unlock HTTP endpoints
        status, uh, ubody = self.request('/unlock/status', hdrs)
        self.assertEqual(status, 200)
        self.assertIn('application/json', uh.get('Content-Type', ''))
        udata = json.loads(ubody)
        self.assertTrue(udata['ok'])
        self.assertTrue(udata['device']['is_op15'])
        self.assertEqual(udata['battery']['super_endurance_mv'], 2900)

        status, _, sbody = self.request('/unlock/save?mode=a1&mv=2750&ps=1&rs=0', hdrs)
        self.assertEqual(status, 200)
        sdata = json.loads(sbody)
        self.assertTrue(sdata['ok'])
        self.assertEqual(sdata['state']['active_mode'], 'a1')
        self.assertEqual(sdata['battery']['effective_shutdown_mv'], 2750)
        self.assertTrue(sdata['state']['policy_applied'])

        # OnePlus 15 Mode B via standalone uvctl.ko (2750 -> derived T=2600mV)
        status, _, bbody = self.request('/unlock/save?mode=b&mv=2750&ps=0&rs=0', hdrs)
        self.assertEqual(status, 200)
        bdata = json.loads(bbody)
        self.assertTrue(bdata['ok'])
        self.assertTrue(bdata['device']['allow_mode_b'])
        self.assertEqual(bdata['state']['active_mode'], 'b')
        self.assertTrue(bdata['state']['hw_dirty'])
        self.assertEqual(bdata['state']['hw_orig_mv'], 2900)
        self.assertEqual(bdata['state']['hw_written_mv'], 2600)

        # Invalid mode explicitly rejected
        status, _, bad_m = self.request('/unlock/save?mode=bogus&mv=2750&ps=0&rs=0', hdrs)
        self.assertEqual(status, 200)
        self.assertFalse(json.loads(bad_m)['ok'])

        status, _, rbody = self.request('/unlock/recon', hdrs)
        self.assertEqual(status, 200)
        self.assertIn('allow_mode_b=true', json.loads(rbody)['text'])

        status, _, rst_body = self.request('/unlock/restore', hdrs)
        self.assertEqual(status, 200)
        rst_data = json.loads(rst_body)
        self.assertTrue(rst_data['ok'])
        self.assertEqual(rst_data['state']['active_mode'], 'factory')
        self.assertFalse(rst_data['state']['hw_dirty'])
        self.assertFalse(rst_data['state']['policy_applied'])

    def test_04_host_origin_preflight_and_slowloris(self):
        for host in ('localhost', '127.0.0.1', '[::1]', f'127.0.0.1:{self.port}'):
            self.assertEqual(self.request('/version', {'Host': host})[0], 200, host)
        for host in ('evil.example', 'localhost.evil', '127.0.0.1:0'):
            self.assertEqual(self.request('/version', {'Host': host})[0], 403, host)
        self.assertEqual(self.request('/version', {'Origin': 'https://evil.example'})[0], 403)
        status, headers, _ = self.request('/status', {
            'Origin': 'https://mui.kernelsu.org',
            'Access-Control-Request-Method': 'GET',
            'Access-Control-Request-Headers': 'x-op15chg-token',
        }, 'OPTIONS')
        self.assertEqual(status, 204)
        self.assertIn('X-OP15Chg-Token', headers.get('Access-Control-Allow-Headers', ''))

        start = time.monotonic()
        with socket.create_connection(('127.0.0.1', self.port), timeout=6) as conn:
            conn.sendall(b'GET /version HTTP/1.1\r\n')
            def trickle():
                for _ in range(12):
                    time.sleep(0.06)
                    try:
                        conn.sendall(b'X')
                    except OSError:
                        return
            t = threading.Thread(target=trickle)
            t.start()
            self.assertIn(b'408 Request Timeout', conn.recv(4096))
            t.join(timeout=3)
        self.assertLess(time.monotonic() - start, 1.5)


JS_TEST = r'''
const assert = require('node:assert/strict');
const vm = require('node:vm');
const source = __APP_SRC__;
const unlockSource = __UNLOCK_SRC__;
function make(hash = '', store = new Map()) {
  const timers = new Map(), messages = [], requests = [], nodes = new Map(), ls = new Map();
  let serial = 0;
  function makeEl(tag, key) {
    const attrs = new Map();
    const cls = new Set();
    const n = {
      tagName: String(tag || 'div').toUpperCase(), value: '450', checked: false, hidden: true,
      open: false, returnValue: '', disabled: false,
      dataset: {}, listeners: {}, children: [], className: '', parentNode: null, isConnected: true,
      classList: {
        add(c){cls.add(c);}, remove(c){cls.delete(c);}, contains(c){return cls.has(c);},
        toggle(c, f){if (f === undefined) { if (cls.has(c)) cls.delete(c); else cls.add(c); } else if (f) cls.add(c); else cls.delete(c);}
      },
      style: { setProperty(k, v){this[k] = v;} },
      addEventListener(type, fn){this.listeners[type] = fn;},
      showModal(){this.open = true;},
      close(val){this.open = false; if (val !== undefined) this.returnValue = val; if (this.listeners.close) this.listeners.close();},
      appendChild(c){
        if (c && c.tagName === 'FRAGMENT') {
          c.children.forEach((ch) => { ch.parentNode = this; this.children.push(ch); });
          c.children = [];
          return c;
        }
        c.parentNode = this; this.children.push(c); return c;
      },
      replaceChildren(...items){ this.children = []; items.forEach((it) => this.appendChild(it)); },
      querySelectorAll(){return [];}, querySelector(){return node((key || tag) + '/child');},
      setAttribute(k, v){attrs.set(k, String(v));}, getAttribute(k){return attrs.has(k) ? attrs.get(k) : null;},
      hasAttribute(k){return attrs.has(k);}, removeAttribute(k){attrs.delete(k);},
      scrollIntoView(){}, _text: '',
      get textContent(){return this._text;},
      set textContent(v){this._text = String(v); if (v === '') this.children = [];},
      set innerHTML(_v){throw new Error('unsafe innerHTML sink used');}
    };
    return n;
  }
  function node(key) {
    if (nodes.has(key)) return nodes.get(key);
    const n = makeEl('div', key);
    nodes.set(key, n); return n;
  }
  const document = {
    querySelector: node, querySelectorAll(){return [];}, getElementById: node,
    documentElement: node('html'), body: {appendChild(){}},
    createElement(tag){return makeEl(tag);}, createDocumentFragment(){return makeEl('fragment');},
    addEventListener(){}, hidden: false
  };
  const location = { hash, search: '', protocol: 'http:', href: 'http://127.0.0.1:7892/' + hash };
  const context = {
    document, location, URLSearchParams, URL, AbortController, Date, console,
    atob: (s) => Buffer.from(s, 'base64').toString('utf8'),
    history: {state: null, replaceState(state, title, url){location.href=url; location.hash=url.includes('#') ? '#' + url.split('#')[1] : ''; }},
    sessionStorage: {getItem(k){return store.get(k);},setItem(k,v){store.set(k,v);},removeItem(k){store.delete(k);}},
    localStorage: {getItem(k){return ls.get(k) ?? null;},setItem(k,v){ls.set(k,String(v));},removeItem(k){ls.delete(k);}},
    setTimeout(fn){const id=++serial;timers.set(id,fn);return id;},clearTimeout(id){timers.delete(id);},
    setInterval(fn){const id=++serial;timers.set(id,fn);return id;},clearInterval(id){timers.delete(id);},
    fetch: async (url, options)=>{requests.push({url,options});return {ok:true,text:async()=> 'ok=done\n'};},
    messages, window: {}
  };
  vm.createContext(context);
  vm.runInContext(source.slice(0, source.indexOf('let pollTimer = null;')), context);
  vm.runInContext(unlockSource, context);
  vm.runInContext("toast=(message)=>messages.push(message);", context);
  const origRefresh = context.refresh;
  vm.runInContext("refresh=async()=>{};", context);
  return {context, timers, messages, requests, nodes, store, ls, origRefresh, run: code => vm.runInContext(code, context)};
}
(async () => {
  const tok = 'c'.repeat(64);
  const a = make('#token=' + tok);
  assert.equal(a.run('WEB_TOKEN'), tok);
  assert(!a.context.location.href.includes(tok));
  await a.run("httpGetOn('', '/set?k=cvchg_enable&v=1')");
  assert.equal(a.requests[0].options.headers['X-OP15Chg-Token'], tok);
  assert.equal(a.run("httpMap('charge')"), '/charge');
  assert.equal(a.run("httpMap('power')"), '/power');
  assert.equal(a.run("httpMap('chglog list')"), '/chglog');
  assert.equal(a.run("httpMap('chglog read chg_20261228_020000.csv')"), '/chglog/read?f=chg_20261228_020000.csv');
  assert.equal(a.run("httpMap('unlock status')"), '/unlock/status');
  assert.equal(a.run("httpMap('unlock save a1 2750 1 0')"), '/unlock/save?mode=a1&mv=2750&ps=1&rs=0');
  assert.equal(a.run("httpMap('unlock restore force')"), '/unlock/restore?force=1');
  assert.equal(a.run("httpMap('unlock recon')"), '/unlock/recon');
  assert.equal(a.run("httpMap('unlock logs 80')"), '/unlock/logs?n=80');

  // KSU v2 ksu.io() zero-shell token fast path
  const e = make();
  e.context.refresh = e.origRefresh;
  e.context.location.protocol = 'https:';
  let execCalls = 0;
  const stBody = 'profile=active\nrunner=running\nmodel=PLK110\ncells=2\nplugged=1\ncharging=1\nchg_w=736\n';
  e.context.window.ksu = {
    exec(){ execCalls++; },
    io(){ return { FileInputStream(){ return {
      open(p){ return p.endsWith('op15_charge/webui.token') ? 's1' : ''; },
      read(id){ return id === 's1' ? Buffer.from(tok + '\n').toString('base64') : ''; },
      close(){ return true; }
    }; } }; }
  };
  e.context.fetch = async (url, opts) => ({
    ok: !!(opts && opts.headers && opts.headers['X-OP15Chg-Token'] === tok),
    text: async () => (opts && opts.headers && opts.headers['X-OP15Chg-Token'] === tok) ? stBody : 'err=unauthorized\n'
  });
  assert.equal(await e.run('probe()'), 'http');
  assert.equal(execCalls, 0);
  assert.equal(e.run('transportLabel()'), '内核直连');

  // Theme <meta name="color-scheme"> sync
  a.run("applyTheme('dark', true);");
  assert.equal(a.nodes.get('meta[name="color-scheme"]').getAttribute('content'), 'dark');
  assert.equal(a.ls.get('op15c-color-scheme'), 'dark');
  a.run("applyTheme('auto', true);");
  assert.equal(a.nodes.get('meta[name="color-scheme"]').getAttribute('content'), 'light dark');
  assert.equal(a.ls.has('op15c-color-scheme'), false);

  // Native <dialog> safe restore flow (cancel does nothing; confirm calls /restore)
  const g = make('#token=' + tok);
  g.run("TRANSPORT='http'; state={profile:'active',runner:'running',cfg_enable:'1',cvchg_engaged:'1',cvchg_phase:'failsafe',cvchg_proto:'UFCS',chg_w:'0'};");
  g.nodes.get('#btnRestore').listeners.click();
  assert.equal(g.nodes.get('#restoreDialog').open, true);
  assert(g.nodes.get('#restoreDialogMsg').textContent.includes('CHG_DISABLE=1'));
  assert.equal(g.requests.length, 0);
  g.nodes.get('#restoreDialog').close('cancel');
  assert.equal(g.requests.length, 0);
  g.nodes.get('#btnRestore').listeners.click();
  g.nodes.get('#restoreDialog').close('confirm');
  await new Promise(r => setImmediate(r));
  assert(g.requests.some(r => r.url.endsWith('/restore')));
  assert.equal(g.nodes.get('#restoreDialog').returnValue, '');

  // Demo curve + CSV parser + USB slow net-discharge + 120W peak boost rendering (zero innerHTML)
  g.run("TRANSPORT='demo'; loadDemoChargeCurve();");
  assert.equal(g.run('chgDetail.points.length'), 60);
  assert.equal(g.nodes.get('#csvDetailGrid').children.length, 6);
  const parsed = g.run("parseChgCsvPayload('RESULT=ok\\nCELL_SERIES=2\\nPROTO=15\\n---BEGIN---\\n1767268800.100,50,4200,5000,360,9200,15,5000,PEAK_HOLD\\n')");
  assert.equal(parsed.points.length, 1);
  assert.equal(parsed.points[0].power, 42);

  g.run("state={profile:'active',runner:'running',cfg_enable:'1',plugged:'1',charging:'1',chg_net_dischg:'1',chg_proto:'USB',chg_w:'0',chg_dischg_w:'14',chg_status:'Charging',chg_mv:'4120',battery:'80'}; render();");
  assert.equal(g.nodes.get('#chgProtoPill').textContent, 'USB 慢充');
  assert.equal(g.nodes.get('#chgHero').dataset.mode, 'slow');
  assert(g.nodes.get('#chgModeHint').textContent.includes('净耗 1.4W'));

  g.run("state={profile:'active',runner:'running',cfg_enable:'1',soc_src:'chip_soc',plugged:'1',charging:'1',chg_net_dischg:'0',chg_proto:'UFCS',chg_w:'934',chg_in_w:'1046',chg_mv:'4285',chg_ma:'10900',battery:'32',cfg_cvchg_enable:'1',cfg_cvchg_timer_reset:'1',cfg_cvchg_peak_boost:'1',cvchg_phase:'engaged',cvchg_engaged:'1',cvchg_proto:'UFCS',cvchg_target_ma:'10900',cvchg_ceiling_ma:'10900',cvchg_setpoint_mv:'4530',cvchg_peak_boost_cnt:'1',cvchg_peak_active:'1',cvchg_vbat_diff_mv:'22'}; render();");
  assert(g.nodes.get('#chgSocLabel').textContent.includes('真实 chip_soc'));
  assert(g.nodes.get('#chgModeHint').textContent.includes('120W 满载冲刺'));
  assert(g.nodes.get('#chgModeHint').textContent.includes('端口输入 104.6W'));
  assert(g.nodes.get('#chgCellsMeta').textContent.includes('芯差 22mV'));

  // Dedicated Unlock tab rendering, Mode A1 apply & restore in demo mode (zero innerHTML)
  g.run("showTab('unlock');");
  assert.equal(g.nodes.get('#ulVbatUvBig').textContent, '2900');
  assert(g.nodes.get('#ulHeroSub').textContent.includes('SUPER_ENDURANCE_MODE_VOTER'));
  assert.equal(g.nodes.get('#ulVotList').children.length, 4);
  g.nodes.get('#btnUlApply').listeners.click();
  await new Promise(r => setImmediate(r));
  assert.equal(g.nodes.get('#ulVbatUvBig').textContent, '2750');
  assert.equal(g.nodes.get('#ulHero').dataset.mode, 'a1');
  g.nodes.get('#btnUlRestore').listeners.click();
  assert.equal(g.nodes.get('#ulRestoreDialog').open, true);
  g.nodes.get('#ulRestoreDialog').close('confirm');
  await new Promise(r => setImmediate(r));
  assert.equal(g.nodes.get('#ulVbatUvBig').textContent, '2900');
  assert.equal(g.nodes.get('#ulHero').dataset.mode, 'factory');
  assert.equal(g.context.window.OP15Unlock.deriveTerm(2750, 2900), 2600);
  assert.equal(g.context.window.OP15Unlock.deriveTerm(2500, 2900), 2400);

  console.log('PASS OP15Charge WebUI token, KSU io fast-path, native <dialog>, color-scheme, 120Hz curve, Unlock Mode A1/A2/B & DOM XSS safety');
})().catch(e => { console.error(e); process.exitCode = 1; });
'''


class WebUiBridgeTests(unittest.TestCase):
    def test_webui_js_invariants(self):
        node = os.environ.get('OP15CHG_TEST_NODE') or shutil.which('node') or shutil.which('node.exe')
        if not node:
            self.skipTest('Node.js not found')
        script = (
            JS_TEST
            .replace('__APP_SRC__', json.dumps((ROOT / 'module/webroot/app.js').read_text(encoding='utf-8')))
            .replace('__UNLOCK_SRC__', json.dumps((ROOT / 'module/webroot/unlock.js').read_text(encoding='utf-8')))
        )
        result = subprocess.run([node, '-'], input=script, capture_output=True, text=True, timeout=20)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        print(result.stdout.strip())


if __name__ == '__main__':
    unittest.main(verbosity=2)
