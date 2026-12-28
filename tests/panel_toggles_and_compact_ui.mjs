// Comprehensive browser E2E for:
//   1. Simplified diff-only offline HTML bundle (no 待审阅 tag, no checkboxes, no 确认版).
//   2. Every show/hide toggle button, filter, collapse, wrap, view switch, diff nav, font popover, theme toggle,
//      narrow-screen drawers, copy-to-Agent fallback dialogs, and cross-file loading.
// Safety: offline file:// pages + local temporary `svnadmin create` repository only.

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
const sleep = ms => new Promise(r => setTimeout(r, ms));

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
}

async function main() {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'svn-ui-toggles-'));
  const dataDir = path.join(work, 'data');
  const repoDir = path.join(work, 'repo');
  execFileSync('svnadmin', ['create', repoDir]);
  const rootUrl = 'file:///' + repoDir.replace(/\\/g, '/');

  const baseContent = Array.from({ length: 20 }, (_, i) => `line_${i + 1} = ${i + 1}`).join('\n') + '\n';
  const editContent = baseContent.replace('line_5 = 5', 'line_5 = 555 # modified').replace('line_15 = 15', 'line_15 = 1555');
  runCli(['call', 'commit', JSON.stringify({
    base_url: rootUrl, message: 'init',
    ops: [
      { action: 'mkdir', path: 'trunk' },
      { action: 'put', path: 'trunk/alpha.py', content: baseContent },
      { action: 'put', path: 'trunk/beta.py', content: baseContent },
      { action: 'put', path: 'trunk/gamma.py', content: baseContent },
    ],
  })], dataDir, rootUrl);

  const r1 = runCli(['review', 'create', '--kind', 'ops', '--base-url', rootUrl + '/trunk',
    '--title', '精简离线提交审阅包示例', '--message', 'Update alpha and beta thresholds',
    '--ops', JSON.stringify([
      { action: 'put', path: 'alpha.py', content: editContent },
      { action: 'put', path: 'beta.py', content: baseContent.replace('line_3 = 3', 'line_3 = 33') },
      { action: 'put', path: 'gamma.py', content: baseContent.replace('line_10 = 10', 'line_10 = 1010') },
    ]), '--no-open'], dataDir, rootUrl);
  const htmlA = r1.review_html_path;

  const r2 = runCli(['review', 'create', '--kind', 'edit', '--url', rootUrl + '/trunk/alpha.py',
    '--old', 'line_1 = 1', '--new', 'line_1 = 1001', '--title', '第二份审阅包', '--message', 'Second bundle message', '--no-open'], dataDir, rootUrl);
  const htmlB = r2.review_html_path;

  const onlineRv = runCli(['call', 'review_create', JSON.stringify({
    kind: 'ops', base_url: rootUrl + '/trunk', message: 'online review',
    open: false, title: '在线审阅单显隐测试',
    ops: [{ action: 'put', path: 'alpha.py', content: editContent + 'extra = 1\n' }],
  })], dataDir, rootUrl);
  runCli(['review', 'server', 'start'], dataDir, rootUrl);
  const srvInfo = JSON.parse(fs.readFileSync(path.join(dataDir, 'review_server.json'), 'utf8'));

  const profileDir = path.join(work, 'profile');
  const browser = spawn(BROWSER, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--no-first-run', '--no-default-browser-check', '--disable-extensions',
    '--remote-debugging-port=0', '--window-size=1680,1050', `--user-data-dir=${profileDir}`, 'about:blank',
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
      if (m.method === 'Runtime.exceptionThrown') errs.push(JSON.stringify(m.params.exceptionDetails).slice(0, 300));
    });
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1680, height: 1050, deviceScaleFactor: 1, mobile: false });

    await cdp.send('Page.navigate', { url: 'file:///' + htmlA.replace(/\\/g, '/') });
    await sleep(1200);

    console.log('[1] Simplified offline bundle contents check...');
    const c1 = await cdp.eval(`(() => {
      const allText = document.body.innerText;
      return {
        noPendingBadge: !allText.includes('待审阅'),
        noConfirmConcept: !allText.includes('确认版'),
        noCheckboxLabels: !allText.includes('勾选提交'),
        noReviewedLabels: !allText.includes('标记已阅') && !allText.includes('已审阅'),
        noFilterUnreviewedVisible: Array.from(document.querySelectorAll('.filter-pills .btn')).filter(b => b.offsetParent !== null).every(b => b.dataset.f !== 'unreviewed'),
        chkOnlyUnreviewedVisible: (() => { const el = document.getElementById('chkOnlyUnreviewed'); return el && el.closest('label').offsetParent !== null; })(),
        cardCheckboxesCount: document.querySelectorAll('#fileCards input[type="checkbox"]').length,
        listCheckboxesCount: document.querySelectorAll('#fileList input[type="checkbox"]').length,
        topStateText: (() => { const el = document.getElementById('topState'); return el && el.offsetParent !== null ? el.textContent : ''; })(),
        noMsgInput: !document.getElementById('bundleMsgInput'),
        noOptInButtons: !Array.from(document.querySelectorAll('button')).some(b => b.textContent.includes('选择一并提交') || b.textContent.includes('已选入提交')),
        noKbdHintsVisible: (() => { const el = document.querySelector('.toolbar-row.sub'); return !el || el.offsetParent === null || getComputedStyle(el).display === 'none'; })(),
        hasCopyPromptBtn: !!document.getElementById('btnBundleCopyPrompt'),
        hasCopyPathBtn: !!document.getElementById('btnBundleCopyPath'),
        rightPanelHiddenByDefault: document.getElementById('layout').classList.contains('hide-right'),
        leftPanelOpenByDefault: !document.getElementById('layout').classList.contains('hide-left'),
        selfVerified: state.bundle && state.bundle.selfVerified,
      };
    })()`);
    console.log(' ', JSON.stringify(c1));
    for (const k of ['noPendingBadge', 'noConfirmConcept', 'noCheckboxLabels', 'noReviewedLabels', 'noFilterUnreviewedVisible', 'noMsgInput', 'noOptInButtons', 'noKbdHintsVisible', 'hasCopyPromptBtn', 'hasCopyPathBtn', 'selfVerified', 'leftPanelOpenByDefault']) {
      if (c1[k] !== true) throw new Error('simplified bundle requirement failed at ' + k + ': ' + JSON.stringify(c1));
    }
    if (c1.cardCheckboxesCount !== 0 || c1.listCheckboxesCount !== 0) throw new Error('checkboxes still rendered in bundle');
    if (c1.chkOnlyUnreviewedVisible) throw new Error('chkOnlyUnreviewed label visible in bundle');
    if (c1.topStateText !== '') throw new Error('topState badge should be hidden in bundle: ' + c1.topStateText);

    console.log('[2] Left / Right panel toggle buttons across repeated clicks + renderDetail()...');
    const togglesWide = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      const ly = document.getElementById('layout');
      const sbL = document.querySelector('.sidebar-left');
      const sbR = document.getElementById('sideRight');
      const btnL = document.getElementById('btnToggleLeft');
      const btnR = document.getElementById('btnToggleRight');
      const vis = el => getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 10;
      const snap = () => ({
        hl: ly.classList.contains('hide-left'), hr: ly.classList.contains('hide-right'),
        visL: vis(sbL), visR: vis(sbR),
        ariaL: btnL.getAttribute('aria-expanded'), ariaR: btnR.getAttribute('aria-expanded'),
        btnLOn: btnL.classList.contains('is-on'), btnROn: btnR.classList.contains('is-on'),
        mainW: Math.round(document.getElementById('mainPane').getBoundingClientRect().width),
      });
      const out = [];
      setLeftPanelOpen(true, false); setRightPanelOpen(true, false);
      out.push({ step: 'both open', ...snap() });
      btnL.click(); await sleep(40); out.push({ step: 'hide L (via btnL)', ...snap() });
      renderDetail(); await sleep(40); out.push({ step: 'L hide after renderDetail', ...snap() });
      btnL.click(); await sleep(40); out.push({ step: 'show L (via btnL)', ...snap() });
      setLeftPanelOpen(true, false); setRightPanelOpen(false, false);
      btnR.click(); await sleep(40); out.push({ step: 'show R from closed (via btnR)', ...snap() });
      renderDetail(); await sleep(40); out.push({ step: 'R show after renderDetail', ...snap() });
      btnR.click(); await sleep(40); out.push({ step: 'hide R from open (via btnR)', ...snap() });
      setLeftPanelOpen(true, false); setRightPanelOpen(true, false);
      btnL.click(); await sleep(40); btnR.click(); await sleep(40); out.push({ step: 'both hidden', ...snap() });
      btnL.click(); await sleep(40); btnR.click(); await sleep(40); out.push({ step: 'both restored', ...snap() });
      return out;
    })()`);
    console.log("STEPS:", JSON.stringify(togglesWide.map(x => ({ step: x.step, visL: x.visL, visR: x.visR, mainW: x.mainW }))));
    for (const s of togglesWide) {
      if (s.hl !== !s.visL || s.hr !== !s.visR) throw new Error('layout class vs actual sidebar visibility mismatch at ' + s.step + ': ' + JSON.stringify(s));
      if (s.ariaL !== (s.visL ? 'true' : 'false') || s.btnLOn !== s.visL) throw new Error('left button state desync at ' + s.step);
      if (s.ariaR !== (s.visR ? 'true' : 'false') || s.btnROn !== s.visR) throw new Error('right button state desync at ' + s.step);
    }
    const bothOpenW = togglesWide[0].mainW;
    const bothHidden = togglesWide.find(x => x.step === 'both hidden');
    if (!bothHidden || bothHidden.mainW < bothOpenW + 500) throw new Error('hiding both sidebars did not expand main pane width: ' + bothOpenW + ' -> ' + (bothHidden && bothHidden.mainW));
    console.log('  panel toggles OK, mainW both open -> both hidden =', bothOpenW, '->', bothHidden.mainW);

    console.log('[3] Narrow viewport drawer behavior (900px)...');
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 900, height: 900, deviceScaleFactor: 1, mobile: false });
    await sleep(120);
    const drawerRes = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      const ly = document.getElementById('layout');
      const bd = document.getElementById('drawerBackdrop');
      const btnL = document.getElementById('btnToggleLeft');
      const btnR = document.getElementById('btnToggleRight');
      const sbL = document.querySelector('.sidebar-left');
      const sbR = document.getElementById('sideRight');
      const vis = el => getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 20;
      const log = [];
      setLeftPanelOpen(false, false); setRightPanelOpen(false, false);
      log.push({ s: 'both closed at 900px', L: vis(sbL), R: vis(sbR), bd: bd.classList.contains('show') });
      btnL.click(); await sleep(40);
      log.push({ s: 'open L', L: vis(sbL), R: vis(sbR), bd: bd.classList.contains('show') });
      btnR.click(); await sleep(40);
      log.push({ s: 'open R (auto-close L)', L: vis(sbL), R: vis(sbR), bd: bd.classList.contains('show') });
      bd.click(); await sleep(40);
      log.push({ s: 'backdrop click', L: vis(sbL), R: vis(sbR), bd: bd.classList.contains('show') });
      btnL.click(); await sleep(40);
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await sleep(40);
      log.push({ s: 'Esc close', L: vis(sbL), R: vis(sbR), bd: bd.classList.contains('show') });
      return log;
    })()`);
    console.log(' ', JSON.stringify(drawerRes));
    if (drawerRes[0].L || drawerRes[0].R || drawerRes[0].bd) throw new Error('narrow initial closed state wrong');
    if (!drawerRes[1].L || drawerRes[1].R || !drawerRes[1].bd) throw new Error('narrow open L wrong');
    if (drawerRes[2].L || !drawerRes[2].R || !drawerRes[2].bd) throw new Error('narrow switching L->R did not close L');
    if (drawerRes[3].L || drawerRes[3].R || drawerRes[3].bd) throw new Error('backdrop click did not close drawers');
    if (drawerRes[4].L || drawerRes[4].R || drawerRes[4].bd) throw new Error('Esc did not close drawers');

    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1680, height: 1050, deviceScaleFactor: 1, mobile: false });
    await sleep(120);
    await cdp.eval(`setLeftPanelOpen(true, false); setRightPanelOpen(false, false);`);

    console.log('[4] Collapse/expand, view switch, wrap, filter, diff nav buttons...');
    const controlsCheck = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      state.collapsed.clear(); renderFileCards();
      document.getElementById('btnExpandAll').click(); await sleep(40);
      const afterCollapse = {
        btnText: document.getElementById('btnExpandAll').textContent,
        collapsedCards: document.querySelectorAll('#fileCards .fc-head.collapsed').length,
        totalCards: document.querySelectorAll('#fileCards .file-card').length,
      };
      document.getElementById('btnExpandAll').click(); await sleep(40);
      const afterExpand = {
        btnText: document.getElementById('btnExpandAll').textContent,
        collapsedCards: document.querySelectorAll('#fileCards .fc-head.collapsed').length,
      };
      document.querySelector('#viewSeg button[data-v="inline"]').click(); await sleep(50);
      const inlineView = { stateView: state.view, inlineTables: document.querySelectorAll('.diff-inline').length, splitPanes: document.querySelectorAll('.split-panes').length };
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 's', bubbles: true, cancelable: true })); await sleep(50);
      const backSplit = { stateView: state.view, splitPanes: document.querySelectorAll('.split-panes').length };

      document.getElementById('chkWrap').click(); await sleep(80);
      const wrapOn = { checked: document.getElementById('chkWrap').checked, cls: document.getElementById('mainPane').classList.contains('wrap-on') };
      document.getElementById('chkWrap').click(); await sleep(60);
      const wrapOff = { checked: document.getElementById('chkWrap').checked, cls: document.getElementById('mainPane').classList.contains('wrap-on') };

      const fs = document.getElementById('fileSearch');
      fs.value = 'beta'; fs.dispatchEvent(new Event('input', { bubbles: true })); await sleep(40);
      const filteredCards = document.querySelectorAll('#fileCards .file-card').length;
      fs.value = ''; fs.dispatchEvent(new Event('input', { bubbles: true })); await sleep(40);
      const restoredCards = document.querySelectorAll('#fileCards .file-card').length;

      document.querySelector('.filter-pills .btn[data-f="conflict"]').click(); await sleep(30);
      const conflictOnlyCards = document.querySelectorAll('#fileCards .file-card').length;
      document.querySelector('.filter-pills .btn[data-f="all"]').click(); await sleep(30);
      const allBackCards = document.querySelectorAll('#fileCards .file-card').length;

      goToDiffTarget(0, { scroll: false, notifyWrap: false });
      document.getElementById('btnNextDiff').click(); await sleep(40);
      const idxNext = state.diffIndex;
      document.getElementById('btnPrevDiff').click(); await sleep(40);
      const idxPrev = state.diffIndex;
      const totalT = state.diffTargets.length;
      document.getElementById('btnPrevDiff').click(); await sleep(40);
      const idxWrapLast = state.diffIndex;
      goToDiffTarget(0, { scroll: false, notifyWrap: false });

      return { afterCollapse, afterExpand, inlineView, backSplit, wrapOn, wrapOff, filteredCards, restoredCards, conflictOnlyCards, allBackCards, idxNext, idxPrev, totalT, idxWrapLast };
    })()`);
    console.log(' ', JSON.stringify(controlsCheck));
    if (controlsCheck.afterCollapse.btnText !== '全部展开' || controlsCheck.afterCollapse.collapsedCards !== controlsCheck.afterCollapse.totalCards) throw new Error('collapse-all failed');
    if (controlsCheck.afterExpand.btnText !== '全部折叠' || controlsCheck.afterExpand.collapsedCards !== 0) throw new Error('expand-all failed');
    if (controlsCheck.inlineView.stateView !== 'inline' || controlsCheck.inlineView.inlineTables < 3 || controlsCheck.inlineView.splitPanes !== 0) throw new Error('switch to inline failed');
    if (controlsCheck.backSplit.stateView !== 'split' || controlsCheck.backSplit.splitPanes < 3) throw new Error('switch back to split failed');
    if (!controlsCheck.wrapOn.checked || !controlsCheck.wrapOn.cls || controlsCheck.wrapOff.checked || controlsCheck.wrapOff.cls) throw new Error('wrap toggle broken');
    if (controlsCheck.filteredCards !== 1 || controlsCheck.restoredCards !== 3) throw new Error('file search filter broken');
    if (controlsCheck.conflictOnlyCards !== 0 || controlsCheck.allBackCards !== 3) throw new Error('filter pills broken');
    if (controlsCheck.idxNext !== 1 || controlsCheck.idxPrev !== 0 || controlsCheck.idxWrapLast !== controlsCheck.totalT - 1) throw new Error('diff prev/next buttons broken');

    console.log('[5] Font popover & theme toggle behavior...');
    const fontThemeCheck = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      const pop = document.getElementById('fontPopover');
      document.getElementById('btnFontSettings').click(); await sleep(30);
      const open1 = pop.classList.contains('show');
      document.getElementById('btnFontPlus').click(); await sleep(30);
      const fsVar = getComputedStyle(document.documentElement).getPropertyValue('--font-size').trim();
      document.getElementById('btnFontReset').click(); await sleep(30);
      const fsReset = getComputedStyle(document.documentElement).getPropertyValue('--font-size').trim();
      document.getElementById('btnFontClose').click(); await sleep(30);
      const closedByBtn = !pop.classList.contains('show');
      document.getElementById('btnFontSettings').click(); await sleep(20);
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true })); await sleep(20);
      const closedByEsc = !pop.classList.contains('show');
      const t0 = document.documentElement.getAttribute('data-theme');
      document.getElementById('btnTheme').click(); await sleep(20);
      const t1 = document.documentElement.getAttribute('data-theme');
      document.getElementById('btnTheme').click(); await sleep(20);
      const t2 = document.documentElement.getAttribute('data-theme');
      return { open1, fsVar, fsReset, closedByBtn, closedByEsc, themeChanged: t0 !== t1 && t0 === t2 };
    })()`);
    if (!fontThemeCheck.open1 || fontThemeCheck.fsVar !== '15px' || fontThemeCheck.fsReset !== '14px' || !fontThemeCheck.closedByBtn || !fontThemeCheck.closedByEsc || !fontThemeCheck.themeChanged) {
      throw new Error('font/theme controls broken: ' + JSON.stringify(fontThemeCheck));
    }

    console.log('[6] Bundle handoff buttons (copy prompt / copy path / load another HTML)...');
    const handoffCheck = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      state.review.message = 'User edited commit message via offline UI';
      document.getElementById('btnBundleCopyPrompt').click(); await sleep(80);
      const modalOpen = document.getElementById('modalMask').classList.contains('show');
      const ta = document.querySelector('#modalBody textarea');
      const promptText = ta ? ta.value : '';
      closeModal(); await sleep(20);
      document.getElementById('btnBundleCopyPath').click(); await sleep(80);
      const ta2 = document.querySelector('#modalBody textarea');
      const pathText = ta2 ? ta2.value : '';
      closeModal();
      return { modalOpen, promptText, pathText };
    })()`);
    console.log('  prompt snippet:', handoffCheck.promptText.slice(0, 220).replace(/\n/g, ' | '));
    if (!handoffCheck.modalOpen || handoffCheck.promptText.indexOf('User edited commit message via offline UI') === -1) throw new Error('copy prompt missing edited message');
    if (handoffCheck.promptText.indexOf('review_file=') === -1 || handoffCheck.promptText.indexOf('approve_first=true') === -1) throw new Error('copy prompt missing params');
    if (!handoffCheck.pathText.endsWith('.html') || handoffCheck.pathText.startsWith('file:')) throw new Error('copy path invalid: ' + handoffCheck.pathText);

    await cdp.send('Page.navigate', { url: 'file:///' + htmlB.replace(/\\/g, '/') });
    await sleep(1200);
    const bState = await cdp.eval(`({ title: state.review.title, files: state.review.files.length, noPending: !document.body.innerText.includes('待审阅'), verified: state.bundle.selfVerified })`);
    if (bState.title !== '第二份审阅包' || bState.files !== 1 || !bState.noPending || !bState.verified) throw new Error('second bundle loaded incorrectly');

    console.log('[7] Online review UI toggles (left/right panels, unreviewed filter, mark reviewed, list-page button cleanup)...');
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${srvInfo.port}/r/${onlineRv.review_id}?k=${srvInfo.token}&workbench=1` });
    await sleep(1300);
    const onlineToggleCheck = await cdp.eval(`(async () => {
      const sleep = ms => new Promise(r => setTimeout(r, ms));
      const btnL = document.getElementById('btnToggleLeft');
      const btnR = document.getElementById('btnToggleRight');
      const sbL = document.querySelector('.sidebar-left');
      const sbR = document.getElementById('sideRight');
      const vis = el => getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 10;
      const init = { L: vis(sbL), R: vis(sbR), labelR: btnR.textContent.trim() };
      btnR.click(); await sleep(40);
      const afterRHide = { R: vis(sbR), btnOn: btnR.classList.contains('is-on'), txt: btnR.textContent.trim() };
      btnL.click(); await sleep(40);
      const afterLHide = { L: vis(sbL), btnOn: btnL.classList.contains('is-on') };
      btnL.click(); await sleep(40); btnR.click(); await sleep(40);
      const restored = { L: vis(sbL), R: vis(sbR) };
      document.querySelector('.filter-pills .btn[data-f="unreviewed"]').click(); await sleep(30);
      toggleReviewed(state.review.files[0].id); await sleep(400);
      const afterMarkReviewedCount = document.querySelectorAll('#fileCards .file-card').length;
      document.querySelector('.filter-pills .btn[data-f="all"]').click(); await sleep(30);
      const allCount = document.querySelectorAll('#fileCards .file-card').length;
      await sendPatch({ reviewed_files: [] }, true, true);
      return { init, afterRHide, afterLHide, restored, afterMarkReviewedCount, allCount };
    })()`);
    console.log(' ', JSON.stringify(onlineToggleCheck));
    if (!onlineToggleCheck.init.L || !onlineToggleCheck.init.R) throw new Error('online initial sidebars not both open');
    if (onlineToggleCheck.afterRHide.R || onlineToggleCheck.afterLHide.L) throw new Error('online toggle button did not hide panel');
    if (!onlineToggleCheck.restored.L || !onlineToggleCheck.restored.R) throw new Error('online toggle did not restore panels');
    if (onlineToggleCheck.afterMarkReviewedCount !== 0 || onlineToggleCheck.allCount !== 1) throw new Error('unreviewed filter + mark reviewed behavior wrong');

    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${srvInfo.port}/?k=${srvInfo.token}` });
    await sleep(1200);
    const listCheck = await cdp.eval(`({
      btnLVisible: document.getElementById('btnToggleLeft').offsetParent !== null,
      btnRVisible: document.getElementById('btnToggleRight').offsetParent !== null,
      listModeClass: document.getElementById('layout').classList.contains('list-mode'),
    })`);
    if (listCheck.btnLVisible || listCheck.btnRVisible || !listCheck.listModeClass) throw new Error('list page panel buttons wrong: ' + JSON.stringify(listCheck));

    if (errs.length) throw new Error('Runtime exceptions occurred during UI tests: ' + errs.join(' || '));
    console.log('ALL PANEL TOGGLE & SIMPLIFIED BUNDLE UI TESTS PASSED! Zero runtime exceptions.');
  } finally {
    try { if (ws) ws.close(); } catch {}
    try { browser.kill(); } catch {}
    try { execFileSync(EXE, ['--data-dir', dataDir, 'review', 'server', 'stop'], { stdio: 'ignore' }); } catch {}
    await sleep(400);
    try { fs.rmSync(work, { recursive: true, force: true }); } catch {}
  }
}

main().catch(e => { console.error('PANEL TOGGLE UI CHECK FAILED:', e); process.exit(1); });
