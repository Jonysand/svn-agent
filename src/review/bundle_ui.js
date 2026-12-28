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
    if (fm.binary) {
      f.push(bundleStr(fm.new_md5), String(Number.isFinite(Number(fm.new_size)) ? Math.trunc(Number(fm.new_size)) : -1), bundleStr(fm.source_url), String(Number.isFinite(Number(fm.source_rev)) ? Math.trunc(Number(fm.source_rev)) : -1));
    }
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

function isBundleReadonly() {
  return state.bundle && state.bundle.readonly;
}

function bundleMsgValid(msg) {
  const rule = (state.bundle && state.bundle.message_rule) || {};
  const t = (msg || '').trim();
  if (!t) return { ok: false, text: '提交说明不能为空' };
  if (rule.message_placeholder && (t === rule.message_placeholder || t.startsWith(rule.message_placeholder + ' '))) {
    return { ok: false, text: '提交说明仍为占位内容（' + rule.message_placeholder + '）' };
  }
  if (rule.message_regex) {
    try {
      if (!(new RegExp(rule.message_regex)).test(t)) return { ok: false, text: rule.message_hint || ('需符合提交说明规范：' + rule.message_regex) };
    } catch (_) {}
  }
  return { ok: true, text: rule.message_hint || '提交说明格式检查通过' };
}

// Pure-diff offline view: no banners, no checkboxes, no review labels. One compact context card + diff.
function renderBundleBanners() {
  const r = state.review;
  const b = state.bundle;
  const ro = isBundleReadonly();
  const targetUrl = ro
    ? ((r.extra && r.extra.url2) || r.url2 || r.base_url || '')
    : (r.dst_url || r.base_url || (r.files && r.files[0] && r.files[0].url) || '');
  const aUrl = ro ? ((r.extra && r.extra.url1) || r.url1 || '') : '';
  const mv = bundleMsgValid(r.message || '');

  document.getElementById('bannerArea').innerHTML = `
    <div class="bundle-context-bar">
      <div class="bundle-context-main">
        ${ro
          ? `<span class="bundle-url">${esc(aUrl)} → ${esc(targetUrl)}</span>`
          : `<span class="bundle-url" title="${esc(targetUrl)}">${esc(targetUrl)}</span>`}
        <span class="spacer"></span>
        <div class="bundle-actions-bar">
          <button class="btn btn-sm btn-accent has-short-label" data-short="${ro ? '复制差异说明' : '复制指令给 Agent'}" id="btnBundleCopyPrompt" title="${ro ? '复制差异说明给 Agent' : '复制提交指令给 Agent'}">${ro ? '复制差异说明给 Agent' : '复制提交指令给 Agent'}</button>
          <button class="btn btn-sm has-short-label" data-short="复制 ID" id="btnBundleCopyPath" title="电脑端复制 HTML 路径；手机端复制审阅单 review_id">复制文件路径</button>
          <button class="btn btn-sm has-short-label" data-short="打开 HTML" id="btnBundleOpenOther" title="打开或拖入另一份审阅 HTML">打开其他 HTML</button>
          <input type="file" accept=".html,text/html" id="bundleOpenFileInput" style="display:none">
        </div>
      </div>
    </div>
  `;

  const copyPromptBtn = document.getElementById('btnBundleCopyPrompt');
  if (copyPromptBtn) copyPromptBtn.onclick = () => copyBundleAgentPrompt();
  const copyPathBtn = document.getElementById('btnBundleCopyPath');
  if (copyPathBtn) copyPathBtn.onclick = () => copyBundlePath();
  const openOtherBtn = document.getElementById('btnBundleOpenOther');
  const fInp = document.getElementById('bundleOpenFileInput');
  if (openOtherBtn && fInp) {
    openOtherBtn.onclick = () => fInp.click();
    fInp.onchange = (e) => { const f = e.target.files && e.target.files[0]; if (f) loadBundleFromLocalFile(f); };
  }
}

function renderBundleSidePanel() {
  // Right panel is optional (toggleable via top-right button); only shows metadata + commit target summary.
  const r = state.review;
  const ro = isBundleReadonly();
  const side = document.getElementById('sideRight');
  const info = ro
    ? `<div class="kv" style="word-break:break-all"><b>基准 A</b><span class="mono" style="font-size:0.76rem">${esc((r.extra && r.extra.url1) || r.url1 || '')}</span></div>
       <div class="kv" style="word-break:break-all"><b>目标 B</b><span class="mono" style="font-size:0.76rem">${esc((r.extra && r.extra.url2) || r.url2 || '')}</span></div>`
    : `<div class="kv" style="word-break:break-all"><b>提交目标</b><span class="mono" style="font-size:0.78rem">${esc(r.dst_url || r.base_url || '')}</span></div>
       <div class="kv" style="word-break:break-all"><span class="mono" style="font-size:0.76rem">${esc(r.message || '')}</span></div>`;
  side.innerHTML = `
    <div class="side-section">
      <div class="side-card-title">信息</div>
      ${info}
      <div class="kv"><b>文件数</b>${(r.files || []).length} 个</div>
      <div class="kv"><b>增删行</b><span class="stat-add">+${r.total_additions || 0}</span> <span class="stat-del">-${r.total_deletions || 0}</span></div>
    </div>
  `;
}

// Kept for backwards-compat with tests and programmatic selection (does not render checkboxes in diff-only UI).
function serializeBundlePayloadForExport() {
  const b = state.bundle;
  const cloneMeta = JSON.parse(JSON.stringify(state.review));
  const hashes = computeBundleHashes(cloneMeta);
  cloneMeta.commit_sha256 = hashes.commitSha256;
  cloneMeta.content_sha256 = b.payload.content_sha256;
  return {
    schema: BUNDLE_SCHEMA_ID,
    exported_at: Math.floor(Date.now() / 1000),
    exported_at_str: b.payload.exported_at_str || '',
    source_review_id: b.payload.source_review_id || cloneMeta.id,
    content_sha256: b.payload.content_sha256,
    commit_sha256: hashes.commitSha256,
    readonly: isBundleReadonly(),
    message_rule: b.message_rule || b.payload.message_rule || {},
    review: cloneMeta,
  };
}

function buildSelfContainedHtmlWithPayload(outPayload) {
  const dp = new DOMParser().parseFromString('<!DOCTYPE html>\n' + state.bundle.originalHtmlText, 'text/html');
  const dataEl = dp.getElementById(BUNDLE_DATA_ID);
  if (!dataEl) throw new Error('未找到审阅数据脚本标签');
  dataEl.textContent = JSON.stringify(outPayload).replace(/&/g, '\\u0026').replace(/</g, '\\u003c').replace(/>/g, '\\u003e');
  return '<!DOCTYPE html>\n' + dp.documentElement.outerHTML;
}

// Kept for programmatic/tests; simplified UI no longer surfaces a separate "confirmed" concept.
function exportConfirmedBundleHtml() {
  try {
    const payload = serializeBundlePayloadForExport();
    const html = buildSelfContainedHtmlWithPayload(payload);
    const blob = new Blob([html], { type: 'text/html;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    const idPart = String(payload.review.id || 'review').replace(/[^a-zA-Z0-9_-]/g, '-');
    a.href = url;
    a.download = 'svn-review-' + idPart + '.html';
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 3000);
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
  openModalHtml('<h3>复制给 Agent</h3><textarea readonly class="mono" id="bundleCopyTextarea" style="width:100%;height:280px;user-select:all;-webkit-user-select:all">' + esc(text) + '</textarea><div style="display:flex;justify-content:flex-end;gap:8px;margin-top:10px"><button type="button" class="btn" id="btnModalCopyAgain">复制文本</button><button type="button" class="btn" onclick="closeModal()">关闭</button></div>');
  const ta = document.getElementById('bundleCopyTextarea');
  if (ta) {
    setTimeout(() => { try { ta.focus(); ta.setSelectionRange(0, ta.value.length); } catch (_) {} }, 40);
    ta.addEventListener('click', () => { try { ta.focus(); ta.setSelectionRange(0, ta.value.length); } catch (_) {} });
  }
  const copyAgain = document.getElementById('btnModalCopyAgain');
  if (copyAgain) copyAgain.onclick = () => {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(() => toast('已复制到剪贴板', 'ok')).catch(() => { if (ta) { ta.focus(); ta.select(); } });
    } else if (ta) { ta.focus(); ta.select(); }
  };
}

function localPathFromFileUrl() {
  // On a phone opening a shared HTML file, the local sandbox path belongs to the phone and is not visible to desktop agents.
  if (typeof isTouchMobileDevice === 'function' && isTouchMobileDevice()) return '';
  if (state.review && state.review.bundle_file_path) return state.review.bundle_file_path;
  try {
    if (location.protocol !== 'file:') return state.bundle.filePathHint || '';
    let p = decodeURIComponent(location.pathname);
    if (/^\/[a-zA-Z]:/.test(p)) p = p.slice(1);
    return p.replace(/\//g, '\\');
  } catch (_) { return state.bundle.filePathHint || ''; }
}

function copyBundlePath() {
  const mobileViewer = typeof isTouchMobileDevice === 'function' && isTouchMobileDevice();
  if (mobileViewer) {
    copyTextFallback(String(state.review.id || ''), '已复制审阅单 review_id：' + (state.review.id || ''));
    return;
  }
  const p = localPathFromFileUrl() || state.bundle.filePathHint;
  if (p) copyTextFallback(p, '已复制 HTML 文件路径：' + p);
  else openBundleCopyModal(location.href);
}

function copyBundleAgentPrompt() {
  const ro = isBundleReadonly();
  const b = state.bundle;
  const mobileViewer = typeof isTouchMobileDevice === 'function' && isTouchMobileDevice();
  const diskPath = localPathFromFileUrl() || (!mobileViewer ? (b.filePathHint || '') : '');
  const contentSha = b.payload.content_sha256 || (b.payload.review && b.payload.review.content_sha256) || '';
  const rid = state.review.id || '';
  const lines = [];
  if (ro) {
    lines.push('请阅读这份 SVN 差异对比 HTML 文件并帮我分析差异（只读，不要提交）：');
    if (diskPath) {
      lines.push('文件路径：' + diskPath);
    } else {
      lines.push('审阅单 review_id：' + rid);
      if (contentSha) lines.push('审阅内容指纹 content_sha256：' + contentSha);
      lines.push('提示：我正在手机上查看这份对比 HTML。请用 svn_review_get(review_id=' + JSON.stringify(rid) + (contentSha ? (', expected_content_sha256=' + JSON.stringify(contentSha)) : '') + ', with_diff=true) 在你所在电脑本地读取完整 diff；若本地找不到该 review_id，请告诉我把 HTML 文件发到电脑上再分析。');
    }
    lines.push('标题：' + (state.review.title || ''));
    if (diskPath) lines.push('可用 svn_review_get(review_file="<HTML路径>", with_diff=true) 读取完整 diff，或直接把该 HTML 拖进工作目录读取。');
  } else {
    const msg = (state.review.message || '').trim();
    const files = state.review.files || [];
    const incFiles = files.filter(x => x.included !== false);
    const excludedOptIn = files.filter(x => x.auto_excluded_conflict && x.included === false);
    const conflicted = files.filter(x => x.conflicted);
    const ids = incFiles.map(x => x.id);
    lines.push('请把这份 HTML 审阅包里的改动提交到 SVN（我已审阅 diff）：');
    if (diskPath) {
      lines.push('HTML 文件路径：' + diskPath);
    } else {
      lines.push('审阅单 review_id：' + rid);
      if (contentSha) lines.push('审阅内容指纹 content_sha256：' + contentSha);
      lines.push('说明：我正在手机上查看这份 HTML，请在你所在电脑本地按 review_id 定位同一份审阅单，并用 content_sha256 确认与我审阅的内容完全一致后再提交；若本地找不到该 review_id，请停下告诉我把 HTML 文件发到电脑上。');
    }
    lines.push('提交说明 message：' + msg);
    lines.push('本次要提交的文件（共 ' + ids.length + ' 个）：' + incFiles.map(x => x.id + '=' + x.path).join('；'));
    const binInc = incFiles.filter(x => x.binary);
    if (binInc.length) {
      lines.push('其中包含 ' + binInc.length + ' 个二进制文件（HTML 未内嵌二进制字节）：提交时 svn-agent 会根据 HTML 内记录的 source_url/source_rev 或本机 CAS 按 MD5 精确拉取并校验与 new_md5/字节大小完全一致后写入；若我另外给你指定了本地二进制文件路径，请用 binary_file_overrides 传入本地文件路径。');
    }
    if (excludedOptIn.length) {
      lines.push('以下 ' + excludedOptIn.length + ' 个合并冲突/待选择项我明确不纳入本次提交（不要提交它们）：' + excludedOptIn.map(x => x.path).join('；'));
    }
    if (conflicted.length) {
      lines.push('注意：以下文件仍有未解决的冲突标记：' + conflicted.map(x => x.path).join('；') + '。请先帮我列出冲突并解决，不要直接提交。');
    } else if (!diskPath) {
      lines.push('请调用 MCP 工具 svn_review_commit 并传 review_id=' + JSON.stringify(rid) + '、expected_content_sha256=' + JSON.stringify(contentSha) + '、approve_first=true、included_files=' + JSON.stringify(ids) + '、message=' + JSON.stringify(msg) + '。若本地 MCP 尚未重启支持 expected_content_sha256，可运行 CLI：svn-agent review commit "' + rid + '" --expect-sha256 "' + contentSha + '" --approve-first --files "' + ids.join(',') + '" --message ' + JSON.stringify(msg) + '。');
    } else {
      lines.push('请调用 MCP 工具 svn_review_commit 并传 review_file="<HTML路径>"、approve_first=true、included_files=' + JSON.stringify(ids) + '、message=' + JSON.stringify(msg) + '。也可运行 CLI：svn-agent review commit --file "' + diskPath + '" --approve-first --files "' + ids.join(',') + '" --message ' + JSON.stringify(msg) + '。');
    }
    lines.push('要求：必须先通过哈希完整性校验和 base_rev 乐观锁检查，若远端有并发修改冲突请停止并告诉我，不要强行覆盖；本次只需执行一次提交。');
  }
  copyTextFallback(lines.join('\n'), '已复制指令，直接粘贴给任意会话的 Agent 即可');
}

function copyBundleSha() {
  const h = computeBundleHashes(state.review);
  copyTextFallback(h.commitSha256, '已复制 commit_sha256');
}

async function loadBundleFromLocalFile(file) {
  const text = await file.text();
  const parsed = extractBundlePayloadFromHtmlText(text);
  if (!parsed) { toast('所选文件不是 svn-agent 审阅 HTML（缺少内嵌审阅数据）', 'err'); return false; }
  // Store original HTML text WITHOUT current DOM runtime classes, using pristine template snapshot from originalHtmlText
  const prevFilePath = state.bundle ? state.bundle.filePathHint : '';
  initBundleMode(parsed, state.bundle ? state.bundle.originalHtmlText : text, prevFilePath || '');
  // Show clean filename in top title tooltip
  toast('已离线打开：' + file.name, 'ok');
  return true;
}

function extractBundlePayloadFromHtmlText(text) {
  try {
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
  // Capture pristine HTML template before we touch the DOM (preserve exact original innerHTML of scripts & styles)
  const pristineHtml = originalHtmlText || ('<!DOCTYPE html>\n' + document.documentElement.outerHTML);
  let pathHint = filePathHint || '';
  state.bundle = {
    payload,
    message_rule: payload.message_rule || {},
    readonly: !!payload.readonly || payload.review.kind === 'branch_compare' || payload.review.readonly === true,
    originalHtmlText: pristineHtml,
    filePathHint: pathHint,
  };

  document.documentElement.classList.add('bundle-mode');
  document.body.classList.add('bundle-mode');
  const linkAll = document.getElementById('linkAllReviews');
  if (linkAll) linkAll.style.display = 'none';
  document.getElementById('layout').classList.remove('list-mode');
  // Pure diff focus: desktop opens left file list (right closed); narrow/drawer screens open with both closed so diff is immediately visible.
  const ly = document.getElementById('layout');
  if (isDrawerViewport()) {
    ly.classList.add('hide-left', 'hide-right');
  } else {
    ly.classList.remove('hide-left');
    if (!state.bundle.readonly) ly.classList.add('hide-right');
  }
  if (typeof syncPanelToggleUi === 'function') syncPanelToggleUi();

  state.review = JSON.parse(JSON.stringify(payload.review));
  state.id = state.review.id;
  state.openCommentAt = null;
  state.editing = new Map();
  state.dirtyForm = false;
  state.collapsed = new Set();
  state.search = '';
  state.filter = 'all';
  state.onlyUnreviewed = false;
  const fsEl = document.getElementById('fileSearch');
  if (fsEl) fsEl.value = '';
  state.activeFileId = (state.review.files && state.review.files[0]) ? state.review.files[0].id : null;
  state.diffIndex = -1;
  state.lastDiffKey = null;

  const refreshBtn = document.getElementById('btnRefresh');
  if (refreshBtn) refreshBtn.style.display = 'none';
  const tbHint = document.getElementById('tbHintRight');
  if (tbHint) tbHint.textContent = '';
  const subToolbarRow = document.querySelector('.toolbar-row.sub');
  if (subToolbarRow) subToolbarRow.style.display = 'none';

  const computed = computeBundleHashes(state.review);
  state.bundle.selfVerified = (computed.contentSha256 === payload.content_sha256);
  renderDetail();
  if (!state.bundle.selfVerified) {
    document.getElementById('bannerArea').innerHTML = '<div class="reject-banner" style="background:var(--red-bg);border:2px solid var(--red);font-weight:600">⛔ 警告：审阅包完整性校验失败（文件可能被篡改）。请勿据此提交，请让 Agent 重新导出审阅 HTML。</div>';
    toast('⛔ 审阅包哈希校验失败，疑似被篡改！', 'err');
  }
}

// Drag-and-drop any .html review bundle into an open page to inspect it.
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
