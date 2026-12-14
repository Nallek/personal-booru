(function () {
  "use strict";
  const invoke = window.__TAURI__ && window.__TAURI__.core ? window.__TAURI__.core.invoke : null;
  if (!invoke) return;

  const shell = document.getElementById("app-shell");
  const navBar = document.getElementById("nav-bar");
  const pageRoot = document.getElementById("page-root");
  const stallBar = document.getElementById("stall-bar");
  const taggerBadge = document.getElementById("tagger-badge");
  const trayBadge = document.getElementById("tray-badge");
  const similarBadge = document.getElementById("similar-badge");
  const vaultPill = document.getElementById("nav-vault-pill");
  const reblurBtn = document.getElementById("btn-reblur");
  const modalBackdrop = document.getElementById("modal-backdrop");
  const modalBox = document.getElementById("modal-box");
  const toastBox = document.getElementById("toast-box");
  const navBtns = Array.from(document.querySelectorAll(".nav-btn"));

  let toastTimer = null;
  let modalCloseTimer = null;
  let lastTaggerRecentKey = "";
  let wasJobRunning = false;

  const ICONS = {
    heart: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20.84 4.61a5.5 5.5 0 0 0-7.78 0L12 5.67l-1.06-1.06a5.5 5.5 0 0 0-7.78 7.78l1.06 1.06L12 21.23l7.78-7.78 1.06-1.06a5.5 5.5 0 0 0 0-7.78z"/></svg>',
    heartFill: '<svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="1.5"><path d="M20.84 4.61a5.5 5.5 0 0 0-7.78 0L12 5.67l-1.06-1.06a5.5 5.5 0 0 0-7.78 7.78l1.06 1.06L12 21.23l7.78-7.78 1.06-1.06a5.5 5.5 0 0 0 0-7.78z"/></svg>',
    thumbUp: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M14 9V5a3 3 0 0 0-3-3l-4 9v11h11.28a2 2 0 0 0 2-1.7l1.38-9a2 2 0 0 0-2-2.3zM7 22H4a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2h3"/></svg>',
    rotate: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 2v6h-6"/><path d="M21 13a9 9 0 1 1-3-7.7L21 8"/></svg>',
    info: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><line x1="12" y1="16" x2="12" y2="12"/><line x1="12" y1="8" x2="12.01" y2="8"/></svg>',
    sidebar: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="18" height="18" rx="2"/><line x1="9" y1="3" x2="9" y2="21"/></svg>',
    folder: '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/></svg>',
    check: '<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg>',
    play: '<svg width="10" height="10" viewBox="0 0 24 24" fill="currentColor"><polygon points="6 4 20 12 6 20 6 4"/></svg>',
    edit: '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M11 4H4a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2v-7"/><path d="M18.5 2.5a2.121 2.121 0 0 1 3 3L12 15l-4 1 1-4 9.5-9.5z"/></svg>',
    sliders: '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="4" y1="21" x2="4" y2="14"/><line x1="4" y1="10" x2="4" y2="3"/><line x1="12" y1="21" x2="12" y2="12"/><line x1="12" y1="8" x2="12" y2="3"/><line x1="20" y1="21" x2="20" y2="16"/><line x1="20" y1="12" x2="20" y2="3"/><line x1="1" y1="14" x2="7" y2="14"/><line x1="9" y1="8" x2="15" y2="8"/><line x1="17" y1="16" x2="23" y2="16"/></svg>',
    trash: '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="3 6 5 6 21 6"/><path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/><path d="M10 11v6M14 11v6"/></svg>',
    upload: '<svg width="26" height="26" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="17 8 12 3 7 8"/><line x1="12" y1="3" x2="12" y2="15"/></svg>',
    x: '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>',
    tag: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M20.59 13.41l-7.17 7.17a2 2 0 0 1-2.83 0L2 12V2h10l8.59 8.59a2 2 0 0 1 0 2.82z"/><line x1="7" y1="7" x2="7.01" y2="7"/></svg>',
    arrowRight: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="5" y1="12" x2="19" y2="12"/><polyline points="12 5 19 12 12 19"/></svg>',
    tray: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="22 12 16 12 14 15 10 15 8 12 2 12"/><path d="M5.45 5.11L2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z"/></svg>',
    gamepad: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="6" y1="12" x2="10" y2="12"/><line x1="8" y1="10" x2="8" y2="14"/><line x1="15" y1="13" x2="15.01" y2="13"/><line x1="18" y1="11" x2="18.01" y2="11"/><rect x="2" y="6" width="20" height="12" rx="4"/></svg>',
    camera: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M23 19a2 2 0 0 1-2 2H3a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h4l2-3h6l2 3h4a2 2 0 0 1 2 2z"/><circle cx="12" cy="13" r="4"/></svg>',
    sparkles: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8L12 3z"/><path d="M19 15l.9 2.1L22 18l-2.1.9L19 21l-.9-2.1L16 18l2.1-.9L19 15z"/></svg>',
    book: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M2 3h6a4 4 0 0 1 4 4v14a3 3 0 0 0-3-3H2z"/><path d="M22 3h-6a4 4 0 0 0-4 4v14a3 3 0 0 1 3-3h7z"/></svg>',
    boxZoom: '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="14" height="14" rx="1.5" stroke-dasharray="3 2"/><circle cx="17" cy="17" r="3.5"/><line x1="19.6" y1="19.6" x2="22" y2="22"/></svg>',
    scissors: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><line x1="20" y1="4" x2="8.12" y2="15.88"/><line x1="14.47" y1="14.48" x2="20" y2="20"/><line x1="8.12" y1="8.12" x2="12" y2="12"/></svg>',
    download: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/></svg>',
  };

  const statusBarEl = document.getElementById("status-bar");
  const sbFillEl = document.getElementById("sb-fill");
  const sbTextEl = document.getElementById("sb-text");
  const sbMetaEl = document.getElementById("sb-meta");
  const sbActionEl = document.getElementById("sb-action");
  const sbClickEl = document.getElementById("sb-click-area");
  const activeTasks = new Map(); // key -> { prio, text, meta, pct (number|null), onClick, actionLabel, actionDanger, onAction }
  let sbCurrentClick = null;
  let sbCurrentAction = null;

  function renderStatusBar() {
    if (!statusBarEl) return;
    let best = null;
    for (const task of activeTasks.values()) {
      if (!best || (task.prio || 0) > (best.prio || 0)) best = task;
    }
    if (!best) {
      statusBarEl.classList.remove("is-busy", "is-indeterminate");
      if (sbFillEl) sbFillEl.style.width = "0%";
      if (sbTextEl) sbTextEl.textContent = "Ready";
      const fc = ctx && ctx.session ? Number(ctx.session.file_count || 0) : 0;
      if (sbMetaEl) sbMetaEl.textContent = fc > 0 ? (fc.toLocaleString() + " item" + (fc === 1 ? "" : "s")) : "";
      if (sbActionEl) sbActionEl.hidden = true;
      sbCurrentClick = null;
      sbCurrentAction = null;
      if (sbClickEl) sbClickEl.classList.remove("clickable");
      return;
    }
    const extraCount = activeTasks.size - 1;
    statusBarEl.classList.add("is-busy");
    if (typeof best.pct === "number" && isFinite(best.pct)) {
      statusBarEl.classList.remove("is-indeterminate");
      if (sbFillEl) sbFillEl.style.width = Math.max(0, Math.min(100, best.pct)) + "%";
    } else {
      statusBarEl.classList.add("is-indeterminate");
      if (sbFillEl) sbFillEl.style.width = "30%";
    }
    if (sbTextEl) sbTextEl.textContent = best.text + (extraCount > 0 ? (" · +" + extraCount + " more") : "");
    if (sbMetaEl) sbMetaEl.textContent = best.meta || "";
    sbCurrentClick = typeof best.onClick === "function" ? best.onClick : null;
    if (sbClickEl) sbClickEl.classList.toggle("clickable", !!sbCurrentClick);
    if (sbActionEl) {
      if (best.actionLabel && typeof best.onAction === "function") {
        sbActionEl.textContent = best.actionLabel;
        sbActionEl.className = "sb-action" + (best.actionDanger ? " danger" : "");
        sbActionEl.hidden = false;
        sbCurrentAction = best.onAction;
      } else {
        sbActionEl.hidden = true;
        sbCurrentAction = null;
      }
    }
  }

  if (sbClickEl) {
    sbClickEl.addEventListener("click", () => { if (sbCurrentClick) sbCurrentClick(); });
  }
  if (sbActionEl) {
    sbActionEl.addEventListener("click", (e) => {
      e.stopPropagation();
      if (sbCurrentAction) sbCurrentAction();
    });
  }

  function setActivity(key, info) {
    if (!info) {
      activeTasks.delete(key);
    } else {
      activeTasks.set(key, info);
    }
    renderStatusBar();
  }

  window.LBSetActivity = setActivity;

  let renderSeq = 0;
  let navLoadingTimer = null;

  const ctx = {
    invoke,
    setActivity,
    icons: ICONS,
    pageRoot,
    prefs: {},
    session: { container_name: "", file_count: 0, similar_count: 0, set_aside_count: 0 },
    state: {
      pageName: "library",
      query: "",
      page: 0,
      libLoadedPages: 1,
      pageScroll: {},
      pageAnchor: {},
      pageLoadedPages: {},
      clickedAnchorItemId: null,
      lastResults: [],
      itemId: null,
      itemOrigin: "library",
      trayIds: [],
      lastSessionTrayIds: [],
      inspectorCollapsed: false,
      aspectOrig: false,
      browseFeedId: null,
      browseCache: {},
      similarTab: "pairs",
      history: [],
      histIndex: -1,
      recordingPanicKey: false,
      nsfwBlurActive: true,
    },
    toast(msg) {
      toastBox.textContent = String(msg);
      toastBox.hidden = false;
      clearTimeout(toastTimer);
      toastTimer = setTimeout(() => { toastBox.hidden = true; }, 3400);
    },
    showModal(title, bodyHtml, footerHtml, onBind) {
      if (modalCloseTimer) {
        clearTimeout(modalCloseTimer);
        modalCloseTimer = null;
      }
      modalBackdrop.classList.remove("closing");
      modalBox.classList.remove("save-success");
      // Backwards-compatible 2-arg form showModal(html, onBind)
      if (typeof footerHtml === "function" || (footerHtml === undefined && onBind === undefined)) {
        const legacyHtml = title;
        const legacyBind = typeof bodyHtml === "function" ? bodyHtml : null;
        modalBox.innerHTML =
          '<div class="modal-head"><h3>Details</h3><button class="icon-btn ghost modal-x" title="Close (Esc)">×</button></div>' +
          '<div class="modal-body">' + legacyHtml + '</div>' +
          '<div class="modal-foot"><button class="modal-x">Close</button></div>';
        modalBox.querySelectorAll(".modal-x").forEach((b) => b.addEventListener("click", () => ctx.closeModal()));
        modalBackdrop.hidden = false;
        if (legacyBind) legacyBind(modalBox);
        return;
      }
      const safeTitle = String(title == null ? "" : title)
        .replace(/&/g, "&amp;")
        .replace(/</g, "&lt;")
        .replace(/>/g, "&gt;")
        .replace(/"/g, "&quot;")
        .replace(/'/g, "&#39;");
      modalBox.innerHTML =
        '<div class="modal-head">' +
          '<h3>' + safeTitle + '</h3>' +
          '<button type="button" class="icon-btn ghost modal-x" title="Close (Esc)">×</button>' +
        '</div>' +
        '<div class="modal-body">' + bodyHtml + '</div>' +
        '<div class="modal-foot">' + (footerHtml || '<button type="button" class="modal-x">Close</button>') + '</div>';
      modalBox.querySelectorAll(".modal-x").forEach((b) => b.addEventListener("click", () => ctx.closeModal()));
      modalBackdrop.hidden = false;
      if (onBind) onBind(modalBox);
    },
    closeModal(opts) {
      if (modalCloseTimer) {
        clearTimeout(modalCloseTimer);
        modalCloseTimer = null;
      }
      const doHide = () => {
        modalBackdrop.classList.remove("closing");
        modalBackdrop.hidden = true;
        modalBox.classList.remove("modal-wide", "save-success");
        modalBox.innerHTML = "";
      };
      if (opts && opts.animate && !modalBackdrop.hidden) {
        modalBackdrop.classList.add("closing");
        modalCloseTimer = setTimeout(() => {
          modalCloseTimer = null;
          doHide();
        }, 190);
      } else {
        doHide();
      }
    },
    showShortcutsModal() {
      const hk = window.LBHotkeys;
      const canPanic = !!(ctx.session && ctx.session.can_manage_decoy);
      let rowsHtml = "";
      if (hk) {
        const all = hk.getAllBindings(ctx.prefs, canPanic);
        for (const act of hk.ACTIONS) {
          if (act.id === "panic" && !canPanic) continue;
          const list = all[act.id] || [];
          const kbds = list.length
            ? list.map((s) => '<kbd>' + hk.prettySpec(s).full.replace(/</g, "&lt;") + '</kbd>').join(" ")
            : '<span class="muted" style="font-size:11.5px">Unbound</span>';
          rowsHtml += '<div class="shortcut-item"><span>' + act.label + '</span><span>' + kbds + '</span></div>';
        }
      }
      rowsHtml +=
        '<div class="shortcut-item"><span>Add / remove from Tray</span><kbd>Middle-click</kbd></div>' +
        '<div class="shortcut-item"><span>Back / Forward</span><span><kbd>Mouse 4/5</kbd> <kbd>Alt+←/→</kbd></span></div>' +
        '<div class="shortcut-item"><span>Show shortcuts</span><kbd>?</kbd></div>';
      ctx.showModal(
        "Keyboard Shortcuts",
        '<div class="shortcut-grid">' + rowsHtml + '</div>',
        '<button type="button" id="sc-open-cfg" class="ghost">Customize in Settings…</button><button type="button" class="primary modal-x">Done</button>',
        (box) => {
          const btn = box.querySelector("#sc-open-cfg");
          if (btn) {
            btn.addEventListener("click", () => {
              ctx.closeModal();
              ctx.render("settings");
            });
          }
        }
      );
    },
    isNsfwBlurred() {
      return ctx.prefs.nsfw_blur !== false && !!ctx.state.nsfwBlurActive;
    },
    setNsfwBlurActive(active, silent) {
      const next = !!active;
      if (ctx.state.nsfwBlurActive === next) {
        ctx.applyPrefs();
        return;
      }
      ctx.state.nsfwBlurActive = next;
      ctx.applyPrefs();
      if (!silent) {
        ctx.toast(next ? "Thumbnails blurred" : "Blur off — click Reblur to hide again");
      }
    },
    applyPrefs() {
      shell.classList.toggle("nav-right", ctx.prefs.nav === "right");
      shell.classList.toggle("nav-left", ctx.prefs.nav !== "right");
      navBar.classList.toggle("collapsed", !!ctx.prefs.navCollapsed);
      const blurEnabled = ctx.prefs.nsfw_blur !== false;
      const blurPx = Math.max(2, Math.min(48, Number(ctx.prefs.nsfw_blur_px || 28)));
      const blurAll = ctx.prefs.nsfw_blur_scope !== "nsfw";
      const blurOn = blurEnabled && !!ctx.state.nsfwBlurActive;
      document.documentElement.style.setProperty("--nsfw-blur-px", blurPx + "px");
      document.body.classList.toggle("nsfw-blur-on", blurOn);
      document.body.classList.toggle("nsfw-blur-all", blurAll);
      document.body.classList.toggle("nsfw-blur-s", !!ctx.prefs.nsfw_blur_sensitive);
      document.body.classList.toggle("nsfw-hover-reveal", !!ctx.prefs.nsfw_blur_hover_reveal);
      syncReblurBtn(blurEnabled, blurOn);
      syncIdleReblurTimer();
    },
    async savePrefsPatch(patch) {
      ctx.prefs = Object.assign({}, ctx.prefs, patch);
      ctx.applyPrefs();
      try { await invoke("save_prefs", { prefs: ctx.prefs }); } catch (_) {}
    },
    async refreshBadges() {
      try {
        const info = await invoke("get_session_info");
        if (info && info.unlocked) {
          ctx.session = info;
          renderStatusBar();
          if (info.similar_count > 0) {
            similarBadge.textContent = String(info.similar_count);
            similarBadge.hidden = false;
          } else {
            similarBadge.hidden = true;
          }
          if (info.container_name) {
            const cleanName = info.container_name.replace(/\.lfb$/i, "");
            vaultPill.innerHTML =
              '<strong>' + cleanName.replace(/</g, "&lt;") + '</strong>' +
              '<span>' + info.file_count + ' items' +
                (info.set_aside_count > 0 ? (' · <a class="vault-aside-link" id="vp-aside">' + info.set_aside_count + ' set aside</a>') : '') +
              '</span>';
            const al = vaultPill.querySelector("#vp-aside");
            if (al) {
              al.addEventListener("click", (e) => {
                e.preventDefault();
                ctx.state.similarTab = "aside";
                ctx.render("similar");
              });
            }
            vaultPill.hidden = false;
          }
        }
      } catch (_) {}
    },
    syncTrayBadge(skipSave) {
      const n = ctx.state.trayIds.length;
      if (trayBadge) {
        trayBadge.textContent = String(n);
        trayBadge.hidden = n === 0;
      }
      if (!skipSave) {
        invoke("save_session_tray", { itemIds: ctx.state.trayIds }).catch(() => {});
      }
    },
    inTray(itemId) {
      return ctx.state.trayIds.includes(itemId);
    },
    addToTray(itemId) {
      if (itemId == null) return false;
      if (ctx.state.trayIds.includes(itemId)) {
        ctx.toast("Already in Tray");
        return false;
      }
      ctx.state.trayIds.push(itemId);
      ctx.syncTrayBadge();
      document.querySelectorAll('.tile[data-item-id="' + itemId + '"]').forEach((el) => el.classList.add("in-tray"));
      ctx.toast("Added to Tray (" + ctx.state.trayIds.length + ")");
      return true;
    },
    removeFromTray(itemId, silent) {
      const idx = ctx.state.trayIds.indexOf(itemId);
      if (idx < 0) return false;
      ctx.state.trayIds.splice(idx, 1);
      ctx.syncTrayBadge();
      document.querySelectorAll('.tile[data-item-id="' + itemId + '"]').forEach((el) => el.classList.remove("in-tray"));
      if (!silent) ctx.toast("Removed from Tray");
      return true;
    },
    loadLastSessionTray() {
      const prev = ctx.state.lastSessionTrayIds || [];
      if (!prev.length) {
        ctx.toast("No items saved from last session");
        return 0;
      }
      let added = 0;
      for (const id of prev) {
        if (!ctx.state.trayIds.includes(id)) {
          ctx.state.trayIds.push(id);
          added++;
        }
      }
      ctx.syncTrayBadge();
      ctx.toast(added > 0 ? ("Loaded " + added + " item" + (added === 1 ? "" : "s") + " from last session") : "All items from last session are already in Tray");
      if (ctx.state.pageName === "tray") ctx.render("tray");
      return added;
    },
    clearTray() {
      ctx.state.trayIds = [];
      ctx.syncTrayBadge();
      document.querySelectorAll(".tile.in-tray").forEach((el) => el.classList.remove("in-tray"));
      ctx.toast("Tray cleared");
      if (ctx.state.pageName === "tray") ctx.render("tray");
    },
    async startJob(kind) {
      try {
        await invoke("start_job", { kind });
        wasJobRunning = true;
        ctx.render("tagger");
      } catch (err) {
        ctx.toast(String(err));
      }
    },
    async render(pageName, opts) {
      const mySeq = ++renderSeq;
      if (navLoadingTimer) {
        clearTimeout(navLoadingTimer);
        navLoadingTimer = null;
      }
      setActivity("nav", null);
      const fromHist = !!(opts && opts.fromHistory);
      const restoreScrollTop = (opts && typeof opts.restoreScrollTop === "number") ? opts.restoreScrollTop : null;
      const restoreAnchor = (opts && opts.restoreAnchor && opts.restoreAnchor.itemId != null) ? opts.restoreAnchor : null;
      const prevPage = ctx.state.pageName;

      // Capture both raw scrollTop AND item-anchored viewport offset before leaving so
      // returning lands on the EXACT item even if new files were imported at the top!
      const captureViewportAnchor = (preferredId) => {
        if (!pageRoot) return null;
        const rootRect = pageRoot.getBoundingClientRect();
        if (preferredId != null) {
          const el = pageRoot.querySelector('.tile[data-item-id="' + String(preferredId) + '"]');
          if (el) {
            const r = el.getBoundingClientRect();
            return { itemId: Number(preferredId), offsetY: Math.round(r.top - rootRect.top) };
          }
        }
        const tiles = pageRoot.querySelectorAll(".tile[data-item-id]");
        for (let i = 0; i < tiles.length; i++) {
          const r = tiles[i].getBoundingClientRect();
          if (r.bottom > rootRect.top + 8 && r.top < rootRect.bottom) {
            const id = Number(tiles[i].dataset.itemId);
            if (Number.isFinite(id) && id > 0) {
              return { itemId: id, offsetY: Math.round(r.top - rootRect.top) };
            }
          }
        }
        return null;
      };

      const prevScroll = pageRoot ? pageRoot.scrollTop : 0;
      const preferredAnchorId = (pageName === "item" && ctx.state.clickedAnchorItemId != null)
        ? ctx.state.clickedAnchorItemId
        : null;
      ctx.state.clickedAnchorItemId = null;
      const prevAnchor = (prevPage && prevPage !== "item") ? captureViewportAnchor(preferredAnchorId) : null;
      if (prevPage && prevPage !== "item") {
        ctx.state.pageScroll[prevPage] = prevScroll;
        if (prevAnchor) ctx.state.pageAnchor[prevPage] = prevAnchor;
        if (prevPage === "library") {
          ctx.state.pageLoadedPages[prevPage] = Math.max(1, Number(ctx.state.libLoadedPages || 1));
        }
      }
      const prevHist = ctx.state.history[ctx.state.histIndex];
      if (prevHist && prevHist.pageName === prevPage) {
        prevHist.scrollTop = prevScroll;
        if (prevAnchor) prevHist.anchor = prevAnchor;
        if (prevPage === "library") {
          prevHist.libLoadedPages = Math.max(1, Number(ctx.state.libLoadedPages || 1));
          prevHist.page = ctx.state.page || 0;
        }
      }

      if (typeof ctx.cancelHotkeyRecorder === "function") {
        try { ctx.cancelHotkeyRecorder(); } catch (_) {}
      }
      if (typeof ctx.destroyActiveViewer === "function") {
        try { ctx.destroyActiveViewer(); } catch (_) {}
        ctx.destroyActiveViewer = null;
      }
      if (window.LBPlayer && window.LBPlayer.pruneDisconnected) {
        try { window.LBPlayer.pruneDisconnected(); } catch (_) {}
      }
      if (window.LBPages && window.LBPages.cancelPendingThumbs) {
        try { window.LBPages.cancelPendingThumbs(pageRoot); } catch (_) {}
      }
      if (prevPage === "item" && pageName !== "item") {
        invoke("set_bundle_embed_active", { itemId: null }).catch(() => {});
      }
      ctx.state.pageName = pageName;
      pageRoot.classList.toggle("is-fixed-view", pageName === "item");
      if (!fromHist) {
        if (pageName === "library" && (prevPage === "library" || !ctx.state.libLoadedPages)) {
          // Fresh search / page jump / filter inside Library resets infinite scroll depth unless explicitly preserved
          if (!(opts && (opts.preserveScroll || opts.restoreAnchor || typeof opts.restoreScrollTop === "number"))) {
            ctx.state.libLoadedPages = 1;
          }
        }
        const snap = {
          pageName,
          itemId: ctx.state.itemId,
          query: ctx.state.query,
          page: ctx.state.page,
          libLoadedPages: pageName === "library" ? Math.max(1, Number(ctx.state.libLoadedPages || 1)) : 1,
          scrollTop: restoreScrollTop || 0,
          anchor: restoreAnchor || null,
          similarTab: ctx.state.similarTab,
          browseFeedId: ctx.state.browseFeedId,
        };
        const cur = ctx.state.history[ctx.state.histIndex];
        const same = cur &&
          cur.pageName === snap.pageName &&
          cur.itemId === snap.itemId &&
          cur.query === snap.query &&
          cur.page === snap.page &&
          cur.similarTab === snap.similarTab &&
          cur.browseFeedId === snap.browseFeedId;
        if (!same) {
          ctx.state.history = ctx.state.history.slice(0, ctx.state.histIndex + 1);
          ctx.state.history.push(snap);
          if (ctx.state.history.length > 60) ctx.state.history.shift();
          ctx.state.histIndex = ctx.state.history.length - 1;
        }
      }
      for (const b of navBtns) {
        const activeParent = ctx.state.itemOrigin === "tray" ? "tray" : "library";
        b.classList.toggle("active", b.dataset.page === pageName || (pageName === "item" && b.dataset.page === activeParent));
      }
      const renderCtx = Object.create(ctx);
      renderCtx.isRenderStale = () => mySeq !== renderSeq;
      renderCtx.preserveScroll = restoreScrollTop != null || restoreAnchor != null || !!(opts && opts.preserveScroll);
      renderCtx.restoreAnchor = restoreAnchor;
      navLoadingTimer = setTimeout(() => {
        if (mySeq === renderSeq) {
          setActivity("nav", { prio: 45, text: "Loading " + pageName + "…", pct: null });
          if (prevPage !== pageName) {
            const nice = pageName.charAt(0).toUpperCase() + pageName.slice(1);
            pageRoot.innerHTML =
              '<div class="card row" style="gap:10px;padding:18px 20px;align-items:center">' +
                '<span class="pulse-dot"></span>' +
                '<span class="muted">Loading ' + nice + '…</span>' +
              '</div>';
          }
        }
      }, 160);
      try {
        if (pageName === "library") await window.LBPages.renderLibrary(renderCtx);
        else if (pageName === "tray") await window.LBPages.renderTray(renderCtx);
        else if (pageName === "item") await window.LBPages.renderItem(renderCtx);
        else if (pageName === "folders") await window.LBPages.renderFolders(renderCtx);
        else if (pageName === "tagger") {
          lastTaggerRecentKey = "";
          await window.LBPages.renderTagger(renderCtx);
        }
        else if (pageName === "similar") await window.LBPages.renderSimilar(renderCtx);
        else if (pageName === "browse") await window.LBPages.renderBrowse(renderCtx);
        else if (pageName === "settings") await window.LBPages.renderSettings(renderCtx);

        if (mySeq === renderSeq && pageName !== "item") {
          const applyRestoredScroll = () => {
            if (mySeq !== renderSeq || !pageRoot) return;
            if (restoreAnchor && restoreAnchor.itemId != null) {
              const tile = pageRoot.querySelector('.tile[data-item-id="' + String(restoreAnchor.itemId) + '"]');
              if (tile) {
                const rootRect = pageRoot.getBoundingClientRect();
                const tileRect = tile.getBoundingClientRect();
                const wantOffset = typeof restoreAnchor.offsetY === "number" ? restoreAnchor.offsetY : 96;
                const targetY = pageRoot.scrollTop + (tileRect.top - rootRect.top) - wantOffset;
                pageRoot.scrollTop = Math.max(0, Math.round(targetY));
                return;
              }
            }
            if (restoreScrollTop != null) {
              pageRoot.scrollTop = restoreScrollTop;
            }
          };
          if (restoreAnchor != null || restoreScrollTop != null) {
            applyRestoredScroll();
            requestAnimationFrame(() => {
              applyRestoredScroll();
              requestAnimationFrame(() => {
                applyRestoredScroll();
              });
            });
          } else if (!(opts && opts.preserveScroll)) {
            pageRoot.scrollTop = 0;
          }
        }
      } catch (err) {
        if (mySeq !== renderSeq) return;
        pageRoot.textContent = "";
        const card = document.createElement("div");
        card.className = "card error-text";
        card.textContent = String(err);
        pageRoot.appendChild(card);
      } finally {
        if (mySeq === renderSeq) {
          if (navLoadingTimer) {
            clearTimeout(navLoadingTimer);
            navLoadingTimer = null;
          }
          setActivity("nav", null);
        }
      }
    },
    goBack() {
      if (!modalBackdrop.hidden) {
        ctx.closeModal();
        return;
      }
      const playerDrawer = document.getElementById("lb-player-drawer");
      if (playerDrawer && !playerDrawer.hidden) {
        playerDrawer.hidden = true;
        return;
      }
      if (ctx.state.histIndex > 0) {
        // Persist current entry's scroll before stepping back (for Mouse Forward!)
        const cur = ctx.state.history[ctx.state.histIndex];
        if (cur && cur.pageName === ctx.state.pageName) {
          cur.scrollTop = pageRoot.scrollTop;
          if (cur.pageName === "library") cur.libLoadedPages = Math.max(1, Number(ctx.state.libLoadedPages || 1));
        }
        ctx.state.histIndex -= 1;
        const entry = ctx.state.history[ctx.state.histIndex];
        ctx.state.itemId = entry.itemId;
        ctx.state.query = entry.query;
        ctx.state.page = entry.page;
        ctx.state.libLoadedPages = entry.libLoadedPages || 1;
        ctx.state.similarTab = entry.similarTab;
        ctx.state.browseFeedId = entry.browseFeedId;
        ctx.render(entry.pageName, {
          fromHistory: true,
          restoreScrollTop: entry.scrollTop || 0,
          restoreAnchor: entry.anchor || null,
        });
      } else if (ctx.state.pageName === "item") {
        const dest = ctx.state.itemOrigin === "tray" ? "tray" : "library";
        if (dest === "library" && ctx.state.pageLoadedPages[dest]) {
          ctx.state.libLoadedPages = ctx.state.pageLoadedPages[dest];
        }
        ctx.render(dest, {
          restoreScrollTop: ctx.state.pageScroll[dest] || 0,
          restoreAnchor: ctx.state.pageAnchor[dest] || null,
        });
      }
    },
    goForward() {
      if (!modalBackdrop.hidden) return;
      if (ctx.state.histIndex >= 0 && ctx.state.histIndex < ctx.state.history.length - 1) {
        const cur = ctx.state.history[ctx.state.histIndex];
        if (cur && cur.pageName === ctx.state.pageName) {
          cur.scrollTop = pageRoot.scrollTop;
          if (cur.pageName === "library") cur.libLoadedPages = Math.max(1, Number(ctx.state.libLoadedPages || 1));
        }
        ctx.state.histIndex += 1;
        const entry = ctx.state.history[ctx.state.histIndex];
        ctx.state.itemId = entry.itemId;
        ctx.state.query = entry.query;
        ctx.state.page = entry.page;
        ctx.state.libLoadedPages = entry.libLoadedPages || 1;
        ctx.state.similarTab = entry.similarTab;
        ctx.state.browseFeedId = entry.browseFeedId;
        ctx.render(entry.pageName, {
          fromHistory: true,
          restoreScrollTop: entry.scrollTop || 0,
          restoreAnchor: entry.anchor || null,
        });
      }
    },
  };

  // Mouse Back (button 3 / XBUTTON1) & Forward (button 4 / XBUTTON2) support
  window.addEventListener("mousedown", (e) => {
    if (e.button === 3 || e.button === 4) {
      e.preventDefault();
    }
  }, true);
  window.addEventListener("mouseup", (e) => {
    if (e.button === 3) {
      e.preventDefault();
      ctx.goBack();
    } else if (e.button === 4) {
      e.preventDefault();
      ctx.goForward();
    }
  }, true);
  window.addEventListener("auxclick", (e) => {
    if (e.button === 3 || e.button === 4) {
      e.preventDefault();
    }
  }, true);

  modalBackdrop.addEventListener("click", (e) => {
    if (e.target === modalBackdrop) ctx.closeModal();
  });

  for (const b of navBtns) {
    b.addEventListener("click", () => {
      const target = b.dataset.page;
      if (target === ctx.state.pageName) {
        // Clicking the already active tab smoothly returns to top
        if (pageRoot) pageRoot.scrollTop = 0;
        return;
      }
      const savedScroll = ctx.state.pageScroll[target];
      const savedAnchor = ctx.state.pageAnchor[target] || null;
      if (target === "library" && ctx.state.pageLoadedPages[target]) {
        ctx.state.libLoadedPages = ctx.state.pageLoadedPages[target];
      }
      if (typeof savedScroll === "number" || savedAnchor) {
        ctx.render(target, {
          restoreScrollTop: typeof savedScroll === "number" ? savedScroll : 0,
          restoreAnchor: savedAnchor,
        });
      } else {
        ctx.render(target);
      }
    });
  }

  let idleReblurTimer = null;
  let lastActivityAt = Date.now();
  let lastMoveMarkAt = 0;

  function syncReblurBtn(blurEnabled, blurOn) {
    if (!reblurBtn) return;
    reblurBtn.hidden = !blurEnabled;
    if (!blurEnabled) return;
    reblurBtn.classList.toggle("is-blurred", !!blurOn);
    reblurBtn.classList.toggle("is-unblurred", !blurOn);
    const lbl = reblurBtn.querySelector(".nav-label");
    if (lbl) lbl.textContent = blurOn ? "Blurred" : "Reblur";
    reblurBtn.title = blurOn
      ? "NSFW thumbnails blurred · Click any blurred thumbnail or here to unblur (Ctrl+B)"
      : "Reblur NSFW thumbnails now (Ctrl+B)";
  }

  function syncIdleReblurTimer() {
    clearTimeout(idleReblurTimer);
    idleReblurTimer = null;
    if (ctx.prefs.nsfw_blur === false || ctx.state.nsfwBlurActive) return;
    const sec = Math.max(0, Math.min(3600, Number(ctx.prefs.nsfw_reblur_idle_sec || 0)));
    if (!sec) return;
    const elapsed = Date.now() - lastActivityAt;
    const waitMs = Math.max(250, sec * 1000 - elapsed);
    idleReblurTimer = setTimeout(() => {
      idleReblurTimer = null;
      if (ctx.prefs.nsfw_blur === false || ctx.state.nsfwBlurActive) return;
      const idleSec = Math.max(0, Math.min(3600, Number(ctx.prefs.nsfw_reblur_idle_sec || 0)));
      if (!idleSec) return;
      const nowElapsed = Date.now() - lastActivityAt;
      if (nowElapsed >= idleSec * 1000 - 150) {
        ctx.setNsfwBlurActive(true, true);
        ctx.toast("NSFW thumbnails reblurred after inactivity");
      } else {
        syncIdleReblurTimer();
      }
    }, waitMs);
  }

  function noteUserActivity(throttled) {
    const now = Date.now();
    if (throttled && now - lastMoveMarkAt < 1000) return;
    if (throttled) lastMoveMarkAt = now;
    lastActivityAt = now;
    if (!ctx.state.nsfwBlurActive && ctx.prefs.nsfw_blur !== false && Number(ctx.prefs.nsfw_reblur_idle_sec || 0) > 0) {
      syncIdleReblurTimer();
    }
  }

  window.addEventListener("pointerdown", () => noteUserActivity(false), { passive: true, capture: true });
  window.addEventListener("keydown", () => noteUserActivity(false), { passive: true, capture: true });
  window.addEventListener("wheel", () => noteUserActivity(true), { passive: true, capture: true });
  window.addEventListener("mousemove", () => noteUserActivity(true), { passive: true, capture: true });

  // Clicking any blurred thumbnail turns blurring off (without opening the item on that first click),
  // unless hover-reveal already uncovered the tile under the pointer.
  pageRoot.addEventListener("click", (e) => {
    if (!ctx.isNsfwBlurred()) return;
    if (ctx.prefs.nsfw_blur_hover_reveal) return;
    const tile = e.target && e.target.closest ? e.target.closest(".tile, .sim-img-box, .folder-mosaic, .sa-thumb-img") : null;
    if (!tile) return;
    const blurAll = ctx.prefs.nsfw_blur_scope !== "nsfw";
    const isBlurredTile =
      !tile.classList.contains("tile") ||
      blurAll ||
      tile.classList.contains("is-nsfw") ||
      tile.classList.contains("is-untagged") ||
      (!!ctx.prefs.nsfw_blur_sensitive && tile.classList.contains("is-sensitive"));
    if (!isBlurredTile) return;
    e.preventDefault();
    e.stopPropagation();
    lastActivityAt = Date.now();
    ctx.setNsfwBlurActive(false);
  }, true);

  if (reblurBtn) {
    reblurBtn.addEventListener("click", () => {
      lastActivityAt = Date.now();
      ctx.setNsfwBlurActive(!ctx.state.nsfwBlurActive);
    });
  }

  document.getElementById("btn-nav-toggle").addEventListener("click", () => {
    ctx.savePrefsPatch({ navCollapsed: !ctx.prefs.navCollapsed });
  });

  document.getElementById("btn-lock").addEventListener("click", async () => {
    await invoke("lock_container");
  });

  document.getElementById("btn-add").addEventListener("click", () => {
    let moveMode = false;
    ctx.showModal(
      "Add to Library",
      '<div id="add-dropzone" class="dropzone" style="cursor:pointer">' +
        '<div style="color:var(--accent-hover);margin-bottom:8px">' + ICONS.upload + '</div>' +
        '<strong style="color:var(--fg);display:block;margin-bottom:3px">Drag & drop images, videos, or folders here</strong>' +
        '<span style="font-size:12px;display:block">Or click to browse · Encrypted &amp; tagged automatically</span>' +
        '<span style="font-size:11px;display:block;margin-top:6px;opacity:0.75">PNG · JPG · WebP · GIF · AVIF · MP4 · WebM · MKV</span>' +
      '</div>' +
      '<div class="col" style="gap:10px">' +
        '<div class="row-between">' +
          '<span class="muted" style="font-size:12px">Import mode</span>' +
          '<div class="seg-tabs">' +
            '<button id="a-mode-copy" type="button" class="seg-tab active">Copy (keep originals)</button>' +
            '<button id="a-mode-move" type="button" class="seg-tab">Move (delete originals)</button>' +
          '</div>' +
        '</div>' +
        '<div id="a-move-warn" class="card" style="margin:0;padding:8px 10px;background:var(--warn-bg);border-color:rgba(227,167,59,0.4);color:#f6cf7f;font-size:12px" hidden>' +
          'Originals will be permanently deleted (skipping Recycle Bin) after being encrypted. Duplicates are always kept.' +
        '</div>' +
        '<div style="position:relative">' +
          '<div class="row-between" style="margin-bottom:4px">' +
            '<span class="muted" style="font-size:12px">Pre-tag this import <span style="opacity:0.7">(optional — preserved alongside AI tags)</span></span>' +
            '<span class="muted" style="font-size:10.5px;opacity:0.75">Supports <code>artist:</code> <code>character:</code> <code>series:</code></span>' +
          '</div>' +
          '<input id="a-pretags" type="text" autocomplete="off" placeholder="e.g. my_collection artist:wlop series:project_name…" style="width:100%" />' +
          '<div id="a-pretags-sug" style="position:absolute;left:0;right:0;top:100%;z-index:30;background:var(--bg-soft);border:1px solid var(--border);border-radius:var(--radius-sm);box-shadow:0 8px 24px rgba(0,0,0,0.45);max-height:150px;overflow-y:auto" hidden></div>' +
          '<div id="a-pretags-chips" class="row" style="gap:5px;flex-wrap:wrap;margin-top:6px"></div>' +
        '</div>' +
        '<div class="row" style="display:grid;grid-template-columns:1fr 1fr;gap:8px">' +
          '<button id="a-files" type="button" class="primary">Choose Files…</button>' +
          '<button id="a-folder" type="button">Choose Folder…</button>' +
        '</div>' +
        '<div style="border-top:1px solid var(--border);padding-top:10px;margin-top:2px">' +
          '<div class="muted" style="font-size:11.5px;margin-bottom:6px">Manga &amp; Image Series (ordered pages, collapsed into 1 card, built-in reader)</div>' +
          '<div class="row" style="display:grid;grid-template-columns:1fr 1fr;gap:8px">' +
            '<button id="a-manga-folder" type="button">' + ICONS.book + ' Manga Folder…</button>' +
            '<button id="a-manga-archive" type="button">' + ICONS.book + ' Manga .cbz / .zip…</button>' +
          '</div>' +
        '</div>' +
        '<div style="border-top:1px solid var(--border);padding-top:10px;margin-top:2px">' +
          '<div class="muted" style="font-size:11.5px;margin-bottom:6px">Complex Media · Games &amp; Apps (kept as 1 item — assets won\u2019t flood your library)</div>' +
          '<div class="row" style="display:grid;grid-template-columns:1fr 1fr;gap:8px">' +
            '<button id="a-bundle-folder" type="button">' + ICONS.gamepad + ' Game / App Folder…</button>' +
            '<button id="a-bundle-file" type="button">' + ICONS.gamepad + ' .swf / .html File…</button>' +
          '</div>' +
        '</div>' +
      '</div>',
      '<button type="button" class="modal-x">Cancel</button>',
      (box) => {
        const copyBtn = box.querySelector("#a-mode-copy");
        const moveBtn = box.querySelector("#a-mode-move");
        const warnEl = box.querySelector("#a-move-warn");
        const pretagsInput = box.querySelector("#a-pretags");
        const pretagsSug = box.querySelector("#a-pretags-sug");
        const pretagsChips = box.querySelector("#a-pretags-chips");
        const filesBtn = box.querySelector("#a-files");
        const folderBtn = box.querySelector("#a-folder");
        const mgFolderBtn = box.querySelector("#a-manga-folder");
        const mgArchBtn = box.querySelector("#a-manga-archive");
        const bnFolderBtn = box.querySelector("#a-bundle-folder");
        const bnFileBtn = box.querySelector("#a-bundle-file");

        const escHtml = (s) => String(s == null ? "" : s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
        const parsePreTokens = (raw) => {
          const seen = new Set();
          const out = [];
          for (const piece of String(raw || "").split(/[\s,]+/)) {
            const tok = piece.trim();
            if (!tok) continue;
            let cat = "general";
            let name = tok;
            const ci = tok.indexOf(":");
            if (ci > 0) {
              const pfx = tok.slice(0, ci).toLowerCase();
              const rest = tok.slice(ci + 1);
              if (pfx === "artist") { cat = "artist"; name = rest; }
              else if (pfx === "character" || pfx === "char") { cat = "character"; name = rest; }
              else if (pfx === "copyright" || pfx === "series" || pfx === "parody") { cat = "copyright"; name = rest; }
              else if (pfx === "general") { cat = "general"; name = rest; }
            }
            const norm = name.trim().toLowerCase().replace(/\s+/g, "_");
            if (!norm || seen.has(norm)) continue;
            seen.add(norm);
            out.push({ raw: tok, name: norm, cat });
          }
          return out;
        };

        const renderPreChips = () => {
          const toks = parsePreTokens(pretagsInput.value);
          if (!toks.length) {
            pretagsChips.innerHTML = "";
            return;
          }
          pretagsChips.innerHTML = toks.map((t) => {
            const cls = t.cat === "artist" ? "tag-cat-artist"
              : t.cat === "character" ? "tag-cat-character"
              : t.cat === "copyright" ? "tag-cat-copyright"
              : "tag-cat-general";
            const label = t.cat === "general" ? t.name : (t.cat + ":" + t.name);
            return '<span class="tag-pill ' + cls + '" style="font-size:11px;padding:2px 7px;gap:4px">' +
              escHtml(label) +
              '<button type="button" class="a-pt-rm" data-tok="' + escHtml(t.raw) + '" style="background:none;border:0;color:inherit;padding:0 1px;cursor:pointer;opacity:0.75;line-height:1">×</button>' +
            '</span>';
          }).join("");
          pretagsChips.querySelectorAll(".a-pt-rm").forEach((b) => {
            b.addEventListener("click", () => {
              const rm = b.dataset.tok;
              const kept = String(pretagsInput.value || "").split(/[\s,]+/).filter((x) => x.trim() && x.trim() !== rm);
              pretagsInput.value = kept.join(" ") + (kept.length ? " " : "");
              renderPreChips();
              pretagsInput.focus();
            });
          });
        };

        let sugSeq = 0;
        const updateSuggestions = async () => {
          const val = pretagsInput.value || "";
          const parts = val.split(/[\s,]+/);
          const last = (parts[parts.length - 1] || "").trim();
          const ci = last.indexOf(":");
          const searchPfx = ci > 0 ? last.slice(ci + 1) : last;
          if (!searchPfx || searchPfx.length < 1) {
            pretagsSug.hidden = true;
            return;
          }
          const seq = ++sugSeq;
          try {
            const list = await invoke("list_matching_tags", { prefix: searchPfx, limit: 8 });
            if (seq !== sugSeq) return;
            if (!list || !list.length) {
              pretagsSug.hidden = true;
              return;
            }
            pretagsSug.innerHTML = list.map((tg) => {
              const full = tg.category && tg.category !== "general" ? (tg.category + ":" + tg.name) : tg.name;
              return '<button type="button" class="a-pt-sug" data-full="' + escHtml(full) + '" style="display:flex;justify-content:space-between;width:100%;text-align:left;padding:6px 10px;border:0;border-bottom:1px solid var(--border);background:transparent;color:var(--fg);font-size:12px;border-radius:0;cursor:pointer">' +
                '<span>' + escHtml(full) + '</span><span class="muted" style="font-size:11px">' + tg.count + '</span>' +
              '</button>';
            }).join("");
            pretagsSug.hidden = false;
            pretagsSug.querySelectorAll(".a-pt-sug").forEach((b) => {
              b.addEventListener("mousedown", (e) => {
                e.preventDefault();
                const full = b.dataset.full || "";
                const cur = pretagsInput.value || "";
                const replaced = cur.replace(/[^\s,]*$/, "") + full + " ";
                pretagsInput.value = replaced;
                pretagsSug.hidden = true;
                renderPreChips();
                pretagsInput.focus();
              });
            });
          } catch (_) {
            pretagsSug.hidden = true;
          }
        };

        pretagsInput.addEventListener("input", () => {
          renderPreChips();
          updateSuggestions();
        });
        pretagsInput.addEventListener("blur", () => {
          setTimeout(() => { pretagsSug.hidden = true; }, 120);
        });
        const getPreTagsParam = () => {
          const v = (pretagsInput.value || "").trim();
          return v ? v : null;
        };

        const syncMode = () => {
          copyBtn.classList.toggle("active", !moveMode);
          moveBtn.classList.toggle("active", moveMode);
          warnEl.hidden = !moveMode;
          filesBtn.className = moveMode ? "warn" : "primary";
          filesBtn.textContent = moveMode ? "Move Files…" : "Choose Files…";
          folderBtn.className = moveMode ? "warn" : "";
          folderBtn.textContent = moveMode ? "Move Folder…" : "Choose Folder…";
          mgFolderBtn.className = moveMode ? "warn" : "";
          mgFolderBtn.innerHTML = ICONS.book + (moveMode ? " Move Manga Folder…" : " Manga Folder…");
          mgArchBtn.className = moveMode ? "warn" : "";
          mgArchBtn.innerHTML = ICONS.book + (moveMode ? " Move Manga .cbz / .zip…" : " Manga .cbz / .zip…");
          bnFolderBtn.className = moveMode ? "warn" : "";
          bnFolderBtn.innerHTML = ICONS.gamepad + (moveMode ? " Move Game / App Folder…" : " Game / App Folder…");
          bnFileBtn.className = moveMode ? "warn" : "";
          bnFileBtn.innerHTML = ICONS.gamepad + (moveMode ? " Move .swf / .html File…" : " .swf / .html File…");
        };
        copyBtn.addEventListener("click", () => { moveMode = false; syncMode(); });
        moveBtn.addEventListener("click", () => { moveMode = true; syncMode(); });
        async function run(folder) {
          const isMove = moveMode;
          const preTags = getPreTagsParam();
          const ptCount = parsePreTokens(preTags).length;
          ctx.closeModal();
          try {
            const n = await invoke("add_via_dialog", { folder, moveFiles: isMove, preTags });
            if (n > 0) {
              const autoTag = ctx.prefs && ctx.prefs.auto_tag_on_unlock;
              const ptSuffix = ptCount ? (" with " + ptCount + " pre-tag" + (ptCount === 1 ? "" : "s")) : "";
              ctx.toast((isMove ? "Moved " : "Imported ") + n + " file" + (n === 1 ? "" : "s") + ptSuffix + (autoTag ? " — AI tagging started." : " into library."));
              ctx.refreshBadges();
              ctx.render(ctx.state.pageName);
            }
          } catch (err) {
            setActivity("import", null);
            ctx.toast("Import failed: " + String(err));
          } finally {
            setActivity("import", null);
          }
        }
        filesBtn.addEventListener("click", () => run(false));
        folderBtn.addEventListener("click", () => run(true));
        async function runBundle(isFolder) {
          const isMove = moveMode;
          const preTags = getPreTagsParam();
          ctx.closeModal();
          setActivity("import-bundle", { prio: 95, text: "Importing game / app bundle…", pct: null });
          try {
            const newId = await invoke("import_bundle_dialog", { folder: isFolder, moveFiles: isMove, preTags });
            if (newId != null) {
              ctx.toast("Imported game/app bundle into vault");
              ctx.refreshBadges();
              ctx.state.itemOrigin = "library";
              ctx.state.itemId = newId;
              ctx.render("item");
            }
          } catch (err) {
            ctx.toast(String(err));
          } finally {
            setActivity("import-bundle", null);
          }
        }
        async function runManga(isFolder) {
          const isMove = moveMode;
          const preTags = getPreTagsParam();
          ctx.closeModal();
          setActivity("import-manga", { prio: 95, text: "Importing manga series…", pct: null });
          try {
            const newId = await invoke("import_manga_dialog", { folder: isFolder, moveFiles: isMove, preTags });
            if (newId != null) {
              ctx.toast("Imported manga series into vault");
              ctx.refreshBadges();
              ctx.state.itemOrigin = "library";
              ctx.state.itemId = newId;
              ctx.render("item");
            }
          } catch (err) {
            ctx.toast(String(err));
          } finally {
            setActivity("import-manga", null);
          }
        }
        box.querySelector("#a-manga-folder").addEventListener("click", () => runManga(true));
        box.querySelector("#a-manga-archive").addEventListener("click", () => runManga(false));
        box.querySelector("#a-bundle-folder").addEventListener("click", () => runBundle(true));
        box.querySelector("#a-bundle-file").addEventListener("click", () => runBundle(false));
        const dz = box.querySelector("#add-dropzone");
        dz.addEventListener("click", () => run(false));
        dz.addEventListener("dragover", (e) => { e.preventDefault(); dz.classList.add("drag-over"); });
        dz.addEventListener("dragleave", () => dz.classList.remove("drag-over"));
        dz.addEventListener("drop", async (e) => {
          e.preventDefault();
          dz.classList.remove("drag-over");
          const files = Array.from((e.dataTransfer && e.dataTransfer.files) || []);
          const paths = files.map((f) => f.path).filter(Boolean);
          if (paths.length) {
            const isMove = moveMode;
            const preTags = getPreTagsParam();
            const ptCount = parsePreTokens(preTags).length;
            ctx.closeModal();
            const n = await invoke("add_paths", { paths, moveFiles: isMove, preTags });
            const autoTag = ctx.prefs && ctx.prefs.auto_tag_on_unlock;
            const ptSuffix = ptCount ? (" with " + ptCount + " pre-tag" + (ptCount === 1 ? "" : "s")) : "";
            ctx.toast((isMove ? "Moved " : "Imported ") + n + " dropped file(s)" + ptSuffix + (autoTag ? " — AI tagging started." : " into library."));
            ctx.refreshBadges();
            ctx.render(ctx.state.pageName);
          } else {
            ctx.toast("Click Choose Files… or Choose Folder… to select local files.");
          }
        });
      }
    );
  });

  // Global window drag-and-drop overlay
  const gOverlay = document.createElement("div");
  gOverlay.className = "global-drop-overlay";
  gOverlay.hidden = true;
  gOverlay.innerHTML =
    '<div class="global-drop-box">' +
      '<div style="color:var(--accent-hover);margin-bottom:8px">' + ICONS.upload + '</div>' +
      '<strong style="font-size:16px;display:block">Drop files or folders to import</strong>' +
      '<span class="muted" style="font-size:12.5px">Encrypted into your vault &amp; tagged automatically</span>' +
    '</div>';
  document.body.appendChild(gOverlay);
  let dragDepth = 0;
  window.addEventListener("dragenter", (e) => {
    if (!modalBackdrop.hidden) return;
    if (e.dataTransfer && Array.from(e.dataTransfer.types || []).includes("Files")) {
      dragDepth++;
      gOverlay.hidden = false;
    }
  });
  window.addEventListener("dragover", (e) => {
    if (!gOverlay.hidden) e.preventDefault();
  });
  window.addEventListener("dragleave", () => {
    if (dragDepth > 0) dragDepth--;
    if (dragDepth === 0) gOverlay.hidden = true;
  });
  window.addEventListener("drop", async (e) => {
    if (!modalBackdrop.hidden) return;
    dragDepth = 0;
    if (!gOverlay.hidden) {
      e.preventDefault();
      gOverlay.hidden = true;
      const files = Array.from((e.dataTransfer && e.dataTransfer.files) || []);
      const paths = files.map((f) => f.path).filter(Boolean);
      if (paths.length) {
        const n = await invoke("add_paths", { paths, moveFiles: false });
        if (n > 0) {
          const autoTag = ctx.prefs && ctx.prefs.auto_tag_on_unlock;
          ctx.toast("Imported " + n + " file" + (n === 1 ? "" : "s") + (autoTag ? " — tagging started." : " into library."));
          ctx.refreshBadges();
          ctx.render(ctx.state.pageName);
        }
      }
    }
  });

  let panicFired = false;
  function executeHotkeyAction(actionId, e) {
    if (actionId === "panic") {
      if (panicFired) return true;
      if (!ctx.session || !ctx.session.can_manage_decoy) return false;
      panicFired = true;
      if (e && e.preventDefault) e.preventDefault();
      if (e && e.stopImmediatePropagation) e.stopImmediatePropagation();
      document.documentElement.style.visibility = "hidden";
      invoke("trigger_panic_hotkey").catch(() => {
        panicFired = false;
        document.documentElement.style.visibility = "";
      });
      return true;
    }

    if (actionId === "game_shot") {
      const shotBtn = document.getElementById("bn-shot");
      if (shotBtn && !shotBtn.disabled) {
        if (e && e.preventDefault) e.preventDefault();
        shotBtn.click();
        return true;
      }
      return false;
    }

    if (actionId === "lock_vault") {
      if (e && e.preventDefault) e.preventDefault();
      invoke("lock_container");
      return true;
    }

    if (actionId === "reblur") {
      if (ctx.prefs.nsfw_blur === false) return false;
      if (e && e.preventDefault) e.preventDefault();
      ctx.setNsfwBlurActive(!ctx.state.nsfwBlurActive);
      return true;
    }

    if (actionId === "back") {
      // Never hijack Escape while exiting fullscreen video!
      if (document.fullscreenElement) return false;
      if (!modalBackdrop.hidden) {
        if (e && e.preventDefault) e.preventDefault();
        ctx.closeModal();
        return true;
      }
      const playerDrawer = document.getElementById("lb-player-drawer");
      if (playerDrawer && !playerDrawer.hidden) {
        if (e && e.preventDefault) e.preventDefault();
        playerDrawer.hidden = true;
        return true;
      }
      if (ctx.state.pageName === "item") {
        if (e && e.preventDefault) e.preventDefault();
        const dest = ctx.state.itemOrigin === "tray" ? "tray" : "library";
        if (ctx.state.histIndex > 0 && ctx.state.history[ctx.state.histIndex - 1].pageName === dest) {
          ctx.goBack();
        } else {
          if (dest === "library" && ctx.state.pageLoadedPages[dest]) {
            ctx.state.libLoadedPages = ctx.state.pageLoadedPages[dest];
          }
          ctx.render(dest, {
            restoreScrollTop: ctx.state.pageScroll[dest] || 0,
            restoreAnchor: ctx.state.pageAnchor[dest] || null,
          });
        }
        return true;
      }
      return false;
    }

    if (actionId === "search") {
      const box = document.getElementById("lib-search");
      if (box) {
        if (e && e.preventDefault) e.preventDefault();
        box.focus();
        box.select();
        return true;
      }
      return false;
    }

    const onItemOrPlayer =
      ctx.state.pageName === "item" ||
      (!modalBackdrop.hidden && !!document.getElementById("lb-player-wrap"));
    if (!onItemOrPlayer) return false;

    if (actionId === "favourite" && ctx.state.pageName === "item" && modalBackdrop.hidden) {
      const btn = document.getElementById("it-fav");
      if (btn) { if (e && e.preventDefault) e.preventDefault(); btn.click(); return true; }
    } else if (actionId === "inspector" && ctx.state.pageName === "item" && modalBackdrop.hidden) {
      const tog = document.getElementById("it-toggle-insp");
      if (tog) { if (e && e.preventDefault) e.preventDefault(); tog.click(); return true; }
    } else if (actionId === "tray" && ctx.state.pageName === "item" && modalBackdrop.hidden && ctx.state.itemId != null && !document.getElementById("mg-stage")) {
      if (e && e.preventDefault) e.preventDefault();
      if (ctx.inTray(ctx.state.itemId)) ctx.removeFromTray(ctx.state.itemId);
      else ctx.addToTray(ctx.state.itemId);
      return true;
    } else if (actionId === "fullscreen") {
      const fs = document.getElementById("p-fs") || document.getElementById("mg-fs");
      if (fs) { if (e && e.preventDefault) e.preventDefault(); fs.click(); return true; }
    } else if (actionId === "prev_item" && ctx.state.pageName === "item" && modalBackdrop.hidden) {
      const p = document.getElementById("it-prev");
      if (p && !p.disabled) { if (e && e.preventDefault) e.preventDefault(); p.click(); return true; }
    } else if (actionId === "next_item" && ctx.state.pageName === "item" && modalBackdrop.hidden) {
      const n = document.getElementById("it-next");
      if (n && !n.disabled) { if (e && e.preventDefault) e.preventDefault(); n.click(); return true; }
    } else if (actionId === "play_pause") {
      const play = document.getElementById("p-play");
      if (play) { if (e && e.preventDefault) e.preventDefault(); play.click(); return true; }
    } else if (actionId === "step_back") {
      const b = document.getElementById("p-step-back");
      if (b) { if (e && e.preventDefault) e.preventDefault(); b.click(); return true; }
    } else if (actionId === "step_fwd") {
      const f = document.getElementById("p-step-fwd");
      if (f) { if (e && e.preventDefault) e.preventDefault(); f.click(); return true; }
    } else if (actionId === "zoom_fit") {
      const fit = document.querySelector('.zoom-hud button[data-z="fit"]');
      if (fit) { if (e && e.preventDefault) e.preventDefault(); fit.click(); return true; }
    } else if (actionId === "mute") {
      const mu = document.getElementById("p-mute");
      if (mu) { if (e && e.preventDefault) e.preventDefault(); mu.click(); return true; }
    }
    return false;
  }

  const hotkeyRuntime = window.LBHotkeys
    ? window.LBHotkeys.createRuntime({
        getBindings() {
          const canPanic = !!(ctx.session && ctx.session.can_manage_decoy);
          return window.LBHotkeys.getAllBindings(ctx.prefs, canPanic);
        },
        getTiming() {
          return {
            tapMs: (ctx.prefs && ctx.prefs.hotkey_tap_ms) || 400,
            holdMs: (ctx.prefs && ctx.prefs.hotkey_hold_ms) || 450,
          };
        },
        isDisabled() {
          return !!(panicFired || ctx.state.recordingPanicKey);
        },
        onTrigger(actionId, ev) {
          return executeHotkeyAction(actionId, ev);
        },
      })
    : null;

  ctx.resetHotkeyRuntime = () => { if (hotkeyRuntime) hotkeyRuntime.reset(); };

  // Capture-phase unified hotkey listener (handles single, combo, 2x/3x rapid tap, and hold)
  window.addEventListener("keydown", (e) => {
    if (ctx.state.recordingPanicKey) return;
    if (hotkeyRuntime && hotkeyRuntime.handleKeyDown(e)) return;

    const tag = document.activeElement && document.activeElement.tagName;
    const inInput = ["INPUT", "TEXTAREA", "SELECT"].includes(tag);
    if (e.altKey && e.key === "ArrowLeft") {
      e.preventDefault();
      ctx.goBack();
      return;
    }
    if (e.altKey && e.key === "ArrowRight") {
      e.preventDefault();
      ctx.goForward();
      return;
    }
    if (!inInput && e.key === "?") {
      e.preventDefault();
      ctx.showShortcutsModal();
    }
  }, true);

  window.addEventListener("keyup", (e) => {
    if (hotkeyRuntime) hotkeyRuntime.handleKeyUp(e);
  }, true);

  window.addEventListener("blur", () => {
    if (hotkeyRuntime) hotkeyRuntime.reset();
  });

  // Pause CSS animations whenever the window is minimized/hidden (zero idle GPU/CPU burn, including standby decoy)
  const syncVisibilityClass = () => {
    document.body.classList.toggle("lb-hidden", !!document.hidden);
  };
  document.addEventListener("visibilitychange", syncVisibilityClass);
  syncVisibilityClass();

  // Adaptive poll: 1000ms while actively watching a running job on Tagger, 2500ms otherwise, 4000ms while hidden
  async function pollStatusLoop() {
    if (document.hidden) {
      setTimeout(pollStatusLoop, 4000);
      return;
    }
    let nextDelay = 2500;
    try {
      const [stall, snap] = await Promise.all([
        invoke("get_stall_status"),
        invoke("get_job_status"),
      ]);
      // Only show the stall banner when an actual slowdown/wait is occurring (never permanent dev telemetry during normal tagging)
      const isActualStall = !!(stall && stall.active && stall.line && (stall.stalled || (stall.wait_s && stall.wait_s >= 3)));
      if (isActualStall) {
        stallBar.textContent = stall.line;
        stallBar.hidden = false;
      } else {
        stallBar.hidden = true;
      }
      const isRunning = !!(snap && snap.running);
      if (isRunning) {
        let badgeTxt = "…";
        let pctNum = null;
        if (snap.overall_total > 0) {
          pctNum = Math.min(100, Math.round((snap.overall_done / snap.overall_total) * 100));
          badgeTxt = pctNum + "%";
        } else if (snap.file_total > 0) {
          pctNum = Math.min(100, Math.round((snap.file_done / snap.file_total) * 100));
          badgeTxt = pctNum + "%";
        } else if (snap.counters && snap.counters.scanned > 0) {
          badgeTxt = String(snap.counters.scanned);
        }
        taggerBadge.textContent = badgeTxt;
        taggerBadge.hidden = false;
        const kindLbl = snap.job_kind === "chapter" ? "Chaptering" : (snap.job_kind === "dupes" ? "Scanning duplicates" : "Tagging");
        const countTxt = snap.overall_total > 0
          ? (" " + Number(snap.overall_done || 0).toLocaleString() + " / " + Number(snap.overall_total).toLocaleString() + " (" + pctNum + "%)")
          : (snap.stage ? (" · " + snap.stage) : "…");
        const elSec = Math.floor(Number(snap.elapsed_ms || 0) / 1000);
        const elTxt = elSec >= 60 ? (Math.floor(elSec / 60) + "m " + (elSec % 60) + "s") : (elSec + "s");
        setActivity("tagger", {
          prio: 80,
          text: kindLbl + countTxt,
          meta: elTxt,
          pct: pctNum,
          onClick: () => { if (ctx.state.pageName !== "tagger") ctx.render("tagger"); },
          actionLabel: ctx.state.pageName === "tagger" ? null : "View",
          onAction: () => ctx.render("tagger"),
        });
        if (ctx.state.pageName === "tagger") {
          nextDelay = 1000;
          const rKey = (snap.recent_item_ids || []).slice(0, 12).join(",");
          if (window.LBPages.updateTaggerLive && document.getElementById("tj-cur-bar")) {
            window.LBPages.updateTaggerLive(ctx, snap, rKey !== lastTaggerRecentKey);
            lastTaggerRecentKey = rKey;
          } else {
            lastTaggerRecentKey = rKey;
            ctx.render("tagger");
          }
        }
      } else {
        taggerBadge.hidden = true;
        setActivity("tagger", null);
        const staleRunningDom = ctx.state.pageName === "tagger" && !!document.getElementById("tj-cur-bar");
        if (wasJobRunning || staleRunningDom) {
          if (window.LBPages && window.LBPages.invalidateThumbCache) {
            try { window.LBPages.invalidateThumbCache(); } catch (_) {}
          }
          ctx.refreshBadges();
          if (ctx.state.pageName === "tagger") {
            ctx.render("tagger");
          } else if (ctx.state.pageName === "item" && snap && snap.last_outcome === "ok") {
            const playingVid = pageRoot && pageRoot.querySelector("video");
            if (!playingVid || playingVid.paused) {
              ctx.render("item", { fromHistory: true });
            }
          }
          if (snap && snap.last_outcome === "ok") {
            ctx.toast("AI Tagger finished" + (snap.detail ? " — " + snap.detail : "."));
          } else if (snap && snap.last_outcome === "stopped") {
            ctx.toast("AI Tagger stopped.");
          } else if (snap && snap.last_outcome === "error") {
            ctx.toast("AI Tagger error" + (snap.detail ? " — " + snap.detail : "."));
          }
        }
      }
      wasJobRunning = isRunning;
    } catch (_) {}
    setTimeout(pollStatusLoop, nextDelay);
  }
  setTimeout(pollStatusLoop, 800);

  // Quiet background update check on launch (only when user explicitly configured an update server + enabled auto-check)
  setTimeout(async () => {
    try {
      if (ctx.prefs && ctx.prefs.auto_check_updates && ctx.prefs.update_url && !document.hidden) {
        const st = await invoke("check_for_updates", {
          url: ctx.prefs.update_url,
          channel: ctx.prefs.update_channel || "stable",
        });
        if (st && st.state === "available" && st.available_version) {
          ctx.toast("Update available: v" + st.available_version + " — open Settings → Auto-Update to install.");
        }
      }
    } catch (_) {}
  }, 4500);

  // Listen for game window screenshot global hotkey events (Ctrl+Shift+F12)
  if (window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen) {
    const tauriListen = window.__TAURI__.event.listen;
    tauriListen("bundle-screenshot-captured", (ev) => {
      const p = (ev && ev.payload) || {};
      ctx.toast("Captured screenshot of " + (p.title || "game") + " (" + (p.count || 1) + ")");
      if (ctx.state.pageName === "item" && ctx.state.itemId === p.item_id && typeof ctx.onBundleScreenshotsUpdated === "function") {
        ctx.onBundleScreenshotsUpdated(p.item_id);
      }
    });
    tauriListen("bundle-hotkey-embed", (ev) => {
      const p = (ev && ev.payload) || {};
      if (ctx.state.pageName === "item" && (!p.item_id || ctx.state.itemId === p.item_id)) {
        const shotBtn = document.getElementById("bn-shot");
        if (shotBtn && !shotBtn.disabled) shotBtn.click();
      }
    });
    tauriListen("bundle-screenshot-error", (ev) => {
      const p = (ev && ev.payload) || {};
      if (p.message) ctx.toast("Screenshot failed: " + p.message);
    });
    tauriListen("import-progress", (ev) => {
      const p = (ev && ev.payload) || {};
      if (!p.active) {
        setActivity("import", null);
        return;
      }
      const fmtGb = (b) => b >= 1024 * 1024 * 1024 ? ((b / (1024 * 1024 * 1024)).toFixed(2) + " GB") : ((b / (1024 * 1024)).toFixed(1) + " MB");
      const hasPct = p.total_bytes > 0 || p.total_files > 0;
      const pct = p.total_bytes > 0
        ? Math.min(100, Math.round((p.done_bytes / p.total_bytes) * 100))
        : (p.total_files > 0 ? Math.min(100, Math.round((p.done_files / p.total_files) * 100)) : null);
      const phaseTxt = p.phase ? String(p.phase) : "";
      const titleTxt = (p.total_files > 0 && p.done_files > 0)
        ? ((phaseTxt && phaseTxt !== "Importing files…" ? (phaseTxt + " · ") : "Importing ") +
           (p.done_files || 0).toLocaleString() + " / " + (p.total_files || 0).toLocaleString() + " (" + pct + "%)")
        : ((phaseTxt || "Scanning folder…") + (p.total_files > 0 ? (" (" + p.total_files.toLocaleString() + " found)") : ""));
      const metaTxt =
        fmtGb(p.done_bytes || 0) + " / " + fmtGb(p.total_bytes || 0) +
        (p.mb_s ? (" · " + p.mb_s + " MB/s") : "") +
        (p.skipped_dups ? (" · " + p.skipped_dups + " dupes") : "");
      setActivity("import", {
        prio: 100,
        text: titleTxt,
        meta: metaTxt,
        pct: hasPct ? pct : null,
        actionLabel: "Cancel",
        actionDanger: true,
        onAction: () => { invoke("cancel_import").catch(() => {}); },
      });
    });

    window.__TAURI__.event.listen("feed-ingest-progress", (ev) => {
      const p = ev && ev.payload;
      if (!p) return;
      if (!p.running) {
        setActivity("ingest", null);
        if (p.finished && p.message) {
          ctx.toast(p.message);
          ctx.refreshBadges();
          if (ctx.state.pageName === "library") ctx.render("library");
        }
        return;
      }
      const maxP = Math.max(1, Number(p.max_posts || 1));
      const saved = Number(p.saved || 0);
      const pct = Math.min(100, Math.round((saved / maxP) * 100));
      const qLbl = p.query ? (' "' + p.query + '"') : "";
      const txt = "Auto-Ingest" + qLbl + " · " + saved + " / " + maxP + " saved";
      const meta = "p." + (p.page || 1) + (p.skipped ? (" · " + p.skipped + " skipped") : "") + (p.failed ? (" · " + p.failed + " failed") : "");
      setActivity("ingest", {
        prio: 92,
        text: txt,
        meta,
        pct: saved > 0 ? pct : null,
        actionLabel: "Stop",
        actionDanger: true,
        onAction: () => { invoke("cancel_feed_ingest").catch(() => {}); },
      });
    });

    window.__TAURI__.event.listen("clip-edit-progress", (ev) => {
      const p = ev && ev.payload;
      if (!p || !p.active) {
        setActivity("clip-edit", null);
        return;
      }
      setActivity("clip-edit", {
        prio: 96,
        text: p.message || "Trimming clip…",
        pct: null,
      });
    });
  }
  // ---- Silent Background & Live SWF Auto-Cover Queue ----
  const IS_STANDBY_WIN = window.location.search.indexOf("standby=1") >= 0;
  ctx.state.coverBust = {};
  const attemptedSwfCovers = new Set();
  let bgSwfRunning = false;
  let bgSwfActive = null; // { itemId, iframe, timer, resolve }

  function bumpTileCover(itemId) {
    const v = Date.now();
    ctx.state.coverBust[itemId] = v;
    document.querySelectorAll('.tile[data-item-id="' + itemId + '"] img').forEach((img) => {
      const cur = img.getAttribute("src") || "";
      if (cur) {
        img.src = cur.split("?")[0] + "?v=" + v;
      }
    });
  }
  ctx.bumpTileCover = bumpTileCover;

  function finishBgSwf() {
    if (!bgSwfActive) return;
    const cur = bgSwfActive;
    bgSwfActive = null;
    clearTimeout(cur.timer);
    if (cur.iframe && cur.iframe.parentNode) cur.iframe.parentNode.removeChild(cur.iframe);
    if (cur.resolve) cur.resolve();
  }

  ctx.cancelBgSwfAutoCover = (itemId) => {
    if (bgSwfActive && (itemId == null || bgSwfActive.itemId === itemId)) {
      finishBgSwf();
    }
  };

  async function scanSwfAutoCovers() {
    if (IS_STANDBY_WIN || document.hidden || bgSwfRunning) return;
    bgSwfRunning = true;
    try {
      const jobs = await invoke("list_swfs_needing_cover");
      if (!Array.isArray(jobs) || !jobs.length) return;
      for (const job of jobs) {
        if (document.hidden || panicFired) break;
        if (attemptedSwfCovers.has(job.item_id)) continue;
        // If user is currently viewing this SWF item, the visible player handles auto-cover
        if (ctx.state.pageName === "item" && ctx.state.itemId === job.item_id) continue;
        attemptedSwfCovers.add(job.item_id);

        await new Promise((resolve) => {
          const mediaEntryUrl = "http://media.localhost/file/" + encodeURIComponent(job.entry_rel_url).replace(/%2F/g, "/");
          const iframe = document.createElement("iframe");
          iframe.setAttribute("aria-hidden", "true");
          iframe.style.cssText = "position:fixed;left:-9999px;top:0;width:640px;height:480px;opacity:0;pointer-events:none;border:0;";
          iframe.src =
            "swf_player.html?src=" + encodeURIComponent(mediaEntryUrl) +
            "&muted=1&autocover=1&token=" + encodeURIComponent("bg:" + job.item_id);
          const timer = setTimeout(() => finishBgSwf(), 14000);
          bgSwfActive = { itemId: job.item_id, iframe, timer, resolve };
          document.body.appendChild(iframe);
        });
      }
    } catch (_) {
    } finally {
      finishBgSwf();
      bgSwfRunning = false;
    }
  }
  ctx.scanSwfAutoCovers = scanSwfAutoCovers;

  window.addEventListener("message", async (ev) => {
    if (!ev || !ev.data) return;
    if (ev.origin && ev.origin !== window.location.origin) return;
    const d = ev.data;
    if (d.type === "lb-bundle-screenshot") {
      const shotBtn = document.getElementById("bn-shot");
      if (shotBtn && !shotBtn.disabled) shotBtn.click();
    } else if (d.type === "lb-iframe-keydown") {
      if (hotkeyRuntime && !ctx.state.recordingPanicKey) hotkeyRuntime.handleKeyDown(d);
    } else if (d.type === "lb-iframe-keyup") {
      if (hotkeyRuntime) hotkeyRuntime.handleKeyUp(d);
    } else if (d.type === "lb-swf-autocover") {
      const tok = String(d.token || "");
      if (tok.startsWith("bg:")) {
        const id = parseInt(tok.slice(3), 10);
        if (d.ok && d.pngBase64 && Number.isFinite(id)) {
          try {
            const saved = await invoke("save_bundle_screenshot_png_b64", {
              itemId: id,
              pngBase64: d.pngBase64,
              setAsCoverIfMissing: true,
              onlyIfMissingCover: true,
            });
            if (saved) bumpTileCover(id);
          } catch (_) {}
        }
        if (bgSwfActive && bgSwfActive.itemId === id) finishBgSwf();
      } else if (tok.startsWith("item:")) {
        const id = parseInt(tok.slice(5), 10);
        if (d.ok && d.pngBase64 && Number.isFinite(id)) {
          try {
            const saved = await invoke("save_bundle_screenshot_png_b64", {
              itemId: id,
              pngBase64: d.pngBase64,
              setAsCoverIfMissing: true,
              onlyIfMissingCover: true,
            });
            if (saved) {
              bumpTileCover(id);
              if (typeof ctx.onBundleAutoCoverSaved === "function") {
                ctx.onBundleAutoCoverSaved(id);
              }
            }
          } catch (_) {
            if (typeof ctx.onBundleAutoCoverFallback === "function") {
              ctx.onBundleAutoCoverFallback(id);
            }
          }
        } else if (Number.isFinite(id) && typeof ctx.onBundleAutoCoverFallback === "function") {
          ctx.onBundleAutoCoverFallback(id);
        }
      }
    }
  });

  Promise.all([
    invoke("load_prefs"),
    ctx.refreshBadges(),
    invoke("init_session_tray").catch(() => []),
  ]).then(([p, _, lastTray]) => {
    ctx.prefs = p || {};
    ctx.state.trayIds = [];
    ctx.state.lastSessionTrayIds = Array.isArray(lastTray) ? lastTray : [];
    ctx.syncTrayBadge(true);
    ctx.applyPrefs();
    ctx.render("library");
    if (!IS_STANDBY_WIN) {
      setTimeout(() => scanSwfAutoCovers(), 1400);
      // Delayed low-priority background check: register any pre-existing unindexed vault media
      // after the initial Library view has already painted cleanly.
      setTimeout(() => {
        setActivity("sync", { prio: 40, text: "Checking vault files…", pct: null });
        invoke("sync_unindexed_media").then((n) => {
          if (n > 0) {
            ctx.refreshBadges();
            if (ctx.state.pageName === "library" || ctx.state.pageName === "tagger") {
              ctx.render(ctx.state.pageName);
            }
          }
        }).catch(() => {}).finally(() => {
          setActivity("sync", null);
        });
      }, 1500);
    }
  });
})();
