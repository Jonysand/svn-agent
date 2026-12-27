// Self-contained offline review bundle mode (embedded into ui.html at build time).
// Note: never emit a literal closing script tag inside JS strings in embedded HTML.
// ---------------- SELF-CONTAINED OFFLINE REVIEW BUNDLE MODE ----------------
const BUNDLE_SCHEMA_ID = 'svn-agent/review-bundle/v1';
const BUNDLE_DATA_ID = 'svn-agent-review-data';

function b64ToBytes(b64) {
  if (!b64) return new Uint8Array(0);
  const bin = atob(b64);
  const u = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) u[i] = bin.charCodeAt(i);
  return u;
}
function bytesToB64(u8) {
  let s = '';
  const CH = 0x8000;
  for (let i = 0; i < u8.length; i += CH) s += String.fromCharCode.apply(null, u8.subarray(i, i + CH));
  return btoa(s);
}
function strToUtf8(str) { return new TextEncoder().encode(String(str)); }
function lpField(s) { const b = strToUtf8(s); return b.length + ':' + s + '|'; }

// Pure-JS SHA-256 identical to Rust bundle::sha256_hex (FIPS 180-4).
function sha256Bytes(inputBytes) {
  const K = new Uint32Array([
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
  ]);
  let h = new Uint32Array([0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19]);
  const bitLenHi = Math.floor(inputBytes.length / 536870912);
  const bitLenLo = (inputBytes.length << 3) >>> 0;
  const padded = new Uint8Array((((inputBytes.length + 9 + 63) / 64) | 0) * 64);
  padded.set(inputBytes);
  padded[inputBytes.length] = 0x80;
  const dv = new DataView(padded.buffer);
  dv.setUint32(padded.length - 8, bitLenHi, false);
  dv.setUint32(padded.length - 4, bitLenLo, false);
  const rotr = (x, n) => ((x >>> n) | (x << (32 - n))) >>> 0;
  const w = new Uint32Array(64);
  for (let off = 0; off < padded.length; off += 64) {
    for (let i = 0; i < 16; i++) w[i] = dv.getUint32(off + i * 4, false);
    for (let i = 16; i < 64; i++) {
      const s0 = (rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3)) >>> 0;
      const s1 = (rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10)) >>> 0;
      w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
    }
    let a = h[0], b = h[1], c = h[2], d = h[3], e = h[4], f = h[5], g = h[6], hh = h[7];
    for (let i = 0; i < 64; i++) {
      const S1 = (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) >>> 0;
      const ch = ((e & f) ^ (~e & g)) >>> 0;
      const t1 = (hh + S1 + ch + K[i] + w[i]) >>> 0;
      const S0 = (rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)) >>> 0;
      const maj = ((a & b) ^ (a & c) ^ (b & c)) >>> 0;
      const t2 = (S0 + maj) >>> 0;
      hh = g; g = f; f = e; e = (d + t1) >>> 0; d = c; c = b; b = a; a = (t1 + t2) >>> 0;
    }
    h[0] = (h[0] + a) >>> 0; h[1] = (h[1] + b) >>> 0; h[2] = (h[2] + c) >>> 0; h[3] = (h[3] + d) >>> 0;
    h[4] = (h[4] + e) >>> 0; h[5] = (h[5] + f) >>> 0; h[6] = (h[6] + g) >>> 0; h[7] = (h[7] + hh) >>> 0;
  }
  let out = '';
  for (let i = 0; i < 8; i++) out += ('00000000' + h[i].toString(16)).slice(-8);
  return out;
}
function sha256HexStr(str) { return sha256Bytes(strToUtf8(str)); }

function bundleStr(v) { return (v === null || v === undefined) ? '' : String(v); }
function contentDigestInputJS(meta) {
  const extra = meta.extra || {};
  const f = [];
  f.push(bundleStr(meta.kind), bundleStr(meta.base_url), bundleStr(meta.dst_url), bundleStr(meta.src_url), bundleStr(meta.mergeinfo_new_value));
  f.push(bundleStr(meta.wc_path) || bundleStr(extra.wc_path));
  const sparse = extra.sparse_wc_commit === undefined ? true : !!extra.sparse_wc_commit;
  f.push(sparse ? '1' : '0');
  f.push(extra.wc_commit ? '1' : '0');
  const files = Array.isArray(meta.files) ? meta.files : [];
  f.push(String(files.length));
  for (const fm of files) {
    f.push(bundleStr(fm.id), bundleStr(fm.path), bundleStr(fm.url), bundleStr(fm.local_path), bundleStr(fm.change));
    f.push(fm.is_dir ? '1' : '0');
    f.push(String(Number.isFinite(Number(fm.base_rev)) ? Math.trunc(Number(fm.base_rev)) : -1));
    f.push(bundleStr(fm.new_blob), bundleStr(fm.old_blob));
    const hfields = [];
    let hCount = 0;
    if (Array.isArray(fm.hunks)) {
      hfields.push('H' + fm.hunks.length + ':');
      for (const h of fm.hunks) {
        hfields.push(bundleStr(h.header));
        hCount++;
        const lines = Array.isArray(h.lines) ? h.lines : [];
        hfields.push('L' + lines.length + ':');
        for (const ln of lines) {
          hfields.push(bundleStr(ln.t || 'ctx'), String(Math.trunc(Number(ln.old || 0))), String(Math.trunc(Number(ln.new || 0))), bundleStr(ln.s));
          hCount++;
        }
      }
    }
    f.push(String(hCount));
    for (const hf of hfields) f.push(hf);
    const pcs = [];
    if (Array.isArray(fm.prop_changes)) {
      for (const p of fm.prop_changes) {
        const n = bundleStr(p.name);
        if (n === '(local WC props)') continue;
        pcs.push([n, bundleStr(p.action), bundleStr(p.new)]);
      }
    }
    pcs.sort((x, y) => (x[0] < y[0] ? -1 : x[0] > y[0] ? 1 : x[1] < y[1] ? -1 : x[1] > y[1] ? 1 : x[2] < y[2] ? -1 : x[2] > y[2] ? 1 : 0));
    f.push(String(pcs.length));
    for (const pc of pcs) f.push(pc[0], pc[1], pc[2]);
  }
  return f.map(lpField).join('');
}
function computeBundleHashes(meta) {
  const contentInput = contentDigestInputJS(meta);
  const contentSha = sha256HexStr(contentInput);
  const ids = (meta.files || []).filter(x => x.included !== false).map(x => bundleStr(x.id)).join(',');
  const msg = bundleStr(meta.message);
  const msgLen = strToUtf8(msg).length;
  const idsLen = strToUtf8(ids).length;
  const commitInput = contentInput + 'MSG' + msgLen + ':' + msg + '|' + 'INC' + idsLen + ':' + ids + '|';
  return { contentSha256: contentSha, commitSha256: sha256HexStr(commitInput) };
}

function applyBundlePatchLocal(patch) {
  const m = state.review;
  if (!m) return;
  if (typeof patch.message === 'string') m.message = patch.message;
  if (Array.isArray(patch.included_files)) {
    const want = new Set(patch.included_files.map(String));
    (m.files || []).forEach(f => { f.included = want.has(String(f.id)); });
  }
}

function isBundleReadonly() {
  return state.bundle && state.bundle.readonly;
}

function bundleMsgValid(msg) {
  const rule = (state.bundle && state.bundle.message_rule) || {};
  const t = (msg || '').trim();
  if (!t) return { ok: false, text: '提交说明不能为空' };
  if (rule.message_placeholder && (t === rule.message_placeholder || t.startsWith(rule.message_placeholder + ' '))) {
    return { ok: false, text: '当前是占位提交说明（' + rule.message_placeholder + '），请填写真实提交说明' };
  }
  if (rule.message_regex) {
    try {
      if (!(new RegExp(rule.message_regex)).test(t)) return { ok: false, text: rule.message_hint || ('需符合提交说明规范：' + rule.message_regex) };
    } catch (_) {}
  }
  return { ok: true, text: rule.message_hint || '提交说明格式检查通过' };
}

function renderBundleBanners() {
  const r = state.review;
  const b = state.bundle;
  const ro = isBundleReadonly();
  document.getElementById('bannerArea').innerHTML = `
    <div class="bundle-banner">
      <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap;margin-bottom:4px">
        <span class="bundle-badge">📄 单文件审阅包 · 完全离线可用</span>
        <b>${ro ? '只读差异对比包（不可提交）' : '提交审阅包（可跨会话交给 Agent 按此文件提交）'}</b>
        <span style="color:var(--muted);font-size:0.8rem">无需本地审阅服务在线 · Codex 退出/重启不影响 · 直接双击本文件即可重新打开</span>
      </div>
      <div style="color:var(--fg-soft);font-size:0.84rem">
        ${ro
          ? '这是分支差异只读快照。可查看 diff、复制差异结论给 Agent，或拖到其他会话讨论。'
          : '审查 diff 后：若勾选了部分文件或修改了提交说明，点右侧「导出确认版 HTML」保存新文件；也可以直接把本 HTML 路径发给 Agent 并说明要提交哪些文件/用什么提交说明。'}
      </div>
      <div class="bundle-sha" id="bundleHashLine" style="margin-top:4px"></div>
    </div>
  `;
  updateBundleHashLine();
}

function updateBundleHashLine() {
  const el = document.getElementById('bundleHashLine');
  if (!el || !state.bundle || !state.review) return;
  const h = computeBundleHashes(state.review);
  state.review.commit_sha256 = h.commitSha256;
  const inc = (state.review.files || []).filter(f => f.included !== false).length;
  el.textContent = '提交指纹 commit_sha256: ' + h.commitSha256 + ' · 已勾选 ' + inc + ' / ' + (state.review.files || []).length + ' 文件';
}

function renderBundleSidePanel() {
  const r = state.review;
  const ro = isBundleReadonly();
  const side = document.getElementById('sideRight');
  const files = r.files || [];
  const incFiles = files.filter(f => f.included !== false);
  const allIncluded = files.length > 0 && incFiles.length === files.length;
  const mv = bundleMsgValid(r.message || '');
  side.innerHTML = `
    <div class="side-section">
      <div class="side-card-title">提交审阅包控制</div>
      <div class="kv"><b>审阅 ID</b><span class="mono">${esc(r.id || '')}</span></div>
      <div class="kv"><b>类型</b>${esc(kindLabel(r.kind))}</div>
      <div class="kv"><b>目标位置</b><span class="mono" style="font-size:0.78rem;word-break:break-all">${esc(r.dst_url || r.base_url || '')}</span></div>
      <div class="kv"><b>文件规模</b>${files.length} 个（${ro ? '只读对比' : '已勾选 ' + incFiles.length + ' 个提交'}）</div>
      ${!ro ? `<div class="kv" style="align-items:center"><b>勾选提交</b><button class="btn btn-sm" onclick="bundleSelectAll(${!allIncluded})">${allIncluded ? '取消全选' : '全选文件'}</button></div>` : ''}
    </div>
    ${!ro ? `
    <div class="side-section">
      <div class="side-label">提交说明 Commit Message</div>
      <input type="text" id="bundleMsgInput" value="${esc(r.message || '')}" placeholder="填写 SVN 提交说明">
      <div class="hint" id="bundleMsgHint"></div>
    </div>
    <div class="side-section">
      <div class="side-label">跨会话 / Codex 重启后提交</div>
      <div class="hint" style="margin-top:0;margin-bottom:8px">把本 HTML 文件路径发给任意 Agent，说「提交这个 HTML 文件」。Agent 会用 svn_review_commit(review_file=...) 校验哈希、预演事务（0 写入）并做乐观锁检查后原子提交，已提交过会自动防重。</div>
      <div class="stack">
        <button class="btn btn-primary" style="width:100%;padding:9px 10px;font-weight:700" id="btnBundleExport" onclick="exportConfirmedBundleHtml()">⬇ 导出确认版 HTML（保存到磁盘）</button>
        <button class="btn btn-accent" style="width:100%" onclick="copyBundleAgentPrompt()">📋 复制提交指令给 Agent</button>
        <button class="btn" style="width:100%" onclick="copyBundleSha()">复制 commit_sha256 指纹</button>
      </div>
      <div class="hint" id="bundleExportHint" style="margin-top:8px">提示：即使不导出，只要对话框里附上了 message 或 included_files 参数，Agent 也会按你指定的参数提交（哈希自动重新核验）。</div>
    </div>` : `
    <div class="side-section">
      <div class="side-label">只读差异结论</div>
      <textarea id="bundleLocalNote" rows="4" placeholder="可本地记录差异结论（仅保存在导出快照中，不会写入 SVN）…">${esc(r.review_note || '')}</textarea>
      <div class="stack" style="margin-top:8px">
        <button class="btn btn-primary" style="width:100%" onclick="exportConfirmedBundleHtml()">⬇ 导出带本地备注的 HTML 副本</button>
        <button class="btn btn-accent" style="width:100%" onclick="copyBundleAgentPrompt()">📋 复制差异摘要给 Agent</button>
      </div>
    </div>`}
    <div class="side-section">
      <div class="side-label">打开另一份审阅 HTML</div>
      <div class="hint" style="margin-top:0;margin-bottom:8px">可以直接把电脑上的任何 svn-agent 审阅 HTML 文件<strong>拖拽到本窗口</strong>，或用下方按钮选择文件打开。</div>
      <input type="file" accept=".html,text/html" id="bundleOpenFileInput" style="font-size:0.8rem;width:100%">
    </div>
  `;

  if (!ro) {
    const msgInp = document.getElementById('bundleMsgInput');
    const updateMsgState = () => {
      const v = msgInp.value;
      state.review.message = v;
      state.dirtyForm = true;
      const mv2 = bundleMsgValid(v);
      const hEl = document.getElementById('bundleMsgHint');
      if (hEl) hEl.innerHTML = mv2.ok ? '<span class="check-ok">✔ ' + esc(mv2.text) + '</span>' : '<span style="color:var(--red)">⚠ ' + esc(mv2.text) + '</span>';
      const expBtn = document.getElementById('btnBundleExport');
      if (expBtn) expBtn.disabled = !mv2.ok;
      updateBundleHashLine();
    };
    msgInp.addEventListener('input', updateMsgState);
    updateMsgState();
  }
  const noteArea = document.getElementById('bundleLocalNote');
  if (noteArea) noteArea.addEventListener('input', () => { state.review.review_note = noteArea.value; });

  const fInp = document.getElementById('bundleOpenFileInput');
  if (fInp) fInp.addEventListener('change', (e) => {
    const f = e.target.files && e.target.files[0];
    if (f) loadBundleFromLocalFile(f);
  });
}

function bundleSelectAll(on) {
  (state.review.files || []).forEach(f => { f.included = !!on; });
  state.dirtyForm = true;
  renderDetail();
}

function serializeBundlePayloadForExport() {
  const b = state.bundle;
  const cloneMeta = JSON.parse(JSON.stringify(state.review));
  // Strip transient computed UI fields that original bundle didn't carry identically? Keep identical fields + updated message/included/review_note.
  const hashes = computeBundleHashes(cloneMeta);
  cloneMeta.commit_sha256 = hashes.commitSha256;
  // Keep original content_sha256 unchanged (code bytes unchanged; edits are not allowed in bundle mode).
  const origContent = b.payload.content_sha256;
  cloneMeta.content_sha256 = origContent;
  const outPayload = {
    schema: BUNDLE_SCHEMA_ID,
    exported_at: Math.floor(Date.now() / 1000),
    exported_at_str: b.payload.exported_at_str || '',
    source_review_id: b.payload.source_review_id || cloneMeta.id,
    content_sha256: origContent,
    commit_sha256: hashes.commitSha256,
    readonly: isBundleReadonly(),
    message_rule: b.message_rule || b.payload.message_rule || {},
    review: cloneMeta,
  };
  outPayload.commit = {
    kind: cloneMeta.kind,
    base_url: cloneMeta.base_url,
    dst_url: cloneMeta.dst_url || null,
    message: cloneMeta.message,
    included_count: (cloneMeta.files || []).filter(f => f.included !== false).length,
    included_files: (cloneMeta.files || []).filter(f => f.included !== false).map(f => ({ id: f.id, path: f.path, change: f.change, base_rev: f.base_rev })),
  };
  return outPayload;
}

function buildSelfContainedHtmlWithPayload(outPayload) {
  // Clone live document so all user font/theme settings in localStorage are irrelevant to payload, then reset dynamic DOM nodes
  // to clean placeholders before serialization so reopening reconstructs deterministically from JSON payload.
  const clone = document.documentElement.cloneNode(true);
  const cloneDocHtml = '<!DOCTYPE html>\n' + clone.outerHTML;
  let html = cloneDocHtml;
  // Reset banner & cards & sidebars in string using a detached DOM parse for surgical cleanliness
  const dp = new DOMParser().parseFromString(html, 'text/html');
  const setHtmlIf = (id, val) => { const el = dp.getElementById(id); if (el) el.innerHTML = val; };
  setHtmlIf('bannerArea', '');
  setHtmlIf('fileCards', '<div class="empty-box">正在加载审阅内容…</div>');
  setHtmlIf('fileList', '');
  setHtmlIf('sideRight', '');
  const dropEl = dp.getElementById('bundleDropMask');
  if (dropEl) dropEl.remove();
  const rootEl = dp.documentElement;
  rootEl.classList.remove('bundle-mode');
  const bodyEl = dp.body;
  bodyEl.classList.remove('bundle-mode');
  // Serialize without html/body dynamic runtime classes and with clean modal
  const modalM = dp.getElementById('modalMask');
  if (modalM) modalM.classList.remove('show');
  const fontPop = dp.getElementById('fontPopover');
  if (fontPop) fontPop.classList.remove('show');
  const dataEl = dp.getElementById(BUNDLE_DATA_ID);
  if (!dataEl) throw new Error('template missing embedded bundle data script tag');
  dataEl.textContent = JSON.stringify(outPayload).replace(/&/g, '\\u0026').replace(/</g, '\\u003c').replace(/>/g, '\\u003e');
  let result = '<!DOCTYPE html>\n' + dp.documentElement.outerHTML;
  // Guard: must not accidentally nest an outer document or contain unescaped closing tag inside script
  result = result.replace('</body></html></html>', '</body></html>');
  return result;
}

function exportConfirmedBundleHtml() {
  try {
    const payload = serializeBundlePayloadForExport();
    const html = buildSelfContainedHtmlWithPayload(payload);
    const ro = payload.readonly;
    const idPart = String(payload.review.id || 'review').replace(/[^a-zA-Z0-9_-]/g, '-');
    const fname = 'svn-review-' + (ro ? 'readonly' : 'confirmed') + '-' + idPart + '.html';
    const blob = new Blob([html], { type: 'text/html;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = fname;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 3000);
    state.bundle.payload = payload;
    toast('已导出确认版 HTML：' + fname + '\n（浏览器下载目录中）\ncommit_sha256: ' + payload.commit_sha256.slice(0, 16) + '…', 'ok');
    const hint = document.getElementById('bundleExportHint');
    if (hint) hint.innerHTML = '已导出 <b>' + esc(fname) + '</b> 到浏览器默认下载目录。把这个新 HTML 文件拖给 Agent 或发路径给 Agent 即可按此确认内容提交。';
    return true;
  } catch (e) {
    toast('导出失败：' + e.message, 'err');
    return false;
  }
}

function copyTextFallback(text, okMsg) {
  if (navigator.clipboard && navigator.clipboard.writeText) {
    navigator.clipboard.writeText(text).then(() => toast(okMsg, 'ok')).catch(() => openBundleCopyModal(text));
  } else {
    openBundleCopyModal(text);
  }
}
function openBundleCopyModal(text) {
  openModalHtml('<h3>复制以下内容给 Agent</h3><textarea class="mono" style="width:100%;height:280px" onclick="this.select()">' + esc(text) + '</textarea><div style="text-align:right;margin-top:8px"><button class="btn" onclick="closeModal()">关闭</button></div>');
}

function copyBundleAgentPrompt() {
  const ro = isBundleReadonly();
  const h = computeBundleHashes(state.review);
  const incIds = (state.review.files || []).filter(f => f.included !== false).map(f => f.id);
  const b = state.bundle;
  const lines = [];
  if (ro) {
    lines.push('请帮我审阅/分析这份只读 SVN 差异对比 HTML 审阅包（不可提交）：');
    lines.push('文件路径（若在本地磁盘）：' + (b.filePathHint || '(本文件)'));
    lines.push('标题：' + (state.review.title || ''));
    lines.push('变更文件数：' + (state.review.files || []).length + '（+' + (state.review.total_additions || 0) + ' / -' + (state.review.total_deletions || 0) + '）');
    if (state.review.review_note) lines.push('我的结论备注：' + state.review.review_note);
    lines.push('可用 svn_review_get(review_file="<路径>") 或直接解析 HTML 中 id="' + BUNDLE_DATA_ID + '" 的 JSON 读取每个文件的 diff。');
  } else {
    const msg = (state.review.message || '').trim();
    lines.push('请提交这份 SVN 审阅单 HTML 文件（我已审查过 diff）：');
    if (b.filePathHint) lines.push('HTML 文件路径：' + b.filePathHint);
    else lines.push('HTML 文件路径：<请把拖入的 HTML 文件真实路径填入此处，或把文件放到磁盘后告诉我路径>');
    lines.push('提交说明 message：' + msg);
    lines.push('勾选的文件 included_files：' + JSON.stringify(incIds));
    lines.push('commit_sha256：' + h.commitSha256);
    lines.push('请调用 MCP 工具 svn_review_commit，传 review_file="<上面HTML路径>", approve_first=true，message 和 included_files 如上方指定（如果与本 HTML 原始值完全一致可省略 message/included_files）；或执行 CLI：svn-agent review commit --file "<HTML路径>" --approve-first --message "<提交说明>"。提交前请确认没有冲突且服务端预演通过。');
  }
  copyTextFallback(lines.join('\n'), '已复制给 Agent 的指令，直接粘贴到新会话即可');
}

function copyBundleSha() {
  const h = computeBundleHashes(state.review);
  copyTextFallback(h.commitSha256, '已复制 commit_sha256');
}

async function loadBundleFromLocalFile(file) {
  const text = await file.text();
  const parsed = extractBundlePayloadFromHtmlText(text);
  if (!parsed) { toast('所选文件不是 svn-agent 审阅单 HTML（缺少内嵌审阅数据）', 'err'); return false; }
  initBundleMode(parsed, text, file.name);
  toast('已离线载入审阅 HTML：' + file.name, 'ok');
  return true;
}

function extractBundlePayloadFromHtmlText(text) {
  try {
    // Parse via DOMParser to handle attribute order/whitespace robustly
    const doc = new DOMParser().parseFromString(text, 'text/html');
    const el = doc.getElementById(BUNDLE_DATA_ID);
    if (!el) return null;
    const obj = JSON.parse(el.textContent);
    if (!obj || obj.schema !== BUNDLE_SCHEMA_ID || !obj.review) return null;
    return obj;
  } catch (_) { return null; }
}

function readEmbeddedBundlePayload() {
  const el = document.getElementById(BUNDLE_DATA_ID);
  if (!el) return null;
  try {
    const obj = JSON.parse(el.textContent);
    return (obj && obj.schema === BUNDLE_SCHEMA_ID && obj.review) ? obj : null;
  } catch (_) { return null; }
}

function initBundleMode(payload, originalHtmlText, filePathHint) {
  state.bundle = {
    payload,
    message_rule: payload.message_rule || {},
    readonly: !!payload.readonly || payload.review.kind === 'branch_compare' || payload.review.readonly === true,
    originalHtmlText: originalHtmlText || ('<!DOCTYPE html>\n' + document.documentElement.outerHTML),
    filePathHint: filePathHint || '',
  };
  // Recompute pristine HTML snapshot BEFORE any DOM mutation so exported files are clean.
  state.bundle.originalHtmlText = state.bundle.originalHtmlText;

  document.documentElement.classList.add('bundle-mode');
  document.body.classList.add('bundle-mode');
  document.getElementById('linkAllReviews').style.display = 'none';
  state.review = JSON.parse(JSON.stringify(payload.review));
  state.id = state.review.id;
  state.openCommentAt = null;
  state.editing = new Map();
  state.dirtyForm = false;
  state.collapsed = new Set();
  state.activeFileId = (state.review.files && state.review.files[0]) ? state.review.files[0].id : null;
  state.diffIndex = -1;
  state.lastDiffKey = null;
  // Offline bundle header polish: pure snapshot semantics (no live polling / refresh / online review status).
  const topStateEl = document.getElementById('topState');
  if (topStateEl) topStateEl.outerHTML = '<span class="badge b-approved" id="topState">' + (state.bundle.readonly ? '离线只读对比' : '离线审阅包') + '</span>';
  const refreshBtn = document.getElementById('btnRefresh');
  if (refreshBtn) refreshBtn.style.display = 'none';
  const subSpans = document.querySelectorAll('.toolbar-row.sub span');
  subSpans.forEach(sp => { if (sp.textContent.includes('写意见')) sp.textContent = '离线快照 · 勾选文件并确认提交说明后即可交给 Agent 提交'; });

  // Self-verify integrity of content hash on open
  const computed = computeBundleHashes(state.review);
  state.bundle.selfVerified = (computed.contentSha256 === payload.content_sha256);
  renderDetail();
  if (!state.bundle.selfVerified) {
    document.getElementById('bannerArea').innerHTML = `<div class="reject-banner" style="background:var(--red-bg);border:2px solid var(--red);font-weight:600">⛔ 警告：审阅包完整性校验失败！声明的 content_sha256=${esc(payload.content_sha256)}，实际计算=${esc(computed.contentSha256)}。本 HTML 可能已被篡改，请勿据此提交。请将原审阅单重新导出。</div>`;
    const exportBtn = document.getElementById('btnBundleExport');
    if (exportBtn) exportBtn.disabled = true;
    toast('⛔ 审阅包哈希校验失败，疑似被篡改！已禁用导出。', 'err');
  }
  // Never poll HTTP server in offline bundle mode.
}

// Drag-and-drop any .html review bundle into an open page (offline or online) to inspect it offline.
(function initBundleDragDrop() {
  const mask = document.createElement('div');
  mask.className = 'bundle-drop-mask';
  mask.id = 'bundleDropMask';
  mask.innerHTML = '<div class="bundle-drop-card">📄 松开鼠标以离线打开这份审阅 HTML</div>';
  document.body.appendChild(mask);
  let depth = 0;
  window.addEventListener('dragenter', (e) => {
    if (!e.dataTransfer || Array.from(e.dataTransfer.types || []).indexOf('Files') === -1) return;
    depth++;
    mask.classList.add('show');
  });
  window.addEventListener('dragover', (e) => { e.preventDefault(); });
  window.addEventListener('dragleave', () => {
    depth = Math.max(0, depth - 1);
    if (depth === 0) mask.classList.remove('show');
  });
  window.addEventListener('drop', async (e) => {
    e.preventDefault();
    depth = 0;
    mask.classList.remove('show');
    const f = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
    if (f) await loadBundleFromLocalFile(f);
  });
})();

