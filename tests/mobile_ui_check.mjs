// Mobile viewport & touch E2E for self-contained offline review HTML bundles.
// Uses Chromium CDP device metrics + touch emulation (iPhone portrait 390x844, landscape 844x390, narrow Android 360x740)
// on local `file://` bundles produced from a temporary local `svnadmin create` repository. Zero remote writes.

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
const sleep = ms => new Promise(r => setTimeout(r, ms));

const IPHONE_UA = 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1';

function runCli(args, dataDir, repoRoot) {
  return JSON.parse(execFileSync(EXE, ['--compact', '--repo-root', repoRoot, '--data-dir', dataDir, ...args], { encoding: 'utf8', timeout: 60000 }));
}

class CDP {
  constructor(ws) {
    this.ws = ws; this.id = 0; this.pending = new Map();
    ws.addEventListener('message', ev => {
      const m = JSON.parse(ev.data);
      if (m.id && this.pending.has(m.id)) {
        const { resolve, reject } = this.pending.get(m.id);
        this.pending.delete(m.id);
        if (m.error) reject(new Error(JSON.stringify(m.error)));
        else resolve(m.result);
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
  async screenshot(file) {
    const r = await this.send('Page.captureScreenshot', { format: 'png' });
    fs.writeFileSync(file, Buffer.from(r.data, 'base64'));
  }
}

async function emulateDevice(cdp, width, height, ua = IPHONE_UA, touch = true) {
  await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 2, mobile: width < 900 });
  await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: touch, maxTouchPoints: 5 });
  if (ua) await cdp.send('Emulation.setUserAgentOverride', { userAgent: ua });
}

function fileUrl(p) { return pathToFileURL(p).href; }

async function main() {
  if (!fs.existsSync(BROWSER)) { console.log('SKIP: no Edge/Chrome installed'); return; }
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'svn-mobile-ui-'));
  const dataDir = path.join(work, 'data');
  const repoDir = path.join(work, 'repo');
  const shotsDir = path.join(PROJ, 'target', 'ui_screenshots');
  fs.mkdirSync(shotsDir, { recursive: true });
  execFileSync('svnadmin', ['create', repoDir]);
  const rootUrl = pathToFileURL(repoDir).href;

  const mkLines = (tag, count = 110) => Array.from({ length: count }, (_, i) =>
    i === 0 ? `"""${tag} module"""` :
    (i % 17 === 0 ? `${tag}_CONFIG_${i} = "very_long_configuration_value_for_mobile_horizontal_scroll_${'abcdef0123456789'.repeat(3)}_${i}"` :
    `    result_${i} = compute_${tag}(item_${i}, option_flag_${i % 3})`)).join('\n') + '\n';

  const seedOps = [
    { action: 'mkdir', path: 'trunk' },
    { action: 'put', path: 'trunk/loader_service.py', content: mkLines('loader', 110) },
    { action: 'put', path: 'trunk/network_retry_policy.py', content: mkLines('retry', 110) },
    { action: 'put', path: 'trunk/visibility_cube_streaming_cache_manager.py', content: mkLines('pvs', 110) },
  ];
  runCli(['call', 'commit', JSON.stringify({ base_url: rootUrl, message: 'init', ops: seedOps })], dataDir, rootUrl);

  const editContent = (tag) => {
    let s = mkLines(tag, 110);
    for (const ln of [25, 45, 65, 95]) {
      s = s.replace(`    result_${ln} = compute_${tag}(item_${ln}, option_flag_${ln % 3})`,
        `    result_${ln} = compute_${tag}_v2(item_${ln}, option_flag_${ln % 3}, enable_mobile_fast_path=True)`);
    }
    return s;
  };

  const created = runCli(['review', 'create', '--kind', 'ops', '--base-url', rootUrl + '/trunk',
    '--title', 'Mobile review layout verification bundle',
    '--message', 'Optimize VisibilityCube streaming cache and retry policy',
    '--ops', JSON.stringify([
      { action: 'put', path: 'loader_service.py', content: editContent('loader') },
      { action: 'put', path: 'network_retry_policy.py', content: editContent('retry') },
      { action: 'put', path: 'visibility_cube_streaming_cache_manager.py', content: editContent('pvs') },
    ]), '--no-open'], dataDir, rootUrl);
  const htmlPath = created.review_html_path;

  const profileDir = path.join(work, 'profile');
  const browser = spawn(BROWSER, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-extensions',
    '--remote-debugging-port=0', '--window-size=900,1000', `--user-data-dir=${profileDir}`, 'about:blank',
  ], { stdio: 'ignore' });

  let ws;
  const errs = [];
  try {
    const pf = path.join(profileDir, 'DevToolsActivePort');
    for (let i = 0; i < 100; i++) { if (fs.existsSync(pf)) break; await sleep(100); }
    const debugPort = parseInt(fs.readFileSync(pf, 'utf8').split('\n')[0].trim(), 10);
    const targets = await (await fetch(`http://127.0.0.1:${debugPort}/json/list`)).json();
    ws = new WebSocket(targets.find(t => t.type === 'page').webSocketDebuggerUrl);
    await new Promise((res, rej) => { ws.addEventListener('open', res); ws.addEventListener('error', rej); });
    const cdp = new CDP(ws);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    ws.addEventListener('message', ev => {
      const m = JSON.parse(ev.data);
      if (m.method === 'Runtime.exceptionThrown') errs.push(JSON.stringify(m.params.exceptionDetails).slice(0, 400));
    });

    await emulateDevice(cdp, 390, 844);
    await cdp.send('Page.navigate', { url: fileUrl(htmlPath) });
    await sleep(1400);

    console.log('[1] iPhone portrait (390x844, touch, iOS Safari UA) initial layout & defaults...');
    const p1 = await cdp.eval(`(() => {
      const vis = el => !!el && getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 5;
      const meta = document.querySelector('meta[name="viewport"]').content;
      const topBtns = Array.from(document.querySelectorAll('.topbar button')).filter(vis).map(b => {
        const r = b.getBoundingClientRect();
        return { id: b.id, left: Math.round(r.left), right: Math.round(r.right), h: Math.round(r.height) };
      });
      const g1 = document.querySelector('.gut-sticky-1').getBoundingClientRect();
      const g2 = document.querySelector('.gut-sticky-2').getBoundingClientRect();
      const gs = document.querySelector('.sign-sticky').getBoundingClientRect();
      const floatBar = document.getElementById('diffNavFloating');
      const fr = floatBar.getBoundingClientRect();
      return {
        viewportMeta: meta,
        innerWidth: window.innerWidth,
        docScrollW: document.documentElement.scrollWidth,
        bodyScrollW: document.body.scrollWidth,
        mainScrollW: document.getElementById('mainPane').scrollWidth,
        view: state.view,
        wrap: state.wrap,
        leftHidden: document.getElementById('layout').classList.contains('hide-left'),
        rightHidden: document.getElementById('layout').classList.contains('hide-right'),
        sbLVisible: vis(document.querySelector('.sidebar-left')),
        sbRVisible: vis(document.getElementById('sideRight')),
        fontPreset: fontPrefs.preset,
        fontPx: getComputedStyle(document.querySelector('.diff-table')).fontSize,
        topBtns,
        gutters: { g1w: Math.round(g1.width), g2left: Math.round(g2.left - g1.left), g2w: Math.round(g2.width), gsLeft: Math.round(gs.left - g1.left), gsRight: Math.round(gs.right - g1.left) },
        floatBarVisible: vis(floatBar),
        floatBarBox: { left: Math.round(fr.left), right: Math.round(fr.right), bottom: Math.round(fr.bottom), top: Math.round(fr.top) },
        searchFontPx: getComputedStyle(document.getElementById('fileSearch')).fontSize,
      };
    })()`);
    console.log(' ', JSON.stringify(p1));
    if (!p1.viewportMeta.includes('viewport-fit=cover')) throw new Error('viewport-fit=cover missing');
    if (p1.docScrollW > p1.innerWidth || p1.bodyScrollW > p1.innerWidth || p1.mainScrollW > p1.innerWidth) throw new Error('horizontal page overflow on portrait');
    const leftBtnTxt = await cdp.eval(`document.getElementById('btnToggleLeft').textContent.replace(/\\s+/g, ' ').trim()`);
    if (leftBtnTxt !== '文件') throw new Error('left button label duplicated/wrong: ' + leftBtnTxt);
    if (p1.view !== 'inline' || p1.wrap !== true) throw new Error('touch mobile default should be inline + wrap: ' + JSON.stringify(p1));
    if (!p1.leftHidden || !p1.rightHidden || p1.sbLVisible || p1.sbRVisible) throw new Error('mobile drawers must start closed');
    if (p1.fontPreset !== 'system-mono' || p1.fontPx !== '14px') throw new Error('mobile font default wrong: ' + JSON.stringify(p1));
    if (p1.topBtns.some(b => b.left < 0 || b.right > p1.innerWidth + 1)) throw new Error('topbar button out of viewport: ' + JSON.stringify(p1.topBtns));
    const g = p1.gutters;
    if (g.g1w !== 32 || g.g2left < 31.5 || g.g2left > 32.5 || g.gsLeft < 63.5 || g.gsLeft > 64.5 || g.gsRight > 83) throw new Error('sticky gutters overlap or wrong width: ' + JSON.stringify(g));
    if (!p1.floatBarVisible || p1.floatBarBox.left < 0 || p1.floatBarBox.right > p1.innerWidth || p1.floatBarBox.bottom > 845) throw new Error('floating nav bar misplaced: ' + JSON.stringify(p1.floatBarBox));
    if (parseFloat(p1.searchFontPx) < 16) throw new Error('search input < 16px would auto-zoom iOS Safari');

    await cdp.eval(`(() => {
      state.diffIndex = -1; state.lastDiffKey = null; renderDiffNavigation();
      document.getElementById('mainPane').scrollTop = 0;
      const u = document.querySelector('.bundle-url'); if (u) u.textContent = 'https://svn.example.com/demo/branches/mobile/trunk';
    })()`);
    await sleep(400);
    await cdp.screenshot(path.join(shotsDir, 'mobile_top.png'));

    console.log('[2] Floating diff prev/next, manual scroll counter sync (no exceptions), wrap & split view gutters...');
    const nav2 = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      const counter = () => document.getElementById('diffNavCounterFloat').textContent.trim();
      const seq = [];
      document.getElementById('btnNextDiffFloat').click(); await sleep(120);
      seq.push({ step: 'next1', idx: state.diffIndex, text: counter() });
      document.getElementById('btnNextDiffFloat').click(); await sleep(120);
      seq.push({ step: 'next2', idx: state.diffIndex, text: counter() });
      document.getElementById('btnPrevDiffFloat').click(); await sleep(120);
      seq.push({ step: 'prev1', idx: state.diffIndex, text: counter() });
      const mp = document.getElementById('mainPane');
      mp.scrollTop = mp.scrollHeight;
      mp.dispatchEvent(new Event('scroll'));
      await sleep(260);
      seq.push({ step: 'after-manual-scroll-bottom', idx: state.diffIndex, counterText: counter(), targets: state.diffTargets.length });
      document.getElementById('chkWrap').click(); await sleep(120);
      document.querySelector('#viewSeg button[data-v="split"]').click(); await sleep(160);
      const card = document.querySelector('.file-card');
      const pa = card.querySelector('.pane-a');
      const paG = pa.querySelector('.split-gut-sticky').getBoundingClientRect();
      const paS = pa.querySelector('.split-sign-sticky').getBoundingClientRect();
      const paScrollable = pa.scrollWidth > pa.clientWidth + 2;
      pa.scrollLeft = 200; await sleep(60);
      const paScrollLeft = pa.scrollLeft;
      return { seq, split: { stateView: state.view, wrap: state.wrap, sgutW: Math.round(paG.width), signLeft: Math.round(paS.left - paG.left), signW: Math.round(paS.width), paScrollable, paScrollLeft } };
    })()`);
    console.log(' ', JSON.stringify(nav2));
    if (nav2.seq[0].idx !== 0 || nav2.seq[1].idx !== 1 || nav2.seq[2].idx !== 0) throw new Error('floating diff nav order wrong: ' + JSON.stringify(nav2.seq));
    if (nav2.seq[3].idx < 0 || nav2.seq[3].counterText !== (nav2.seq[3].idx + 1) + ' / ' + nav2.seq[3].targets) throw new Error('manual scroll did not sync diff counter: ' + JSON.stringify(nav2.seq[3]));
    if (nav2.split.stateView !== 'split' || nav2.split.wrap !== false) throw new Error('split/wrap switch failed on mobile');
    if (nav2.split.sgutW !== 32 || Math.abs(nav2.split.signLeft - 32) > 1 || nav2.split.signW !== 18) throw new Error('split sticky gutter offsets wrong: ' + JSON.stringify(nav2.split));
    if (!nav2.split.paScrollable || nav2.split.paScrollLeft <= 0) throw new Error('long line horizontal scroll not working on mobile: ' + JSON.stringify(nav2.split));

    await cdp.eval(`(() => {
      localStorage.removeItem('svnAgentView'); localStorage.removeItem('svnAgentWrap');
      state.view = 'inline'; state.wrap = true; renderDetail();
      goToDiffTarget(1, { scroll: true, flash: false, notifyWrap: false });
      const u = document.querySelector('.bundle-url'); if (u) u.textContent = 'https://svn.example.com/demo/branches/mobile/trunk';
    })()`);
    await sleep(500);
    await cdp.screenshot(path.join(shotsDir, 'mobile_portrait.png'));
    if (process.env.UPDATE_DOCS_SCREENSHOTS === '1') fs.copyFileSync(path.join(shotsDir, 'mobile_top.png'), path.join(PROJ, 'docs', 'review_mobile.png'));

    console.log('[3] Drawers: open/close, backdrop, swipe-close, tap file auto-close, font sheet & modal fit...');
    const drawer3 = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      const vis = el => getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 20;
      const out = {};
      const sbL = document.querySelector('.sidebar-left');
      const sbR = document.getElementById('sideRight');
      const bd = document.getElementById('drawerBackdrop');

      document.getElementById('btnToggleLeft').click(); await sleep(60);
      out.leftOpened = { vis: vis(sbL), bd: bd.classList.contains('show'), txt: document.getElementById('btnToggleLeft').textContent.trim() };
      sbL.dispatchEvent(new TouchEvent('touchstart', { touches: [new Touch({ identifier: 1, target: sbL, clientX: 240, clientY: 300 })], bubbles: true }));
      sbL.dispatchEvent(new TouchEvent('touchmove', { touches: [new Touch({ identifier: 1, target: sbL, clientX: 60, clientY: 305 })], bubbles: true }));
      sbL.dispatchEvent(new TouchEvent('touchend', { bubbles: true }));
      await sleep(60);
      out.swipeClosed = !vis(sbL);

      document.getElementById('btnToggleLeft').click(); await sleep(60);
      const secondItem = document.querySelectorAll('#fileList .file-item')[1];
      const expectedFid = secondItem.dataset.fid;
      secondItem.click(); await sleep(100);
      out.tapFile = { autoClosed: !vis(sbL), activeFid: state.activeFileId, expectedFid };

      document.getElementById('btnToggleRight').click(); await sleep(60);
      out.rightOpened = { vis: vis(sbR), leftAutoClosed: !vis(sbL) };
      document.getElementById('btnToggleRight').click(); await sleep(60);
      out.rightClosedAgain = !vis(sbR);

      document.getElementById('btnFontSettings').click(); await sleep(60);
      const pop = document.getElementById('fontPopover');
      const pr = pop.getBoundingClientRect();
      out.fontPopover = { open: pop.classList.contains('show'), left: Math.round(pr.left), right: Math.round(pr.right), bottom: Math.round(pr.bottom), h: Math.round(pr.height), vw: window.innerWidth, vh: window.innerHeight };
      document.getElementById('btnFontClose').click(); await sleep(40);

      out.mobilePromptViaState = (() => {
        try { Object.defineProperty(navigator, 'clipboard', { value: { writeText: (t) => { window.__lastCopied = t; return Promise.resolve(); } }, configurable: true }); } catch (_) {}
        copyBundleAgentPrompt();
        const t = window.__lastCopied || '';
        const cpBtn = document.getElementById('btnBundleCopyPath');
        return { hasReviewId: t.indexOf('review_id：' + state.review.id) !== -1, hasExpectSha: t.indexOf('expected_content_sha256=') !== -1, noSandboxPath: t.indexOf('HTML 文件路径：C:') === -1, shortBtnLabel: cpBtn ? cpBtn.getAttribute('data-short') : '', fullText: cpBtn ? cpBtn.textContent.trim() : '' };
      })();

      try { Object.defineProperty(navigator, 'clipboard', { value: undefined, configurable: true }); } catch (_) {}
      document.getElementById('btnBundleCopyPrompt').click(); await sleep(120);
      const mask = document.getElementById('modalMask');
      const m = document.getElementById('modalBody').getBoundingClientRect();
      const ta = document.getElementById('bundleCopyTextarea');
      out.modal = { show: mask.classList.contains('show'), left: Math.round(m.left), right: Math.round(m.right), vw: window.innerWidth, hasCopyAgain: !!document.getElementById('btnModalCopyAgain'), selectedLen: ta ? (ta.selectionEnd - ta.selectionStart) : 0, valLen: ta ? ta.value.length : 0 };
      mask.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      await sleep(30);
      out.backdropClosedModal = !mask.classList.contains('show');
      return out;
    })()`);
    console.log(' ', JSON.stringify(drawer3));
    if (!drawer3.leftOpened.vis || !drawer3.leftOpened.bd) throw new Error('left drawer open failed');
    if (!drawer3.swipeClosed) throw new Error('swipe-to-close on left drawer failed');
    if (!drawer3.tapFile.autoClosed || drawer3.tapFile.activeFid !== drawer3.tapFile.expectedFid) throw new Error('tap file auto-close failed: ' + JSON.stringify(drawer3.tapFile));
    if (!drawer3.rightOpened.vis || !drawer3.rightOpened.leftAutoClosed || !drawer3.rightClosedAgain) throw new Error('right drawer toggle/mutual exclusion failed');
    const fp = drawer3.fontPopover;
    if (!fp.open || fp.left < 0 || fp.right > fp.vw + 1 || fp.bottom > fp.vh + 1) throw new Error('font popover overflows mobile viewport: ' + JSON.stringify(fp));
    if (!drawer3.modal.show || drawer3.modal.left < 0 || drawer3.modal.right > drawer3.modal.vw + 1 || !drawer3.modal.hasCopyAgain || drawer3.modal.selectedLen !== drawer3.modal.valLen || drawer3.modal.valLen === 0) {
      throw new Error('copy modal mobile fit/selection failed: ' + JSON.stringify(drawer3.modal));
    }
    if (!drawer3.backdropClosedModal) throw new Error('modal backdrop tap did not close modal');
    if (!drawer3.mobilePromptViaState.hasReviewId || !drawer3.mobilePromptViaState.hasExpectSha || !drawer3.mobilePromptViaState.noSandboxPath || drawer3.mobilePromptViaState.shortBtnLabel !== '复制 ID' || drawer3.mobilePromptViaState.fullText !== '复制文件路径') {
      throw new Error('mobile viewer prompt should hand off review_id + content_sha256: ' + JSON.stringify(drawer3.mobilePromptViaState));
    }

    console.log('[4] Landscape rotation (844x390) and compact Android (360x740) checks...');
    await emulateDevice(cdp, 844, 390);
    await cdp.eval(`window.dispatchEvent(new Event('resize')); window.dispatchEvent(new Event('orientationchange'));`);
    await sleep(400);
    const land = await cdp.eval(`(() => {
      const vis = el => getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 5;
      const topBtns = Array.from(document.querySelectorAll('.topbar button')).filter(vis).map(b => {
        const r = b.getBoundingClientRect(); return { id: b.id, left: Math.round(r.left), right: Math.round(r.right) };
      });
      const fb = document.getElementById('diffNavFloating').getBoundingClientRect();
      const topbarH = document.querySelector('.topbar').getBoundingClientRect().height;
      const layoutH = document.getElementById('layout').getBoundingClientRect().height;
      return {
        vw: window.innerWidth, vh: window.innerHeight,
        docW: document.documentElement.scrollWidth,
        topBtns,
        fbBottom: Math.round(fb.bottom), fbLeft: Math.round(fb.left), fbRight: Math.round(fb.right),
        topbarH: Math.round(topbarH), layoutH: Math.round(layoutH), bodyH: Math.round(document.body.getBoundingClientRect().height),
      };
    })()`);
    console.log('  landscape:', JSON.stringify(land));
    if (land.docW > land.vw) throw new Error('landscape horizontal overflow');
    if (land.topBtns.some(b => b.left < 0 || b.right > land.vw + 1)) throw new Error('landscape topbar overflow: ' + JSON.stringify(land.topBtns));
    if (land.fbLeft < 0 || land.fbRight > land.vw || land.fbBottom > land.vh + 1) throw new Error('landscape floating bar off screen');
    if (Math.abs((land.topbarH + land.layoutH) - land.bodyH) > 2) throw new Error('dvh layout height mismatch after rotation: ' + JSON.stringify(land));
    await cdp.screenshot(path.join(shotsDir, 'mobile_landscape.png'));

    await emulateDevice(cdp, 360, 740, 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Mobile Safari/537.36');
    await cdp.send('Page.navigate', { url: fileUrl(htmlPath) });
    await sleep(1200);
    const andr = await cdp.eval(`(() => ({
      vw: window.innerWidth,
      docW: document.documentElement.scrollWidth,
      fontPreset: fontPrefs.preset,
      floatVisible: getComputedStyle(document.getElementById('diffNavFloating')).display !== 'none',
    }))()`);
    console.log('  android 360:', JSON.stringify(andr));
    if (andr.docW > andr.vw || andr.fontPreset !== 'system-mono' || !andr.floatVisible) throw new Error('Android 360px layout issue: ' + JSON.stringify(andr));

    if (errs.length) throw new Error('Runtime exceptions occurred during mobile UI test: ' + errs.join(' || '));
    console.log('ALL MOBILE UI E2E CHECKS PASSED! Zero runtime exceptions.');
  } finally {
    try { if (ws) ws.close(); } catch {}
    try { browser.kill(); } catch {}
    await sleep(300);
    try { fs.rmSync(work, { recursive: true, force: true }); } catch {}
  }
}

main().catch(e => { console.error('MOBILE UI CHECK FAILED:', e); process.exit(1); });
