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
  for (const name of ['file_helper.py', 'batch_manager.py', 'manifest_cache.py']) {
    ops.push({ action: 'put', path: `trunk/${name}`, content: baseContent });
    ops.push({ action: 'put', path: `branches/release/${name}`, content: baseContent });
  }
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
        if (typeof val !== 'string' || val.indexOf('file:') === -1) return val;
        const idx = val.indexOf('repo');
        return idx !== -1 ? demoRoot + val.slice(idx + 4) : demoRoot;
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

    console.log('[2] Load review detail (split diff, inline comments, inline edit)...');
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${r1.review_id}?k=${info.token}` });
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
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${rNav.review_id}?k=${info.token}` });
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
      const curRows = document.querySelectorAll('#fileCards tr.diff-current').length;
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
      if (!document.querySelector('#card-' + firstFid + ' tr.diff-current')) return 'no diff-current inside first card after expand';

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
      const inlineHighlighted = document.querySelectorAll('tr.diff-current').length;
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

    console.log('[3] Server dry-run via real button click...');
    const dryOk = await cdp.eval(`(async () => {
      document.getElementById('btnDryRun').click();
      for (let i=0; i<50; i++) {
        await new Promise(r => setTimeout(r, 100));
        const el = document.querySelector('.check-ok');
        if (el && el.textContent.includes('预演通过')) return el.textContent;
      }
      return null;
    })()`);
    if (!dryOk) throw new Error('server dry-run did not pass in UI');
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
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${r2.review_id}?k=${info.token}` });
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
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${info.port}/r/${r3.review_id}?k=${info.token}` });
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
    await cdp.eval(`document.documentElement.setAttribute('data-theme','dark'); state.dirtyForm = true; renderDetail();`);
    await cleanDomForScreenshot();
    await cdp.eval(`document.getElementById('mainPane').scrollTop = 0;`);
    await cdp.screenshot(path.join(shotsDir, '08_branch_compare_readonly.png'));
    fs.copyFileSync(path.join(shotsDir, '08_branch_compare_readonly.png'), path.join(PROJ, 'docs', 'review_branch_compare.png'));
    console.log('  branch_compare read-only UI gates OK');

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
