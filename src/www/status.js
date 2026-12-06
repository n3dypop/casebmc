'use strict';
// casebmc status page. Plain DOM, no external resources. Every value from the
// device is inserted as text, never as HTML.
const $ = (id) => document.getElementById(id);
const el = (tag, props, ...kids) => { const e = document.createElement(tag); Object.assign(e, props || {}); for (const k of kids) e.append(k); return e; };
const fmtBytes = (b) => { const u = ['B', 'K', 'M', 'G', 'T']; let i = 0; while (b >= 1024 && i < u.length - 1) { b /= 1024; i++; } return b.toFixed(i ? 1 : 0) + u[i]; };
let unit = 'C';
let status = null;
const toUnit = (c) => (unit === 'F' ? c * 9 / 5 + 32 : c);
const tText = (c) => (c == null ? '--' : toUnit(c).toFixed(unit === 'F' ? 0 : 1) + '°' + unit);

function card(title, value, sub, warn) {
  return el('section', {}, el('h2', { textContent: title }), el('div', { className: 'v' + (warn ? ' warn' : ''), textContent: value }), sub ? el('div', { className: 's', textContent: sub }) : '');
}

async function tick() {
  try {
    const r = await fetch('/api/v1/status', { cache: 'no-store' });
    const j = await r.json();
    if (!j.ok) throw new Error(j.error);
    const d = (status = j.data), s = d.system, f = d.fan;
    unit = d.temperature_unit;
    $('host').textContent = d.hostname;
    $('model').textContent = d.model.name + ' · casebmc ' + d.version;
    const cores = s.cpu_per_core.map((x) => x.toFixed(0) + '%').join(' ');
    const freq = s.cpu_freq_mhz != null ? (s.cpu_freq_mhz / 1000).toFixed(2) + ' GHz · ' : '';
    const fanSub = [f.rpm != null ? f.rpm + ' RPM' : '', f.gpio_fan_on != null ? 'case fans ' + (f.gpio_fan_on ? 'on' : 'off') : '', f.controller].filter(Boolean).join(' · ');
    const cards = [
      card('CPU', s.cpu_percent.toFixed(0) + '%', freq + s.cpu_count + ' cores: ' + cores + '\nload ' + s.load.map((x) => x.toFixed(2)).join(' ')),
      card('Temperature', tText(s.cpu_temperature), s.nvme_temperature != null ? 'NVMe ' + tText(s.nvme_temperature) : '', f.failsafe || (s.cpu_temperature || 0) >= 80),
      card('Memory', s.memory_percent.toFixed(0) + '%', fmtBytes(s.memory_used) + ' / ' + fmtBytes(s.memory_total) + (s.swap_total ? '\nswap ' + fmtBytes(s.swap_used) + ' / ' + fmtBytes(s.swap_total) : '')),
      card('Fan', f.level_name, fanSub, f.stalled || f.failsafe),
    ];
    for (const k of s.disks) {
      if (k.mounted) cards.push(card('Disk ' + k.name, k.percent.toFixed(0) + '%', fmtBytes(k.fs_used) + ' / ' + fmtBytes(k.fs_total) + (k.temperature != null ? ' · ' + tText(k.temperature) : ''), k.percent >= 90));
    }
    for (const n of s.net.filter((x) => x.up)) {
      const addr = n.ipv4.concat(n.ipv6).join('\n') || 'no address';
      cards.push(card(n.name, n.ipv4[0] || n.ipv6[0] || 'no address', '↓ ' + fmtBytes(n.rx_bps) + '/s  ↑ ' + fmtBytes(n.tx_bps) + '/s' + (n.mac ? '\nMAC ' + n.mac : '') + (addr.includes('\n') ? '\n' + addr : '')));
    }
    if (d.ups) {
      const u = d.ups;
      const v = (mv) => (mv / 1000).toFixed(2) + ' V';
      cards.push(card('Battery', u.percent + '%', v(u.battery_mv) + ' · ' + (u.battery_ma / 1000).toFixed(2) + ' A · ' + (u.charging ? 'charging' : u.on_battery ? 'on battery' : 'idle') + (u.runtime_secs ? '\n' + Math.round(u.runtime_secs / 60) + ' min left' : ''), u.on_battery));
      cards.push(card('Input', u.input_present ? v(u.input_mv) : 'unplugged', u.input_present ? (u.input_ma / 1000).toFixed(2) + ' A · ' + ((u.input_mv * u.input_ma) / 1e6).toFixed(1) + ' W' : '', !u.input_present));
      cards.push(card('Pi power', v(u.output_mv), (u.output_ma / 1000).toFixed(2) + ' A · ' + ((u.output_mv * u.output_ma) / 1e6).toFixed(1) + ' W'));
    }
    const sv = d.services;
    if (sv && sv.total) {
      const lines = sv.list.map((x) => x.name + '  ' + x.state + (x.error || x.detail ? '  ' + (x.error || x.detail) : ''));
      cards.push(card('Services', sv.up + ' / ' + (sv.total - sv.stopped) + ' up', lines.join('\n'), sv.problems > 0));
    }
    if (s.throttle && (s.throttle.undervoltage || s.throttle.throttled)) cards.push(card('Power', 'throttled', s.throttle.undervoltage ? 'undervoltage' : '', true));
    $('cards').replaceChildren(...cards);
  } catch (e) {
    $('cards').replaceChildren(card('casebmc', 'unavailable', String(e), true));
  }
}

// --- History -----------------------------------------------------------------
const RANGES = [['5 min', 300], ['30 min', 1800], ['1 h', 3600], ['6 h', 21600], ['24 h', 86400]];
const SERIES = [
  { k: 'cpu_temperature', name: 'Temperature', fmt: (x) => toUnit(x).toFixed(1) + '°' + unit, map: (x) => toUnit(x), on: true },
  { k: 'cpu_percent', name: 'CPU', fmt: (x) => x.toFixed(0) + '%', on: true },
  { k: 'memory_percent', name: 'Memory', fmt: (x) => x.toFixed(0) + '%', on: true },
  { k: 'fan_rpm', name: 'Fan', fmt: (x) => x.toFixed(0) + ' RPM', on: true },
  { k: 'fan_level', name: 'Fan level', fmt: (x) => x.toFixed(0) },
  { k: 'net_rx_bps', name: 'Download', fmt: (x) => fmtBytes(x) + '/s' },
  { k: 'net_tx_bps', name: 'Upload', fmt: (x) => fmtBytes(x) + '/s' },
  { k: 'battery_percent', name: 'Battery', fmt: (x) => x.toFixed(0) + '%', on: true },
];
let range = 3600;
let samples = [];

function chart(s) {
  const pts = samples.filter((p) => p[s.k] != null).map((p) => [p.t, s.map ? s.map(p[s.k]) : p[s.k]]);
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 300 100');
  svg.setAttribute('preserveAspectRatio', 'none');
  const latest = samples.filter((p) => p[s.k] != null).pop();
  const head = el('h3', {}, el('span', { textContent: s.name }), el('span', { textContent: latest ? s.fmt(latest[s.k]) : 'no data' }));
  if (pts.length > 1) {
    const now = Date.now() / 1000, t0 = now - range;
    let lo = Math.min(...pts.map((p) => p[1])), hi = Math.max(...pts.map((p) => p[1]));
    if (hi - lo < 1e-9) { lo -= 1; hi += 1; }
    const pad = (hi - lo) * 0.08; lo -= pad; hi += pad;
    const line = document.createElementNS('http://www.w3.org/2000/svg', 'polyline');
    line.setAttribute('points', pts.map(([t, v]) => (((t - t0) / range) * 300).toFixed(1) + ',' + (100 - ((v - lo) / (hi - lo)) * 100).toFixed(1)).join(' '));
    line.setAttribute('fill', 'none');
    line.setAttribute('stroke', '#6af');
    line.setAttribute('stroke-width', '1.5');
    line.setAttribute('vector-effect', 'non-scaling-stroke');
    svg.append(line);
    svg.setAttribute('aria-label', s.name + ' from ' + lo.toFixed(1) + ' to ' + hi.toFixed(1));
  }
  return el('div', { className: 'chart' }, head, svg);
}

function drawCharts() {
  $('charts').replaceChildren(...SERIES.filter((s) => s.on && samples.some((p) => p[s.k] != null)).map(chart));
  $('hinfo').textContent = samples.length ? samples.length + ' points, kept in memory by casebmcd' : 'no history yet';
}

async function loadHistory() {
  try {
    const r = await fetch('/api/v1/history?seconds=' + range + '&points=300', { cache: 'no-store' });
    const j = await r.json();
    if (!j.ok) throw new Error(j.error);
    samples = j.data;
  } catch (e) {
    samples = [];
    $('hinfo').textContent = 'history unavailable: ' + e;
  }
  drawCharts();
}

function buildHistoryBar() {
  $('ranges').replaceChildren(...RANGES.map(([name, secs]) => {
    const b = el('button', { textContent: name, className: secs === range ? 'on' : '' });
    b.onclick = () => { range = secs; buildHistoryBar(); loadHistory(); };
    return b;
  }));
  $('series').replaceChildren(...SERIES.map((s) => {
    const c = el('input', { type: 'checkbox', checked: !!s.on });
    c.onchange = () => { s.on = c.checked; drawCharts(); };
    return el('label', {}, c, ' ' + s.name);
  }));
}

$('csv').onclick = async () => {
  const r = await fetch('/api/v1/history?seconds=' + range, { cache: 'no-store' });
  const j = await r.json();
  if (!j.ok) return;
  const keys = ['t'].concat(SERIES.map((s) => s.k));
  const rows = [['time'].concat(SERIES.map((s) => s.k)).join(',')];
  for (const p of j.data) rows.push([new Date(p.t * 1000).toISOString()].concat(keys.slice(1).map((k) => (p[k] == null ? '' : p[k]))).join(','));
  const a = el('a', { href: URL.createObjectURL(new Blob([rows.join('\n') + '\n'], { type: 'text/csv' })), download: 'casebmc-history.csv' });
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 1000);
};

// --- Control (token) ---------------------------------------------------------
const STYLES = ['solid', 'breathing', 'flow', 'flow_reverse', 'rainbow', 'rainbow_reverse', 'hue_cycle'];
const SETTINGS = [
  ['temperature_unit', 'Temperature unit', ['C', 'F']],
  ['fan.gpio_mode', 'Case fans', ['always_on', 'performance', 'cool', 'balanced', 'quiet'], (d) => d.model.features.gpio_fan],
  ['fan.pwm_min_level', 'Pi 5 fan minimum level', ['0', '1', '2', '3', '4'], (d) => d.model.features.pwm_fan],
  ['fan.led', 'Fan LED', ['follow', 'on', 'off'], (d) => d.model.features.fan_led],
  ['rgb.enable', 'LEDs on', 'bool', (d) => d.model.features.ws2812 || d.model.features.i2c_rgb],
  ['rgb.style', 'LED style', STYLES, (d) => d.model.features.ws2812 || d.model.features.i2c_rgb],
  ['rgb.color', 'LED color', 'color', (d) => d.model.features.ws2812 || d.model.features.i2c_rgb],
  ['rgb.brightness', 'LED brightness (0-100)', 'number', (d) => d.model.features.ws2812 || d.model.features.i2c_rgb],
  ['rgb.speed', 'LED speed (0-100)', 'number', (d) => d.model.features.ws2812 || d.model.features.i2c_rgb],
  ['rgb.quality', 'LED animation', ['eco', 'high'], (d) => d.model.features.ws2812],
  ['oled.enable', 'Display on', 'bool', (d) => d.model.features.oled],
  ['oled.rotation', 'Display rotation', ['0', '180'], (d) => d.model.features.oled],
  ['oled.sleep_timeout', 'Display sleep after (s, 0 = never)', 'number', (d) => d.model.features.oled],
  ['oled.pages', 'Display pages (JSON list)', 'text', (d) => d.model.features.oled],
  ['ups.shutdown_percentage', 'Shut down at battery %', 'number', (d) => d.model.features.ups],
  ['ups.buzzer_volume', 'Buzzer volume (0-10)', 'number', (d) => d.model.features.ups],
  ['log_level', 'Log level', ['error', 'warn', 'info', 'debug']],
];
const ACTIONS = [
  ['OLED next page', { cmd: 'action', action: 'oled_next' }],
  ['LEDs on/off', { cmd: 'action', action: 'rgb_toggle' }],
  ['Test notification', { cmd: 'notify_test' }],
  ['Clear history', { cmd: 'history_clear' }, 'Forget the history kept in memory?'],
  ['Reboot', { cmd: 'action', action: 'reboot' }, 'Reboot the Raspberry Pi now?', true],
  ['Shut down', { cmd: 'action', action: 'shutdown' }, 'Shut down the Raspberry Pi now?', true],
];
let token = sessionStorage.getItem('casebmc-token') || '';

function say(text, bad) { $('msg').textContent = text; $('msg').className = bad ? 'warn' : 's'; }

async function api(path, body) {
  const opt = { headers: { Authorization: 'Bearer ' + token }, cache: 'no-store' };
  if (body) { opt.method = 'POST'; opt.headers['Content-Type'] = 'application/json'; opt.body = JSON.stringify(body); }
  const r = await fetch(path, opt);
  const j = await r.json().catch(() => ({ ok: false, error: 'HTTP ' + r.status }));
  if (!j.ok) throw new Error(j.error || 'HTTP ' + r.status);
  return j.data;
}

const getKey = (obj, key) => key.split('.').reduce((o, k) => (o == null ? undefined : o[k]), obj);

async function loadPanel() {
  if (!token) { $('panel').hidden = true; return; }
  try {
    const cfg = await api('/api/v1/config');
    const rows = [];
    for (const [key, label, kind, show] of SETTINGS) {
      if (show && status && !show(status)) continue;
      const cur = getKey(cfg, key);
      let input;
      if (Array.isArray(kind)) {
        input = el('select', {}, ...kind.map((o) => el('option', { value: o, textContent: o, selected: String(cur) === o })));
      } else if (kind === 'bool') {
        input = el('input', { type: 'checkbox', checked: !!cur });
      } else if (kind === 'color') {
        input = el('input', { type: 'color', value: /^#[0-9a-fA-F]{6}$/.test(cur) ? cur : '#000000' });
      } else {
        input = el('input', { type: kind === 'number' ? 'number' : 'text', value: kind === 'text' ? JSON.stringify(cur) : String(cur), size: 24 });
      }
      input.onchange = async () => {
        const value = kind === 'bool' ? String(input.checked) : input.value;
        try { await api('/api/v1/request', { cmd: 'config_set', key, value }); say(key + ' = ' + value); tick(); } catch (e) { say(key + ': ' + e.message, true); }
      };
      const reset = el('button', { textContent: 'default', title: 'Back to the file or model default' });
      reset.onclick = async () => {
        try { await api('/api/v1/request', { cmd: 'config_unset', key }); say(key + ' reset'); loadPanel(); tick(); } catch (e) { say(key + ': ' + e.message, true); }
      };
      rows.push(el('tr', {}, el('td', { textContent: label }), el('td', {}, input), el('td', {}, reset)));
    }
    $('settings').replaceChildren(...rows);
    $('actions').replaceChildren(...ACTIONS.map(([name, body, ask, danger]) => {
      const b = el('button', { textContent: name, className: danger ? 'danger' : '' });
      b.onclick = async () => {
        if (ask && !confirm(ask)) return;
        try { await api('/api/v1/request', body); say(name + ': done'); if (body.cmd === 'history_clear') loadHistory(); } catch (e) { say(name + ': ' + e.message, true); }
      };
      return b;
    }));
    const ev = await api('/api/v1/events?n=50');
    $('events').textContent = ev.map((e) => new Date(e.time * 1000).toLocaleString() + '  ' + e.name + (e.detail ? '  ' + e.detail : '')).join('\n') || 'no events';
    $('panel').hidden = false;
    say('');
  } catch (e) {
    $('panel').hidden = true;
    say(String(e.message || e), true);
  }
}

$('login').onclick = () => { token = $('token').value.trim(); $('token').value = ''; sessionStorage.setItem('casebmc-token', token); loadPanel(); };
$('logout').onclick = () => { token = ''; sessionStorage.removeItem('casebmc-token'); $('panel').hidden = true; say('token forgotten'); };
$('control').addEventListener('toggle', () => { if ($('control').open) loadPanel(); });

buildHistoryBar();
tick().then(loadHistory);
setInterval(tick, 2000);
setInterval(loadHistory, 30000);
