(function () {
  "use strict";
  const invoke = window.__TAURI__ && window.__TAURI__.core ? window.__TAURI__.core.invoke : null;
  const listen = window.__TAURI__ && window.__TAURI__.event ? window.__TAURI__.event.listen : null;
  if (!invoke) return;

  function splitVaultPath(fullPath) {
    const clean = String(fullPath || "");
    const sep = Math.max(clean.lastIndexOf("\\"), clean.lastIndexOf("/"));
    const rawName = sep < 0 ? clean : clean.slice(sep + 1);
    const name = rawName.replace(/\.lfb$/i, "");
    return { name, rawName, dir: sep < 0 ? "" : clean.slice(0, sep) };
  }

  function fmtBytes(n) {
    const v = Number(n || 0);
    if (v < 1024) return v + " B";
    if (v < 1024 * 1024) return (v / 1024).toFixed(1) + " KB";
    if (v < 1024 * 1024 * 1024) return (v / (1024 * 1024)).toFixed(1) + " MB";
    return (v / (1024 * 1024 * 1024)).toFixed(2) + " GB";
  }

  function parsePreTagTokens(raw) {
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
      if (!norm || seen.has(cat + ":" + norm)) continue;
      seen.add(cat + ":" + norm);
      out.push({ cat, name: norm, label: cat === "general" ? norm : (cat + ":" + norm) });
    }
    return out;
  }

  // ---- Shared Sealed Drop Controller (Quick Unlock & Main Unlock) ----
  function setupLockedDropController(opts) {
    const getTargetPath = opts.getTargetPath;
    const isDropAllowed = opts.isDropAllowed || (() => !!getTargetPath());
    const onPendingCount = opts.onPendingCount || (() => {});
    const onStatus = opts.onStatus || (() => {});
    const isQuickWin = !!opts.isQuickWin;

    const dropzone = document.getElementById("locked-dropzone");
    const btnFiles = document.getElementById("btn-drop-files");
    const btnFolder = document.getElementById("btn-drop-folder");
    const overlay = document.getElementById("drag-overlay");
    const overlayTitle = document.getElementById("drag-overlay-title");

    const modal = document.getElementById("drop-modal");
    const dmTitle = document.getElementById("dm-title");
    const dmSub = document.getElementById("dm-sub");
    const dmSamples = document.getElementById("dm-samples");
    const dmConfig = document.getElementById("dm-config");
    const dmCopyBtn = document.getElementById("dm-mode-copy");
    const dmMoveBtn = document.getElementById("dm-mode-move");
    const dmMoveWarn = document.getElementById("dm-move-warn");
    const dmPretags = document.getElementById("dm-pretags");
    const dmChips = document.getElementById("dm-chips");
    const dmSubfolder = document.getElementById("dm-subfolder");
    const dmBgTag = document.getElementById("dm-bgtag");
    const dmProgress = document.getElementById("dm-progress");
    const dmProgTitle = document.getElementById("dm-prog-title");
    const dmProgPct = document.getElementById("dm-prog-pct");
    const dmBarFill = document.getElementById("dm-bar-fill");
    const dmProgMeta = document.getElementById("dm-prog-meta");
    const dmResult = document.getElementById("dm-result");
    const dmCancel = document.getElementById("dm-cancel");
    const dmConfirm = document.getElementById("dm-confirm");

    let stagedPaths = [];
    let moveMode = false;
    let running = false;
    let finished = false;
    let startedAt = 0;

    function syncModeUi() {
      if (!dmCopyBtn || !dmMoveBtn) return;
      dmCopyBtn.classList.toggle("active", !moveMode);
      dmMoveBtn.classList.toggle("active", moveMode);
      if (dmMoveWarn) dmMoveWarn.hidden = !moveMode;
      if (dmConfirm && !running && !finished) {
        dmConfirm.className = moveMode ? "warn" : "primary";
        dmConfirm.textContent = moveMode ? "Encrypt & Move" : "Encrypt & Add";
      }
    }

    function renderChips() {
      if (!dmChips || !dmPretags) return;
      const toks = parsePreTagTokens(dmPretags.value);
      dmChips.innerHTML = "";
      for (const t of toks) {
        const sp = document.createElement("span");
        sp.className = "dm-chip cat-" + t.cat;
        sp.textContent = t.label;
        dmChips.appendChild(sp);
      }
    }

    function openModalSize() {
      if (isQuickWin) {
        invoke("resize_unlock_window", { width: 500, height: 530 }).catch(() => {});
      }
    }
    function restoreModalSize() {
      if (isQuickWin) {
        invoke("resize_unlock_window", { width: 460, height: 355 }).catch(() => {});
      }
    }

    function closeModal() {
      if (running) return;
      if (modal) modal.hidden = true;
      stagedPaths = [];
      finished = false;
      restoreModalSize();
    }

    async function refreshPendingCount() {
      const p = getTargetPath();
      if (!p) {
        onPendingCount(0);
        return;
      }
      try {
        const n = await invoke("get_locked_vault_drop_count", { path: p });
        onPendingCount(Number(n || 0));
      } catch (_) {
        onPendingCount(0);
      }
    }

    async function handleIncomingPaths(paths) {
      if (running || !Array.isArray(paths) || paths.length === 0) return;
      const containerPath = getTargetPath();
      if (!containerPath || !isDropAllowed()) {
        onStatus("Select a vault first before dropping files.", true);
        return;
      }

      onStatus("Scanning dropped files…", false);
      try {
        const info = await invoke("inspect_locked_drop_paths", {
          containerPath,
          paths,
        });
        onStatus("", false);
        if (info.is_mounted) {
          onStatus("This vault is currently unlocked — drop files directly into the Library window instead.", true);
          return;
        }
        if (!info.total_files) {
          onStatus("No readable files were found in what you dropped.", true);
          return;
        }

        stagedPaths = paths;
        moveMode = false;
        finished = false;
        if (dmTitle) dmTitle.textContent = "Add to " + info.container_name;
        const folderNote = info.folder_count
          ? (info.folder_count + " folder" + (info.folder_count === 1 ? "" : "s") + " · ")
          : "";
        if (dmSub) {
          dmSub.textContent =
            folderNote +
            info.total_files.toLocaleString() +
            " file" + (info.total_files === 1 ? "" : "s") +
            " (" + fmtBytes(info.total_bytes) + ")";
        }
        if (dmSamples) {
          const names = info.sample_names || [];
          const more = info.total_files > names.length ? (" +" + (info.total_files - names.length) + " more") : "";
          dmSamples.textContent = names.join(", ") + more;
        }
        if (dmPretags) dmPretags.value = "";
        if (dmSubfolder) dmSubfolder.value = "";
        if (dmBgTag) dmBgTag.checked = true;
        renderChips();

        if (dmConfig) dmConfig.hidden = false;
        if (dmProgress) dmProgress.hidden = true;
        if (dmResult) {
          dmResult.hidden = true;
          dmResult.classList.remove("is-error");
          dmResult.textContent = "";
        }
        if (dmCancel) {
          dmCancel.hidden = false;
          dmCancel.disabled = false;
          dmCancel.textContent = "Cancel";
        }
        if (dmConfirm) {
          dmConfirm.hidden = false;
          dmConfirm.disabled = false;
        }
        syncModeUi();
        openModalSize();
        if (modal) modal.hidden = false;
        if (dmPretags) setTimeout(() => dmPretags.focus(), 40);
      } catch (err) {
        onStatus(String(err), true);
      }
    }

    async function pickAndStage(folder) {
      if (running) return;
      const containerPath = getTargetPath();
      if (!containerPath || !isDropAllowed()) {
        onStatus("Select a vault first.", true);
        return;
      }
      try {
        const picked = await invoke("pick_locked_drop_paths", { folder: !!folder });
        if (Array.isArray(picked) && picked.length > 0) {
          handleIncomingPaths(picked);
        }
      } catch (err) {
        onStatus(String(err), true);
      }
    }

    if (dmCopyBtn) dmCopyBtn.addEventListener("click", () => { moveMode = false; syncModeUi(); });
    if (dmMoveBtn) dmMoveBtn.addEventListener("click", () => { moveMode = true; syncModeUi(); });
    if (dmPretags) dmPretags.addEventListener("input", renderChips);

    if (dropzone) {
      dropzone.addEventListener("click", (e) => {
        if (e.target && e.target.closest && e.target.closest("button")) return;
        pickAndStage(false);
      });
      dropzone.addEventListener("keydown", (e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          pickAndStage(false);
        }
      });
    }
    if (btnFiles) btnFiles.addEventListener("click", (e) => { e.stopPropagation(); pickAndStage(false); });
    if (btnFolder) btnFolder.addEventListener("click", (e) => { e.stopPropagation(); pickAndStage(true); });

    if (dmCancel) {
      dmCancel.addEventListener("click", () => {
        if (running) {
          dmCancel.disabled = true;
          dmCancel.textContent = "Stopping…";
          invoke("cancel_locked_drop").catch(() => {});
        } else {
          closeModal();
        }
      });
    }

    if (dmConfirm) {
      dmConfirm.addEventListener("click", async () => {
        if (finished) {
          closeModal();
          return;
        }
        if (running || !stagedPaths.length) return;
        const containerPath = getTargetPath();
        if (!containerPath) return;

        running = true;
        startedAt = Date.now();
        if (dmConfig) dmConfig.hidden = true;
        if (dmProgress) dmProgress.hidden = false;
        if (dmResult) dmResult.hidden = true;
        if (dmProgTitle) dmProgTitle.textContent = moveMode ? "Encrypting & moving into vault…" : "Encrypting into vault…";
        if (dmProgPct) dmProgPct.textContent = "0%";
        if (dmBarFill) dmBarFill.style.width = "0%";
        if (dmProgMeta) dmProgMeta.textContent = "Preparing sealed drop…";
        if (dmConfirm) dmConfirm.hidden = true;
        if (dmCancel) {
          dmCancel.hidden = false;
          dmCancel.disabled = false;
          dmCancel.textContent = "Cancel";
        }

        const preTagsVal = dmPretags ? dmPretags.value.trim() : "";
        const subVal = dmSubfolder ? dmSubfolder.value.trim() : "";
        const bgTag = dmBgTag ? !!dmBgTag.checked : true;

        try {
          const sum = await invoke("drop_into_locked_container", {
            containerPath,
            paths: stagedPaths,
            moveFiles: moveMode,
            preTags: preTagsVal || null,
            subfolder: subVal || null,
            bgTag,
          });
          running = false;
          finished = true;
          if (dmProgress) dmProgress.hidden = true;
          if (dmResult) {
            dmResult.hidden = false;
            dmResult.classList.remove("is-error");
            const parts = [];
            if (sum.moved > 0) parts.push("Moved " + sum.moved + " file" + (sum.moved === 1 ? "" : "s"));
            if (sum.added > 0) parts.push("Added " + sum.added + " file" + (sum.added === 1 ? "" : "s"));
            if (sum.duplicates > 0) parts.push(sum.duplicates + " duplicate" + (sum.duplicates === 1 ? "" : "s") + " kept");
            if (sum.failed > 0) parts.push(sum.failed + " failed");
            if (sum.cancelled) parts.push("stopped early");
            const tagNote = sum.pre_tag_count > 0
              ? (" " + sum.pre_tag_count + " pre-tag" + (sum.pre_tag_count === 1 ? "" : "s") + " sealed & queued for next unlock.")
              : " Files will appear automatically on next unlock.";
            dmResult.textContent = (parts.length ? parts.join(" · ") + "." : "Done.") + tagNote;
          }
          if (dmCancel) dmCancel.hidden = true;
          if (dmConfirm) {
            dmConfirm.hidden = false;
            dmConfirm.className = "primary";
            dmConfirm.textContent = "Done";
          }
          onPendingCount(Number(sum.pending_drops || 0));
        } catch (err) {
          running = false;
          finished = true;
          if (dmProgress) dmProgress.hidden = true;
          if (dmResult) {
            dmResult.hidden = false;
            dmResult.classList.add("is-error");
            dmResult.textContent = String(err);
          }
          if (dmCancel) dmCancel.hidden = true;
          if (dmConfirm) {
            dmConfirm.hidden = false;
            dmConfirm.className = "primary";
            dmConfirm.textContent = "Close";
          }
        }
      });
    }

    if (modal) {
      modal.addEventListener("click", (e) => {
        if (e.target === modal && !running) closeModal();
      });
    }
    window.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && modal && !modal.hidden && !running) {
        e.preventDefault();
        closeModal();
      }
    });

    if (listen) {
      listen("locked-drop-enter", () => {
        if (running || !isDropAllowed() || (modal && !modal.hidden)) return;
        const p = getTargetPath();
        const nm = p ? splitVaultPath(p).name : "vault";
        if (overlayTitle) overlayTitle.textContent = "Drop to add to " + nm;
        if (overlay) overlay.hidden = false;
      });
      listen("locked-drop-leave", () => {
        if (overlay) overlay.hidden = true;
      });
      listen("locked-drop-paths", (ev) => {
        if (overlay) overlay.hidden = true;
        if (modal && !modal.hidden) return;
        const paths = Array.isArray(ev && ev.payload) ? ev.payload : [];
        if (paths.length) handleIncomingPaths(paths);
      });
      listen("locked-drop-progress", (ev) => {
        const d = ev && ev.payload;
        if (!d || !running) return;
        const pct = d.total_bytes > 0
          ? Math.min(100, Math.round((d.done_bytes / d.total_bytes) * 100))
          : (d.total > 0 ? Math.min(100, Math.round((d.current / d.total) * 100)) : 0);
        if (dmProgPct) dmProgPct.textContent = pct + "%";
        if (dmBarFill) dmBarFill.style.width = pct + "%";
        const elapsedSec = Math.max(0.1, (Date.now() - startedAt) / 1000);
        const mbps = (d.done_bytes / (1024 * 1024)) / elapsedSec;
        const extras = [];
        if (d.duplicates > 0) extras.push(d.duplicates + " dup");
        if (d.failed > 0) extras.push(d.failed + " err");
        if (dmProgMeta) {
          dmProgMeta.textContent =
            d.current + " / " + d.total + " files · " +
            fmtBytes(d.done_bytes) + " / " + fmtBytes(d.total_bytes) +
            (mbps >= 0.5 ? (" · " + mbps.toFixed(1) + " MB/s") : "") +
            (extras.length ? (" · " + extras.join(", ")) : "");
        }
      });
    }

    return { refreshPendingCount };
  }

  // ---- First-run WinFsp check (zero-friction 1-click install if missing) ----
  (function initWinFspCheck() {
    const banner = document.getElementById("winfsp-banner");
    const msgEl = document.getElementById("winfsp-msg");
    const btn = document.getElementById("btn-install-winfsp");
    if (!banner || !btn) return;
    invoke("check_environment").then((env) => {
      if (env && env.winfsp_installed === false) {
        banner.hidden = false;
      }
    }).catch(() => {});
    if (listen) {
      listen("setup-progress", (ev) => {
        const d = ev && ev.payload;
        if (!d || d.component !== "winfsp") return;
        if (msgEl && d.stage) msgEl.textContent = d.stage;
        if (d.ok) {
          setTimeout(() => { banner.hidden = true; }, 1200);
        }
      });
    }
    btn.addEventListener("click", async () => {
      btn.disabled = true;
      btn.textContent = "Installing…";
      try {
        await invoke("install_winfsp");
        banner.hidden = true;
      } catch (err) {
        if (msgEl) msgEl.textContent = String(err);
        btn.disabled = false;
        btn.textContent = "Retry Install";
      }
    });
  })();

  const unlockProgWrap = document.getElementById("unlock-prog");
  const unlockProgFill = document.getElementById("unlock-prog-fill");
  function setUnlockProgress(active, pct) {
    if (!unlockProgWrap || !unlockProgFill) return;
    unlockProgWrap.hidden = !active;
    if (active) {
      unlockProgFill.style.width = Math.max(0, Math.min(100, Math.round(pct || 0))) + "%";
    } else {
      unlockProgFill.style.width = "0%";
    }
  }
  function bindUnlockProgressListener(statusTarget) {
    if (!listen || !statusTarget) return;
    listen("unlock-progress", (ev) => {
      const d = ev && ev.payload;
      if (!d || d.stage !== "merging_drops") return;
      const done = Number(d.done || 0);
      const total = Number(d.total || 0);
      const doneB = Number(d.done_bytes || 0);
      const totalB = Number(d.total_bytes || 0);
      const pct = totalB > 0
        ? (doneB / totalB) * 100
        : (total > 0 ? (done / total) * 100 : 0);
      statusTarget.classList.remove("is-error");
      statusTarget.textContent =
        "Merging queued drops: " + done + " / " + total +
        (totalB > 0 ? (" (" + fmtBytes(doneB) + " / " + fmtBytes(totalB) + ")") : "") + "…";
      setUnlockProgress(true, pct);
    });
  }

  const isQuick = document.body.classList.contains("quick");

  if (isQuick) {
    const titleEl = document.getElementById("quick-title");
    const pathEl = document.getElementById("quick-path");
    const pendingPill = document.getElementById("quick-pending-pill");
    const pwEl = document.getElementById("quick-pw");
    const pwToggle = document.getElementById("quick-pw-toggle");
    const submitBtn = document.getElementById("quick-submit");
    const form = document.getElementById("quick-form");
    const statusEl = document.getElementById("quick-status");
    let targetPath = "";
    bindUnlockProgressListener(statusEl);

    const dropCtrl = setupLockedDropController({
      getTargetPath: () => targetPath,
      isDropAllowed: () => !!targetPath,
      isQuickWin: true,
      onPendingCount(n) {
        if (!pendingPill) return;
        if (n > 0) {
          pendingPill.textContent = n + " queued";
          pendingPill.title = n + " sealed drop(s) waiting to merge on next unlock";
          pendingPill.hidden = false;
        } else {
          pendingPill.hidden = true;
        }
      },
      onStatus(msg, isErr) {
        statusEl.classList.toggle("is-error", !!isErr);
        statusEl.textContent = msg || "";
      },
    });

    if (pwToggle) {
      pwToggle.addEventListener("click", () => {
        const showing = pwEl.type === "text";
        pwEl.type = showing ? "password" : "text";
        pwToggle.textContent = showing ? "Show" : "Hide";
        pwEl.focus();
      });
    }

    invoke("get_quick_unlock_path").then((p) => {
      targetPath = p || "";
      const parts = splitVaultPath(targetPath);
      if (titleEl && parts.name) titleEl.textContent = "Unlock " + parts.name;
      pathEl.textContent = targetPath;
      dropCtrl.refreshPendingCount();
    });

    form.addEventListener("submit", async (e) => {
      e.preventDefault();
      const pw = pwEl.value;
      pwEl.value = "";
      if (submitBtn) submitBtn.disabled = true;
      statusEl.classList.remove("is-error");
      statusEl.textContent = "Unlocking…";
      setUnlockProgress(false, 0);
      try {
        await invoke("unlock_container", { path: targetPath, password: pw });
        setUnlockProgress(false, 0);
        statusEl.textContent = "";
        if (submitBtn) submitBtn.disabled = false;
      } catch (err) {
        setUnlockProgress(false, 0);
        statusEl.classList.add("is-error");
        statusEl.textContent = String(err);
        if (submitBtn) submitBtn.disabled = false;
        pwEl.focus();
      }
    });
    return;
  }

  const listEl = document.getElementById("container-list");
  const emptyEl = document.getElementById("empty-hint");
  const panelEl = document.getElementById("unlock-form-panel");
  const formTitle = document.getElementById("form-title");
  const pathEl = document.getElementById("selected-path");
  const form = document.getElementById("unlock-form");
  const pwInput = document.getElementById("pw-input");
  const pwToggle = document.getElementById("btn-pw-toggle");
  const pwConfirmWrap = document.getElementById("pw-confirm-wrap");
  const pwConfirm = document.getElementById("pw-confirm");
  const decoyWrap = document.getElementById("decoy-create-wrap");
  const decoyEnable = document.getElementById("decoy-enable");
  const decoyFields = document.getElementById("decoy-fields");
  const decoyPw = document.getElementById("decoy-pw");
  const decoyPwConfirm = document.getElementById("decoy-pw-confirm");
  const decoyTheme = document.getElementById("decoy-theme");
  const capsHint = document.getElementById("caps-hint");
  const submitBtn = document.getElementById("btn-submit");
  const statusEl = document.getElementById("status-msg");
  const dropSection = document.getElementById("unlock-drop-section");
  const unlockPendingPill = document.getElementById("unlock-pending-pill");

  let mode = "unlock";
  let selectedPath = "";
  let unlockBusy = false;
  bindUnlockProgressListener(statusEl);

  const dropCtrl = setupLockedDropController({
    getTargetPath: () => selectedPath,
    isDropAllowed: () => mode === "unlock" && !!selectedPath,
    isQuickWin: false,
    onPendingCount(n) {
      if (!unlockPendingPill) return;
      if (n > 0) {
        unlockPendingPill.textContent = n + " queued";
        unlockPendingPill.title = n + " sealed drop(s) waiting to merge on next unlock";
        unlockPendingPill.hidden = false;
      } else {
        unlockPendingPill.hidden = true;
      }
    },
    onStatus(msg, isErr) {
      statusEl.classList.toggle("is-error", !!isErr);
      statusEl.textContent = msg || "";
    },
  });

  function syncSelectionHighlight() {
    listEl.querySelectorAll("li").forEach((li) => {
      li.classList.toggle("selected", li.dataset.path === selectedPath);
    });
  }

  function openForm(newMode, path) {
    mode = newMode;
    selectedPath = path;
    const parts = splitVaultPath(path);
    formTitle.textContent = mode === "create"
      ? ("Create Vault: " + parts.name)
      : ("Unlock " + parts.name);
    submitBtn.textContent = mode === "create" ? "Create & Unlock" : "Unlock";
    submitBtn.disabled = false;
    pathEl.textContent = parts.dir || path;
    pathEl.hidden = mode !== "create";
    document.getElementById("btn-cancel").hidden = mode !== "create";
    pwConfirmWrap.hidden = mode !== "create";
    pwConfirm.required = mode === "create";
    if (decoyWrap) decoyWrap.hidden = mode !== "create";
    if (decoyEnable) decoyEnable.checked = false;
    if (decoyFields) decoyFields.hidden = true;
    if (decoyPw) { decoyPw.value = ""; decoyPw.required = false; decoyPw.type = "password"; }
    if (decoyPwConfirm) { decoyPwConfirm.value = ""; decoyPwConfirm.required = false; decoyPwConfirm.type = "password"; }
    if (dropSection) dropSection.hidden = mode !== "unlock";
    pwInput.value = "";
    pwInput.type = "password";
    if (pwToggle) pwToggle.textContent = "Show";
    pwConfirm.value = "";
    statusEl.textContent = "";
    panelEl.hidden = false;
    syncSelectionHighlight();
    if (mode === "unlock") dropCtrl.refreshPendingCount();
    pwInput.focus();
  }

  async function refreshList() {
    const items = await invoke("list_known_containers");
    listEl.innerHTML = "";
    emptyEl.hidden = items.length > 0;
    for (const item of items) {
      const parts = splitVaultPath(item);
      const li = document.createElement("li");
      li.dataset.path = item;
      const meta = document.createElement("div");
      meta.className = "vault-meta";
      const nm = document.createElement("div");
      nm.className = "vault-name";
      nm.textContent = parts.name;
      const dir = document.createElement("div");
      dir.className = "vault-dir";
      dir.textContent = parts.dir;
      meta.appendChild(nm);
      meta.appendChild(dir);
      const dot = document.createElement("span");
      dot.className = "vault-dot";
      li.appendChild(meta);
      li.appendChild(dot);
      li.addEventListener("click", () => openForm("unlock", item));
      listEl.appendChild(li);
    }
    if (items.length > 0 && !selectedPath) {
      openForm("unlock", items[0]);
    } else {
      syncSelectionHighlight();
      if (mode === "unlock" && selectedPath) dropCtrl.refreshPendingCount();
    }
  }

  if (decoyEnable && decoyFields) {
    decoyEnable.addEventListener("change", () => {
      const on = decoyEnable.checked;
      decoyFields.hidden = !on;
      if (decoyPw) decoyPw.required = on;
      if (decoyPwConfirm) decoyPwConfirm.required = on;
      if (on && decoyPw) decoyPw.focus();
    });
  }

  if (pwToggle) {
    pwToggle.addEventListener("click", () => {
      const showing = pwInput.type === "text";
      pwInput.type = showing ? "password" : "text";
      pwConfirm.type = showing ? "password" : "text";
      if (decoyPw) decoyPw.type = showing ? "password" : "text";
      if (decoyPwConfirm) decoyPwConfirm.type = showing ? "password" : "text";
      pwToggle.textContent = showing ? "Show" : "Hide";
      pwInput.focus();
    });
  }

  function checkCaps(e) {
    if (capsHint && e.getModifierState) {
      capsHint.hidden = !e.getModifierState("CapsLock");
    }
  }
  pwInput.addEventListener("keydown", checkCaps);
  pwInput.addEventListener("keyup", checkCaps);

  document.getElementById("btn-browse").addEventListener("click", async () => {
    const picked = await invoke("pick_container_to_open");
    if (picked) openForm("unlock", picked);
  });

  document.getElementById("btn-new").addEventListener("click", async () => {
    const picked = await invoke("pick_container_to_create");
    if (picked) openForm("create", picked);
  });

  document.getElementById("btn-cancel").addEventListener("click", () => {
    panelEl.hidden = true;
    if (dropSection) dropSection.hidden = true;
    selectedPath = "";
    pwInput.value = "";
    pwConfirm.value = "";
    statusEl.textContent = "";
    syncSelectionHighlight();
  });

  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    const pw = pwInput.value;
    const confirm = pwConfirm.value;
    const useDecoy = mode === "create" && decoyEnable && decoyEnable.checked;
    const dpw = useDecoy && decoyPw ? decoyPw.value : "";
    const dcfm = useDecoy && decoyPwConfirm ? decoyPwConfirm.value : "";
    const dtheme = useDecoy && decoyTheme ? decoyTheme.value : "";
    if (mode === "create" && pw !== confirm) {
      statusEl.classList.add("is-error");
      statusEl.textContent = "Passwords do not match.";
      return;
    }
    if (useDecoy) {
      if (!dpw) {
        statusEl.classList.add("is-error");
        statusEl.textContent = "Enter a decoy password or uncheck the decoy vault option.";
        return;
      }
      if (dpw !== dcfm) {
        statusEl.classList.add("is-error");
        statusEl.textContent = "Decoy passwords do not match.";
        return;
      }
      if (dpw === pw) {
        statusEl.classList.add("is-error");
        statusEl.textContent = "Decoy password must be different from your main vault password.";
        return;
      }
    }
    pwInput.value = "";
    pwConfirm.value = "";
    if (decoyPw) decoyPw.value = "";
    if (decoyPwConfirm) decoyPwConfirm.value = "";
    unlockBusy = true;
    submitBtn.disabled = true;
    statusEl.classList.remove("is-error");
    statusEl.textContent = mode === "create" ? "Creating encrypted vault…" : "Unlocking vault…";
    setUnlockProgress(false, 0);
    try {
      if (mode === "create") {
        await invoke("create_container", {
          path: selectedPath,
          password: pw,
          decoyPassword: useDecoy ? dpw : null,
          decoyTheme: useDecoy ? dtheme : null,
        });
      } else {
        await invoke("unlock_container", { path: selectedPath, password: pw });
      }
      unlockBusy = false;
      setUnlockProgress(false, 0);
      submitBtn.disabled = false;
      statusEl.classList.remove("is-error");
      statusEl.textContent = "";
    } catch (err) {
      unlockBusy = false;
      setUnlockProgress(false, 0);
      statusEl.classList.add("is-error");
      statusEl.textContent = String(err);
      submitBtn.disabled = false;
      pwInput.focus();
    }
  });

  window.addEventListener("focus", () => {
    if (unlockBusy) return;
    submitBtn.disabled = false;
    if (statusEl.textContent === "Unlocking vault…" || statusEl.textContent === "Creating encrypted vault…") {
      statusEl.textContent = "";
    }
    refreshList();
  });

  refreshList();
})();
