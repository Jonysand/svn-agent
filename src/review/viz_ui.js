(function () {
  var root = document.getElementById("__VIZ_ROOT_ID__");
  if (!root || root.getAttribute("data-init") === "1") return;
  root.setAttribute("data-init", "1");

  var dataEl = document.getElementById("__VIZ_DATA_ID__");
  var D = {};
  try {
    D = JSON.parse(dataEl ? dataEl.textContent : "{}");
  } catch (e) {
    D = { fs: [], err: String(e) };
  }
  if (dataEl) dataEl.remove();

  var files = Array.isArray(D.fs) ? D.fs : [];
  var mode = "split";
  var fontSize = 14;
  var activeIdx = 0;
  var showAll = false;
  var showFilesBar = true;
  var hunkAnchors = [];

  var savedState = null;
  try {
    var ws = window.openai && window.openai.widgetState;
    if (ws && ws.privateContent) savedState = ws.privateContent;
  } catch (e) {}
  if (savedState && typeof savedState === "object") {
    if (savedState.mode === "inline" || savedState.mode === "split") mode = savedState.mode;
    if (typeof savedState.fontSize === "number" && savedState.fontSize >= 11 && savedState.fontSize <= 22) {
      fontSize = savedState.fontSize;
    }
  }

  function persistState() {
    try {
      if (window.openai && typeof window.openai.setWidgetState === "function") {
        window.openai.setWidgetState({
          privateContent: { mode: mode, fontSize: fontSize, showAll: showAll }
        }).catch(function () {});
      }
    } catch (e) {}
  }

  function el(id) { return root.querySelector('[data-role="' + id + '"]'); }

  function escHtml(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function escCode(s) {
    return String(s == null ? "" : s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  }

  function renderWithSpans(text, spans) {
    var chars = Array.from(String(text == null ? "" : text));
    if (!Array.isArray(spans) || spans.length === 0) {
      return escCode(chars.join(""));
    }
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

  function buildSplitRows(hs) {
    var rows = [];
    for (var h = 0; h < hs.length; h++) {
      var hunk = hs[h];
      rows.push({ sep: true, text: "@@ -" + hunk.os + "," + hunk.oc + " +" + hunk.ns + "," + hunk.nc + " @@", hunk: true });
      var ls = hunk.ls || [];
      var dels = [];
      var adds = [];
      function flush() {
        if (!dels.length && !adds.length) return;
        var n = Math.max(dels.length, adds.length);
        for (var i = 0; i < n; i++) {
          rows.push({ l: dels[i] || null, r: adds[i] || null, change: i === 0 });
        }
        dels = [];
        adds = [];
      }
      for (var j = 0; j < ls.length; j++) {
        var ln = ls[j];
        var t = ln[0];
        if (t === "del") {
          dels.push(ln);
        } else if (t === "add") {
          adds.push(ln);
        } else {
          flush();
          rows.push({ l: ln, r: ln, ctx: true });
        }
      }
      flush();
    }
    return rows;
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
      pcDiv.textContent = "属性变更: " + f.pc.join("; ");
      wrap.appendChild(pcDiv);
    }

    if (f.b) {
      var bin = document.createElement("div");
      bin.className = "sv-binary";
      var lines = [
        "二进制文件（仅标记，不在审阅预览中展开字节）",
        "大小: " + (f.sz || 0) + " B" + (f.md5 ? "  ·  MD5: " + f.md5 : "")
      ];
      if (f.su) lines.push("来源: " + f.su + (f.sr > 0 ? " @ r" + f.sr : ""));
      bin.textContent = lines.join("\n");
      wrap.appendChild(bin);
      return wrap;
    }

    var hs = Array.isArray(f.hs) ? f.hs : [];
    if (!hs.length) {
      var empty = document.createElement("div");
      empty.className = "sv-binary";
      empty.textContent = f.pc && f.pc.length ? "（仅属性变更，无文本行差异）" : "（无文本行差异）";
      wrap.appendChild(empty);
    } else {
      var scroller = document.createElement("div");
      scroller.className = "sv-scroll";
      scroller.style.fontSize = fontSize + "px";

      var table = document.createElement("table");
      table.className = mode === "split" ? "sv-table sv-split" : "sv-table sv-inline";

      function cellHtml(ln, side) {
        if (!ln) return '<td class="sv-no"></td><td class="sv-code sv-empty-cell"></td>';
        var no = side === "l" ? ln[1] : ln[2];
        var t = ln[0];
        var cls = t === "add" ? " sv-add-line" : t === "del" ? " sv-del-line" : "";
        var sign = t === "add" ? "+" : t === "del" ? "-" : " ";
        return '<td class="sv-no">' + (no == null ? "" : no) + '</td><td class="sv-code' + cls + '">' +
          '<span class="sv-sign">' + sign + "</span>" + renderWithSpans(ln[3], ln[4]) + "</td>";
      }

      if (mode === "split") {
        table.innerHTML = "<colgroup><col class='sv-col-no'><col class='sv-col-code'><col class='sv-col-no'><col class='sv-col-code'></colgroup><tbody>" +
          buildSplitRows(hs).map(function (r) {
            if (r.sep) {
              return '<tr class="sv-hunk-row" data-hunk="1"><td class="sv-no"></td><td class="sv-hunk" colspan="3">' + escHtml(r.text) + "</td></tr>";
            }
            return "<tr" + (r.change ? ' data-chg="1"' : "") + ">" + cellHtml(r.l, "l") + cellHtml(r.r, "r") + "</tr>";
          }).join("") + "</tbody>";
      } else {
        table.innerHTML = "<colgroup><col class='sv-col-no'><col class='sv-col-no'><col class='sv-col-code'></colgroup><tbody>" +
          hs.map(function (h) {
            var s = '<tr class="sv-hunk-row" data-hunk="1"><td class="sv-no"></td><td class="sv-no"></td><td class="sv-hunk">@@ -' +
              h.os + "," + h.oc + " +" + h.ns + "," + h.nc + " @@</td></tr>";
            for (var j = 0; j < (h.ls || []).length; j++) {
              var ln = h.ls[j];
              var t = ln[0];
              var cls = t === "add" ? "sv-add-line" : t === "del" ? "sv-del-line" : "";
              var sign = t === "add" ? "+" : t === "del" ? "-" : " ";
              s += '<tr data-chg="' + (t !== "ctx" ? "1" : "0") + '" class="' + cls + '"><td class="sv-no">' + (ln[1] == null ? "" : ln[1]) + '</td><td class="sv-no">' +
                (ln[2] == null ? "" : ln[2]) + '</td><td class="sv-code"><span class="sv-sign">' + sign + "</span>" +
                renderWithSpans(ln[3], ln[4]) + "</td></tr>";
            }
            return s;
          }).join("") + "</tbody>";
      }
      scroller.appendChild(table);
      wrap.appendChild(scroller);
    }

    if (f.tr) {
      var trNote = document.createElement("div");
      trNote.className = "sv-trunc-note";
      trNote.textContent = "内嵌预览已截断过长内容，完整 diff 请查看审阅 HTML 文件。";
      wrap.appendChild(trNote);
    }
    return wrap;
  }

  function collectHunkAnchors() {
    hunkAnchors = Array.prototype.slice.call(root.querySelectorAll('[data-role="stage"] [data-chg="1"]'));
    if (!hunkAnchors.length) {
      hunkAnchors = Array.prototype.slice.call(root.querySelectorAll('[data-role="stage"] [data-hunk="1"]'));
    }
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
          if (showAll) {
            showAll = false;
            syncAllBtn();
          }
          renderStage();
        });
        bar.appendChild(b);
      })(i);
    }
    if (files.length > limit) {
      var more = document.createElement("span");
      more.className = "text-small text-muted";
      more.style.padding = "0 6px";
      more.textContent = "… 共 " + files.length + " 个文件（用上方下拉框选择）";
      bar.appendChild(more);
    }
  }

  function syncAllBtn() {
    var b = el("btn-all");
    if (b) {
      b.setAttribute("aria-pressed", String(showAll));
      b.textContent = showAll ? "单文件聚焦" : "连续看全部";
    }
  }

  function renderStage() {
    var stage = el("stage");
    var sel = el("file-select");
    if (sel && sel.value !== String(activeIdx)) sel.value = String(activeIdx);
    stage.innerHTML = "";
    hunkAnchors = [];
    if (!files.length) {
      stage.innerHTML = '<div class="sv-empty">没有可展示的文本差异文件。</div>';
      el("file-counter").textContent = "0 / 0";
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
    collectHunkAnchors();
    renderFilesBar();
  }

  function setStatus(msg) {
    var s = el("status");
    if (s) s.textContent = msg;
  }

  function copyText(text, okMsg) {
    if (!text) return;
    function fallback() {
      try {
        var ta = document.createElement("textarea");
        ta.value = text;
        ta.style.position = "fixed";
        ta.style.left = "-9999px";
        root.appendChild(ta);
        ta.select();
        var ok = document.execCommand("copy");
        ta.remove();
        setStatus(ok ? okMsg : "复制失败，请手动选择文本复制");
      } catch (e) {
        setStatus("复制不可用: " + String(e));
      }
    }
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(function () { setStatus(okMsg); }, fallback);
      } else {
        fallback();
      }
    } catch (e) {
      fallback();
    }
  }

  function commitInstruction() {
    var msg = "我已审阅并确认提交这份 SVN 审阅单。审阅文件: " + (D.hp || "") +
      "，content_sha256: " + (D.cs || "") + "。" +
      "请调用 svn_review_commit(review_file=\"" + (D.hp || "") + "\", approve_first=true, expected_content_sha256=\"" + (D.cs || "") + "\") 提交（使用审阅单内提交说明）";
    return msg + "，完成后告诉我新的 revision。";
  }

  function buildPromptDialog(prefill, title) {
    var overlay = document.createElement("div");
    overlay.className = "sv-dialog-backdrop";
    var box = document.createElement("div");
    box.className = "sv-dialog card";
    box.setAttribute("role", "dialog");
    box.setAttribute("aria-label", title || "发送给 Agent");
    box.innerHTML =
      '<div class="sv-dialog-title">' + escHtml(title || "发送给 Agent") + "</div>" +
      '<textarea class="form-control sv-ta" rows="5"></textarea>' +
      '<div class="viz-row sv-dialog-actions">' +
      '<button type="button" class="btn btn-primary" data-act="send">发送给 Agent</button>' +
      '<button type="button" class="btn" data-act="copy">复制指令</button>' +
      '<button type="button" class="btn btn-ghost" data-act="close">关闭</button>' +
      "</div>" +
      '<div class="text-small text-muted sv-dialog-hint">也可以直接在下方对话输入框粘贴指令，或点击“发送给 Agent”由 Codex 原生转发。</div>';
    overlay.appendChild(box);
    root.appendChild(overlay);
    var ta = box.querySelector("textarea");
    ta.value = prefill;
    function close() { overlay.remove(); }
    overlay.addEventListener("click", function (ev) { if (ev.target === overlay) close(); });
    box.querySelector('[data-act="close"]').addEventListener("click", close);
    box.querySelector('[data-act="copy"]').addEventListener("click", function () {
      copyText(ta.value, "指令已复制，可直接粘贴到对话中");
    });
    box.querySelector('[data-act="send"]').addEventListener("click", function () {
      var promptText = ta.value.trim();
      if (!promptText) return;
      try {
        if (window.openai && typeof window.openai.sendFollowUpMessage === "function") {
          window.openai.sendFollowUpMessage({ prompt: promptText, title: "SVN 审阅操作" }).then(function () {
            setStatus("已交给 Codex 转发给当前会话 Agent");
            close();
          }, function () {
            copyText(promptText, "已复制指令，请粘贴到对话中发送");
          });
        } else {
          copyText(promptText, "当前环境不支持直接转发，已复制指令");
          close();
        }
      } catch (e) {
        copyText(promptText, "已复制指令，请粘贴到对话中发送");
      }
    });
    ta.focus();
  }

  function jumpHunk(dir) {
    var stage = el("stage");
    if (!hunkAnchors.length) {
      setStatus("当前视图没有更多 diff 块（可切换“连续看全部”浏览其他文件）");
      return;
    }
    var firstScroller = root.querySelector('[data-role="stage"] .sv-scroll');
    var anchorTop = firstScroller ? firstScroller.getBoundingClientRect().top : stage.getBoundingClientRect().top;
    var current = -1;
    for (var i = 0; i < hunkAnchors.length; i++) {
      if (hunkAnchors[i].getBoundingClientRect().top - anchorTop <= 12) current = i;
    }
    var next = dir > 0 ? current + 1 : current - 1;
    if (next < 0) {
      if (!showAll && files.length > 1 && activeIdx > 0) {
        activeIdx -= 1;
        renderStage();
        var firstFileSc = root.querySelector('[data-role="stage"] .sv-scroll');
        if (firstFileSc) firstFileSc.scrollTop = 0;
        jumpHunk(1);
        return;
      }
      next = 0;
    } else if (next >= hunkAnchors.length) {
      if (!showAll && files.length > 1 && activeIdx < files.length - 1) {
        activeIdx += 1;
        renderStage();
        // Jump to first change in next file
        var newSc = root.querySelector('[data-role="stage"] .sv-scroll');
        var anchorsNow = Array.prototype.slice.call(root.querySelectorAll('[data-role="stage"] [data-chg="1"]'));
        if (newSc && anchorsNow.length) {
          newSc.scrollTop = Math.max(0, anchorsNow[0].getBoundingClientRect().top - newSc.getBoundingClientRect().top + newSc.scrollTop - 12);
          setStatus("已切换到下一个文件（文件 " + (activeIdx + 1) + " / " + files.length + "）");
        }
        return;
      }
      next = hunkAnchors.length - 1;
    }
    var target = hunkAnchors[next];
    if (target) {
      var scrollParent = target.closest(".sv-scroll") || firstScroller;
      if (scrollParent) {
        var delta = target.getBoundingClientRect().top - scrollParent.getBoundingClientRect().top - 12;
        scrollParent.scrollTo({ top: Math.max(0, scrollParent.scrollTop + delta), behavior: "smooth" });
      }
      setStatus("定位到变更 " + (next + 1) + " / " + hunkAnchors.length);
    }
  }

  function bind() {
    el("btn-mode").addEventListener("click", function () {
      mode = mode === "split" ? "inline" : "split";
      syncModeBtn();
      renderStage();
      persistState();
    });
    el("btn-font-dec").addEventListener("click", function () {
      fontSize = Math.max(11, fontSize - 1);
      el("font-label").textContent = fontSize + "px";
      var scs = stageScrollerList();
      for (var i = 0; i < scs.length; i++) scs[i].style.fontSize = fontSize + "px";
      persistState();
    });
    el("btn-font-inc").addEventListener("click", function () {
      fontSize = Math.min(22, fontSize + 1);
      el("font-label").textContent = fontSize + "px";
      var scs = stageScrollerList();
      for (var i = 0; i < scs.length; i++) scs[i].style.fontSize = fontSize + "px";
      persistState();
    });
    el("btn-prev-file").addEventListener("click", function () {
      if (!files.length) return;
      showAll = false;
      syncAllBtn();
      activeIdx = (activeIdx - 1 + files.length) % files.length;
      renderStage();
    });
    el("btn-next-file").addEventListener("click", function () {
      if (!files.length) return;
      showAll = false;
      syncAllBtn();
      activeIdx = (activeIdx + 1) % files.length;
      renderStage();
    });
    el("file-select").addEventListener("change", function (ev) {
      var idx = parseInt(ev.target.value, 10);
      if (!isNaN(idx)) {
        activeIdx = idx;
        showAll = false;
        syncAllBtn();
        renderStage();
      }
    });
    el("btn-all").addEventListener("click", function () {
      showAll = !showAll;
      syncAllBtn();
      renderStage();
      persistState();
    });
    el("btn-prev-hunk").addEventListener("click", function () { jumpHunk(-1); });
    el("btn-next-hunk").addEventListener("click", function () { jumpHunk(1); });
    el("btn-toggle-files").addEventListener("click", function () {
      showFilesBar = !showFilesBar;
      renderFilesBar();
    });

    var btnExpand = el("btn-expand");
    if (btnExpand) {
      btnExpand.addEventListener("click", function () {
        try {
          if (window.openai && typeof window.openai.requestDisplayMode === "function") {
            window.openai.requestDisplayMode({ mode: "fullscreen" }).catch(function () {});
          } else {
            setStatus("可点击 Codex 卡片右上角的全屏/展开按钮查看更大视图");
          }
        } catch (e) {}
      });
    }

    var btnCommit = el("btn-commit");
    if (btnCommit) {
      btnCommit.addEventListener("click", function () {
        buildPromptDialog(commitInstruction(), "确认提交此 SVN 审阅单");
      });
    }
    var btnResolve = el("btn-resolve");
    if (btnResolve) {
      btnResolve.addEventListener("click", function () {
        var names = [];
        for (var i = 0; i < files.length; i++) {
          if (files[i].cf || files[i].b || !files[i].inc) names.push(files[i].p);
        }
        var p = "请处理 SVN 审阅单中的冲突/待确认项（审阅文件: " + (D.hp || "") + "，review_id: " + (D.rid || "") + "）。涉及文件: " +
          names.join(", ") + "。请给出处理方案，解决后用 svn_review_update（resolved_overrides）更新并重新生成 diff 给我看，先不要提交。";
        buildPromptDialog(p, "请求 Agent 处理冲突");
      });
    }
    el("btn-copy-path").addEventListener("click", function () {
      copyText(D.hp || "", "审阅文件路径已复制");
    });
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

  function stageScrollerList() {
    return Array.prototype.slice.call(root.querySelectorAll(".sv-scroll"));
  }

  function syncModeBtn() {
    var b = el("btn-mode");
    b.textContent = mode === "split" ? "并排视图" : "行内视图";
    b.setAttribute("aria-pressed", mode === "split" ? "true" : "false");
  }

  var titleEl = el("title");
  if (titleEl) titleEl.textContent = D.title || "SVN 代码审阅";
  el("add-total").textContent = "+" + (D.add || 0);
  el("del-total").textContent = "-" + (D.del || 0);
  var urlEl = el("url-line");
  if (urlEl) {
    urlEl.textContent = D.url || "";
    urlEl.title = D.url || "";
  }
  if (D.msg) {
    var msgEl = el("msg-line");
    msgEl.textContent = D.msg;
    msgEl.title = D.msg;
  } else {
    el("msg-line").style.display = "none";
  }

  var sel = el("file-select");
  for (var i = 0; i < files.length; i++) {
    var o = document.createElement("option");
    o.value = String(i);
    var f = files[i];
    var tag = f.b ? "[二进制] " : (f.cf ? "[冲突] " : "[" + changeLabel(f.c) + "] ");
    o.textContent = (i + 1) + ". " + tag + f.p + " (+" + (f.a || 0) + "/-" + (f.d || 0) + ")";
    sel.appendChild(o);
  }

  if (D.ro) {
    var bc = el("btn-commit");
    if (bc) bc.style.display = "none";
    el("btn-copy-cmd").textContent = "复制 HTML 路径";
  }
  if (!D.ro && (D.cf > 0)) {
    el("btn-resolve").style.display = "";
  } else {
    el("btn-resolve").style.display = "none";
  }
  if (D.tr) {
    el("trunc-banner").style.display = "";
  }

  el("font-label").textContent = fontSize + "px";
  syncModeBtn();
  syncAllBtn();
  renderStage();
  bind();

  window.addEventListener("openai:set_globals", function (ev) {
    var ws = ev && ev.detail && ev.detail.globals && ev.detail.globals.widgetState;
    if (ws && ws.privateContent && ws.privateContent.mode) {
      var m = ws.privateContent.mode;
      var fs = ws.privateContent.fontSize;
      if ((m === "split" || m === "inline") && (m !== mode || (typeof fs === "number" && fs !== fontSize))) {
        mode = m;
        if (typeof fs === "number" && fs >= 11 && fs <= 22) {
          fontSize = fs;
          el("font-label").textContent = fontSize + "px";
        }
        syncModeBtn();
        renderStage();
      }
    }
  });
})();
