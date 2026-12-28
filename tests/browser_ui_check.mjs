import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn, execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const PROJ = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const EXE = path.join(PROJ, 'target', 'release', 'svn-agent.exe');
const EDGE = 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe';
const CHROME = 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe';
const BROWSER = fs.existsSync(EDGE) ? EDGE : CHROME;

function runCli(dataDir, args, repoRoot) {
  const full = ['--compact', '--data-dir', dataDir];
  if (repoRoot) full.push('--repo-root', repoRoot);
  full.push(...args);
  const out = execFileSync(EXE, full, { encoding: 'utf8', timeout: 60000 });
  return JSON.parse(out);
}

const sleep = ms => new Promise(r => setTimeout(r, ms));

async function waitPort(getPort, timeout = 15000) {
  const t0 = Date.now();
  while (Date.now() - t0 < timeout) {
    try {
      const port = typeof getPort === 'function' ? getPort() : getPort;
      if (!port) { await sleep(150); continue; }
      const r = await fetch(`http://127.0.0.1:${port}/json/version`, { signal: AbortSignal.timeout(1000) });
      if (r.ok) return true;
    } catch {}
    await sleep(150);
  }
  throw new Error('browser debug port not ready');
}

class CDP {
  constructor(ws) {
    this.ws = ws;
    this.id = 0;
    this.pending = new Map();
    ws.addEventListener('message', ev => {
      const msg = JSON.parse(ev.data);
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
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'svn-ui-check-'));
  const dataDir = path.join(work, 'data');
  const repoDir = path.join(work, 'repo');
  const shotsDir = path.join(PROJ, 'target', 'ui_screenshots');
  fs.mkdirSync(shotsDir, { recursive: true });
  fs.mkdirSync(dataDir, { recursive: true });
  execFileSync('svnadmin', ['create', repoDir]);
  const rootUrl = 'file:///' + repoDir.replace(/\\/g, '/');

  const baseContent = [
    '"""Batch manifest helper for demo project."""',
    '',
    'def load_batch_manifest(path):',
    '    with open(path, "r", encoding="utf-8") as f:',
    '        return f.read()',
    '',
    'def reconcile_batch_items(items, cache):',
    '    result = []',
    '    for item in items:',
    '        if item not in cache:',
    '            result.append(item)',
    '    return result',
    '',
    'def verify_patch_index(index):',
    '    return len(index) > 0',
    '',
  ].join('\n');

  const ops = [
    { action: 'mkdir', path: 'trunk' },
    { action: 'mkdir', path: 'branches' },
    { action: 'mkdir', path: 'branches/release' },
  ];
  const wideBaseLines = [
    '# Wide resource manifest rules for horizontal scrolling verification',
    'BASE_POLICIES = {}',
    'def resolve_rule(name):',
    '    return BASE_POLICIES.get(name)',
    '',
    'def build_resource_manifest(items, strict=True, follow_symlinks=False, skip_hidden=True, comment=""):',
    '    return legacy_pipeline(items, policy="base_policy_mode", options={"strict": strict, "max_depth": 8, "note": "旧分支基准超宽配置行，包含足够长的公共参数用于测试左侧横向滚动条与行号吸左效果"})',
    '',
  ];
  for (const name of ['file_helper.py', 'batch_manager.py', 'manifest_cache.py']) {
    ops.push({ action: 'put', path: `trunk/${name}`, content: baseContent });
    ops.push({ action: 'put', path: `branches/release/${name}`, content: baseContent });
  }
  ops.push({ action: 'put', path: 'trunk/wide_config_table.py', content: wideBaseLines.join('\n') });
  ops.push({ action: 'put', path: 'branches/release/wide_config_table.py', content: wideBaseLines.join('\n') });
  runCli(dataDir, ['call', 'commit', JSON.stringify({ base_url: rootUrl, ops, message: 'init r1' })], rootUrl);

  const r1 = runCli(dataDir, ['call', 'review_create', JSON.stringify({
    kind: 'ops',
    base_url: rootUrl + '/trunk',
    title: '优化清单加载与索引校验示例',
    message: 'Improve manifest load and index verification',
    open: false,
    ops: [
      { action: 'put', path: 'file_helper.py', content: baseContent.replace('return f.read()', 'data = f.read().strip()  # strip trailing newline\n        return data').replace('if item not in cache:', 'if item and item not in cache:  # skip empty resource path') },
      { action: 'put', path: 'batch_manager.py', content: baseContent.replace('return len(index) > 0', 'return bool(index) and "version" in index') },
      { action: 'put', path: 'new_tool.py', content: '# new batch helper\nVALUE = 42\n' },
      { action: 'put', path: 'wide_config_table.py', content: [
        '# Wide resource manifest rules for horizontal scrolling verification',
        'BASE_POLICIES = {}',
        'def resolve_rule(name):',
        '    return BASE_POLICIES.get(name)',
        '',
        'def build_resource_manifest(items, strict=True, follow_symlinks=False, skip_hidden=True, comment=""):',
        '    return [x for x in items if x is not None]',
        '',
      ].join('\n').replace('return [x for x in items if x is not None]',
        'const_stable_common_prefix_for_testing_horizontal_jump = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" + call_target("OLD_VALUE_PLACEHOLDER") # tail_marker=__RESOURCE_MANIFEST_PIPELINE_END_MARKER__') },
    ],
  })], rootUrl);

  const navOps = [];
  const mkLongBase = () => Array.from({ length: 42 }, (_, i) => 'line_' + (i + 1) + ' = ' + (i + 1));
  const baseLong = mkLongBase();
  const vA = baseLong.slice();
  vA[2] = 'line_3 = "alpha changed"';
  vA[3] = 'line_4 = "alpha extra"';
  vA[18] = 'line_19 = "beta changed"';
  vA[35] = 'line_36 = "gamma changed"';
  const vB = baseLong.slice();
  vB[8] = 'line_9 = "delta changed"';
  vB[24] = 'line_25 = "epsilon changed"';
  vB[25] = 'line_26 = "epsilon extra 2"';
  vB[38] = 'line_39 = "zeta changed"';
  for (const f of ['alpha_module.py', 'beta_module.py', 'gamma_module.py']) {
    navOps.push({ action: 'put', path: f, content: vB.join('\n') + '\n' });
  }
  navOps.push({ action: 'put', path: 'same_content.py', content: baseLong.join('\n') + '\n' });
  runCli(dataDir, ['call', 'commit', JSON.stringify({ base_url: rootUrl + '/trunk', ops: navOps, message: 'nav seed base' })], rootUrl);

  const navChanges = [];
  const vA2 = vA.slice();
  vA2[9] = 'line_10 = "alpha additional on vB baseline"';
  navChanges.push({ action: 'put', path: 'alpha_module.py', content: vA.join('\n') + '\n' });
  navChanges.push({ action: 'put', path: 'beta_module.py', content: vA.slice(0, 40).join('\n') + '\n' });
  navChanges.push({ action: 'put', path: 'gamma_module.py', content: vA2.join('\n') + '\n' });
  const rNav = runCli(dataDir, ['call', 'review_create', JSON.stringify({
    kind: 'ops',
    base_url: rootUrl + '/trunk',
    title: '多文件多变更块审阅示例',
    message: 'Refine batch scheduling and retry policy',
    open: false,
    ops: navChanges,
  })], rootUrl);

  const releaseDir = rootUrl + '/branches/release';
  const trunkDir = rootUrl + '/trunk';
  runCli(dataDir, ['call', 'commit', JSON.stringify({
    base_url: rootUrl, message: 'trunk change conflict line',
    ops: [{ action: 'put', path: 'trunk/manifest_cache.py', content: baseContent.replace('return len(index) > 0', 'return index is not None  # trunk version') }],
  })], rootUrl);
  runCli(dataDir, ['call', 'commit', JSON.stringify({
    base_url: rootUrl, message: 'branch change conflict line',
    ops: [{ action: 'put', path: 'branches/release/manifest_cache.py', content: baseContent.replace('return len(index) > 0', 'return len(index) >= 2  # release hotfix') }],
  })], rootUrl);
  const logs = runCli(dataDir, ['log', trunkDir, '-l', '1'], rootUrl);
  const mergeRev = logs[0].rev;
  const r2 = runCli(dataDir, ['call', 'merge', JSON.stringify({
    src_url: trunkDir, dst_url: releaseDir, revs: [mergeRev],
    title: `合并 main r${mergeRev} → release（含冲突）`,
    message: `Merge r${mergeRev} into release`,
    review: true, open: false,
  })], rootUrl);

  runCli(dataDir, ['review', 'server', 'start'], rootUrl);
  const info = JSON.parse(fs.readFileSync(path.join(dataDir, 'review_server.json'), 'utf8'));

  const profileDir = path.join(work, 'browser_profile');
  const browser = spawn(BROWSER, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-extensions',
    '--remote-debugging-port=0', '--window-size=1680,1050',
    `--user-data-dir=${profileDir}`, 'about:blank',
  ], { stdio: 'ignore' });
  const debugPortFile = path.join(profileDir, 'DevToolsActivePort');
  const getPort = () => fs.existsSync(debugPortFile) ? parseInt(fs.readFileSync(debugPortFile, 'utf8').split('\n')[0].trim(), 10) : null;

  let ws;
  try {
    await waitPort(getPort);
    const debugPort = getPort();
    const targets = await (await fetch(`http://127.0.0.1:${debugPort}/json/list`, { signal: AbortSignal.timeout(3000) })).json();
    const page = targets.find(t => t.type === 'page');
    ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise((res, rej) => { ws.addEventListener('open', res); ws.addEventListener('error', rej); });
    const cdp = new CDP(ws);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1680, height: 1050, deviceScaleFactor: 1, mobile: false });

  const cleanDomForScreenshot = async () => {
    await cdp.eval(`(async () => {
      const demoRoot = 'https://svn.example.com/demo';
      const cleanStr = (val) => {
        if (typeof val !== 'string') return val;
        const idx = val.indexOf('repo');
        if (val.indexOf('file:') !== -1) return idx !== -1 ? demoRoot + val.slice(idx + 4) : demoRoot;
        if (val.indexOf('svn.example.com') !== -1) return val;
        if (val.indexOf('http') === 0) {
          const clean = val.split('/').filter(Boolean);
          return demoRoot + '/' + clean.slice(-2).join('/');
        }
        return val;
      };
      if (typeof state !== 'undefined' && state.review) {
        if (state.review.extra) {
          state.review.extra.src_url = cleanStr(state.review.extra.src_url);
          state.review.extra.dst_url = cleanStr(state.review.extra.dst_url);
          state.review.extra.url1 = cleanStr(state.review.extra.url1);
          state.review.extra.url2 = cleanStr(state.review.extra.url2);
        }
        state.review.base_url = cleanStr(state.review.base_url);
        state.review.dst_url = cleanStr(state.review.dst_url);
        if (Array.isArray(state.review.files)) {
          state.review.files = state.review.files.map(f => Object.assign({}, f, { url: cleanStr(f.url) }));
        }
        state.dirtyForm = true; // prevent background poll from overwriting DOM until next screenshot
        if (typeof renderDetail === 'function') renderDetail();
      } else if (typeof renderListPage === 'function') {
        const origFetch = window.fetch;
      }
      document.querySelectorAll('#toastWrap .toast').forEach(el => el.remove());
      const walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
      const nodes = [];
      while (walk.nextNode()) nodes.push(walk.currentNode);
      for (const n of nodes) n.nodeValue = cleanStr(n.nodeValue);
      await new Promise(r => setTimeout(r, 50));
      const walk2 = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
      const nodes2 = [];
      while (walk2.nextNode()) nodes2.push(walk2.currentNode);
      for (const n of nodes2) n.nodeValue = cleanStr(n.nodeValue);
    })()`);
  };
    console.log('[1] Load list page...');
    const errs = [];
    ws.addEventListener('message', ev => { const m = JSON.parse(ev.data); if (m.method === 'Runtime.exceptionThrown' || m.method === 'Runtime.consoleAPICalled') errs.push(JSON.stringify(m.params).slice(0, 400)); });

    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/?k=${info.token}` });
    await sleep(1500);
    const listText = await cdp.eval('document.body.innerText');
    if (!listText.includes('优化清单加载')) throw new Error('list page missing review 1; actual=' + listText.slice(0, 500) + ' href=' + await cdp.eval('location.href') + ' errs=' + JSON.stringify(errs) + ' eval=' + JSON.stringify(await cdp.eval('typeof renderListPage + \" | \" + String(isListPage)')));
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '01_review_list.png'));

    console.log('[1.5] Review URL contract: review_url is file:// to simplified HTML, and default /r/<id> is simplified too...');
    if (!String(r1.review_url || '').startsWith('file:///') || !fs.existsSync(r1.review_html_path)) {
      throw new Error('create review must return file:// review_url and existing review_html_path: ' + JSON.stringify({ review_url: r1.review_url, review_html_path: r1.review_html_path }));
    }
    await cdp.send('Page.navigate', { url: r1.review_url });
    await sleep(1200);
    const viaFileUrl = await cdp.eval(`({ bundle: !!(state.bundle && !state.bundle.readonly), pending: document.body.innerText.includes('待审阅'), copyPrompt: !!document.getElementById('btnBundleCopyPrompt') })`);
    if (!viaFileUrl.bundle || viaFileUrl.pending || !viaFileUrl.copyPrompt) throw new Error('file:// review_url must show simplified diff view: ' + JSON.stringify(viaFileUrl));
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${r1.review_id}?k=${info.token}` });
    await sleep(1200);
    const viaHttpDefault = await cdp.eval(`({ bundle: !!(state.bundle && !state.bundle.readonly), pending: document.body.innerText.includes('待审阅'), cardCheckboxes: document.querySelectorAll('#fileCards input[type="checkbox"]').length, copyPrompt: !!document.getElementById('btnBundleCopyPrompt') })`);
    if (!viaHttpDefault.bundle || viaHttpDefault.pending || viaHttpDefault.cardCheckboxes !== 0 || !viaHttpDefault.copyPrompt) {
      throw new Error('default http /r/<id> must render simplified bundle view (not pre-simplification workbench): ' + JSON.stringify(viaHttpDefault));
    }
    console.log('  review_url (file://) and default /r/<id> both render simplified diff HTML OK');

    console.log('[2] Load review detail (split diff, inline comments, inline edit)...');
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${r1.review_id}?k=${info.token}&workbench=1` });
    await sleep(1500);
    const wordSpans = await cdp.eval(`document.querySelectorAll('span.word-add, span.word-del').length`);
    if (wordSpans < 2) {
      await cdp.screenshot(path.join(shotsDir, 'debug_detail.png'));
      const st = await cdp.eval('JSON.stringify({hasRev: !!state.review, files: state.review && state.review.files.length, cardsHtml: document.getElementById("fileCards").innerText.slice(0,300)})');
      throw new Error('missing intraline highlight spans: ' + wordSpans + ' state=' + st + ' errs=' + JSON.stringify(errs));
    }
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '02_split_diff.png'));

    const cmResult = await cdp.eval(`(async () => {
      const btn = document.querySelector('#fileCards .add-comment-btn');
      btn.style.display = 'inline-block';
      btn.click();
      await new Promise(r => setTimeout(r, 100));
      document.getElementById('cmInput').value = '这里建议补充一下空文件读取时的默认值兜底处理。';
      await submitInlineComment(state.review.files[0].id);
      await new Promise(r => setTimeout(r, 400));
      return document.body.innerText.includes('这里建议补充一下空文件读取时的默认值兜底处理');
    })()`);
    if (!cmResult) throw new Error('inline comment did not render');
    console.log('  inline comment OK');

    const editOk = await cdp.eval(`(async () => {
      const f = state.review.files[0];
      startEdit(f.id);
      await new Promise(r => setTimeout(r, 100));
      const ta = document.getElementById('editor-' + f.id);
      ta.value = ta.value + '\\n# UI inline edit verified\\n';
      onEditorInput(f.id);
      await saveEdit(f.id);
      await new Promise(r => setTimeout(r, 300));
      return state.review.files[0].new_text.includes('# UI inline edit verified');
    })()`);
    if (!editOk) throw new Error('inline code edit failed');
    console.log('  inline code edit -> diff recompute OK');

    await cdp.eval(`state.view='inline'; state.openCommentAt=null; renderDetail();`);
    await sleep(300);
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '03_inline_diff.png'));
    await cdp.eval(`state.view='split'; renderDetail();`);

    console.log('[2.5] Font settings (default 14px, platform font, size/font switch, persistence, reset)...');
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${rNav.review_id}?k=${info.token}&workbench=1` });
    await sleep(1200);
    const fontDefaults = await cdp.eval(`(() => {
      const cs = getComputedStyle(document.documentElement);
      const table = document.querySelector('.diff-table');
      return {
        cssVar: cs.getPropertyValue('--font-size').trim(),
        rootFontPx: parseFloat(getComputedStyle(document.documentElement).fontSize),
        stack: cs.getPropertyValue('--font-family').trim(),
        tableSize: table ? parseFloat(getComputedStyle(table).fontSize) : 0,
        tableFont: table ? getComputedStyle(table).fontFamily : '',
        btnLabel: document.getElementById('btnFontLabel').textContent,
      };
    })()`);
    if (fontDefaults.rootFontPx !== 14 || fontDefaults.tableSize !== 14 || fontDefaults.btnLabel !== '14px') {
      throw new Error('default font size must be 14px: ' + JSON.stringify(fontDefaults));
    }
    const expectWin = fontDefaults.tableFont.indexOf('Microsoft YaHei') !== -1;
    if (!expectWin) throw new Error('Windows default font must include Microsoft YaHei: ' + fontDefaults.tableFont);

    // Open popover via keyboard shortcut t (when not typing in input)
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 't', code: 'KeyT', windowsVirtualKeyCode: 84 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 't', code: 'KeyT', windowsVirtualKeyCode: 84 });
    await sleep(100);
    const popShownByKey = await cdp.eval(`document.getElementById('fontPopover').classList.contains('show')`);
    if (!popShownByKey) throw new Error('pressing t did not open font popover');

    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '09_font_popover.png'));

    // Stepper + preset size + preset font + custom font
    const fontSwitch = await cdp.eval(`(async () => {
      document.getElementById('btnFontPlus').click();
      const afterPlus = getComputedStyle(document.documentElement).getPropertyValue('--font-size').trim();
      document.querySelector('#fontSizePresets button[data-size="16"]').click();
      const afterPreset16 = getComputedStyle(document.querySelector('.diff-table')).fontSize;
      document.querySelector('#fontPresetList .font-opt[data-preset="consolas"]').click();
      const consolasFont = getComputedStyle(document.querySelector('.diff-table')).fontFamily;
      const persisted = JSON.parse(localStorage.getItem('svnAgentFontPrefsV1') || '{}');
      // Custom font
      document.getElementById('customFontInput').value = 'JetBrains Mono';
      document.getElementById('btnApplyCustomFont').click();
      const customFont = getComputedStyle(document.querySelector('.diff-table')).fontFamily;
      return { afterPlus, afterPreset16, consolasFont, customFont, persisted };
    })()`);
    if (fontSwitch.afterPlus !== '15px' || fontSwitch.afterPreset16 !== '16px') throw new Error('font size buttons broken: ' + JSON.stringify(fontSwitch));
    if (fontSwitch.consolasFont.indexOf('Consolas') === -1) throw new Error('preset font switch broken: ' + fontSwitch.consolasFont);
    if (fontSwitch.customFont.indexOf('JetBrains Mono') === -1) throw new Error('custom font broken: ' + fontSwitch.customFont);
    if (fontSwitch.persisted.size !== 16) throw new Error('font prefs not persisted to localStorage: ' + JSON.stringify(fontSwitch.persisted));

    // Reload and confirm persistence
    await cdp.send('Page.reload');
    await sleep(1200);
    const persistedAfterReload = await cdp.eval(`({
      tableSize: getComputedStyle(document.querySelector('.diff-table')).fontSize,
      tableFont: getComputedStyle(document.querySelector('.diff-table')).fontFamily,
      btnLabel: document.getElementById('btnFontLabel').textContent,
    })`);
    if (persistedAfterReload.tableSize !== '16px' || persistedAfterReload.tableFont.indexOf('JetBrains Mono') === -1) {
      throw new Error('font prefs did not survive page reload: ' + JSON.stringify(persistedAfterReload));
    }

    // Typing multi-digit size char-by-char must not overwrite intermediate digits
    const typingRes = await cdp.eval(`(() => {
      const inp = document.getElementById('fontSizeInput');
      inp.value = '1';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      const after1 = inp.value;
      inp.value = '15';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      const after15 = inp.value;
      const applied15 = getComputedStyle(document.documentElement).getPropertyValue('--font-size').trim();
      document.getElementById('btnFontReset').click();
      return { after1, after15, applied15 };
    })()`);
    if (typingRes.after1 !== '1' || typingRes.after15 !== '15' || typingRes.applied15 !== '15px') {
      throw new Error('fontSizeInput typing guard failed: ' + JSON.stringify(typingRes));
    }

    // Reset via button -> 14px + default font
    await cdp.eval(`document.getElementById('btnFontReset').click(); document.getElementById('btnFontClose').click();`);
    const afterReset = await cdp.eval(`({
      tableSize: getComputedStyle(document.querySelector('.diff-table')).fontSize,
      tableFont: getComputedStyle(document.querySelector('.diff-table')).fontFamily,
      popOpen: document.getElementById('fontPopover').classList.contains('show'),
    })`);
    if (afterReset.tableSize !== '14px' || afterReset.tableFont.indexOf('Microsoft YaHei') === -1 || afterReset.popOpen) {
      throw new Error('font reset failed: ' + JSON.stringify(afterReset));
    }
    // Verify macOS platform detection defaults to SF Mono (non-destructive probe)
    const macProbe = await cdp.eval(`(() => {
      const origPlatform = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform');
      Object.defineProperty(navigator, 'platform', { value: 'MacIntel', configurable: true });
      const id = defaultFontPresetId();
      fontPrefs.preset = id; fontPrefs.size = 14;
      applyFontPrefs(false);
      const stack = getComputedStyle(document.documentElement).getPropertyValue('--font-family');
      delete navigator.platform;
      resetFontPrefs();
      return { id, stack, afterRestore: defaultFontPresetId(), savedAfterProbe: localStorage.getItem('svnAgentFontPrefsV1') };
    })()`);
    if (macProbe.id !== 'sfmono' || macProbe.stack.indexOf('SF Mono') === -1 || macProbe.afterRestore !== 'yahei') {
      throw new Error('mac default SF Mono probe failed: ' + JSON.stringify(macProbe));
    }
    console.log('  font settings OK (Windows yahei + macOS SF Mono branch verified; persisted state cleaned)');

    console.log('[2.6] Diff navigation (grouping, n/p, buttons, Alt+Arrow, cross-file wrap, collapsed expand, input guard)...');
    const navCheck = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      // Expected groups computed directly from review model hunks (split across hunk boundaries)
      let expectedGroups = 0;
      for (const f of state.review.files) {
        for (const h of (f.hunks || [])) {
          let open = false;
          for (const ln of h.lines || []) {
            if (ln.t !== 'ctx') { if (!open) { expectedGroups++; open = true; } }
            else open = false;
          }
        }
      }
      document.getElementById('mainPane').scrollTop = 0;
      renderDetail();
      const total = state.diffTargets.length;
      if (total !== expectedGroups || total < 8) return 'unexpected group count: dom=' + total + ' expected=' + expectedGroups;

      const press = (key, code, mods=0, vk=0) => {
        document.dispatchEvent(new KeyboardEvent('keydown', { key, code, bubbles: true, cancelable: true, altKey: !!(mods & 1), shiftKey: !!(mods & 8) }));
      };

      // Initial n jumps to diff #1
      press('n', 'KeyN');
      await sleep(80);
      if (state.diffIndex !== 0) return 'first n did not land on index 0: ' + state.diffIndex;
      const firstFid = state.diffTargets[0].fid;
      if (document.getElementById('diffNavCounter').textContent.trim() !== '1 / ' + total) return 'counter wrong after first n: ' + document.getElementById('diffNavCounter').textContent;
      const curRows = document.querySelectorAll('#fileCards .diff-row.diff-current').length;
      if (curRows !== getTargetRows(state.diffTargets[0]).length) return 'current highlight rows mismatch: ' + curRows + ' vs ' + state.diffTargets[0].rows.length;

      // Button next
      document.getElementById('btnNextDiff').click();
      await sleep(60);
      if (state.diffIndex !== 1) return 'btnNextDiff failed: ' + state.diffIndex;

      // Button prev
      document.getElementById('btnPrevDiff').click();
      await sleep(60);
      if (state.diffIndex !== 0) return 'btnPrevDiff failed: ' + state.diffIndex;

      // Alt+ArrowDown and Alt+ArrowUp
      press('ArrowDown', 'ArrowDown', 1);
      await sleep(60);
      if (state.diffIndex !== 1) return 'Alt+ArrowDown failed: ' + state.diffIndex;
      press('ArrowUp', 'ArrowUp', 1);
      await sleep(60);
      if (state.diffIndex !== 0) return 'Alt+ArrowUp failed: ' + state.diffIndex;

      // p previous from 0 wraps to last
      press('p', 'KeyP');
      await sleep(60);
      if (state.diffIndex !== total - 1) return 'p wrap-to-last failed: ' + state.diffIndex;

      // Collapse the first file, jump from last -> should wrap to 0 and auto-expand file 0
      state.collapsed.add(firstFid);
      renderFileCards();
      nextDiff();
      await sleep(80);
      if (state.diffIndex !== 0) return 'next wrap from last failed: ' + state.diffIndex;
      if (state.collapsed.has(firstFid)) return 'collapsed target file was not auto-expanded';
      if (!document.querySelector('#card-' + firstFid + ' .diff-row.diff-current')) return 'no diff-current inside first card after expand';

      // Jump to a diff belonging to another file (verify cross-file continuity)
      const otherIdx = state.diffTargets.findIndex(t => t.fid !== firstFid);
      goToDiffTarget(otherIdx, { scroll: false });
      await sleep(50);
      if (state.activeFileId !== state.diffTargets[otherIdx].fid) return 'activeFileId not synced to target file';
      if (!document.querySelector('.file-item.active[data-fid="' + state.activeFileId + '"]')) return 'sidebar active item not synced';

      // Typing n in search input must NOT trigger diff jump
      const idxBeforeInput = state.diffIndex;
      const inp = document.getElementById('fileSearch');
      inp.focus();
      inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'n', bubbles: true, cancelable: true }));
      if (state.diffIndex !== idxBeforeInput) { inp.blur(); return 'n inside input triggered diff navigation!'; }
      inp.value = '';
      inp.blur();

      // n and p normal progression
      goToDiffTarget(0, { scroll: false });
      press('n', 'KeyN'); press('n', 'KeyN');
      await sleep(50);
      if (state.diffIndex !== 2) return 'double n did not reach index 2: ' + state.diffIndex;
      press('p', 'KeyP');
      await sleep(50);
      if (state.diffIndex !== 1) return 'p after n did not reach index 1: ' + state.diffIndex;

      // Switch to inline view and verify diff targets still work
      state.view = 'inline';
      renderDetail();
      const inlineCount = collectDiffTargets().length;
      goToDiffTarget(1, { scroll: false });
      const inlineHighlighted = document.querySelectorAll('.diff-row.diff-current').length;
      state.view = 'split';
      goToDiffTarget(0, { scroll: false });
      document.getElementById('mainPane').scrollTop = 0;
      return { ok: true, total, inlineCount, inlineHighlighted };
    })()`);
    if (!navCheck || !navCheck.ok || navCheck.inlineCount !== navCheck.total || navCheck.inlineHighlighted < 1) {
      throw new Error('diff navigation checks failed: ' + JSON.stringify(navCheck));
    }
    await cdp.eval(`(async () => {
      goToDiffTarget(0, { scroll: false });
      const pane = document.getElementById('mainPane');
      const card = document.querySelector('#fileCards .file-card');
      const tb = pane.querySelector('.toolbar');
      if (card) pane.scrollTop = Math.max(0, card.offsetTop - pane.offsetTop - (tb ? tb.offsetHeight : 80) - 10);
      await new Promise(r => setTimeout(r, 500));
    })()`);
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '02_split_diff.png'));
    // Export sanitized docs screenshots for README
    fs.copyFileSync(path.join(shotsDir, '02_split_diff.png'), path.join(PROJ, 'docs', 'review_split_diff.png'));
    await cdp.eval(`document.getElementById('fontPopover').classList.add('show'); renderFontPresetList();`);
    await sleep(100);
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '09_font_popover.png'));
    fs.copyFileSync(path.join(shotsDir, '09_font_popover.png'), path.join(PROJ, 'docs', 'review_font_settings.png'));
    await cdp.eval(`closeFontPopover();`);
    console.log('  diff navigation + font persistence checks OK');

    console.log('[2.7] Horizontal scrolling (independent left/right split sliders + linked sync + auto jump + inline)...');
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${r1.review_id}?k=${info.token}&workbench=1` });
    await sleep(1200);
    const hsCheck = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      state.filter = 'all'; state.search = ''; state.onlyUnreviewed = false; state.wrap = false;
      state.view = 'split';
      state.syncHScroll = true;
      renderDetail();
      await sleep(120);

      const findCard = (name) => Array.from(document.querySelectorAll('.file-card')).find(c => c.querySelector('.fc-path') && c.querySelector('.fc-path').textContent.includes(name));
      const wideCard = findCard('wide_config_table.py');
      if (!wideCard) return 'wide_config_table.py card missing';
      const paneA = wideCard.querySelector('.split-pane.pane-a');
      const paneB = wideCard.querySelector('.split-pane.pane-b');
      if (!paneA || !paneB) return 'split panes A/B missing';
      if (getComputedStyle(paneA).overflowX !== 'auto' || getComputedStyle(paneB).overflowX !== 'auto') return 'split panes overflowX must be auto';

      // Scroll main pane to wide card
      const main = document.getElementById('mainPane');
      const tb = main.querySelector('.toolbar');
      main.scrollTop = Math.max(0, wideCard.getBoundingClientRect().top - main.getBoundingClientRect().top + main.scrollTop - (tb ? tb.offsetHeight : 80) - 12);
      paneA.scrollLeft = 0; paneB.scrollLeft = 0;
      await sleep(80);

      const overA = paneA.scrollWidth - paneA.clientWidth;
      const overB = paneB.scrollWidth - paneB.clientWidth;
      if (overA < 100 || overB < 100) return 'expected horizontal overflow on both panes: overA=' + overA + ' overB=' + overB;
      if (getComputedStyle(wideCard.querySelector('.h-scroll-hint')).display === 'none') return 'wide card h-scroll hint not shown';

      // Short file must NOT overflow on either pane
      const shortCard = findCard('new_tool.py');
      if (!shortCard) return 'short card missing';
      // Structural layout check: hunk header above code rows, left/right rows vertically aligned
      for (const fc of document.querySelectorAll('#fileCards .file-card')) {
        const tA = fc.querySelector('.diff-pane-table[data-side="a"]');
        const tB = fc.querySelector('.diff-pane-table[data-side="b"]');
        if (!tA || !tB) continue;
        const firstRowA = tA.querySelector('.diff-row');
        const hdrA = tA.querySelector('.hunk-hdr');
        if (hdrA && firstRowA) {
          if (hdrA.getBoundingClientRect().height < 20) return 'hunk header collapsed height: ' + hdrA.getBoundingClientRect().height;
          if (hdrA.getBoundingClientRect().top > firstRowA.getBoundingClientRect().top + 1) return 'hunk header rendered below first code row!';
        }
        for (const ra of tA.querySelectorAll('.diff-row')) {
          const seq = ra.getAttribute('data-seq');
          const rb = tB.querySelector('.diff-row[data-seq="' + seq + '"]');
          if (!rb) return 'missing paired row seq=' + seq;
          if (Math.abs(ra.getBoundingClientRect().top - rb.getBoundingClientRect().top) > 2) {
            return 'left/right row vertical misalignment at seq=' + seq + ': ' + ra.getBoundingClientRect().top + ' vs ' + rb.getBoundingClientRect().top;
          }
        }
      }
      for (const p of shortCard.querySelectorAll('.split-pane')) {
        if (p.scrollWidth > p.clientWidth + 2) return 'short file pane overflows horizontally: ' + p.scrollWidth + ' > ' + p.clientWidth;
      }
      if (getComputedStyle(shortCard.querySelector('.h-scroll-hint')).display !== 'none') return 'short file should not show h-scroll-hint';

      // CRITICAL UX: at scrollLeft=0, BOTH left (A) and right (B) code starts must be visible on screen simultaneously
      const firstCodeA = paneA.querySelector('.diff-row[data-g] .code-flex').getBoundingClientRect();
      const firstCodeB = paneB.querySelector('.diff-row[data-g] .code-flex').getBoundingClientRect();
      const rectA = paneA.getBoundingClientRect(), rectB = paneB.getBoundingClientRect();
      if (firstCodeA.left < rectA.left + 70 || firstCodeB.left < rectB.left + 70 || firstCodeA.left > rectA.right - 30 || firstCodeB.left > rectB.right - 30) {
        return 'both code columns must start visible at scrollLeft=0: ' + JSON.stringify({ aL: firstCodeA.left, aR: rectA.right, bL: firstCodeB.left, bR: rectB.right });
      }

      // Linked proportional horizontal scrolling: scroll left pane -> right pane follows ratio
      paneA.scrollLeft = Math.floor(overA * 0.5);
      paneA.dispatchEvent(new Event('scroll'));
      await sleep(60);
      const ratioA = paneA.scrollLeft / overA;
      const ratioB = paneB.scrollLeft / overB;
      if (Math.abs(ratioA - ratioB) > 0.05) return 'linked horizontal scroll ratio mismatch: ' + ratioA + ' vs ' + ratioB;

      // Sticky gutter stays at left edge on each pane after scrolling
      const gA = paneA.querySelector('.split-gut-sticky').getBoundingClientRect();
      const gB = paneB.querySelector('.split-gut-sticky').getBoundingClientRect();
      if (Math.abs(gA.left - rectA.left) > 2 || Math.abs(gB.left - rectB.left) > 2) return 'sticky gutters drifted: ' + (gA.left - rectA.left) + ', ' + (gB.left - rectB.left);

      // Uncheck linked scroll -> independent horizontal scrolling
      state.syncHScroll = false;
      const prevB = paneB.scrollLeft;
      paneA.scrollLeft = 50;
      paneA.dispatchEvent(new Event('scroll'));
      await sleep(50);
      if (Math.abs(paneB.scrollLeft - prevB) > 2) return 'independent mode: right pane still moved when linked=false';
      state.syncHScroll = true;
      document.getElementById('chkSyncHScroll').checked = true;

      // renderFileCards preserves horizontal scrollLeft on both panes
      const savedA = paneA.scrollLeft, savedB = paneB.scrollLeft;
      renderFileCards();
      await sleep(50);
      const card2 = document.getElementById(wideCard.id);
      const pA2 = card2.querySelector('.split-pane.pane-a'), pB2 = card2.querySelector('.split-pane.pane-b');
      if (Math.abs(pA2.scrollLeft - savedA) > 3 || Math.abs(pB2.scrollLeft - savedB) > 3) return 'horizontal scroll positions lost on re-render: ' + pA2.scrollLeft + '/' + pB2.scrollLeft;

      // Auto-wrap: no horizontal overflow on either pane, and rows aligned in height
      document.getElementById('chkWrap').click();
      await sleep(150);
      const cardWrap = document.getElementById(wideCard.id);
      for (const p of cardWrap.querySelectorAll('.split-pane')) {
        if (p.scrollWidth > p.clientWidth + 3) return 'wrap-on pane still overflows: ' + p.scrollWidth + ' > ' + p.clientWidth;
      }
      const tWA = cardWrap.querySelector('.diff-pane-table[data-side="a"]');
      const tWB = cardWrap.querySelector('.diff-pane-table[data-side="b"]');
      let maxRowMismatch = 0;
      for (let i = 0; i < Math.min(tWA.children.length, tWB.children.length); i++) {
        if (tWA.children[i].style.display === 'none' && tWB.children[i].style.display === 'none') continue;
        const d = Math.abs(tWA.children[i].getBoundingClientRect().height - tWB.children[i].getBoundingClientRect().height);
        if (d > maxRowMismatch) maxRowMismatch = d;
      }
      if (maxRowMismatch > 2) return 'wrap-on left/right row heights misaligned: max diff=' + maxRowMismatch;
      document.getElementById('chkWrap').click();
      await sleep(100);

      // Jump to diff with long common prefix on left and right: both sides must scroll horizontally to show their change word
      const wideF = state.review.files.find(f => f.path.includes('wide_config_table.py'));
      wideF.hunks = [
        {
          header: '@@ -5,1 +5,1 @@',
          lines: [
            { t: 'del', s: 'OLD_CFG = "' + 'a'.repeat(100) + '" + value("OLD_SIDE_TOKEN")', old: 5, spans: [[120, 133]] },
            { t: 'add', s: 'NEW_CFG = "' + 'a'.repeat(100) + '" + value("NEW_SIDE_LONGER_TOKEN")', new: 5, spans: [[120, 141]] },
          ]
        }
      ];
      renderDetail();
      await sleep(80);
      const cardJ = document.getElementById('card-' + wideF.id);
      const jA = cardJ.querySelector('.split-pane.pane-a'), jB = cardJ.querySelector('.split-pane.pane-b');
      jA.scrollLeft = 0; jB.scrollLeft = 0;
      state.diffTargets = collectDiffTargets();
      const tIdx = state.diffTargets.findIndex(t => t.fid === wideF.id);
      goToDiffTarget(tIdx, { notifyWrap: false });
      await sleep(600);
      const wordA = cardJ.querySelector('.split-pane.pane-a span.word-del').getBoundingClientRect();
      const wordB = cardJ.querySelector('.split-pane.pane-b span.word-add').getBoundingClientRect();
      const jRA = jA.getBoundingClientRect(), jRB = jB.getBoundingClientRect();
      const visA = wordA.left >= jRA.left + 60 && wordA.right <= jRA.right + 2;
      const visB = wordB.left >= jRB.left + 60 && wordB.right <= jRB.right + 2;
      if (!visA || !visB) return 'jump did not reveal change words on both sides: ' + JSON.stringify({ visA, visB, aL: wordA.left, aR: wordA.right, bL: wordB.left, bR: wordB.right, jAR: jRA.right, jBR: jRB.right });
      // Restore clean state from server forcibly so wideF.hunks stub does not linger in DOM
      const freshR = (await api('/api/review?id=' + encodeURIComponent(state.id) + '&text=1', 'GET')).review;
      state.review = freshR;
      state.lastDiffKey = null;
      renderDetail();
      await sleep(80);

      return { ok: true, overA, overB, linkedRatioA: ratioA, linkedRatioB: ratioB, wrapMaxMismatch: maxRowMismatch, jumpA: wordA.left - jRA.left, jumpB: wordB.left - jRB.left };
    })()`);
    if (!hsCheck || !hsCheck.ok) throw new Error('horizontal scrolling checks failed: ' + JSON.stringify(hsCheck));

    // Position scroll nicely on wide card for screenshot showing both panes with horizontal sliders
    await cdp.eval(`(async () => {
      await new Promise(r => setTimeout(r, 200));
      const card = Array.from(document.querySelectorAll('.file-card')).find(c => c.querySelector('.fc-path') && c.querySelector('.fc-path').textContent.includes('wide_config_table.py'));
      if (card) {
        state.lastDiffKey = null;
        const sp = card.querySelector('.split-panes');
        if (sp) {
          const a = sp.querySelector('.pane-a'), b = sp.querySelector('.pane-b');
          a.scrollLeft = Math.floor((a.scrollWidth - a.clientWidth) * 0.16);
          b.scrollLeft = Math.floor((b.scrollWidth - b.clientWidth) * 0.16);
          state.lastDiffKey = null;
          renderDiffNavigation();
          goToDiffTarget(collectDiffTargets().findIndex(t => t.fid === (card.getAttribute('data-fid'))), { scroll: false, flash: false, notifyWrap: false });
          a.scrollLeft = Math.floor((a.scrollWidth - a.clientWidth) * 0.16);
          b.scrollLeft = Math.floor((b.scrollWidth - b.clientWidth) * 0.16);
          syncSplitRowHeights(sp);
        }
        const main = document.getElementById('mainPane');
        const tb = main.querySelector('.toolbar');
        // Account for any other file above it by scrolling so wide card header is near top of main pane
        const prevCard = card.previousElementSibling && card.previousElementSibling.classList.contains('file-card') ? card.previousElementSibling : null;
        const targetTopEl = prevCard || card;
        main.scrollTop = Math.max(0, targetTopEl.getBoundingClientRect().top - main.getBoundingClientRect().top + main.scrollTop - (tb ? tb.offsetHeight : 80) - 4);
      }
      await new Promise(r => setTimeout(r, 200));
    })()`);
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '10_horizontal_scrolled_split.png'));
    fs.copyFileSync(path.join(shotsDir, '10_horizontal_scrolled_split.png'), path.join(PROJ, 'docs', 'review_horizontal_scroll.png'));

    // Inline horizontal scroll check on fresh page
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${r1.review_id}?k=${info.token}&workbench=1` });
    await sleep(1000);
    const inlineHs = await cdp.eval(`(async () => {
      state.view = 'inline'; renderDetail();
      await new Promise(r => setTimeout(r, 80));
      const card = Array.from(document.querySelectorAll('.file-card')).find(c => c.querySelector('.fc-path') && c.querySelector('.fc-path').textContent.includes('wide_config_table.py'));
      const w = card.querySelector('.diff-wrap.inline-wrap');
      w.scrollLeft = 320;
      await new Promise(r => setTimeout(r, 60));
      const wr = w.getBoundingClientRect();
      const deltas = Array.from(w.querySelectorAll('.gut-sticky-1')).map(g => Math.abs(g.getBoundingClientRect().left - wr.left));
      const maxDelta = Math.max(...deltas);
      const res = { scrollLeft: w.scrollLeft, overflow: w.scrollWidth - w.clientWidth, gutDelta: maxDelta };
      state.view = 'split'; renderDetail();
      return res;
    })()`);
    if (inlineHs.scrollLeft < 200 || inlineHs.overflow < 200 || inlineHs.gutDelta > 2) {
      throw new Error('inline horizontal scroll failed: ' + JSON.stringify(inlineHs));
    }
    console.log('  horizontal scrolling OK:', JSON.stringify(hsCheck), 'inline:', JSON.stringify(inlineHs));

    console.log('[3] Server dry-run via real button click...');
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${r1.review_id}?k=${info.token}&workbench=1&fresh=${Date.now()}` });
    await sleep(1200);
    const dryOk = await cdp.eval(`(async () => {
      document.getElementById('btnDryRun').click();
      for (let i=0; i<50; i++) {
        await new Promise(r => setTimeout(r, 100));
        const el = document.querySelector('.check-ok');
        if (el && el.textContent.includes('预演通过')) return el.textContent;
      }
      return 'NOT_PASSED: toasts=' + Array.from(document.querySelectorAll('.toast')).map(t => t.textContent).join(' | ') + ' checks=' + JSON.stringify(state.review && state.review.checks);
    })()`);
    if (typeof dryOk !== 'string' || !dryOk.includes('预演通过')) throw new Error('server dry-run did not pass in UI: ' + dryOk);
    console.log('  dry-run OK:', dryOk);
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '04_after_dry_run.png'));

    console.log('[4] Approve & commit review 1 via UI button clicks...');
    const commitOk = await cdp.eval(`(async () => {
      document.getElementById('btnApproveCommit').click();
      await new Promise(r => setTimeout(r, 200));
      const btn = document.getElementById('btnConfirmGo');
      if (!btn) return 'no modal confirm button';
      btn.click();
      for (let i=0; i<80; i++) {
        await new Promise(r => setTimeout(r, 100));
        if (state.review && state.review.state === 'committed') return state.review.commit_result;
      }
      return 'timeout waiting committed';
    })()`);
    if (typeof commitOk !== 'object') throw new Error('UI commit failed: ' + commitOk);
    console.log('  committed revision:', commitOk.revision);
    await sleep(300);
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '05_committed.png'));

    console.log('[5] Conflict merge review: resolve conflict + dark theme screenshot...');
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${r2.review_id}?k=${info.token}&workbench=1` });
    await sleep(1500);
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '06_merge_conflict_light.png'));
    fs.copyFileSync(path.join(shotsDir, '06_merge_conflict_light.png'), path.join(PROJ, 'docs', 'review_merge_conflict.png'));

    const resolveOk = await cdp.eval(`(async () => {
      const cf = state.review.files.find(f => f.conflicted);
      if (!cf) return 'no conflicted file found';
      await resolveConflictQuick(cf.id, 'source');
      await new Promise(r => setTimeout(r, 400));
      const nf = state.review.files.find(f => f.id === cf.id);
      return !nf.conflicted && nf.new_text.includes('trunk version');
    })()`);
    if (!resolveOk) throw new Error('conflict resolution in UI failed: ' + resolveOk);
    await cdp.eval(`document.documentElement.setAttribute('data-theme','dark'); renderDetail(); document.getElementById('mainPane').scrollTop = 0;`);
    await sleep(300);
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '07_conflict_resolved_dark.png'));
    fs.copyFileSync(path.join(shotsDir, '07_conflict_resolved_dark.png'), path.join(PROJ, 'docs', 'review_dark_resolved.png'));

    const leaked = await cdp.eval(`(() => { const t = document.documentElement.outerHTML; return t.indexOf(String.fromCharCode(102,105,108,101,58) + ':///') !== -1; })()`);
    if (leaked) throw new Error('screenshot DOM contains sensitive strings');

    console.log('[6] Read-only cross-branch compare review (branch_compare) ...');
    const r3 = runCli(dataDir, ['compare', trunkDir, releaseDir, '--review', '--no-open'], rootUrl);
    if (!String(r3.review_url || '').startsWith('file:///') || !String(r3.review_html_path || '').endsWith('.html') || !fs.existsSync(r3.review_html_path)) {
      throw new Error('branch_compare default review_url must point to the exported .html file: ' + JSON.stringify({ review_url: r3.review_url, review_html_path: r3.review_html_path }));
    }
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${r3.review_id}?k=${info.token}` });
    await sleep(1500);
    const roSimple = await cdp.eval(`(() => {
      const allText = document.body.innerText;
      const vis = el => el && getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 0;
      return {
        bundleMode: !!(state.bundle && state.bundle.readonly),
        noPending: !allText.includes('待审阅'),
        noApprove: !Array.from(document.querySelectorAll('button')).some(b => vis(b) && b.textContent.includes('批准')),
        hasCopyPrompt: !!document.getElementById('btnBundleCopyPrompt'),
      };
    })()`);
    if (!roSimple.bundleMode || !roSimple.noPending || !roSimple.noApprove || !roSimple.hasCopyPrompt) {
      throw new Error('default /r/<id> branch_compare must render simplified diff view: ' + JSON.stringify(roSimple));
    }
    await cdp.eval(`document.documentElement.setAttribute('data-theme','dark'); renderDetail();`);
    await sleep(80);
    await cleanDomForScreenshot();
    await cdp.eval(`document.getElementById('mainPane').scrollTop = 0;`);
    await cdp.screenshot(path.join(shotsDir, '08_branch_compare_readonly.png'));
    fs.copyFileSync(path.join(shotsDir, '08_branch_compare_readonly.png'), path.join(PROJ, 'docs', 'review_branch_compare.png'));
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${r3.review_id}?k=${info.token}&workbench=1` });
    await sleep(1500);
    const roCheck = await cdp.eval(`({
      readonlyBannerPresent: document.getElementById('bannerArea').innerText.includes('不会提交到 SVN'),
      hasApproveCommit: !!document.getElementById('btnApproveCommit'),
      hasApproveOnly: !!document.getElementById('btnApproveOnly'),
      hasDryRun: !!document.getElementById('btnDryRun'),
      hasEditCode: Array.from(document.querySelectorAll('button')).some(b => b.textContent.includes('修改代码')),
      hasCopySummary: typeof copyCompareSummaryForAgent === 'function',
    })`);
    if (!roCheck.readonlyBannerPresent || roCheck.hasApproveCommit || roCheck.hasApproveOnly || roCheck.hasDryRun || roCheck.hasEditCode || !roCheck.hasCopySummary) {
      throw new Error('branch_compare UI gate check failed: ' + JSON.stringify(roCheck));
    }
    console.log('  branch_compare read-only UI gates OK (simplified default screenshot + workbench opt-in gates)');

    console.log('UI BROWSER E2E CHECK PASSED! Screenshots in:', shotsDir);
  } finally {
    try { if (ws) ws.close(); } catch {}
    try { browser.kill(); } catch {}
    try { execFileSync(EXE, ['--data-dir', dataDir, 'review', 'server', 'stop'], { stdio: 'ignore' }); } catch {}
    await sleep(400);
    try { fs.rmSync(work, { recursive: true, force: true }); } catch {}
  }
}

main().catch(e => { console.error('UI CHECK FAILED:', e); process.exit(1); });
