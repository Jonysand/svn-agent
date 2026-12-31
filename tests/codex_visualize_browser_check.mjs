import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn, execFileSync } from 'node:child_process';
import net from 'node:net';
import http from 'node:http';
import { fileURLToPath, pathToFileURL } from 'node:url';

const PROJ = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const EXE = path.join(PROJ, 'target', 'release', process.platform === 'win32' ? 'svn-agent.exe' : 'svn-agent');
const BROWSER_CANDIDATES = process.platform === 'darwin' ? [
  process.env.CHROME_BIN || '',
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/Applications/Chromium.app/Contents/MacOS/Chromium',
  '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
] : [
  process.env.CHROME_BIN || '',
  'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
  'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
  'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
];
const BROWSER = BROWSER_CANDIDATES.find(p => p && fs.existsSync(p)) || BROWSER_CANDIDATES.find(Boolean) || '';

const sleep = ms => new Promise(r => setTimeout(r, ms));

function runCli(dataDir, args, envExtra = {}) {
  const env = { ...process.env, SVNAGENT_NO_OPEN: '1', ...envExtra };
  const out = execFileSync(EXE, ['--compact', '--data-dir', dataDir, ...args], { encoding: 'utf8', timeout: 60000, env });
  return JSON.parse(out);
}

async function waitPort(getPort, timeout = 15000) {
  const t0 = Date.now();
  while (Date.now() - t0 < timeout) {
    try {
      const p = typeof getPort === 'function' ? getPort() : getPort;
      const ok = await new Promise(resolve => {
        const req = http.get({ host: '127.0.0.1', port: p, path: '/json/version', timeout: 800 }, res => {
          res.resume();
          resolve(res.statusCode === 200);
        });
        req.on('error', () => resolve(false));
        req.on('timeout', () => { req.destroy(); resolve(false); });
      });
      if (ok) return true;
    } catch {}
    await sleep(150);
  }
  throw new Error('browser debug port not ready');
}

function httpGetJson(port, urlPath) {
  return new Promise((resolve, reject) => {
    const req = http.get({ host: '127.0.0.1', port, path: urlPath, timeout: 3000 }, res => {
      let body = '';
      res.setEncoding('utf8');
      res.on('data', c => { body += c; });
      res.on('end', () => {
        try { resolve(JSON.parse(body)); } catch (e) { reject(e); }
      });
    });
    req.on('error', reject);
    req.on('timeout', () => req.destroy(new Error('timeout')));
  });
}

class CDP {
  constructor(ws) {
    this.ws = ws;
    this.id = 0;
    this.pending = new Map();
    this.exceptions = [];
    ws.addEventListener('message', ev => {
      const msg = JSON.parse(ev.data);
      if (msg.method === 'Runtime.exceptionThrown') {
        this.exceptions.push(JSON.stringify(msg.params.exceptionDetails));
      }
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(JSON.stringify(msg.error)));
        else resolve(msg.result);
      }
    });
  }
  send(method, params = {}) {
    const id = ++this.id;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }
  async eval(expr) {
    const r = await this.send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error('JS exception: ' + JSON.stringify(r.exceptionDetails));
    return r.result.value;
  }
  async screenshot(file) {
    const r = await this.send('Page.captureScreenshot', { format: 'png' });
    fs.writeFileSync(file, Buffer.from(r.data, 'base64'));
  }
}

async function main() {
  if (!BROWSER) {
    console.log('No Chrome/Edge found; skipping visualize browser test');
    return;
  }
  const work = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'svn-viz-ui-')));
  const dataDir = path.join(work, 'data');
  const repoDir = path.join(work, 'repo');
  const codexHome = path.join(work, 'codex_home');
  const svnCfg = path.join(work, 'svn_cfg');
  fs.mkdirSync(dataDir, { recursive: true });
  fs.mkdirSync(codexHome, { recursive: true });
  fs.mkdirSync(svnCfg, { recursive: true });
  execFileSync('svnadmin', ['create', repoDir]);
  const rootUrl = pathToFileURL(repoDir).href;
  const scfg = ['--config-dir', svnCfg, '--non-interactive', '--no-auth-cache'];

  const oldLines = [];
  const newLines = [];
  for (let i = 1; i <= 80; i++) {
    oldLines.push(`def block_${i}():`);
    newLines.push(`def block_${i}():`);
    oldLines.push(`    return compute_value_${i}(alpha=${i}, beta=0, legacy_left_segment_for_horizontal_scroll_testing_${'q'.repeat(85)})`);
    newLines.push(`    return compute_value_${i}(alpha=${i}, beta=99, gamma="extended_string_segment_for_horizontal_scroll_testing_${'z'.repeat(90)}")`);
    oldLines.push('');
    newLines.push('');
  }
  execFileSync('svn', ['mkdir', rootUrl + '/trunk', '-m', 'init trunk', ...scfg]);
  fs.writeFileSync(path.join(work, 'core.py'), oldLines.join('\n') + '\n');
  fs.writeFileSync(path.join(work, 'second.py'), 'x = 1\ny = 2\n');
  execFileSync('svn', ['import', path.join(work, 'core.py'), rootUrl + '/trunk/core.py', '-m', 'add core', ...scfg]);
  execFileSync('svn', ['import', path.join(work, 'second.py'), rootUrl + '/trunk/second.py', '-m', 'add second', ...scfg]);

  const tid = '01a2b234-51d1-73f0-a74b-8944644ac8f9';
  const created = runCli(dataDir, ['call', 'review_create', JSON.stringify({
    kind: 'ops', base_url: rootUrl, message: 'ticket #1234 codex visualize ui check',
    codex_thread_id: tid,
    ops: [
      { action: 'put', path: rootUrl + '/trunk/core.py', content: newLines.join('\n') + '\n' },
      { action: 'put', path: rootUrl + '/trunk/second.py', content: 'x = 42\ny = 2\nz = 99\n' },
    ],
  })], { CODEX_HOME: codexHome, CODEX_THREAD_ID: tid });

  if (!created.codex_visualize_ref) throw new Error('expected codex_visualize_ref in Codex env');
  const fragPath = path.join(codexHome, 'visualizations', '2026', '12', '26', tid, path.basename(created.codex_visualize_path));
  if (!fs.existsSync(fragPath)) throw new Error('visualize fragment missing at canonical path: ' + fragPath);

  // Wrap fragment into a standalone HTML page using the official visualize skill's render.py when present,
  // otherwise build a minimal faithful sandbox page exposing window.openai APIs.
  const wrapperPath = path.join(work, 'preview.html');
  let renderPy = null;
  const vizRootCache = path.join(os.homedir(), '.codex', 'plugins', 'cache', 'openai-bundled', 'visualize');
  if (fs.existsSync(vizRootCache)) {
    for (const ver of fs.readdirSync(vizRootCache)) {
      const cand = path.join(vizRootCache, ver, 'skills', 'visualize', 'scripts', 'render.py');
      if (fs.existsSync(cand)) { renderPy = cand; break; }
    }
  }
  // Build a faithful host page for the inline visualize fragment: includes visualize.css tokens, host
  // theme variables, and window.openai bridge APIs (sendFollowUpMessage, setWidgetState, widgetState).
  const fragHtml = fs.readFileSync(fragPath, 'utf8');
  fs.writeFileSync(wrapperPath, `<!doctype html>
<html lang="zh-CN" data-theme="dark">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>
:root {
  color-scheme: dark;
  --font-size-base: 14px;
  --font-mono: ui-monospace, "SF Mono", Consolas, monospace;
  --background: #181818; --foreground: #f0f0f0;
  --card: #232323; --card-foreground: #f0f0f0;
  --popover: #2d2d2d; --popover-foreground: #f0f0f0;
  --primary: #339cff; --primary-foreground: #0d0d0d;
  --secondary: #363636; --secondary-foreground: #f0f0f0;
  --muted-foreground: #a0a0a0; --border: #3a3a3a;
  --green: #40c977; --red: #fa423e;
}
body { margin: 0; padding: 16px; background: var(--background); color: var(--foreground); font-family: system-ui, "Microsoft YaHei", sans-serif; }
.btn { display:inline-flex; align-items:center; justify-content:center; min-height:30px; padding:4px 12px; border:1px solid var(--border); border-radius:8px; background:var(--secondary); color:var(--secondary-foreground); font:inherit; font-size:13px; cursor:pointer; }
.btn-primary { background: var(--primary); color: #fff; border-color: transparent; }
.btn-ghost { background: transparent; color: var(--muted-foreground); border-color: transparent; }
.btn-sm { min-height: 26px; padding: 2px 8px; font-size: 12px; }
.card { background: var(--card); color: var(--card-foreground); border-radius: 12px; padding: 14px; }
.form-control, .form-select { background: var(--background); color: var(--foreground); border: 1px solid var(--border); border-radius: 8px; padding: 5px 8px; font: inherit; }
.text-small { font-size: 12px; } .text-muted { color: var(--muted-foreground); } .tabular-nums { font-variant-numeric: tabular-nums; }
.viz-row { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; }
</style>
</head>
<body>
${fragHtml}
<script>
window.__followUpCalls = [];
window.__widgetStateWrites = [];
window.openai = {
  widgetState: null,
  sendFollowUpMessage: function(args) { window.__followUpCalls.push(args); return Promise.resolve(); },
  setWidgetState: function(s) { window.__widgetStateWrites.push(s); window.openai.widgetState = s; return Promise.resolve(); },
  requestDisplayMode: function() { return Promise.resolve(); }
};
</script>
</body></html>`);

  const freePort = await new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.listen(0, '127.0.0.1', () => { const p = srv.address().port; srv.close(() => resolve(p)); });
    srv.on('error', reject);
  });
  const userDataDir = path.join(work, 'chrome-profile');
  const proc = spawn(BROWSER, [
    '--headless=new', '--disable-gpu', '--no-sandbox', `--remote-debugging-port=${freePort}`,
    `--user-data-dir=${userDataDir}`, '--window-size=1280,900', 'about:blank',
  ], { stdio: 'ignore' });
  const getPort = () => freePort;

  let cdp;
  try {
    await waitPort(getPort);
    const targets = await httpGetJson(getPort(), '/json');
    const page = targets.find(t => t.type === 'page');
    const ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise(r => ws.addEventListener('open', r, { once: true }));
    cdp = new CDP(ws);
    await cdp.send('Runtime.enable');
    await cdp.send('Page.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.navigate', { url: pathToFileURL(wrapperPath).href });
    await sleep(900);

    const evalInViz = async expr => {
      const r = await cdp.send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
      if (r.exceptionDetails) throw new Error('Viz eval exception: ' + JSON.stringify(r.exceptionDetails));
      return r.result.value;
    };

    console.log('[1] Default split render + intraline highlights');
    const initState = await evalInViz(`(function(){
      const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])');
      return {
        init: root.getAttribute('data-init'),
        modeText: root.querySelector('[data-role="btn-mode"]').textContent,
        rows: root.querySelectorAll('[data-pane="l"] .sv-code-line').length,
        hunkRows: root.querySelectorAll('[data-chg="1"]').length,
        highlights: root.querySelectorAll('.sv-hl').length,
        addBgCells: root.querySelectorAll('.sv-code-line.sv-add-line').length,
        fontLabel: root.querySelector('[data-role="font-label"]').textContent,
        hasCommitBtn: !!root.querySelector('[data-role="btn-commit"]') && root.querySelector('[data-role="btn-commit"]').style.display !== 'none'
      };
    })()`);
    if (initState.init !== '1' || initState.modeText !== '并排视图' || initState.rows < 50 || initState.hunkRows < 10 || initState.highlights === 0) {
      throw new Error('Initial render state unexpected: ' + JSON.stringify(initState));
    }
    if (initState.fontLabel !== '14px' || !initState.hasCommitBtn) {
      throw new Error('Default font size or commit button wrong: ' + JSON.stringify(initState));
    }

    const shotsDir = path.join(PROJ, 'target', 'ui_screenshots');
    fs.mkdirSync(shotsDir, { recursive: true });
    // Capture screenshot of the iframe by resizing viewport or taking outer page screenshot
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.screenshot(path.join(shotsDir, 'viz_codex_split.png'));

    console.log('[2] Toggle inline mode + font size adjust');
    const modeAfterToggle = await evalInViz(`(function(){
      const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])');
      root.querySelector('[data-role="btn-mode"]').click();
      const m = root.querySelector('[data-role="btn-mode"]').textContent;
      root.querySelector('[data-role="btn-font-inc"]').click();
      const fs1 = root.querySelector('[data-role="font-label"]').textContent;
      root.querySelector('[data-role="btn-font-dec"]').click();
      root.querySelector('[data-role="btn-font-dec"]').click();
      const fs2 = root.querySelector('[data-role="font-label"]').textContent;
      return { m, fs1, fs2 };
    })()`);
    if (modeAfterToggle.m !== '行内视图' || modeAfterToggle.fs1 !== '15px' || modeAfterToggle.fs2 !== '13px') {
      throw new Error('Mode/font toggle failed: ' + JSON.stringify(modeAfterToggle));
    }

    console.log('[3] Horizontal scrolling of long lines');
    await evalInViz(`(function(){
      const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])');
      if (root.querySelector('[data-role="btn-mode"]').textContent !== '并排视图') root.querySelector('[data-role="btn-mode"]').click();
      root.querySelector('[data-role="file-select"]').value = '0';
      root.querySelector('[data-role="file-select"]').dispatchEvent(new Event('change'));
      return true;
    })()`);
    await sleep(60);
    await evalInViz(`(function(){
      const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])');
      const lCode = root.querySelector('[data-code-scroll="l"]');
      const rCode = root.querySelector('[data-code-scroll="r"]');
      lCode.scrollLeft = 220;
      return true;
    })()`);
    await sleep(80);
    const scrollState = await evalInViz(`(function(){
      const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])');
      const lCode = root.querySelector('[data-code-scroll="l"]');
      const rCode = root.querySelector('[data-code-scroll="r"]');
      const lPane = root.querySelector('[data-pane="l"]');
      const rPane = root.querySelector('[data-pane="r"]');
      const lGut = lPane.querySelector('.sv-gut-col');
      const rGut = rPane.querySelector('.sv-gut-col');
      const lGutRect = lGut.getBoundingClientRect();
      const rGutRect = rGut.getBoundingClientRect();
      const lPaneRect = lPane.getBoundingClientRect();
      const rPaneRect = rPane.getBoundingClientRect();

      // At gutter positions, elementsFromPoint must NEVER include code lines (gutter is opaque & covers scrolled text)
      const midY = (lGutRect.top + Math.min(lGutRect.bottom, window.innerHeight) ) / 2 - 40;
      const sampleY = Math.max(lGutRect.top + 30, Math.min(lGutRect.bottom - 10, lGutRect.top + 150));
      function stackHasCode(x, y) {
        return document.elementsFromPoint(x, y).some(el => el.classList && el.classList.contains('sv-code-line') && !el.classList.contains('sv-code-empty'));
      }
      const gutCleanL = !stackHasCode(lGutRect.left + lGutRect.width / 2, sampleY);
      const gutCleanR = !stackHasCode(rGutRect.left + rGutRect.width / 2, sampleY);
      // Right gutter area must never contain left-pane code lines
      const rGutNoLeftCode = !document.elementsFromPoint(rGutRect.left + 10, sampleY).some(el => el.classList && el.classList.contains('sv-code-line') && el.getAttribute('data-side') === 'l');
      // Gutter backgrounds must be opaque (not transparent)
      const lBgOpaque = getComputedStyle(lGut).backgroundColor !== 'rgba(0, 0, 0, 0)' && getComputedStyle(lGut).backgroundColor !== 'transparent';
      const rBgOpaque = getComputedStyle(rGut).backgroundColor !== 'rgba(0, 0, 0, 0)' && getComputedStyle(rGut).backgroundColor !== 'transparent';

      // Compare corresponding rows y/height across entire file
      const lRows = Array.from(lCode.querySelectorAll('.sv-code-line')).map(x => x.getBoundingClientRect());
      const rRows = Array.from(rCode.querySelectorAll('.sv-code-line')).map(x => x.getBoundingClientRect());
      let maxYDiff = 0, maxHDiff = 0;
      for (let i = 0; i < Math.min(lRows.length, rRows.length); i++) {
        maxYDiff = Math.max(maxYDiff, Math.abs(lRows[i].top - rRows[i].top));
        maxHDiff = Math.max(maxHDiff, Math.abs(lRows[i].height - rRows[i].height));
      }
      return {
        lAfter: lCode.scrollLeft, rAfter: rCode.scrollLeft,
        lGutOff: Math.round(lGutRect.left - lPaneRect.left),
        rGutOff: Math.round(rGutRect.left - rPaneRect.left),
        gutCleanL, gutCleanR, rGutNoLeftCode, lBgOpaque, rBgOpaque,
        countEq: lRows.length === rRows.length,
        maxYDiff, maxHDiff,
        lGutW: Math.round(lGutRect.width), rGutW: Math.round(rGutRect.width),
        widthEqual: lCode.scrollWidth === rCode.scrollWidth && lCode.scrollWidth > lCode.clientWidth
      };
    })()`);
    if (scrollState.lAfter < 100 || scrollState.rAfter !== scrollState.lAfter
        || scrollState.lGutOff !== 0 || scrollState.rGutOff !== 0
        || !scrollState.gutCleanL || !scrollState.gutCleanR || !scrollState.rGutNoLeftCode || !scrollState.lBgOpaque || !scrollState.rBgOpaque
        || !scrollState.countEq || scrollState.maxYDiff !== 0 || scrollState.maxHDiff !== 0
        || scrollState.lGutW !== 44 || scrollState.rGutW !== 44 || !scrollState.widthEqual) {
      throw new Error('Horizontal scroll failed: ' + JSON.stringify(scrollState));
    }
    await cdp.screenshot(path.join(shotsDir, 'viz_codex_split_hscroll.png'));

    // Test independent scroll toggle while in split mode
    await evalInViz(`(function(){
      const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])');
      root.querySelector('[data-role="btn-link-scroll"]').click();
      root.querySelector('[data-code-scroll="l"]').scrollLeft = 60;
      return true;
    })()`);
    await sleep(60);
    const indep = await evalInViz(`(function(){
      const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])');
      const out = { l: root.querySelector('[data-code-scroll="l"]').scrollLeft, r: root.querySelector('[data-code-scroll="r"]').scrollLeft };
      root.querySelector('[data-role="btn-link-scroll"]').click();
      return out;
    })()`);
    if (indep.l !== 60 || indep.r !== 220) throw new Error('Independent hscroll failed: ' + JSON.stringify(indep));

    // Capture inline mode with horizontal scroll
    await evalInViz(`(function(){ const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])'); root.querySelector('[data-role="btn-mode"]').click(); root.querySelector('[data-code-scroll="i"]').scrollLeft = 260; })()`);
    await sleep(100);
    await cdp.screenshot(path.join(shotsDir, 'viz_codex_inline_scroll.png'));

    // Switch back to split mode
    await evalInViz(`(function(){ const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])'); root.querySelector('[data-role="btn-mode"]').click(); })()`);
    await sleep(80);
    console.log('[4] Prev/next diff jump + file switching');
    const navState = await evalInViz(`(async function(){
      const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])');
      root.querySelector('[data-role="btn-next-hunk"]').click();
      await new Promise(r => setTimeout(r, 350));
      const vscEl = root.querySelector('.sv-vscroll');
      const st1 = root.querySelector('[data-role="status"]').textContent;
      const topAfterNext = root.querySelector('.sv-vscroll').scrollTop;
      root.querySelector('[data-role="btn-next-hunk"]').click();
      await new Promise(r => setTimeout(r, 350));
      const topAfterSecond = root.querySelector('.sv-vscroll').scrollTop;
      root.querySelector('[data-role="btn-prev-hunk"]').click();
      await new Promise(r => setTimeout(r, 350));
      const topAfterPrev = root.querySelector('.sv-vscroll').scrollTop;
      root.querySelector('[data-role="btn-next-file"]').click();
      const counterAfterNextFile = root.querySelector('[data-role="file-counter"]').textContent;
      return { topAfterNext, topAfterSecond, topAfterPrev, counterAfterNextFile,  st1, stLast: root.querySelector('[data-role="status"]').textContent, chgCount: root.querySelectorAll('[data-chg="1"]').length };
    })()`);
    if (!(navState.topAfterSecond > navState.topAfterNext) || !(navState.topAfterPrev < navState.topAfterSecond) || navState.counterAfterNextFile.trim() !== '2 / 2') {
      throw new Error('Navigation failed: ' + JSON.stringify(navState));
    }

    console.log('[5] Confirm-commit dialog sends structured follow-up prompt via window.openai');
    const followUp = await evalInViz(`(function(){
      const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])');
      window.__followUpCalls = [];
      root.querySelector('[data-role="btn-commit"]').click();
      const ta = root.querySelector('.sv-ta');
      const prefill = ta ? ta.value : '';
      const sendBtn = root.querySelector('[data-act="send"]');
      if (sendBtn) sendBtn.click();
      return new Promise(resolve => setTimeout(() => {
        resolve({ prefill, calls: window.__followUpCalls, dialogClosed: !root.querySelector('.sv-dialog-backdrop') });
      }, 100));
    })()`);
    if (!followUp.prefill.includes('svn_review_commit') || !followUp.prefill.includes('expected_content_sha256="' + created.content_sha256 + '"')) {
      throw new Error('Commit instruction prefill missing sha/path: ' + followUp.prefill);
    }
    if (!followUp.calls || followUp.calls.length !== 1 || !followUp.calls[0].prompt.includes('approve_first=true')) {
      throw new Error('sendFollowUpMessage was not called with commit prompt: ' + JSON.stringify(followUp.calls));
    }
    console.log('[6] Hostile external CSS immunity (table/td/preflight overrides)');
    const immunity = await evalInViz(`(function(){
      const style = document.createElement('style');
      style.id = 'hostile-test-style';
      style.textContent = 'div, span { display: block !important; padding: 20px 30px !important; margin: 5px !important; border: 2px solid red !important; font-family: serif !important; line-height: 40px !important; height: auto !important; max-height: none !important; width: auto !important; min-width: 0 !important; }';
      document.head.appendChild(style);
      const root = document.querySelector('div[id^="svn-viz-"]:not([id*="data-"])');
      if (root.querySelector('[data-role="btn-mode"]').textContent !== '并排视图') root.querySelector('[data-role="btn-mode"]').click();
      root.querySelector('[data-role="btn-prev-file"]').click();
      const lCode = root.querySelector('[data-code-scroll="l"]');
      const rCode = root.querySelector('[data-code-scroll="r"]');
      const ll = Array.from(lCode.querySelectorAll('.sv-code-line')).slice(0, 12);
      const rr = Array.from(rCode.querySelectorAll('.sv-code-line')).slice(0, 12);
      const yDiff = ll.map((el, i) => Math.abs(el.getBoundingClientRect().top - rr[i].getBoundingClientRect().top));
      const heights = ll.map(el => Math.round(el.getBoundingClientRect().height));
      const hbar = root.querySelector('.sv-hbar');
      const rGut = root.querySelector('[data-pane="r"] .sv-gut-col').getBoundingClientRect();
      const gutterHasNoLeftCode = !document.elementsFromPoint(rGut.left + 10, rGut.top + 50).some(el => el.classList && el.classList.contains('sv-code-line') && el.getAttribute('data-side') === 'l');
      const hbarLeft = hbar.getBoundingClientRect().left - root.querySelector('.sv-vscroll').getBoundingClientRect().left;
      const fontFam = getComputedStyle(ll[0]).fontFamily;
      style.remove();
      return { maxYDiff: Math.max(...yDiff), heights, fontFam, hbarText: hbar.textContent, hbarLeft, gutterHasNoLeftCode };
    })()`);
    if (immunity.maxYDiff !== 0 || immunity.heights.some(h => h !== immunity.heights[0] || h > 25) || !immunity.hbarText.startsWith('@@ -') || Math.round(immunity.hbarLeft) !== 0 || immunity.fontFam.includes('serif') || !immunity.gutterHasNoLeftCode) {
      throw new Error('External CSS immunity failed: ' + JSON.stringify(immunity));
    }


    if (cdp.exceptions.length) {
      throw new Error('Uncaught JS exceptions during visualize interaction: ' + cdp.exceptions.join('; '));
    }

    console.log('ALL CODEX VISUALIZE BROWSER CHECKS PASSED');
  } finally {
    try { if (cdp) cdp.ws.close(); } catch {}
    proc.kill();
    await sleep(500);
    fs.rmSync(work, { recursive: true, force: true });
  }
}

main().catch(err => {
  console.error(err);
  process.exit(1);
});

