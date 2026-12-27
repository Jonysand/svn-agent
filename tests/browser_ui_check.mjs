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
    await cdp.screenshot(path.join(shotsDir, '08_branch_compare_readonly.png'));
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
