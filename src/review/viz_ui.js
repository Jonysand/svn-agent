(function () {
  var root = document.getElementById("__VIZ_ROOT_ID__");
  if (!root || root.getAttribute("data-init") === "1") return;
  root.setAttribute("data-init", "1");

  var dataEl = document.getElementById("__VIZ_DATA_ID__");
  var D = {};
  try {
    D = JSON.parse(dataEl ? dataEl.textContent : "{}");
  } catch (e) {
    D = { fs: [] };
  }
  if (dataEl) dataEl.remove();

  var files = Array.isArray(D.fs) ? D.fs : [];
  var mode = "split";
  var fontSize = 14;
  var activeIdx = 0;
  var showAll = false;
  var showFilesBar = true;
  var linkHScroll = true;
  var navIdx = -1;
  var lastLinkScrollLeft = 0;

  try {
    var ws = window.openai && window.openai.widgetState;
    if (ws && ws.privateContent && typeof ws.privateContent === "object") {
      var sp = ws.privateContent;
      if (sp.mode === "inline" || sp.mode === "split") mode = sp.mode;
      if (typeof sp.fontSize === "number" && sp.fontSize >= 11 && sp.fontSize <= 22) fontSize = sp.fontSize;
    }
  } catch (e) {}

  function persistState() {
    try {
      if (window.openai && typeof window.openai.setWidgetState === "function") {
        window.openai.setWidgetState({
          privateContent: { mode: mode, fontSize: fontSize, showAll: showAll }
        }).catch(function () {});
      }
    } catch (e) {}
  }

  function el(role) { return root.querySelector('[data-role="' + role + '"]'); }

  function escHtml(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
  }

  function escCode(s) {
    return String(s == null ? "" : s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  }

  function renderWithSpans(text, spans) {
    var chars = Array.from(String(text == null ? "" : text));
    if (!Array.isArray(spans) || spans.length === 0) return escCode(chars.join(""));
    var out = "";
    var pos = 0;
    var sorted = spans.slice().sort(function (a, b) { return a[0] - b[0]; });
    for (var i = 0; i < sorted.length; i++) {
      var st = Math.max(pos, sorted[i][0]);
      var en = Math.min(chars.length, sorted[i][1]);
      if (st >= en) continue;
      if (st > pos) out += escCode(chars.slice(pos, st).join(""));
      out += '<span class="sv-hl">' + escCode(chars.slice(st, en).join("")) + "</span>";
      pos = en;
    }
    if (pos < chars.length) out += escCode(chars.slice(pos).join(""));
    return out || " ";
  }

  function changeLabel(c) {
    if (c === "added" || c === "A") return "新增";
    if (c === "deleted" || c === "D") return "删除";
    if (c === "replaced" || c === "R") return "替换";
    return "修改";
  }

  function lineH() { return Math.round(fontSize * 1.5); }
  function gutterFontPx() { return Math.max(10, Math.round(fontSize * 0.86)); }

  function buildSplitPairs(ls) {
    var pairs = [];
    var dels = [];
    var adds = [];
    function flush() {
      if (!dels.length && !adds.length) return;
      var n = Math.max(dels.length, adds.length);
      for (var i = 0; i < n; i++) pairs.push([dels[i] || null, adds[i] || null, i === 0]);
      dels = [];
      adds = [];
    }
    for (var j = 0; j < ls.length; j++) {
      var ln = ls[j];
      if (ln[0] === "del") dels.push(ln);
      else if (ln[0] === "add") adds.push(ln);
      else { flush(); pairs.push([ln, ln, false]); }
    }
    flush();
    return pairs;
  }

  function renderCodeLine(ln, side, lh) {
    if (!ln) {
      return '<div class="sv-code-line sv-code-empty" data-side="' + side + '"></div>';
    }
    var t = ln[0];
    var cls = t === "add" ? "sv-add-line" : t === "del" ? "sv-del-line" : "";
    var sign = t === "add" ? "+" : t === "del" ? "-" : " ";
    return '<div class="sv-code-line ' + cls + '" data-side="' + side + '">' +
      '<span class="sv-sg">' + sign + "</span>" +
      renderWithSpans(ln[3], ln[4]) + "</div>";
  }

  function renderNumCell(no, lh, fsPx, rowIdx, isChg, side) {
    var txt = no == null ? "" : String(no);
    return '<div class="sv-num-cell" data-side="' + side + '" data-row="' + rowIdx + '"' + (isChg ? ' data-chg="1"' : "") +
      ' style="font-size:' + fsPx + 'px">' +
      escHtml(txt) + "</div>";
  }

  function renderOneFile(f, idx) {
    var wrap = document.createElement("div");
    wrap.className = "sv-file-block";
    wrap.setAttribute("data-file-idx", String(idx));

    var head = document.createElement("div");
    head.className = "sv-file-head";
    head.innerHTML =
      '<span class="sv-file-path" title="' + escHtml(f.p) + '">' + escHtml(f.p) + "</span>" +
      '<span class="sv-meta-tag">' + escHtml(changeLabel(f.c)) + "</span>" +
      (f.cf ? '<span class="sv-conflict-tag">冲突</span>' : "") +
      (!f.inc ? '<span class="sv-meta-tag">已排除</span>' : "") +
      '<span class="sv-count sv-add">+' + (f.a || 0) + '</span> <span class="sv-count sv-del">-' + (f.d || 0) + "</span>";
    wrap.appendChild(head);

    if (f.pc && f.pc.length) {
      var pcDiv = document.createElement("div");
      pcDiv.className = "sv-prop";
      pcDiv.textContent = "属性变更: " + f.pc.map(function (p) { return typeof p === "string" ? p : JSON.stringify(p); }).join("; ");
      wrap.appendChild(pcDiv);
    }

    if (f.b) {
      var bin = document.createElement("div");
      bin.className = "sv-binary";
      var bl = [
        "二进制文件（仅标记，不在审阅预览中展开字节）",
        "大小: " + (f.sz || 0) + " B" + (f.md5 ? "  ·  MD5: " + f.md5 : "")
      ];
      if (f.su) bl.push("来源: " + f.su + (f.sr > 0 ? " @ r" + f.sr : ""));
      bin.textContent = bl.join("\n");
      wrap.appendChild(bin);
      return wrap;
    }

    var hs = Array.isArray(f.hs) ? f.hs : [];
    if (!hs.length) {
      var empty = document.createElement("div");
      empty.className = "sv-binary";
      empty.textContent = f.pc && f.pc.length ? "（仅属性变更，无文本行差异）" : "（无文本行差异）";
      wrap.appendChild(empty);
      return wrap;
    }

    var vscroll = document.createElement("div");
    vscroll.className = "sv-vscroll";
    vscroll.style.setProperty("--sv-lh", lineH() + "px");
    vscroll.style.setProperty("--sv-fs", fontSize + "px");
    vscroll.style.setProperty("--sv-gfs", gutterFontPx() + "px");
    vscroll.style.fontSize = fontSize + "px";

    var lh = lineH();
    var fsPx = gutterFontPx();
    var sideLPanes = [];
    var sideRPanes = [];
    var allCodePanes = [];

    for (var h = 0; h < hs.length; h++) {
      var hunk = hs[h];
      var hb = document.createElement("div");
      hb.className = "sv-hbar";
      hb.setAttribute("data-hunk", "1");
      hb.textContent = "@@ -" + hunk.os + "," + hunk.oc + " +" + hunk.ns + "," + hunk.nc + " @@";
      vscroll.appendChild(hb);

      if (mode === "split") {
        var pairs = buildSplitPairs(hunk.ls || []);
        var rowFlex = document.createElement("div");
        rowFlex.className = "sv-split-hunk";
        rowFlex.style.cssText = "display:flex;flex-direction:row;align-items:flex-start;width:100%;margin:0;padding:0;box-sizing:border-box;overflow:hidden;";

        var leftSide = document.createElement("div");
        leftSide.className = "sv-side sv-side-l";
        leftSide.setAttribute("data-pane", "l");
        leftSide.style.cssText = "display:flex;flex-direction:row;flex:1 1 50%;width:50%;min-width:0;margin:0;padding:0;box-sizing:border-box;overflow:hidden;";
        var rightSide = document.createElement("div");
        rightSide.className = "sv-side sv-side-r";
        rightSide.setAttribute("data-pane", "r");
        rightSide.style.cssText = "display:flex;flex-direction:row;flex:1 1 50%;width:50%;min-width:0;margin:0;padding:0;box-sizing:border-box;overflow:hidden;";

        var lGut = document.createElement("div");
        lGut.className = "sv-gut-col";
        lGut.style.cssText = "flex:0 0 44px;width:44px;min-width:44px;max-width:44px;margin:0;padding:0;box-sizing:border-box;overflow:hidden;";
        var lCode = document.createElement("div");
        lCode.className = "sv-code-scroll";
        lCode.setAttribute("data-code-scroll", "l");
        lCode.style.cssText = "flex:1 1 auto;min-width:0;margin:0;padding:0;overflow-x:auto;overflow-y:hidden;box-sizing:border-box;";

        var rGut = document.createElement("div");
        rGut.className = "sv-gut-col";
        rGut.style.cssText = "flex:0 0 44px;width:44px;min-width:44px;max-width:44px;margin:0;padding:0;box-sizing:border-box;overflow:hidden;";
        var rCode = document.createElement("div");
        rCode.className = "sv-code-scroll";
        rCode.setAttribute("data-code-scroll", "r");
        rCode.style.cssText = "flex:1 1 auto;min-width:0;margin:0;padding:0;overflow-x:auto;overflow-y:hidden;box-sizing:border-box;";

        var lg = "", lc = "", rg = "", rc = "";
        for (var i = 0; i < pairs.length; i++) {
          var L = pairs[i][0], R = pairs[i][1], isStart = pairs[i][2];
          lg += renderNumCell(L ? L[1] : null, lh, fsPx, i, isStart && L !== null, "l");
          rg += renderNumCell(R ? R[2] : null, lh, fsPx, i, isStart, "r");
          lc += renderCodeLine(L, "l", lh);
          rc += renderCodeLine(R, "r", lh);
        }
        lGut.innerHTML = lg; lCode.innerHTML = lc;
        rGut.innerHTML = rg; rCode.innerHTML = rc;
        wrapInCodeBody(lCode, lc);
        wrapInCodeBody(rCode, rc);
        leftSide.appendChild(lGut); leftSide.appendChild(lCode);
        rightSide.appendChild(rGut); rightSide.appendChild(rCode);
        rowFlex.appendChild(leftSide); rowFlex.appendChild(rightSide);
        vscroll.appendChild(rowFlex);
        sideLPanes.push(lCode); sideRPanes.push(rCode);
        allCodePanes.push(lCode, rCode);
      } else {
        var rawLs = hunk.ls || [];
        var iFlex = document.createElement("div");
        iFlex.className = "sv-inline-hunk";
        iFlex.setAttribute("data-pane", "i");
        iFlex.style.cssText = "display:flex;flex-direction:row;align-items:flex-start;width:100%;margin:0;padding:0;box-sizing:border-box;overflow:hidden;";
        var iGut = document.createElement("div");
        iGut.className = "sv-gut-col sv-gut-dual";
        iGut.style.cssText = "flex:0 0 84px;width:84px;min-width:84px;max-width:84px;margin:0;padding:0;box-sizing:border-box;overflow:hidden;";
        var iCode = document.createElement("div");
        iCode.className = "sv-code-scroll";
        iCode.setAttribute("data-code-scroll", "i");
        iCode.style.cssText = "flex:1 1 auto;min-width:0;margin:0;padding:0;overflow-x:auto;overflow-y:hidden;box-sizing:border-box;";
        var ig = "", ic = "";
        for (var k = 0; k < rawLs.length; k++) {
          var ln = rawLs[k];
          var prevCtx = k === 0 || rawLs[k - 1][0] === "ctx";
          var chg = ln[0] !== "ctx" && prevCtx;
          ig += '<div class="sv-num-cell sv-dual-cell"' + (chg ? ' data-chg="1"' : "") +
            '><span class="sv-on">' + escHtml(ln[1] == null ? "" : String(ln[1])) + '</span>' +
            '<span class="sv-nn">' + escHtml(ln[2] == null ? "" : String(ln[2])) + "</span></div>";
          ic += renderCodeLine(ln, "i", lh);
        }
        iGut.innerHTML = ig; iCode.innerHTML = ic;
        wrapInCodeBody(iCode, ic);
        iFlex.appendChild(iGut); iFlex.appendChild(iCode);
        vscroll.appendChild(iFlex);
        allCodePanes.push(iCode);
      }
    }

    bindHScrollSync(sideLPanes, sideRPanes, allCodePanes);
    wrap.appendChild(vscroll);
    return wrap;
  }

  function wrapInCodeBody(scrollEl, html) {
    var body = document.createElement("div");
    body.className = "sv-code-body";
    body.style.cssText = "display:block;width:max-content;min-width:0;margin:0;padding:0;border:0;";
    body.innerHTML = html;
    scrollEl.innerHTML = "";
    scrollEl.appendChild(body);
  }

  function equalizeCodeWidths(container) {
    var bodies = container.querySelectorAll(".sv-code-body");
    var maxW = 0;
    for (var i = 0; i < bodies.length; i++) {
      bodies[i].style.width = "max-content";
      bodies[i].style.minWidth = "0";
      var w = bodies[i].scrollWidth || Math.ceil(bodies[i].getBoundingClientRect().width) || 0;
      if (w > maxW) maxW = w;
    }
    if (maxW <= 0) return;
    for (var j = 0; j < bodies.length; j++) {
      bodies[j].style.minWidth = "0";
      bodies[j].style.width = maxW + "px";
    }
  }

  function bindHScrollSync(lPanes, rPanes, allPanes) {
    var syncing = false;
    allPanes.forEach(function (p) {
      p.addEventListener("scroll", function () {
        if (syncing) return;
        syncing = true;
        var side = p.getAttribute("data-code-scroll");
        if (linkHScroll) {
          lastLinkScrollLeft = p.scrollLeft;
          allPanes.forEach(function (q) { if (q !== p) q.scrollLeft = p.scrollLeft; });
        } else {
          var group = side === "l" ? lPanes : side === "r" ? rPanes : allPanes;
          group.forEach(function (q) { if (q !== p) q.scrollLeft = p.scrollLeft; });
        }
        syncing = false;
      });
    });
  }

  function collectHunkAnchors() {
    var list = Array.prototype.slice.call(root.querySelectorAll('[data-role="stage"] [data-chg="1"]'));
    if (!list.length) list = Array.prototype.slice.call(root.querySelectorAll('[data-role="stage"] [data-hunk="1"]'));
    return list;
  }

  function scrollToAnchor(anchor, container) {
    if (!anchor || !container) return;
    if (linkHScroll) {
      var all = container.querySelectorAll("[data-code-scroll]");
      for (var i = 0; i < all.length; i++) all[i].scrollLeft = lastLinkScrollLeft;
    }
    var top = anchor.getBoundingClientRect().top - container.getBoundingClientRect().top + container.scrollTop - 8;
    container.scrollTop = Math.max(0, top);
  }

  function renderStage() {
    var stage = el("stage");
    var sel = el("file-select");
    if (sel && sel.value !== String(activeIdx)) sel.value = String(activeIdx);
    stage.innerHTML = "";
    navIdx = -1;
    if (!files.length) {
      stage.innerHTML = '<div class="sv-empty">没有可展示的文本差异文件。</div>';
      el("file-counter").textContent = "0 / 0";
      renderFilesBar();
      return;
    }
    if (showAll) {
      var maxFiles = Math.min(files.length, 40);
      for (var i = 0; i < maxFiles; i++) stage.appendChild(renderOneFile(files[i], i));
      if (files.length > maxFiles) {
        var note = document.createElement("div");
        note.className = "sv-trunc-note";
        note.textContent = "内嵌视图一次最多连续展示 40 个文件；其余文件请用上方下拉框选择查看。";
        stage.appendChild(note);
      }
      el("file-counter").textContent = "全部 (" + maxFiles + "/" + files.length + ")";
    } else {
      if (activeIdx < 0) activeIdx = 0;
      if (activeIdx >= files.length) activeIdx = files.length - 1;
      stage.appendChild(renderOneFile(files[activeIdx], activeIdx));
      el("file-counter").textContent = (activeIdx + 1) + " / " + files.length;
    }
    equalizeCodeWidths(stage);
    renderFilesBar();
  }

  function renderFilesBar() {
    var bar = el("filebar");
    if (!bar) return;
    bar.style.display = showFilesBar ? "" : "none";
    if (!showFilesBar) return;
    bar.innerHTML = "";
    var limit = Math.min(files.length, 80);
    for (var i = 0; i < limit; i++) {
      (function (i) {
        var f = files[i];
        var b = document.createElement("button");
        b.type = "button";
        b.className = "btn btn-ghost sv-chip" + (!showAll && i === activeIdx ? " is-selected" : "");
        b.setAttribute("aria-pressed", String(!showAll && i === activeIdx));
        var name = String(f.p || "").split("/").pop();
        b.textContent = name;
        b.setAttribute("data-tooltip", f.p + "  (+" + (f.a || 0) + "/-" + (f.d || 0) + ")");
        b.addEventListener("click", function () {
          activeIdx = i;
          if (showAll) { showAll = false; syncAllBtn(); }
          renderStage();
        });
        bar.appendChild(b);
      })(i);
    }
  }

  function syncAllBtn() {
    var b = el("btn-all");
    if (b) {
      b.setAttribute("aria-pressed", String(showAll));
      b.textContent = showAll ? "单文件聚焦" : "连续看全部";
    }
  }

  function setStatus(msg) { var s = el("status"); if (s) s.textContent = msg; }

  function copyText(text, okMsg) {
    if (!text) return;
    function fallback() {
      try {
        var ta = document.createElement("textarea");
        ta.value = text;
        ta.style.cssText = "position:fixed;left:-9999px;";
        root.appendChild(ta); ta.select();
        var ok = document.execCommand("copy");
        ta.remove();
        setStatus(ok ? okMsg : "复制失败，请手动复制");
      } catch (e) { setStatus("复制不可用"); }
    }
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(function () { setStatus(okMsg); }, fallback);
      } else fallback();
    } catch (e) { fallback(); }
  }

  function commitInstruction() {
    return "我已审阅并确认提交这份 SVN 审阅单。审阅文件: " + (D.hp || "") +
      "，content_sha256: " + (D.cs || "") + "。请调用 svn_review_commit(review_file=\"" + (D.hp || "") +
      "\", approve_first=true, expected_content_sha256=\"" + (D.cs || "") + "\") 提交（使用审阅单内提交说明），完成后告诉我新的 revision。";
  }

  function buildPromptDialog(prefill, title) {
    var overlay = document.createElement("div");
    overlay.className = "sv-dialog-backdrop";
    var box = document.createElement("div");
    box.className = "sv-dialog card";
    box.setAttribute("role", "dialog");
    box.innerHTML =
      '<div class="sv-dialog-title">' + escHtml(title || "发送给 Agent") + "</div>" +
      '<textarea class="form-control sv-ta" rows="5"></textarea>' +
      '<div class="viz-row sv-dialog-actions">' +
      '<button type="button" class="btn btn-primary" data-act="send">发送给 Agent</button>' +
      '<button type="button" class="btn" data-act="copy">复制指令</button>' +
      '<button type="button" class="btn btn-ghost" data-act="close">关闭</button>' +
      "</div>" +
      '<div class="text-small text-muted sv-dialog-hint">也可直接在下方对话输入框粘贴指令。</div>';
    overlay.appendChild(box);
    root.appendChild(overlay);
    var ta = box.querySelector("textarea");
    ta.value = prefill;
    function close() { overlay.remove(); }
    overlay.addEventListener("click", function (ev) { if (ev.target === overlay) close(); });
    box.querySelector('[data-act="close"]').addEventListener("click", close);
    box.querySelector('[data-act="copy"]').addEventListener("click", function () { copyText(ta.value, "指令已复制"); });
    box.querySelector('[data-act="send"]').addEventListener("click", function () {
      var promptText = ta.value.trim();
      if (!promptText) return;
      try {
        if (window.openai && typeof window.openai.sendFollowUpMessage === "function") {
          window.openai.sendFollowUpMessage({ prompt: promptText, title: "SVN 审阅操作" }).then(function () {
            setStatus("已交给 Codex 转发给当前会话 Agent"); close();
          }, function () { copyText(promptText, "已复制指令，请粘贴到对话中发送"); });
        } else {
          copyText(promptText, "当前环境不支持直接转发，已复制指令"); close();
        }
      } catch (e) { copyText(promptText, "已复制指令，请粘贴到对话中发送"); }
    });
    ta.focus();
  }

  function jumpHunk(dir) {
    var anchors = collectHunkAnchors();
    if (!anchors.length) {
      setStatus("当前视图没有变更块（可切换“连续看全部”浏览其他文件）");
      return;
    }
    var next = navIdx < 0 ? (dir > 0 ? 0 : anchors.length - 1) : navIdx + dir;
    if (next < 0) {
      if (!showAll && files.length > 1 && activeIdx > 0) {
        activeIdx -= 1; renderStage();
        var a2 = collectHunkAnchors();
        navIdx = a2.length - 1;
        scrollToAnchor(a2[navIdx], el("stage").querySelector(".sv-vscroll"));
        setStatus("上一个文件 · 变更 " + (navIdx + 1) + " / " + a2.length);
        return;
      }
      next = 0;
    } else if (next >= anchors.length) {
      if (!showAll && files.length > 1 && activeIdx < files.length - 1) {
        activeIdx += 1; renderStage();
        var a3 = collectHunkAnchors();
        navIdx = a3.length ? 0 : -1;
        if (a3.length) scrollToAnchor(a3[0], el("stage").querySelector(".sv-vscroll"));
        setStatus("下一个文件 · 变更 1 / " + a3.length);
        return;
      }
      next = anchors.length - 1;
    }
    navIdx = next;
    scrollToAnchor(anchors[next], el("stage").querySelector(".sv-vscroll"));
    setStatus("定位到变更 " + (next + 1) + " / " + anchors.length);
  }

  function syncModeBtn() {
    var b = el("btn-mode");
    b.textContent = mode === "split" ? "并排视图" : "行内视图";
    b.setAttribute("aria-pressed", mode === "split" ? "true" : "false");
  }

  function bind() {
    el("btn-mode").addEventListener("click", function () {
      mode = mode === "split" ? "inline" : "split";
      syncModeBtn(); renderStage(); persistState();
    });
    el("btn-font-dec").addEventListener("click", function () {
      fontSize = Math.max(11, fontSize - 1);
      el("font-label").textContent = fontSize + "px";
      renderStage(); persistState();
    });
    el("btn-font-inc").addEventListener("click", function () {
      fontSize = Math.min(22, fontSize + 1);
      el("font-label").textContent = fontSize + "px";
      renderStage(); persistState();
    });
    el("btn-prev-file").addEventListener("click", function () {
      if (!files.length) return;
      showAll = false; syncAllBtn();
      activeIdx = (activeIdx - 1 + files.length) % files.length;
      renderStage();
    });
    el("btn-next-file").addEventListener("click", function () {
      if (!files.length) return;
      showAll = false; syncAllBtn();
      activeIdx = (activeIdx + 1) % files.length;
      renderStage();
    });
    el("file-select").addEventListener("change", function (ev) {
      var idx = parseInt(ev.target.value, 10);
      if (!isNaN(idx)) { activeIdx = idx; showAll = false; syncAllBtn(); renderStage(); }
    });
    el("btn-all").addEventListener("click", function () {
      showAll = !showAll; syncAllBtn(); renderStage(); persistState();
    });
    el("btn-prev-hunk").addEventListener("click", function () { jumpHunk(-1); });
    el("btn-next-hunk").addEventListener("click", function () { jumpHunk(1); });
    el("btn-toggle-files").addEventListener("click", function () {
      showFilesBar = !showFilesBar; renderFilesBar();
    });
    el("btn-link-scroll").addEventListener("click", function () {
      linkHScroll = !linkHScroll;
      this.setAttribute("aria-pressed", String(linkHScroll));
      this.textContent = linkHScroll ? "联动横滑" : "独立横滑";
    });

    el("btn-expand").addEventListener("click", function () {
      try {
        if (window.openai && typeof window.openai.requestDisplayMode === "function") {
          window.openai.requestDisplayMode({ mode: "fullscreen" }).catch(function () {});
        } else setStatus("可点击 Codex 卡片右上角的全屏/展开按钮查看更大视图");
      } catch (e) {}
    });
    el("btn-commit").addEventListener("click", function () {
      buildPromptDialog(commitInstruction(), "确认提交此 SVN 审阅单");
    });
    el("btn-resolve").addEventListener("click", function () {
      var names = [];
      for (var i = 0; i < files.length; i++) {
        if (files[i].cf || files[i].b || !files[i].inc) names.push(files[i].p);
      }
      buildPromptDialog(
        "请处理 SVN 审阅单中的冲突/待确认项（审阅文件: " + (D.hp || "") + "，review_id: " + (D.rid || "") + "）。涉及文件: " +
        names.join(", ") + "。请给出处理方案，解决后用 svn_review_update（resolved_overrides）更新并重新生成 diff 给我看，先不要提交。",
        "请求 Agent 处理冲突"
      );
    });
    el("btn-copy-path").addEventListener("click", function () { copyText(D.hp || "", "审阅文件路径已复制"); });
    el("btn-copy-cmd").addEventListener("click", function () {
      copyText(D.ro ? (D.hp || "") : commitInstruction(), D.ro ? "文件路径已复制" : "提交指令已复制，可粘贴给任意会话的 Agent");
    });

    root.addEventListener("keydown", function (ev) {
      var tag = (ev.target && ev.target.tagName) ? ev.target.tagName.toUpperCase() : "";
      if (tag === "TEXTAREA" || tag === "INPUT" || tag === "SELECT") return;
      if (ev.metaKey || ev.ctrlKey || ev.altKey) return;
      if (ev.key === "j") { jumpHunk(1); ev.preventDefault(); }
      else if (ev.key === "k") { jumpHunk(-1); ev.preventDefault(); }
      else if (ev.key === "]") { el("btn-next-file").click(); ev.preventDefault(); }
      else if (ev.key === "[") { el("btn-prev-file").click(); ev.preventDefault(); }
    });
  }

  el("title").textContent = D.title || "SVN 代码审阅";
  el("add-total").textContent = "+" + (D.add || 0);
  el("del-total").textContent = "-" + (D.del || 0);
  el("url-line").textContent = D.url || "";
  el("url-line").title = D.url || "";
  if (D.msg) { el("msg-line").textContent = D.msg; el("msg-line").title = D.msg; }
  else el("msg-line").style.display = "none";

  var sel = el("file-select");
  for (var i = 0; i < files.length; i++) {
    var o = document.createElement("option");
    o.value = String(i);
    var f = files[i];
    var tag = f.b ? "[二进制] " : (f.cf ? "[冲突] " : "[" + changeLabel(f.c) + "] ");
    o.textContent = (i + 1) + ". " + tag + f.p + " (+" + (f.a || 0) + "/-" + (f.d || 0) + ")";
    sel.appendChild(o);
  }
  if (D.ro) { el("btn-commit").style.display = "none"; el("btn-copy-cmd").textContent = "复制 HTML 路径"; }
  el("btn-resolve").style.display = (!D.ro && D.cf > 0) ? "" : "none";
  el("trunc-banner").style.display = D.tr ? "" : "none";
  el("font-label").textContent = fontSize + "px";

  syncModeBtn(); syncAllBtn();
  renderStage();
  bind();

  window.addEventListener("openai:set_globals", function (ev) {
    var ws = ev && ev.detail && ev.detail.globals && ev.detail.globals.widgetState;
    if (ws && ws.privateContent && ws.privateContent.mode) {
      var m = ws.privateContent.mode, fsz = ws.privateContent.fontSize;
      if ((m === "split" || m === "inline") && (m !== mode || (typeof fsz === "number" && fsz !== fontSize))) {
        mode = m;
        if (typeof fsz === "number" && fsz >= 11 && fsz <= 22) { fontSize = fsz; el("font-label").textContent = fontSize + "px"; }
        syncModeBtn(); renderStage();
      }
    }
  });
})();
