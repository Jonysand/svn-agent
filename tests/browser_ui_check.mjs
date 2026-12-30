import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn, execFileSync } from 'node:child_process';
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

function fileUrl(p) { return pathToFileURL(p).href; }

async function main() {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'svn-ui-check-'));
  const dataDir = path.join(work, 'data');
  const repoDir = path.join(work, 'repo');
  const shotsDir = path.join(PROJ, 'target', 'ui_screenshots');
  fs.mkdirSync(shotsDir, { recursive: true });
  fs.mkdirSync(dataDir, { recursive: true });
  execFileSync('svnadmin', ['create', repoDir]);
  const rootUrl = pathToFileURL(repoDir).href;

  const baseContent = [
    '"""Batch manifest helper for demo project."""', '',
    'def load_batch_manifest(path):',
    '    with open(path, "r", encoding="utf-8") as f:',
    '        return f.read()', '',
    'def reconcile_batch_items(items, cache):',
    '    result = []',
    '    for item in items:',
    '        if item not in cache:',
    '            result.append(item)',
    '    return len(result)',
  ].join('\n') + '\n';
  const editedContent = baseContent.replace('        return f.read()', '        return f.read().strip()  # trim trailing newline');
  runCli(dataDir, ['call', 'commit', JSON.stringify({
    base_url: rootUrl, message: 'seed trunk',
    ops: [
      { action: 'mkdir', path: 'trunk' },
      { action: 'mkdir', path: 'branches' },
      { action: 'mkdir', path: 'branches/release' },
      { action: 'put', path: 'trunk/manifest_cache.py', content: baseContent },
      { action: 'put', path: 'branches/release/manifest_cache.py', content: baseContent },
      { action: 'put', path: 'trunk/wide_config_table.py', content: Array.from({ length: 25 }, (_, i) => `CONFIG_KEY_${i} = "prefix_segment_alpha_beta_gamma_delta_${'x'.repeat(120)}_${i}"`).join('\n') + '\n' },
    ],
  })], rootUrl);
  // Ensure branches/release exists via root-level ops
  runCli(dataDir, ['call', 'commit', JSON.stringify({
    base_url: rootUrl, message: 'add wide table to release',
    ops: [{ action: 'put', path: 'branches/release/wide_config_table.py', content: Array.from({ length: 25 }, (_, i) => `CONFIG_KEY_${i} = "prefix_segment_alpha_beta_gamma_delta_${'x'.repeat(120)}_${i}"`).join('\n') + '\n' }],
  })], rootUrl);

  const r1 = runCli(dataDir, ['call', 'review_create', JSON.stringify({
    kind: 'ops', base_url: rootUrl + '/trunk', title: '优化清单加载与超宽配置表核对',
    message: 'Refine batch manifest loading and retry policy', open: false,
    ops: [
      { action: 'put', path: 'manifest_cache.py', content: editedContent.replace('    return len(result)', '    return result') },
      { action: 'put', path: 'wide_config_table.py', content: Array.from({ length: 25 }, (_, i) => `CONFIG_KEY_${i} = "prefix_segment_ALPHA_MODIFIED_gamma_delta_${'x'.repeat(140)}_${i}"`).join('\n') + '\n' },
    ],
  })], rootUrl);

  const rNav = runCli(dataDir, ['call', 'review_create', JSON.stringify({
    kind: 'ops', base_url: rootUrl + '/trunk', title: '多文件多变更块审阅示例',
    message: 'Refine batch scheduling and retry policy', open: false,
    ops: Array.from({ length: 6 }, (_, i) => ({ action: 'put', path: `file_${i}.py`, content: Array.from({ length: 30 }, (_, l) => l === (i % 25 + 2) ? `val_${l} = "changed_${i}"` : `val_${l} = ${l}`).join('\n') + '\n' })),
  })], rootUrl);

  const profileDir = path.join(work, 'browser_profile');
  const browser = spawn(BROWSER, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-extensions',
    '--remote-debugging-port=0', '--window-size=1680,1050', `--user-data-dir=${profileDir}`, 'about:blank',
  ], { stdio: 'ignore' });
  const debugPortFile = path.join(profileDir, 'DevToolsActivePort');
  const getPort = () => fs.existsSync(debugPortFile) ? parseInt(fs.readFileSync(debugPortFile, 'utf8').split('\n')[0].trim(), 10) : null;

  let ws;
  const errs = [];
  try {
    await waitPort(getPort);
    const targets = await (await fetch(`http://127.0.0.1:${getPort()}/json/list`)).json();
    ws = new WebSocket(targets.find(t => t.type === 'page').webSocketDebuggerUrl);
    await new Promise((res, rej) => { ws.addEventListener('open', res); ws.addEventListener('error', rej); });
    const cdp = new CDP(ws);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1680, height: 1050, deviceScaleFactor: 1, mobile: false });
    ws.addEventListener('message', ev => {
      const m = JSON.parse(ev.data);
      if (m.method === 'Runtime.exceptionThrown') errs.push(JSON.stringify(m.params).slice(0, 300));
    });

    const cleanDomForScreenshot = async () => {
      await cdp.eval(`(() => {
        const demoRoot = 'https://svn.example.com/demo';
        const clean = s => {
          if (typeof s !== 'string') return s;
          const i = s.indexOf('/repo/');
          return i >= 0 ? demoRoot + s.slice(i + 5) : s.replace(/^file:\\/\\/.*?(?=\\s|$|→)/, demoRoot);
        };
        if (typeof state !== 'undefined' && state.review) {
          state.review.base_url = clean(state.review.base_url);
          state.review.dst_url = clean(state.review.dst_url);
          state.review.url1 = clean(state.review.url1);
          state.review.url2 = clean(state.review.url2);
          if (state.review.extra) {
            state.review.extra.url1 = clean(state.review.extra.url1);
            state.review.extra.url2 = clean(state.review.extra.url2);
          }
          state.review.files = (state.review.files || []).map(f => Object.assign({}, f, { url: clean(f.url), bundle_file_path: '' }));
          renderDetail();
        }
        document.querySelectorAll('#toastWrap .toast').forEach(el => el.remove());
        const txtEls = Array.from(document.querySelectorAll('#bannerArea *, #sideRight *, .bundle-context-bar *'));
        for (const el of txtEls) {
          if (el.children.length === 0 && el.textContent.includes('file:')) el.textContent = clean(el.textContent);
        }
      })()`);
    };

    console.log('[1] Simplified file:// HTML review renders pure diff with zero server...');
    await cdp.send('Page.navigate', { url: fileUrl(r1.review_html_path) });
    await sleep(1200);
    const initCheck = await cdp.eval(`({
      isBundle: !!(state.bundle && state.bundle.selfVerified),
      protocol: location.protocol,
      files: state.review.files.length,
      splitPanes: document.querySelectorAll('.split-panes').length,
      wordSpans: document.querySelectorAll('span.word-add, span.word-del').length,
      noApproveBtns: !Array.from(document.querySelectorAll('button')).some(b => b.textContent.includes('批准')),
      noFetchApi: typeof api === 'undefined',
      noPendingText: !document.body.innerText.includes('待审阅'),
    })`);
    console.log(' ', JSON.stringify(initCheck));
    if (!initCheck.isBundle || initCheck.protocol !== 'file:' || !initCheck.noApproveBtns || !initCheck.noFetchApi || !initCheck.noPendingText || initCheck.wordSpans < 2) {
      throw new Error('offline HTML initial check failed');
    }
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '02_split_diff.png'));
    if (process.env.UPDATE_DOCS_SCREENSHOTS === '1') fs.copyFileSync(path.join(shotsDir, '02_split_diff.png'), path.join(PROJ, 'docs', 'review_split_diff.png'));

    console.log('[2] Font settings (default 14px, yahei/SF Mono, switch, persistence)...');
    const fontCheck = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      const table = document.querySelector('.diff-table');
      const before = { rootPx: parseFloat(getComputedStyle(document.documentElement).fontSize), tablePx: parseFloat(getComputedStyle(table).fontSize), font: getComputedStyle(table).fontFamily, label: document.getElementById('btnFontLabel').textContent };
      document.getElementById('btnFontSettings').click(); await sleep(50);
      const popOpen = document.getElementById('fontPopover').classList.contains('show');
      document.getElementById('btnFontPlus').click();
      const afterPlus = getComputedStyle(table).fontSize;
      document.querySelector('#fontPresetList .font-opt[data-preset="consolas"]').click();
      const consolasFont = getComputedStyle(table).fontFamily;
      document.getElementById('btnFontReset').click(); await sleep(30);
      const afterReset = getComputedStyle(table).fontSize;
      closeFontPopover();
      return { before, popOpen, afterPlus, consolasFont, afterReset };
    })()`);
    console.log(' ', JSON.stringify(fontCheck));
    if (fontCheck.before.rootPx !== 14 || fontCheck.before.tablePx !== 14 || fontCheck.before.label !== '14px' || !fontCheck.popOpen || fontCheck.afterPlus !== '15px' || fontCheck.afterReset !== '14px' || fontCheck.consolasFont.indexOf('Consolas') === -1) {
      throw new Error('font controls failed: ' + JSON.stringify(fontCheck));
    }
    await cdp.eval(`document.getElementById('fontPopover').classList.add('show'); renderFontPresetList();`);
    await sleep(100);
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '09_font_popover.png'));
    if (process.env.UPDATE_DOCS_SCREENSHOTS === '1') fs.copyFileSync(path.join(shotsDir, '09_font_popover.png'), path.join(PROJ, 'docs', 'review_font_settings.png'));
    await cdp.eval(`closeFontPopover();`);

    console.log('[3] Diff navigation (buttons, shortcuts, cross-file wrap)...');
    await cdp.send('Page.navigate', { url: fileUrl(rNav.review_html_path) });
    await sleep(1000);
    const navRes = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      const total = state.diffTargets.length;
      document.getElementById('btnNextDiff').click(); await sleep(40);
      const afterNext = state.diffIndex;
      document.getElementById('btnPrevDiff').click(); await sleep(40);
      const afterPrev = state.diffIndex;
      goToDiffTarget(total - 1, { scroll: false });
      nextDiff();
      await sleep(40);
      const afterWrap = state.diffIndex;
      state.view = 'inline'; renderDetail(); await sleep(60);
      const inlineTables = document.querySelectorAll('.diff-inline').length;
      state.view = 'split'; renderDetail();
      return { total, afterNext, afterPrev, afterWrap, inlineTables };
    })()`);
    console.log(' ', JSON.stringify(navRes));
    if (navRes.total < 6 || navRes.afterNext !== 0 || navRes.afterPrev !== 0 && navRes.afterPrev === navRes.afterNext || navRes.afterWrap !== 0 || navRes.inlineTables !== 6) {
      throw new Error('diff nav failed: ' + JSON.stringify(navRes));
    }

    console.log('[4] Horizontal scroll (independent panes + linked sync + inline)...');
    await cdp.send('Page.navigate', { url: fileUrl(r1.review_html_path) });
    await sleep(1000);
    const hsCheck = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      state.view = 'split'; state.wrap = false; state.syncHScroll = true;
      document.getElementById('chkWrap').checked = false; document.getElementById('chkSyncHScroll').checked = true;
      renderDetail(); await sleep(80);
      const findCard = () => Array.from(document.querySelectorAll('.file-card')).find(c => c.querySelector('.fc-path') && c.querySelector('.fc-path').textContent.includes('wide_config_table.py'));
      const paneA1 = findCard().querySelector('.split-pane.pane-a');
      const paneB1 = findCard().querySelector('.split-pane.pane-b');
      const overflowA = paneA1.scrollWidth - paneA1.clientWidth;
      paneA1.scrollLeft = 250;
      paneA1.dispatchEvent(new Event('scroll', { bubbles: false }));
      await sleep(100);
      const aLeft = paneA1.scrollLeft, bLeft = paneB1.scrollLeft;
      state.view = 'inline'; renderDetail(); await sleep(80);
      const iw = findCard().querySelector('.diff-wrap.inline-wrap');
      iw.scrollLeft = 300; await sleep(50);
      const inlineScroll = iw.scrollLeft;
      state.view = 'split'; renderDetail();
      return { overflowA, aLeft, bLeft, inlineScroll };
    })()`);
    console.log(' ', JSON.stringify(hsCheck));
    if (hsCheck.overflowA < 200 || hsCheck.aLeft < 200 || hsCheck.bLeft < 100 || hsCheck.inlineScroll < 200) throw new Error('horizontal scroll failed');
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '10_horizontal_scrolled_split.png'));
    if (process.env.UPDATE_DOCS_SCREENSHOTS === '1') fs.copyFileSync(path.join(shotsDir, '10_horizontal_scrolled_split.png'), path.join(PROJ, 'docs', 'review_horizontal_scroll.png'));

    console.log('[5] Cross-branch branch_compare read-only HTML & CLI commit flow...');
    const trunkDir = rootUrl + '/trunk';
    const relDir = rootUrl + '/branches/release';
    runCli(dataDir, ['call', 'commit', JSON.stringify({
      base_url: rootUrl, message: 'release branch divergence for compare test',
      ops: [{ action: 'put', path: 'branches/release/manifest_cache.py', content: baseContent.replace('        if item not in cache:', '        if cache.get(item) is None:') }],
    })], rootUrl);
    const r3 = runCli(dataDir, ['compare', trunkDir, relDir, '--review', '--no-open'], rootUrl);
    await cdp.send('Page.navigate', { url: fileUrl(r3.review_html_path) });
    await sleep(1200);
    const roCheck = await cdp.eval(`({
      readonly: !!(state.bundle && state.bundle.readonly && state.review.readonly),
      copyLabel: document.getElementById('btnBundleCopyPrompt')?.textContent,
      noPending: !document.body.innerText.includes('待审阅'),
      noApprove: !Array.from(document.querySelectorAll('button')).some(b => b.textContent.includes('批准')),
      cards: document.querySelectorAll('#fileCards .file-card').length,
    })`);
    console.log(' ', JSON.stringify(roCheck));
    if (!roCheck.readonly || roCheck.copyLabel !== '复制差异说明给 Agent' || !roCheck.noPending || !roCheck.noApprove || roCheck.cards < 1) throw new Error('branch_compare UI check failed');
    await cdp.eval(`document.documentElement.setAttribute('data-theme','dark'); renderDetail();`);
    await sleep(80);
    await cleanDomForScreenshot();
    await cdp.screenshot(path.join(shotsDir, '08_branch_compare_readonly.png'));
    if (process.env.UPDATE_DOCS_SCREENSHOTS === '1') fs.copyFileSync(path.join(shotsDir, '08_branch_compare_readonly.png'), path.join(PROJ, 'docs', 'review_branch_compare.png'));

    if (errs.length) throw new Error('Runtime exceptions occurred: ' + errs.join(' || '));
    console.log('ALL OFFLINE HTML UI BROWSER E2E CHECKS PASSED!');
  } finally {
    try { if (ws) ws.close(); } catch {}
    try { browser.kill(); } catch {}
    await sleep(400);
    try { fs.rmSync(work, { recursive: true, force: true }); } catch {}
  }
}

main().catch(e => { console.error('UI CHECK FAILED:', e); process.exit(1); });
