/* uvctl v13 COUI WebUI — concurrency-safe async bridge, liquid-glass save pill, scrub dock & OPC bottom sheet */
(function () {
  "use strict";

  var BIN = "/data/adb/modules/uvctl/bin/uvctl";
  var TAB_IDS = ["tab-home", "tab-control", "tab-diag"];
  var curTab = 0;
  var lastData = null;
  var draft = { mode: "a1", target_mv: 2800, no_super_ps: true, real_soc: false };
  var opBusy = false;
  var refreshing = false;
  var sheetLoading = false;
  var pendingCount = 0;
  var renderSeq = 0;
  var cbSeq = 0;
  var toastTimer = null;
  var lastPresetKey = "";

  var $ = function (id) { return document.getElementById(id); };

  function onEl(id, ev, fn, opts) {
    var el = typeof id === "string" ? $(id) : id;
    if (!el) { console.warn("[bind] 缺少元素 #" + id + "，已跳过 " + ev); return null; }
    el.addEventListener(ev, fn, opts);
    return el;
  }

  function hasKsuSpawn() {
    return !!(window.ksu && typeof window.ksu.spawn === "function");
  }

  function hasKsuExec() {
    return !!(window.ksu && typeof window.ksu.exec === "function");
  }

  function ksuRun(args, timeoutMs) {
    var limit = timeoutMs || 15000;
    return new Promise(function (resolve) {
      if (!hasKsuSpawn() && !hasKsuExec()) {
        resolve({ rc: -1, out: "", err: "no_ksu_bridge", chunks: [] });
        return;
      }
      var cbName = "_uvctl_cb_" + (++cbSeq) + "_" + Date.now();
      var done = false;
      var outLines = [];
      var errLines = [];
      var timer = setTimeout(function () {
        if (!done) {
          done = true;
          try { delete window[cbName]; } catch (e) {}
          resolve({ rc: -2, out: outLines.join("\n"), err: "timeout", chunks: outLines });
        }
      }, limit);

      function finish(rc, out, err, chunks) {
        if (done) return;
        done = true;
        clearTimeout(timer);
        try { delete window[cbName]; } catch (e) {}
        resolve({
          rc: rc,
          out: out == null ? "" : String(out),
          err: err == null ? "" : String(err),
          chunks: chunks || outLines
        });
      }

      function runExecFallback() {
        var cmd = [BIN].concat(args).map(function (a) {
          return "'" + String(a).replace(/'/g, "'\\''") + "'";
        }).join(" ");
        window[cbName] = function (a, b, c) {
          if (a && typeof a === "object") finish(Number(a.errno) || 0, a.stdout, a.stderr, []);
          else finish(Number(a) || 0, b, c, []);
        };
        try {
          var ret = window.ksu.exec(cmd, "{}", cbName);
          if (typeof ret === "string" && !done) finish(0, ret, "", []);
        } catch (e1) {
          try {
            var ret2 = window.ksu.exec(cmd, cbName);
            if (typeof ret2 === "string" && !done) finish(0, ret2, "", []);
          } catch (e2) {
            finish(-1, "", String(e2), []);
          }
        }
      }

      if (hasKsuSpawn()) {
        window[cbName] = {
          stdout: {
            emit: function (ev, data) {
              if (ev === "data" && data != null) outLines.push(String(data));
            }
          },
          stderr: {
            emit: function (ev, data) {
              if (ev === "data" && data != null) errLines.push(String(data));
            }
          },
          emit: function (ev, code) {
            if (ev === "exit") finish(Number(code) || 0, outLines.join("\n"), errLines.join("\n"), outLines);
            if (ev === "error") finish(-1, outLines.join("\n"), String(code || "spawn_error"), outLines);
          }
        };
        try {
          window.ksu.spawn(BIN, JSON.stringify(args), "{}", cbName);
          return;
        } catch (e) {
          if (hasKsuExec()) {
            runExecFallback();
            return;
          }
          finish(-1, "", String((e && e.message) || e), []);
          return;
        }
      }

      runExecFallback();
    });
  }

  function tryParseJson(txt) {
    var s = (txt || "").trim();
    if (!s) return null;
    try { return JSON.parse(s); } catch (_e) {}
    var lines = s.split(/\r?\n/);
    for (var i = lines.length - 1; i >= 0; i--) {
      var ln = lines[i].trim();
      if (ln.charAt(0) === "{") {
        try { return JSON.parse(ln); } catch (_e2) {}
      }
    }
    return null;
  }

  function extractJsonPayload(raw, chunks) {
    var parsed = tryParseJson(raw);
    if (parsed) return parsed;
    if (chunks && chunks.length > 1) {
      return tryParseJson(chunks.join(""));
    }
    return null;
  }

  function callBackend(subArgs) {
    var sub = subArgs[0] || "status";
    var isLongOp = (sub === "save" || sub === "apply" || sub === "toggle" || sub === "restore" || sub === "recon");
    var timeoutMs = isLongOp ? 45000 : 15000;
    pendingCount++;
    $("busyBar").hidden = false;
    return ksuRun(["webui"].concat(subArgs), timeoutMs).then(function (r) {
      pendingCount = Math.max(0, pendingCount - 1);
      if (pendingCount === 0) $("busyBar").hidden = true;
      var parsed = extractJsonPayload(r.out, r.chunks);
      if (parsed) return parsed;
      return { ok: false, error: r.err || (r.out ? r.out.trim().slice(0, 140) : ("rc=" + r.rc)) };
    });
  }

  function showToast(msg) {
    var el = $("couiToast");
    el.textContent = msg;
    el.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(function () { el.hidden = true; }, 2500);
  }

  function blurIfInside(container) {
    try {
      var ae = document.activeElement;
      if (ae && container && container.contains(ae) && typeof ae.blur === "function") {
        ae.blur();
      }
    } catch (_e) {}
  }

  function copyText(text) {
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      navigator.clipboard.writeText(text).then(function () {
        showToast("已复制到剪贴板");
      }).catch(function () {
        fallbackCopy(text);
      });
    } else {
      fallbackCopy(text);
    }
  }

  function fallbackCopy(text) {
    try {
      var ta = document.createElement("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.appendChild(ta);
      ta.select();
      var ok = document.execCommand && document.execCommand("copy");
      document.body.removeChild(ta);
      showToast(ok ? "已复制到剪贴板" : "请长按上方文本复制");
    } catch (_e) {
      showToast("请长按上方文本复制");
    }
  }

  function syncScrollLock() {
    var mask = $("sheetMask");
    var anyOpen = !!(mask && mask.classList.contains("open"));
    document.documentElement.classList.toggle("modal-open", anyOpen);
    document.body.classList.toggle("modal-open", anyOpen);
  }

  function openSheet(title, bodyHtml, buttons) {
    var mask = $("sheetMask");
    var sheet = $("couiSheet");
    if (!mask || !sheet) return;
    $("sheetTitle").textContent = title;
    $("sheetBody").innerHTML = bodyHtml;
    $("sheetBody").scrollTop = 0;
    var act = $("sheetActions");
    act.innerHTML = "";
    var list = (buttons && buttons.length) ? buttons : [{ label: "关闭", cls: "coui-sheet-cancel" }];
    list.forEach(function (b) {
      var btn = document.createElement("button");
      btn.type = "button";
      btn.className = b.cls || "coui-sheet-cancel";
      btn.textContent = b.label;
      btn.onclick = function () {
        if (b.close !== false) closeSheet();
        if (b.onClick) b.onClick();
      };
      act.appendChild(btn);
    });
    sheet.style.transform = "";
    sheet.classList.remove("dragging");
    mask.setAttribute("aria-hidden", "false");
    // 解除 content-visibility: hidden 后强制同步结算初始布局，确保首次弹窗有 translateY(100%) 过渡起点
    void sheet.offsetHeight;
    requestAnimationFrame(function () {
      if (mask.getAttribute("aria-hidden") !== "false") return;
      mask.classList.add("open");
      syncScrollLock();
    });
    syncScrollLock();
  }

  function closeSheet() {
    var mask = $("sheetMask");
    var sheet = $("couiSheet");
    if (!mask) return;
    blurIfInside(mask);
    if (sheet) {
      sheet.classList.remove("dragging");
      sheet.style.transform = "";
    }
    mask.classList.remove("open");
    mask.setAttribute("aria-hidden", "true");
    syncScrollLock();
  }

  // touchmove guard：弹窗打开时，起点落在弹窗内容区外的拖动直接拦截，防止穿透滚动底层面板
  document.addEventListener("touchmove", function (e) {
    var mask = $("sheetMask");
    if (!mask || !mask.classList.contains("open")) return;
    var sheet = $("couiSheet");
    if (sheet && sheet.contains(e.target)) return;
    if (e.cancelable) e.preventDefault();
  }, { passive: false });

  function initSheetDragDismiss() {
    var zone = $("sheetDragZone");
    var sheet = $("couiSheet");
    var mask = $("sheetMask");
    if (!zone || !sheet || !mask) return;
    var pid = null;
    var startY = 0;
    var dy = 0;

    zone.addEventListener("pointerdown", function (e) {
      if (pid !== null || !mask.classList.contains("open")) return;
      pid = e.pointerId;
      startY = e.clientY;
      dy = 0;
      sheet.classList.add("dragging");
      try { zone.setPointerCapture(e.pointerId); } catch (_err) {}
    });

    zone.addEventListener("pointermove", function (e) {
      if (e.pointerId !== pid) return;
      dy = Math.max(0, e.clientY - startY);
      sheet.style.transform = "translate3d(0, " + dy.toFixed(1) + "px, 0)";
    });

    function finishDrag() {
      if (pid === null) return;
      pid = null;
      sheet.classList.remove("dragging");
      if (dy > 72) {
        closeSheet();
      } else {
        sheet.style.transform = "";
      }
      dy = 0;
    }

    zone.addEventListener("pointerup", function (e) {
      if (e.pointerId !== pid) return;
      finishDrag();
    });
    zone.addEventListener("pointercancel", finishDrag);
    zone.addEventListener("lostpointercapture", finishDrag);
  }

  function escapeHtml(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  /* ==========================================================================
   * OPCamera Pro 同款悬浮底栏：点击整条回弹 + 按住拖移跟手切换 + 原地淡入淡出
   * ======================================================================== */
  function switchTab(idx) {
    idx = Math.max(0, Math.min(2, idx));
    curTab = idx;
    TAB_IDS.forEach(function (tid, i) {
      var panel = $(tid);
      if (!panel) return;
      var on = i === idx;
      if (!on) blurIfInside(panel);
      panel.classList.toggle("active", on);
      if (on) {
        panel.removeAttribute("aria-hidden");
        panel.removeAttribute("inert");
      } else {
        panel.setAttribute("aria-hidden", "true");
        panel.setAttribute("inert", "");
      }
    });
    document.querySelectorAll(".dock-item").forEach(function (btn) {
      var active = Number(btn.getAttribute("data-tab")) === idx;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-selected", active ? "true" : "false");
    });
  }

  function initDockScrub() {
    var dock = $("couiDock");
    if (!dock) return;
    var activePointer = null;
    var startX = 0;
    var isDragging = false;
    var lastPointerTs = 0;

    function getMetrics(clientX) {
      var rect = dock.getBoundingClientRect();
      var pad = 5;
      var innerW = Math.max(1, rect.width - pad * 2);
      var slotW = innerW / 3;
      var relX = clientX - rect.left - pad;
      var clampedX = Math.max(0, Math.min(innerW - 1, relX));
      var targetIdx = Math.min(2, Math.floor(clampedX / slotW));
      return { targetIdx: targetIdx, rect: rect };
    }

    function updateFromClientX(clientX) {
      var m = getMetrics(clientX);
      if (m.targetIdx !== curTab) {
        switchTab(m.targetIdx);
      }
    }

    function resetPointer() {
      activePointer = null;
      isDragging = false;
      dock.classList.remove("scrubbing");
      dock.classList.remove("is-pressed");
    }

    dock.addEventListener("pointerdown", function (e) {
      if (activePointer !== null) return;
      if (e.button !== 0 && e.pointerType === "mouse") return;
      activePointer = e.pointerId;
      startX = e.clientX;
      isDragging = false;
      dock.classList.add("is-pressed");
      try { dock.setPointerCapture(e.pointerId); } catch (_err) {}
    });

    dock.addEventListener("pointermove", function (e) {
      if (e.pointerId !== activePointer) return;
      if (!isDragging) {
        if (Math.abs(e.clientX - startX) < 6) return;
        isDragging = true;
        dock.classList.add("scrubbing");
      }
      updateFromClientX(e.clientX);
    });

    dock.addEventListener("pointerup", function (e) {
      if (e.pointerId !== activePointer) return;
      lastPointerTs = Date.now();
      if (isDragging) {
        updateFromClientX(e.clientX);
        resetPointer();
      } else {
        var m = getMetrics(e.clientX);
        var insideY = e.clientY >= m.rect.top - 16 && e.clientY <= m.rect.bottom + 16;
        resetPointer();
        if (insideY) switchTab(m.targetIdx);
      }
    });

    dock.addEventListener("pointercancel", function () {
      if (activePointer === null) return;
      resetPointer();
    });
    dock.addEventListener("lostpointercapture", function () {
      if (activePointer === null) return;
      resetPointer();
    });

    document.querySelectorAll(".dock-item").forEach(function (btn) {
      btn.addEventListener("click", function () {
        if (Date.now() - lastPointerTs < 350) return;
        switchTab(Number(btn.getAttribute("data-tab")));
      });
    });
  }

  /* ==========================================================================
   * 同帧零闪烁日/夜主题切换
   * ======================================================================== */
  function initTheme() {
    var root = document.documentElement;
    var mq = window.matchMedia ? window.matchMedia("(prefers-color-scheme: dark)") : null;

    function isDark() {
      var attr = root.getAttribute("data-theme");
      if (attr === "dark") return true;
      if (attr === "light") return false;
      return !!(mq && mq.matches);
    }

    onEl("themeBtn", "click", function () {
      var next = isDark() ? "light" : "dark";
      root.classList.add("theme-switching");
      root.setAttribute("data-theme", next);
      void root.offsetHeight;
      requestAnimationFrame(function () {
        requestAnimationFrame(function () {
          root.classList.remove("theme-switching");
        });
      });
      try { localStorage.setItem("uvctl_theme", next); } catch (_e) {}
    });
  }

  /* ==========================================================================
   * 全局草稿状态 & 右上角液态玻璃撤销/保存组控制（全三页可见）
   * ======================================================================== */
  function syncDraftFromServer(data) {
    var cfg = data.config || {};
    draft = {
      mode: cfg.mode || "a1",
      target_mv: Number(cfg.target_mv || (data.device && data.device.default_target_mv) || 2800),
      no_super_ps: !!cfg.no_super_ps,
      real_soc: !!cfg.real_soc
    };
  }

  function isDraftDirty() {
    if (!lastData || !lastData.device || !lastData.device.supported) return false;
    var cfg = lastData.config || {};
    if (draft.mode !== (cfg.mode || "a1")) return true;
    if (draft.mode !== "a2" && Number(draft.target_mv) !== Number(cfg.target_mv)) return true;
    if (!!draft.no_super_ps !== !!cfg.no_super_ps) return true;
    if (!!draft.real_soc !== !!cfg.real_soc) return true;
    return false;
  }

  function updateSavePill() {
    var dirty = isDraftDirty();
    var actions = $("topActions");
    var grp = $("topBtnGroup");
    var saveGrp = $("topSaveGroup");
    var discBtn = $("discardBtn");
    var saveBtn = $("saveBtn");
    if (!grp || !saveGrp) return;
    if (!dirty) blurIfInside(saveGrp);
    if (actions) actions.classList.toggle("has-save", dirty);
    grp.classList.toggle("has-save", dirty);
    if (dirty && saveGrp.offsetWidth > 0) {
      grp.style.setProperty("--save-shift", (saveGrp.offsetWidth + 6) + "px");
    }
    saveGrp.setAttribute("aria-hidden", dirty ? "false" : "true");
    if (discBtn) {
      discBtn.tabIndex = dirty ? 0 : -1;
      discBtn.disabled = !dirty || opBusy;
    }
    if (saveBtn) {
      saveBtn.tabIndex = dirty ? 0 : -1;
      saveBtn.disabled = !dirty || opBusy;
    }
    var heroBtn = $("heroActionBtn");
    if (heroBtn) heroBtn.disabled = opBusy;
  }

  /* ==========================================================================
   * 精炼中文映射
   * ======================================================================== */
  function formatModeLabel(mode) {
    if (mode === "a1") return "Mode A1 · 纯改关机电压";
    if (mode === "a2") return "Mode A2 · 去除渐进锁容";
    if (mode === "b") return "Mode B · 深度校准";
    if (mode === "factory") return "原厂模式";
    return mode || "未激活";
  }

  function formatGaugeLabel(g) {
    var map = {
      qbg_adsp: "高通 ADSP QBG",
      ext_bq27541: "外置 I2C (BQ27541)",
      ext_mpc7022: "外置 I2C (MPC7022)",
      ext_sn28z729: "外置 I2C (SN28Z729)",
      ext_sc5891: "外置 I2C (SC5891)",
      dual_ext_i2c: "双电池外置 I2C",
      hybrid_adsp_sc5891: "ADSP + SC5891",
      none: "非硅碳无 DDRC",
      unknown: "自动探测"
    };
    return map[g] || g || "—";
  }

  function formatVoterClient(cli) {
    if (!cli) return "未就绪";
    if (cli === "DEBUG_FORCE_CLIENT") return "uvctl 用户态";
    if (cli === "UVCTL") return "uvctl 内核";
    if (cli === "UV2800") return "旧版残留";
    if (cli === "DEEP_COUNT_VOTER") return "原厂老化表";
    if (cli === "SPEC_VOTER") return "原厂下限";
    if (cli === "SUPER_ENDURANCE_MODE_VOTER") return "超级续航";
    return cli;
  }

  var VOT_CN = {
    GAUGE_SHUTDOWN_VOLTAGE: "关机电压 · 生效",
    TARGET_SHUTDOWN_VOLTAGE: "关机电压 · 目标",
    GAUGE_TERM_VOLTAGE: "空电锚点 · 生效",
    TARGET_TERM_VOLTAGE: "空电锚点 · 目标"
  };

  function renderControlDraftUI() {
    if (!lastData) return;
    var dev = lastData.device;
    var isA2 = draft.mode === "a2";
    var isB = draft.mode === "b";

    document.querySelectorAll(".mode-item").forEach(function (el) {
      var m = el.getAttribute("data-mode");
      el.classList.toggle("selected", m === draft.mode);
      el.classList.toggle("disabled", !dev.supported || (m === "b" && !dev.allow_mode_b));
    });

    $("voltSectionLabel").textContent = isA2 ? "0 循环原厂锁定档" : "关机截止电压";
    $("sliderCard").hidden = isA2;
    $("a2LockCard").hidden = !isA2;

    if (isA2) {
      $("a2V0Val").textContent = dev.fresh_vbat0_mv > 0 ? String(dev.fresh_vbat0_mv) : "—";
      $("a2V1Val").textContent = dev.fresh_vbat1_mv > 0 ? String(dev.fresh_vbat1_mv) : "—";
    } else {
      var v = Number(draft.target_mv);
      $("voltSlider").value = String(v);
      $("sliderValText").textContent = String(v);
      var base = dev.derive_base_mv || 0;
      if (isB && base > 0) {
        var t = v < base ? Math.max(2000, Math.min(5000, 2 * v - base)) : v;
        $("sliderSubText").textContent = "派生空电点 T = " + t + " mV · 基线 " + base;
      } else {
        $("sliderSubText").textContent = "零写芯片，仅下调关机判决门槛";
      }
      var showWarn = dev.uv_thr_mv > 0 && v < dev.uv_thr_mv;
      $("uvWarnPill").hidden = !showWarn;
      $("uvWarnThr").textContent = String(dev.uv_thr_mv);

      document.querySelectorAll(".preset-pill").forEach(function (el) {
        el.classList.toggle("active", Number(el.getAttribute("data-v")) === v);
        el.disabled = !dev.supported;
      });
    }

    $("swPolicy").checked = !!draft.no_super_ps;
    $("swPolicy").disabled = !dev.supported;
    $("swRealSoc").checked = !!draft.real_soc;
    $("swRealSoc").disabled = !dev.supported;
    $("realSocDesc").textContent = isB
      ? "绑定芯片真实电量到系统百分比"
      : "Mode A 下建议关闭，防止提前关机";

    updateSavePill();
  }

  function renderHomeSection(data) {
    var dev = data.device;
    var cfg = data.config;
    var st = data.state;
    var bat = data.battery;

    $("topBadge").textContent = "uvctl v" + data.version;
    $("aboutVerMeta").textContent = "v" + data.version;

    // 旧版 uv2800 残留提醒
    var legacyMsg = "";
    if (st.legacy_uv2800_present && st.legacy_uv2800_loaded) {
      legacyMsg = "检测到旧版 <code>uv2800</code> 仍在安装并驻留内存，请卸载后重启。";
    } else if (st.legacy_uv2800_loaded) {
      legacyMsg = "旧版 <code>uv2800.ko</code> 仍驻留内存（卸载后未重启），重启即可清除。";
    } else if (st.legacy_uv2800_present) {
      legacyMsg = "检测到旧版 <code>uv2800</code> 目录，请卸载以免开机冲突。";
    }
    $("legacyBanner").hidden = !legacyMsg;
    $("legacyBanner").innerHTML = legacyMsg;
    $("diagLegacyBanner").hidden = !legacyMsg;
    $("diagLegacyBanner").innerHTML = legacyMsg;

    // Hero 状态主卡
    var circle = $("heroCircle");
    var actBtn = $("heroActionBtn");
    if (!dev.supported) {
      circle.className = "status-circle err";
      $("heroTitle").textContent = "机型不支持";
      $("heroSub").textContent = dev.display_name + " · 非硅碳 DDRC";
      $("heroDesc").textContent = dev.unsupported_reason || "设备树无 ddrc_strategy，已安全拒启。";
      actBtn.textContent = "硬件侦察";
      actBtn.onclick = openReconSheet;
    } else if (!cfg.enabled || st.active_mode === "factory") {
      circle.className = "status-circle warn";
      $("heroTitle").textContent = "原厂模式";
      $("heroSub").textContent = dev.display_name + " · 未施加解容";
      $("heroDesc").textContent = "已交还原厂动态管理，点击右侧可重新启用。";
      actBtn.textContent = "启用解容";
      actBtn.onclick = doEnableFromFactory;
    } else {
      var degraded = !!st.degraded_reason;
      circle.className = degraded ? "status-circle warn" : "status-circle ok";
      $("heroTitle").textContent = degraded ? "已降级运行" : "解容已生效";
      $("heroSub").textContent = formatModeLabel(st.active_mode || cfg.mode) + (st.hw_dirty ? " · 芯片已写" : " · 零写芯片");
      if (degraded) {
        $("heroDesc").textContent = "已降级或告警：" + st.degraded_reason;
      } else if (st.active_mode === "b") {
        var termShow = st.hw_term_live_mv || st.hw_written_mv || cfg.derived_term_mv;
        $("heroDesc").textContent = "内核接管中，目标 " + cfg.target_mv + " mV · 空电点 " + (termShow ? termShow + " mV" : "待读取") + "。";
      } else if (st.active_mode === "a2") {
        $("heroDesc").textContent = "已锁至 0 循环原厂档 (" + dev.fresh_vbat0_mv + " / " + dev.fresh_vbat1_mv + " mV)，免 .ko。";
      } else {
        $("heroDesc").textContent = "纯用户态覆写关机门槛，免加载模块、卸载零残留。";
      }
      actBtn.textContent = "恢复原厂";
      actBtn.onclick = promptRestore;
    }

    // KPI 卡
    var effSd = bat.effective_shutdown_mv != null ? bat.effective_shutdown_mv : bat.vbat_uv_mv;
    $("kpiVbatUv").textContent = effSd != null ? String(effSd) : "—";
    var kpiLeftNote = $("kpiVbatNote");
    if (bat.orig_vbat0_mv != null && effSd != null) {
      var diff = bat.orig_vbat0_mv - effSd;
      if (diff > 0) {
        kpiLeftNote.textContent = "低于原厂 " + diff + " mV";
        kpiLeftNote.className = "kpi-foot ok";
      } else {
        kpiLeftNote.textContent = "原厂值 " + bat.orig_vbat0_mv + " mV";
        kpiLeftNote.className = "kpi-foot";
      }
    } else if (dev.fresh_vbat0_mv > 0) {
      kpiLeftNote.textContent = "0 循环 " + dev.fresh_vbat0_mv + " mV";
      kpiLeftNote.className = "kpi-foot";
    } else {
      kpiLeftNote.textContent = "—";
      kpiLeftNote.className = "kpi-foot";
    }

    $("kpiSoc").textContent = bat.ui_soc != null ? String(bat.ui_soc) : "—";
    var tempStr = bat.temp_01c != null ? (bat.temp_01c / 10).toFixed(1) + "°C" : "—";
    $("kpiVoltNote").textContent = (bat.vbat_now_mv != null ? bat.vbat_now_mv + " mV" : "—") + " · " + tempStr;

    // 键值卡
    $("kvModel").textContent = dev.display_name + (dev.model ? " (" + dev.model + ")" : "");
    $("kvSysVer").textContent = dev.system_version || "—";
    $("kvKmi").innerHTML =
      '<span class="kv-kmi-text">' + escapeHtml(dev.kmi) + '</span>' +
      (st.ko_loaded
        ? '<span class="mini-tag blue">已载入</span>'
        : '<span class="mini-tag gray">免加载</span>');
    $("kvGauge").textContent = formatGaugeLabel(dev.gauge_backend);
    if (bat.orig_vbat0_mv != null && bat.orig_vbat1_mv != null) {
      $("kvOrigDdrc").textContent = bat.orig_vbat0_mv + " / " + bat.orig_vbat1_mv + " mV";
    } else if (dev.fresh_vbat0_mv > 0 && dev.fresh_vbat1_mv > 0) {
      $("kvOrigDdrc").textContent = dev.fresh_vbat0_mv + " / " + dev.fresh_vbat1_mv + " mV";
    } else {
      $("kvOrigDdrc").textContent = "—";
    }
    $("kvCapacity").textContent = (bat.rm_mah != null ? bat.rm_mah : "—") + " / "
      + (bat.fcc_mah != null ? bat.fcc_mah + " mAh" : "—");
    $("kvCycle").textContent = (bat.cc != null ? bat.cc + " 次" : "—") + " / "
      + (bat.ddrc_counts != null ? bat.ddrc_counts : "—");
  }

  function renderControlStaticSection(dev) {
    $("modeBTag").textContent = dev.allow_mode_b ? "已标定" : "未开放";
    $("modeBDesc").textContent = dev.allow_mode_b
      ? "按需载入 .ko · 切回 A 自动还原并卸载"
      : "当前芯片未通过写盘标定，请使用 Mode A";

    var slider = $("voltSlider");
    slider.min = String(dev.slider_min_mv);
    slider.max = String(dev.slider_max_mv);
    slider.disabled = !dev.supported;
    $("rangeTag").textContent = dev.slider_min_mv + "–" + dev.slider_max_mv + " mV";
    $("tickMin").textContent = String(dev.slider_min_mv);
    $("tickMid").textContent = dev.uv_thr_mv > 0 ? ("标称 " + dev.uv_thr_mv) : "";
    $("tickMax").textContent = String(dev.slider_max_mv);

    var presets = dev.quick_presets || [];
    var presetKey = presets.join(",");
    if (presetKey !== lastPresetKey) {
      lastPresetKey = presetKey;
      var pRow = $("presetRow");
      pRow.innerHTML = "";
      presets.forEach(function (pv) {
        var btn = document.createElement("button");
        btn.type = "button";
        btn.className = "preset-pill";
        btn.setAttribute("data-v", String(pv));
        btn.textContent = String(pv);
        btn.onclick = function () {
          if (!lastData || !lastData.device.supported) return;
          draft.target_mv = Number(pv);
          renderControlDraftUI();
        };
        pRow.appendChild(btn);
      });
    }
  }

  function renderDiagSection(data) {
    var st = data.state;
    var bat = data.battery;
    var vots = data.votables || [];

    var votByName = {};
    vots.forEach(function (v) { votByName[v.name] = v; });
    var vGsd = votByName.GAUGE_SHUTDOWN_VOLTAGE;
    var vGtm = votByName.GAUGE_TERM_VOLTAGE;

    $("diagSdVal").textContent = (vGsd && vGsd.effective_val != null) ? (vGsd.effective_val + " mV") : "—";
    var sdSrc = $("diagSdSrc");
    if (vGsd && vGsd.exists) {
      sdSrc.textContent = formatVoterClient(vGsd.effective_client);
      sdSrc.className = "diag-sum-src " + (vGsd.force_active || vGsd.effective_client === "UVCTL" ? "blue" : (vGsd.effective_client === "UV2800" ? "warn" : "ok"));
    } else {
      sdSrc.textContent = "未就绪";
      sdSrc.className = "diag-sum-src";
    }

    $("diagTermVal").textContent = (vGtm && vGtm.effective_val != null) ? (vGtm.effective_val + " mV") : "—";
    var tmSrc = $("diagTermSrc");
    if (vGtm && vGtm.exists) {
      tmSrc.textContent = formatVoterClient(vGtm.effective_client);
      tmSrc.className = "diag-sum-src " + (vGtm.effective_client === "UV2800" ? "warn" : (vGtm.force_active || vGtm.effective_client === "UVCTL" ? "blue" : ""));
    } else {
      tmSrc.textContent = "未就绪";
      tmSrc.className = "diag-sum-src";
    }

    $("diagSysfsVal").textContent = bat.vbat_uv_mv != null ? (bat.vbat_uv_mv + " mV") : "—";
    var sysfsSrc = $("diagSysfsSrc");
    if (bat.vbat_uv_mv == null || !vGsd || vGsd.effective_val == null) {
      sysfsSrc.textContent = "未就绪";
      sysfsSrc.className = "diag-sum-src";
    } else if (bat.vbat_uv_mv !== vGsd.effective_val) {
      sysfsSrc.textContent = st.legacy_uv2800_loaded ? "旧 uv2800 拦截（需重启）" : "与关机门槛不一致";
      sysfsSrc.className = "diag-sum-src warn";
    } else {
      sysfsSrc.textContent = "与关机门槛一致";
      sysfsSrc.className = "diag-sum-src ok";
    }

    var vList = $("votList");
    vList.innerHTML = "";
    if (vots.length === 0) {
      vList.innerHTML = '<div class="vot-empty">暂无投票器数据</div>';
    } else {
      vots.forEach(function (v) {
        var cn = VOT_CN[v.name] || v.name;
        var tagHtml = v.force_active
          ? '<span class="mini-tag blue">模块接管</span>'
          : (v.effective_client === "UVCTL"
              ? '<span class="mini-tag blue">内核接管</span>'
              : (v.effective_client === "UV2800"
                  ? '<span class="mini-tag amber">旧版残留</span>'
                  : '<span class="mini-tag gray">原厂托管</span>'));

        var metaParts = [];
        if (v.deep_count_val != null) metaParts.push("原厂值 " + v.deep_count_val + " mV");
        if (v.spec_val != null) metaParts.push("规格 " + v.spec_val + " mV");
        var metaText = metaParts.length ? metaParts.join(" · ") : "原厂动态维护";

        var row = document.createElement("div");
        row.className = "vot-row";
        row.innerHTML =
          '<div class="vot-left">' +
            '<div class="vot-head"><span class="vot-cn">' + escapeHtml(cn) + '</span>' + tagHtml + '</div>' +
            '<div class="vot-meta">' + escapeHtml(metaText) + '</div>' +
          '</div>' +
          '<div class="vot-right">' +
            '<div class="vot-val">' + (v.effective_val != null ? v.effective_val + " mV" : "—") + '</div>' +
            '<div class="vot-owner">' + escapeHtml(formatVoterClient(v.effective_client)) + '</div>' +
          '</div>';
        vList.appendChild(row);
      });
    }

    $("logCountMeta").textContent = (st.log_lines || 0) + " 行";
  }

  function render(data, seq) {
    if (typeof seq === "number" && seq < renderSeq) return;
    if (typeof seq === "number") renderSeq = seq;

    if (!data || !data.ok) {
      $("heroCircle").className = "status-circle err";
      $("heroTitle").textContent = "读取失败";
      $("heroSub").textContent = (data && data.error) ? data.error : "无法调用 uvctl";
      $("heroDesc").textContent = "请检查 Root/KSU 授权或模块二进制是否完整。";
      var retryBtn = $("heroActionBtn");
      retryBtn.textContent = "重试";
      retryBtn.disabled = false;
      retryBtn.onclick = function () { refresh(); };
      return;
    }
    lastData = data;
    syncDraftFromServer(data);
    renderHomeSection(data);
    renderControlStaticSection(data.device);
    renderControlDraftUI();
    renderDiagSection(data);
  }

  function refresh() {
    var seq = ++renderSeq;
    return callBackend(["status"]).then(function (r) {
      render(r, seq);
      return r;
    });
  }

  function doSaveDraft() {
    if (opBusy || !isDraftDirty()) return;
    opBusy = true;
    updateSavePill();
    var seq = ++renderSeq;
    var wasKoLoaded = !!(lastData && lastData.state && lastData.state.ko_loaded);
    var mvArg = draft.mode === "a2" ? "-" : String(draft.target_mv);
    var psArg = draft.no_super_ps ? "1" : "0";
    var rsArg = draft.real_soc ? "1" : "0";

    callBackend(["save", draft.mode, mvArg, psArg, rsArg]).then(function (r) {
      opBusy = false;
      if (r && r.ok) {
        render(r, seq);
        if (wasKoLoaded && !r.state.ko_loaded) {
          showToast("已保存 · 已自动还原并卸载内核模块");
        } else {
          showToast("已保存 · " + formatModeLabel(r.state.active_mode));
        }
      } else {
        updateSavePill();
        showToast("保存失败：" + ((r && r.error) || "未知错误"));
        refresh();
      }
    });
  }

  function doEnableFromFactory() {
    if (opBusy) return;
    opBusy = true;
    updateSavePill();
    var seq = ++renderSeq;
    callBackend(["toggle", "enabled", "1"]).then(function (r) {
      opBusy = false;
      if (r && r.ok) {
        render(r, seq);
        showToast("已启用 " + formatModeLabel(r.state.active_mode));
      } else {
        updateSavePill();
        showToast("启用失败：" + ((r && r.error) || "未知错误"));
      }
    });
  }

  function promptRestore() {
    if (opBusy) return;
    var isDirty = !!(lastData && lastData.state && lastData.state.hw_dirty);
    var isKo = !!(lastData && lastData.state && lastData.state.ko_loaded);
    var vnow = lastData && lastData.battery ? lastData.battery.vbat_now_mv : null;
    var orig = lastData && lastData.state ? lastData.state.hw_orig_mv : 0;
    var needMv = orig > 0 ? (orig + 50) : 3150;
    var warnHtml = isDirty
      ? ("<p>将自动把电量计空电点写回原厂值" +
         (orig > 0 ? ("（<b>" + orig + " mV</b>）") : "") +
         "，卸载内核模块并清除全部覆写，无需重启。</p>" +
         (vnow && orig && vnow < needMv
           ? "<p style='color:var(--coui-amber)'>⚠️ 当前单芯电压 " + vnow + " mV 偏低，建议先充至 >" + needMv + " mV 再回写芯片。</p>"
           : ""))
      : ("<p>将立即清除全部电压覆写" + (isKo ? "、卸载内核模块" : "") + "并恢复系统原厂策略，卸载后零文件残留。</p>");

    openSheet("恢复原厂状态", warnHtml, [
      { label: "取消", cls: "coui-sheet-cancel" },
      {
        label: "确认恢复",
        cls: "coui-danger-btn",
        onClick: function () {
          if (opBusy) return;
          opBusy = true;
          updateSavePill();
          var seq = ++renderSeq;
          callBackend(["restore"]).then(function (r) {
            opBusy = false;
            if (r && r.ok) {
              render(r, seq);
              showToast("已恢复原厂状态");
            } else {
              updateSavePill();
              showToast("恢复失败：" + ((r && r.error) || "未知错误"));
            }
          });
        }
      }
    ]);
  }

  function openReconSheet() {
    if (sheetLoading) return;
    sheetLoading = true;
    callBackend(["recon"]).then(function (r) {
      sheetLoading = false;
      if (!r || !r.ok) {
        showToast("侦察失败：" + ((r && r.error) || ""));
        return;
      }
      openSheet("硬件侦察报告 (recon)", '<pre class="sheet-pre">' + escapeHtml(r.text) + "</pre>", [
        { label: "关闭", cls: "coui-sheet-cancel" },
        {
          label: "复制报告",
          cls: "coui-primary-btn",
          close: false,
          onClick: function () { copyText(r.text); }
        }
      ]);
    });
  }

  function openLogsSheet() {
    if (sheetLoading) return;
    sheetLoading = true;
    callBackend(["logs", "120"]).then(function (r) {
      sheetLoading = false;
      var txt = (r && r.ok && r.text) ? r.text : "暂无日志";
      openSheet("运行日志（最近 120 行）", '<pre class="sheet-pre">' + escapeHtml(txt) + "</pre>", [
        { label: "关闭", cls: "coui-sheet-cancel" },
        {
          label: "清空日志",
          cls: "coui-danger-btn",
          onClick: function () {
            if (opBusy) return;
            opBusy = true;
            updateSavePill();
            callBackend(["clear-logs"]).then(function (cr) {
              opBusy = false;
              updateSavePill();
              if (cr && cr.ok) {
                showToast("日志已清空");
                refresh();
              } else {
                showToast("清空失败：" + ((cr && cr.error) || ""));
              }
            });
          }
        }
      ]);
    });
  }

  function openAboutSheet() {
    var ver = lastData ? lastData.version : "13.0.0";
    openSheet(
      "关于模块",
      "<p><b>欧加电池解容 (uvctl v" + escapeHtml(ver) + ")</b></p>" +
      "<p>欧加真硅碳电池关机电压与 DDRC 渐进锁容控制模块，支持高通与天玑全系（Linux 6.1–6.18）。</p>" +
      "<p>配置与状态全部收口于 <code>/data/adb/modules/uvctl/</code>；默认 Mode A 免加载内核模块、零写芯片；切出 Mode B 时自动回写原厂并即时卸载 <code>uvctl.ko</code>，无需重启。</p>",
      [{ label: "知道了", cls: "coui-sheet-cancel" }]
    );
  }

  // Event bindings
  initTheme();
  initDockScrub();
  initSheetDragDismiss();

  onEl("refreshBtn", "click", function () {
    if (opBusy || refreshing) return;
    refreshing = true;
    refresh().then(function (r) {
      refreshing = false;
      if (r && r.ok) showToast("状态已刷新");
      else showToast("刷新失败：" + ((r && r.error) || ""));
    }, function () {
      refreshing = false;
    });
  });

  onEl("discardBtn", "click", function () {
    if (opBusy || !lastData || !isDraftDirty()) return;
    syncDraftFromServer(lastData);
    renderControlDraftUI();
    showToast("已撤销未保存修改");
  });

  onEl("saveBtn", "click", doSaveDraft);

  document.querySelectorAll(".mode-item").forEach(function (el) {
    el.addEventListener("click", function () {
      if (!lastData || !lastData.device.supported) return;
      if (el.classList.contains("disabled")) {
        showToast("当前机型未开放 Mode B，请使用 Mode A");
        return;
      }
      var nextMode = el.getAttribute("data-mode");
      if (draft.mode === "b" && nextMode !== "b" && draft.real_soc) {
        draft.real_soc = false;
        showToast("切回 Mode A 已联动关闭真实电量");
      }
      draft.mode = nextMode;
      renderControlDraftUI();
    });
  });

  onEl("voltSlider", "input", function (e) {
    if (!lastData || !lastData.device.supported) return;
    draft.target_mv = Number(e.target.value);
    renderControlDraftUI();
  });

  onEl("swPolicy", "change", function (e) {
    if (!lastData || !lastData.device.supported) {
      e.target.checked = !!draft.no_super_ps;
      return;
    }
    draft.no_super_ps = !!e.target.checked;
    updateSavePill();
  });

  onEl("swRealSoc", "change", function (e) {
    if (!lastData || !lastData.device.supported) {
      e.target.checked = !!draft.real_soc;
      return;
    }
    var want = !!e.target.checked;
    if (want && draft.mode !== "b") {
      e.target.checked = false;
      openSheet(
        "风险提示：Mode A 下不建议开启",
        "<p>当前未改写电量计空电点。若把 <code>chip_soc</code> 绑定至系统电量，电压跌到原厂阈值时芯片报 <b>0%</b> 会触发系统提前关机，导致解容失效。</p>",
        [
          { label: "保持关闭", cls: "coui-sheet-cancel" },
          {
            label: "仍要开启",
            cls: "coui-danger-btn",
            onClick: function () {
              draft.real_soc = true;
              renderControlDraftUI();
            }
          }
        ]
      );
      return;
    }
    draft.real_soc = want;
    updateSavePill();
  });

  onEl("btnRecon", "click", openReconSheet);
  onEl("btnLogs", "click", openLogsSheet);
  onEl("btnAbout", "click", openAboutSheet);
  onEl("sheetMask", "click", function (e) {
    if (e.target === $("sheetMask")) closeSheet();
  });
  document.addEventListener("keydown", function (e) {
    if (e.key === "Escape" && $("sheetMask") && $("sheetMask").classList.contains("open")) {
      closeSheet();
    }
  });

  refresh();
})();
