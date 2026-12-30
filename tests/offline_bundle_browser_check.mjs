// Offline self-contained HTML bundle browser E2E:
// Verifies file:// opening with NO review HTTP server running, diff rendering, diff navigation,
// SHA-256 self-verification, exporting a confirmed HTML via browser download (JS hash <-> Rust hash cross-check),
// and committing that exported HTML via a separate fresh CLI invocation.
// Safety: uses only a local temporary `svnadmin create` repository. Zero external network writes.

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

function runCli(args, dataDir, repoRoot) {
  const full = ['--compact', '--repo-root', repoRoot, '--data-dir', dataDir, ...args];
  const out = execFileSync(EXE, full, { encoding: 'utf8', timeout: 60000 });
  return JSON.parse(out);
}
const sleep = ms => new Promise(r => setTimeout(r, ms));

class CDP {
  constructor(ws) {
    this.ws = ws; this.id = 0; this.pending = new Map();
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
  async eval(expression) {
    const r = await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error('JS exception: ' + JSON.stringify(r.exceptionDetails));
    return r.result.value;
  }
}

async function main() {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'svn-offline-bundle-'));
  const dataDirA = path.join(work, 'session_A');
  const dataDirB = path.join(work, 'session_B_after_restart');
  const repoDir = path.join(work, 'repo');
  const downloadDir = path.join(work, 'downloads');
  fs.mkdirSync(downloadDir, { recursive: true });
  execFileSync('svnadmin', ['create', repoDir]);
  const rootUrl = pathToFileURL(repoDir).href;

  const baseA = 'def load_manifest(path):\n    with open(path) as f:\n        return f.read()\n\n' + Array.from({ length: 30 }, (_, i) => `VALUE_${i + 1} = ${i + 1}`).join('\n') + '\n';
  runCli(['call', 'commit', JSON.stringify({
    base_url: rootUrl, message: 'init',
    ops: [
      { action: 'mkdir', path: 'trunk' },
      { action: 'put', path: 'trunk/a.py', content: baseA },
      { action: 'put', path: 'trunk/b.py', content: 'X = 1\n' },
      { action: 'put', path: 'trunk/c.py', content: 'Y = 1\n' },
    ],
  })], dataDirA, rootUrl);

  const created = runCli([
    'review', 'create', '--kind', 'ops', '--base-url', rootUrl + '/trunk',
    '--title', '离线审阅包浏览器测试', '--message', 'Update manifest loader and configs',
    '--ops', JSON.stringify([
      { action: 'put', path: 'a.py', content: baseA.replace('return f.read()', 'return f.read().strip()  # trim newline') },
      { action: 'put', path: 'b.py', content: 'X = 2  # updated\n' },
      { action: 'put', path: 'c.py', content: 'Y = 999\n' },
    ]),
    '--no-open',
  ], dataDirA, rootUrl);
  const htmlPath = created.review_html_path;
  if (!htmlPath || !fs.existsSync(htmlPath)) throw new Error('review_html_path not generated: ' + JSON.stringify(created));
  console.log('[1] Created offline HTML bundle:', htmlPath);
  const serverInfoPath = path.join(dataDirA, 'review_server.json');
  console.log('  HTTP review server running for this data_dir:', fs.existsSync(serverInfoPath));

  const profileDir = path.join(work, 'browser_profile');
  const browser = spawn(BROWSER, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-extensions',
    '--remote-debugging-port=0', '--window-size=1680,1050',
    `--user-data-dir=${profileDir}`, 'about:blank',
  ], { stdio: 'ignore' });

  let ws;
  try {
    const portFile = path.join(profileDir, 'DevToolsActivePort');
    for (let i = 0; i < 100; i++) { if (fs.existsSync(portFile)) break; await sleep(100); }
    const debugPort = parseInt(fs.readFileSync(portFile, 'utf8').split('\n')[0].trim(), 10);
    const targets = await (await fetch(`http://127.0.0.1:${debugPort}/json/list`)).json();
    const page = targets.find(t => t.type === 'page');
    ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise((res, rej) => { ws.addEventListener('open', res); ws.addEventListener('error', rej); });
    const cdp = new CDP(ws);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Browser.setDownloadBehavior', { behavior: 'allow', downloadPath: downloadDir, eventsEnabled: true });

    const fileUrl = pathToFileURL(htmlPath).href;
    const netUrls = [];
    ws.addEventListener('message', ev => {
      const m = JSON.parse(ev.data);
      if (m.method === 'Network.requestWillBeSent') netUrls.push(m.params.request.url);
    });
    await cdp.send('Network.enable');
    await cdp.send('Page.navigate', { url: fileUrl });
    await sleep(1500);

    const check1 = await cdp.eval(`({
      isBundle: !!(state.bundle && state.bundle.selfVerified),
      protocol: location.protocol,
      title: document.getElementById('topTitle').textContent,
      filesCount: (state.review.files || []).length,
      hasSplitPanes: document.querySelectorAll('.split-panes').length,
      hasAddCommentButtonsVisible: Array.from(document.querySelectorAll('.add-comment-btn')).some(b => getComputedStyle(b).display !== 'none'),
      bannerText: document.getElementById('bannerArea').innerText.slice(0, 140),
      commitShaLine: (document.getElementById('bundleHashLine') || {}).textContent || '',
      diffTargetsCount: state.diffTargets.length,
    })`);
    console.log('  Offline file:// render check:', JSON.stringify(check1));
    if (!check1.isBundle || check1.protocol !== 'file:' || check1.filesCount !== 3 || check1.hasSplitPanes < 3) {
      throw new Error('offline bundle did not initialize correctly: ' + JSON.stringify(check1));
    }
    if (check1.hasAddCommentButtonsVisible) throw new Error('comment + buttons must be hidden in diff-only offline bundle');
    const nonFileNet = netUrls.filter(u => u.startsWith('http://') || u.startsWith('ws://'));
    if (nonFileNet.length) throw new Error('offline bundle made unexpected network requests: ' + JSON.stringify(nonFileNet));

    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'n', code: 'KeyN', windowsVirtualKeyCode: 78 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'n', code: 'KeyN', windowsVirtualKeyCode: 78 });
    await sleep(100);
    const diffIdxAfterN = await cdp.eval('state.diffIndex');
    if (diffIdxAfterN !== 0) throw new Error('n key did not navigate diff offline: ' + diffIdxAfterN);

    const exportInfo = await cdp.eval(`(async () => {
      // Programmatic API path for partial selection (UI itself is pure diff-only without checkboxes)
      state.review.files.forEach(f => { if (f.id !== 'f1') f.included = false; });
      state.review.message = 'Approved subset: a.py only by browser user';
      await new Promise(r => setTimeout(r, 80));
      const ok = exportConfirmedBundleHtml();
      return { ok, included: state.review.files.filter(f => f.included !== false).map(f => f.path), sha: state.review.commit_sha256 };
    })()`);
    console.log('  Browser user exported confirmed bundle:', JSON.stringify(exportInfo));
    if (!exportInfo.ok) throw new Error('exportConfirmedBundleHtml returned false');

    let exportedFile = null;
    for (let i = 0; i < 50; i++) {
      const files = fs.readdirSync(downloadDir).filter(f => f.endsWith('.html'));
      if (files.length) { exportedFile = path.join(downloadDir, files[0]); break; }
      await sleep(150);
    }
    if (!exportedFile) throw new Error('confirmed HTML was not downloaded to ' + downloadDir);
    console.log('  Exported file on disk:', exportedFile);

    await cdp.send('Page.navigate', { url: pathToFileURL(exportedFile).href });
    await sleep(1200);
    const check2 = await cdp.eval(`({
      selfVerified: state.bundle && state.bundle.selfVerified,
      included: state.review.files.filter(f => f.included !== false).map(f => f.id),
      message: state.review.message,
    })`);
    console.log('  Re-opened exported HTML in browser:', JSON.stringify(check2));
    if (!check2.selfVerified || check2.included.join(',') !== 'f1' || check2.message !== 'Approved subset: a.py only by browser user') {
      throw new Error('re-opened exported HTML did not preserve user selection & verify hash: ' + JSON.stringify(check2));
    }

    const commitRes = runCli([
      'call', 'review_commit', JSON.stringify({ review_file: exportedFile, approve_first: true }),
    ], dataDirB, rootUrl);
    console.log('  Rust committed browser-exported HTML (hash cross-verified!): revision', commitRes.revision);
    if (!commitRes.committed) throw new Error('commit of exported HTML failed: ' + JSON.stringify(commitRes));

    const aCat = runCli(['cat', rootUrl + '/trunk/a.py'], dataDirB, rootUrl);
    const bCat = runCli(['cat', rootUrl + '/trunk/b.py'], dataDirB, rootUrl);
    const cCat = runCli(['cat', rootUrl + '/trunk/c.py'], dataDirB, rootUrl);
    if (!aCat.content.includes('.strip()')) throw new Error('a.py not committed');
    if (!bCat.content.includes('X = 1')) throw new Error('b.py should NOT be committed (unchecked in browser)');
    if (!cCat.content.includes('Y = 1')) throw new Error('c.py should NOT be committed (unchecked in browser)');

    await cdp.send('Page.navigate', { url: pathToFileURL(exportedFile).href + '?after_commit=1' });
    await sleep(1200);
    const afterCommitView = await cdp.eval(`({
      selfVerified: state.bundle && state.bundle.selfVerified,
      stateLabel: state.review && state.review.state,
    })`);
    console.log('  Committed HTML re-opened offline:', JSON.stringify(afterCommitView));
    if (!afterCommitView.selfVerified) throw new Error('receipt-stamped HTML failed hash self-check on reopen!');

    console.log('ALL OFFLINE HTML BUNDLE BROWSER E2E TESTS PASSED!');
  } finally {
    try { if (ws) ws.close(); } catch {}
    try { browser.kill(); } catch {}
    await sleep(400);
    try { fs.rmSync(work, { recursive: true, force: true }); } catch {}
  }
}

main().catch(e => { console.error('OFFLINE BUNDLE BROWSER CHECK FAILED:', e); process.exit(1); });
