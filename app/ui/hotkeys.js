(function () {
  "use strict";

  const ACTIONS = [
    {
      id: "panic",
      label: "Quick-Lock / Boss Key",
      desc: "Instantly hides & locks this vault (or switches to your decoy vault).",
      group: "panic",
      defaults: ["2x Escape"],
      allowStandaloneMod: true,
      priority: true,
    },
    { id: "search", label: "Focus Search", group: "nav", defaults: ["/", "Ctrl+F"] },
    { id: "back", label: "Back / Close Modal", group: "nav", defaults: ["Escape"] },
    { id: "prev_item", label: "Previous Item", group: "nav", defaults: ["ArrowLeft"] },
    { id: "next_item", label: "Next Item", group: "nav", defaults: ["ArrowRight"] },
    { id: "inspector", label: "Toggle Inspector", group: "nav", defaults: ["I"] },
    { id: "zoom_fit", label: "Reset Image Zoom", group: "nav", defaults: ["0"] },
    { id: "lock_vault", label: "Lock Vault", group: "nav", defaults: ["Ctrl+L"] },
    { id: "reblur", label: "Toggle NSFW Blur", group: "nav", defaults: ["Ctrl+B"] },
    { id: "favourite", label: "Toggle Favourite", group: "media", defaults: ["F"] },
    { id: "tray", label: "Toggle Item in Tray", group: "media", defaults: ["T"] },
    { id: "play_pause", label: "Play / Pause Media", group: "media", defaults: ["Space"] },
    { id: "fullscreen", label: "Fullscreen Video", group: "media", defaults: ["Shift+F"] },
    { id: "mute", label: "Mute / Unmute Video", group: "media", defaults: ["M"] },
    { id: "step_back", label: "Step Frame Back", group: "media", defaults: [","] },
    { id: "step_fwd", label: "Step Frame Forward", group: "media", defaults: ["."] },
    { id: "game_shot", label: "Capture Game Screenshot", group: "media", defaults: ["Ctrl+Shift+F12"] },
  ];

  const ACTION_MAP = {};
  for (const a of ACTIONS) ACTION_MAP[a.id] = a;

  const STANDALONE_MOD_MAP = {
    control: "Ctrl",
    ctrl: "Ctrl",
    shift: "Shift",
    alt: "Alt",
    meta: "Meta",
  };

  function normalizeKeyToken(raw) {
    if (!raw) return "";
    const k = String(raw);
    if (k === " ") return "Space";
    const low = k.toLowerCase();
    if (low === "esc" || low === "escape") return "Escape";
    if (low === "space" || low === "spacebar") return "Space";
    if (low === "control" || low === "ctrl") return "Ctrl";
    if (low === "shift") return "Shift";
    if (low === "alt") return "Alt";
    if (low === "meta" || low === "os" || low === "win") return "Meta";
    if (low === "arrowleft" || low === "left") return "ArrowLeft";
    if (low === "arrowright" || low === "right") return "ArrowRight";
    if (low === "arrowup" || low === "up") return "ArrowUp";
    if (low === "arrowdown" || low === "down") return "ArrowDown";
    if (low === "enter" || low === "return") return "Enter";
    if (low === "backspace") return "Backspace";
    if (low === "delete" || low === "del") return "Delete";
    if (low === "tab") return "Tab";
    if (low === "pause") return "Pause";
    if (low === "insert") return "Insert";
    if (low === "home") return "Home";
    if (low === "end") return "End";
    if (low === "pageup") return "PageUp";
    if (low === "pagedown") return "PageDown";
    if (/^f\d{1,2}$/i.test(k)) return k.toUpperCase();
    if (k.length === 1) return k.toUpperCase();
    return k;
  }

  function prettyKeyToken(tok) {
    switch (tok) {
      case "Escape": return "Esc";
      case "ArrowLeft": return "←";
      case "ArrowRight": return "→";
      case "ArrowUp": return "↑";
      case "ArrowDown": return "↓";
      case "Backspace": return "Bksp";
      case "Delete": return "Del";
      case "PageUp": return "PgUp";
      case "PageDown": return "PgDn";
      default: return tok;
    }
  }

  function isStandaloneModKey(normKey) {
    return normKey === "Ctrl" || normKey === "Shift" || normKey === "Alt" || normKey === "Meta";
  }

  function buildComboString(ctrl, alt, shift, meta, key) {
    const parts = [];
    if (ctrl && key !== "Ctrl") parts.push("Ctrl");
    if (alt && key !== "Alt") parts.push("Alt");
    if (shift && key !== "Shift") parts.push("Shift");
    if (meta && key !== "Meta") parts.push("Meta");
    parts.push(key);
    return parts.join("+");
  }

  function parseSpec(raw) {
    if (!raw || typeof raw !== "string") return null;
    let s = raw.trim();
    if (!s) return null;

    let mode = "tap";
    let taps = 1;
    const holdMatch = /^hold\s+(.+)$/i.exec(s);
    const tapMatch = /^([23])[x×]\s+(.+)$/i.exec(s);
    if (holdMatch) {
      mode = "hold";
      taps = 1;
      s = holdMatch[1].trim();
    } else if (tapMatch) {
      mode = "tap";
      taps = parseInt(tapMatch[1], 10);
      s = tapMatch[2].trim();
    }

    // Split combo on "+" while preserving literal "+" key if present
    let tokens;
    if (s === "+") {
      tokens = ["+"];
    } else if (s.endsWith("++")) {
      tokens = s.slice(0, -1).split("+").filter(Boolean);
      tokens.push("+");
    } else {
      tokens = s.split("+").filter(Boolean);
    }
    if (!tokens.length) return null;

    let ctrl = false, alt = false, shift = false, meta = false;
    let mainKey = "";
    for (let i = 0; i < tokens.length; i++) {
      const nt = normalizeKeyToken(tokens[i]);
      const isLast = i === tokens.length - 1;
      if (!isLast) {
        if (nt === "Ctrl") ctrl = true;
        else if (nt === "Alt") alt = true;
        else if (nt === "Shift") shift = true;
        else if (nt === "Meta") meta = true;
      } else {
        mainKey = nt;
      }
    }
    if (!mainKey) return null;

    const standaloneMod = isStandaloneModKey(mainKey) && !ctrl && !alt && !shift && !meta;
    // Standalone modifiers are only valid for 2x, 3x, or Hold (never single-tap)
    if (standaloneMod && mode === "tap" && taps < 2) return null;

    const combo = buildComboString(ctrl, alt, shift, meta, mainKey);
    const comboKey = combo.toLowerCase();
    const prefix = mode === "hold" ? "Hold " : (taps > 1 ? (taps + "x ") : "");
    const canonical = prefix + combo;
    return {
      mode,
      taps,
      ctrl,
      alt,
      shift,
      meta,
      key: mainKey,
      isStandaloneMod: standaloneMod,
      combo,
      comboKey,
      canonical,
    };
  }

  function formatEventCombo(e) {
    const rawKey = e.key || "";
    if (!rawKey) return null;
    const low = rawKey.toLowerCase();
    if (STANDALONE_MOD_MAP[low]) {
      return {
        isStandaloneMod: true,
        key: STANDALONE_MOD_MAP[low],
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
        combo: STANDALONE_MOD_MAP[low],
        comboKey: STANDALONE_MOD_MAP[low].toLowerCase(),
      };
    }
    const normKey = normalizeKeyToken(rawKey);
    if (!normKey) return null;
    const ctrl = !!e.ctrlKey;
    const alt = !!e.altKey;
    const meta = !!e.metaKey;
    // Include Shift for letters, special keys, or when combined with Ctrl/Alt/Meta;
    // skip implicit Shift on shifted punctuation like "?" or "!" when no other modifier is held
    const isLetter = /^[A-Z]$/.test(normKey);
    const isSpecial = normKey.length > 1;
    const shift = !!e.shiftKey && (isLetter || isSpecial || ctrl || alt || meta);
    const combo = buildComboString(ctrl, alt, shift, meta, normKey);
    return {
      isStandaloneMod: false,
      key: normKey,
      ctrl,
      alt,
      shift,
      meta,
      combo,
      comboKey: combo.toLowerCase(),
    };
  }

  function prettySpec(specStr) {
    const p = parseSpec(specStr);
    if (!p) return { modeBadge: "", comboText: String(specStr || ""), full: String(specStr || "") };
    const parts = [];
    if (p.ctrl) parts.push("Ctrl");
    if (p.alt) parts.push("Alt");
    if (p.shift) parts.push("Shift");
    if (p.meta) parts.push("Meta");
    parts.push(prettyKeyToken(p.key));
    const comboText = parts.join("+");
    const modeBadge = p.mode === "hold" ? "Hold" : (p.taps > 1 ? (p.taps + "×") : "");
    return {
      modeBadge,
      comboText,
      full: modeBadge ? (modeBadge + " " + comboText) : comboText,
      parsed: p,
    };
  }

  function setSpecMode(specStr, nextMode) {
    const p = parseSpec(specStr);
    if (!p) return specStr;
    if (nextMode === "hold") return "Hold " + p.combo;
    if (nextMode === "3x") return "3x " + p.combo;
    if (nextMode === "2x") return "2x " + p.combo;
    if (p.isStandaloneMod) return "2x " + p.combo;
    return p.combo;
  }

  function cycleSpecMode(specStr) {
    const p = parseSpec(specStr);
    if (!p) return specStr;
    if (p.isStandaloneMod) {
      if (p.mode === "tap" && p.taps === 2) return "3x " + p.combo;
      if (p.mode === "tap" && p.taps === 3) return "Hold " + p.combo;
      return "2x " + p.combo;
    }
    if (p.mode === "tap" && p.taps === 1) return "2x " + p.combo;
    if (p.mode === "tap" && p.taps === 2) return "3x " + p.combo;
    if (p.mode === "tap" && p.taps === 3) return "Hold " + p.combo;
    return p.combo;
  }

  function getBindingsForAction(prefs, actionId, includePanic) {
    if (actionId === "panic" && !includePanic) return [];
    const map = (prefs && prefs.hotkeys && typeof prefs.hotkeys === "object") ? prefs.hotkeys : {};
    if (Object.prototype.hasOwnProperty.call(map, actionId) && Array.isArray(map[actionId])) {
      return map[actionId].map((s) => parseSpec(s)).filter(Boolean).map((p) => p.canonical);
    }
    if (actionId === "panic") {
      if (prefs && typeof prefs.panic_hotkey === "string") {
        const trimmed = prefs.panic_hotkey.trim();
        if (!trimmed) return [];
        const p = parseSpec(trimmed);
        return p ? [p.canonical] : ["2x Escape"];
      }
      return ["2x Escape"];
    }
    const def = ACTION_MAP[actionId];
    return def ? def.defaults.slice() : [];
  }

  function getAllBindings(prefs, includePanic) {
    const out = {};
    for (const a of ACTIONS) {
      if (a.id === "panic" && !includePanic) continue;
      out[a.id] = getBindingsForAction(prefs, a.id, includePanic);
    }
    return out;
  }

  function findConflicts(prefs, includePanic) {
    const all = getAllBindings(prefs, includePanic);
    const byCanonical = new Map();
    for (const [aid, list] of Object.entries(all)) {
      for (const spec of list) {
        const key = spec.toLowerCase();
        if (!byCanonical.has(key)) byCanonical.set(key, []);
        byCanonical.get(key).push(aid);
      }
    }
    const conflicts = {};
    for (const [key, aids] of byCanonical.entries()) {
      if (aids.length > 1) {
        for (const aid of aids) {
          if (!conflicts[aid]) conflicts[aid] = [];
          const others = aids.filter((x) => x !== aid).map((x) => (ACTION_MAP[x] ? ACTION_MAP[x].label : x));
          conflicts[aid].push("Shared with " + others.join(", "));
        }
      }
    }
    if (includePanic && all.panic && all.panic.some((s) => s.toLowerCase() === "escape")) {
      if (!conflicts.panic) conflicts.panic = [];
      conflicts.panic.push("Single Esc also exits fullscreen video & closes modals — 2× Esc recommended");
    }
    return conflicts;
  }

  function createRuntime(opts) {
    const tapStreaks = new Map();     // comboKey -> { count, ts }
    const activeHolds = new Map();    // comboKey -> { timer, actionId, spec }
    let modDown = null;               // "Ctrl" | "Shift" | "Alt" | "Meta" | null
    let modTainted = false;

    function clearAllHolds() {
      for (const h of activeHolds.values()) clearTimeout(h.timer);
      activeHolds.clear();
    }

    function clearHoldFor(comboKey) {
      const h = activeHolds.get(comboKey);
      if (h) {
        clearTimeout(h.timer);
        activeHolds.delete(comboKey);
      }
    }

    function canRunInInput(spec) {
      if (spec.isStandaloneMod) return true;
      if (spec.ctrl || spec.alt || spec.meta) return true;
      return spec.key === "Escape" || spec.key === "Pause" || /^F\d{1,2}$/.test(spec.key);
    }

    function isInputFocused() {
      const el = document.activeElement;
      if (!el) return false;
      const tag = el.tagName;
      return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || !!el.isContentEditable;
    }

    function collectParsedBindings() {
      const raw = opts.getBindings() || {};
      const parsed = [];
      // Ensure priority actions (panic) are evaluated first
      const ids = Object.keys(raw).sort((a, b) => {
        const pa = ACTION_MAP[a] && ACTION_MAP[a].priority ? 0 : 1;
        const pb = ACTION_MAP[b] && ACTION_MAP[b].priority ? 0 : 1;
        return pa - pb;
      });
      for (const aid of ids) {
        const list = raw[aid] || [];
        for (const s of list) {
          const p = parseSpec(s);
          if (p) parsed.push({ actionId: aid, spec: p });
        }
      }
      return parsed;
    }

    function handleKeyDown(e) {
      if (opts.isDisabled && opts.isDisabled()) return false;
      if (e.repeat) return false;
      const evCombo = formatEventCombo(e);
      if (!evCombo) return false;

      const timing = (opts.getTiming && opts.getTiming()) || {};
      const tapMs = Math.max(150, Math.min(1000, Number(timing.tapMs) || 400));
      const holdMs = Math.max(200, Math.min(2000, Number(timing.holdMs) || 450));
      const now = performance.now();
      const inInput = isInputFocused();
      const entries = collectParsedBindings();

      if (evCombo.isStandaloneMod) {
        if (modDown && modDown !== evCombo.key) {
          // Two different modifiers pressed together -> not a standalone modifier tap
          modTainted = true;
          clearAllHolds();
        } else {
          modDown = evCombo.key;
          modTainted = false;
          // Start hold timer if any action binds Hold <Mod>
          const holdMatch = entries.find(
            (x) => x.spec.mode === "hold" && x.spec.isStandaloneMod && x.spec.comboKey === evCombo.comboKey
          );
          if (holdMatch && !activeHolds.has(evCombo.comboKey)) {
            const timer = setTimeout(() => {
              activeHolds.delete(evCombo.comboKey);
              if (modDown === evCombo.key && !modTainted && !(opts.isDisabled && opts.isDisabled())) {
                modTainted = true;
                opts.onTrigger(holdMatch.actionId, e, holdMatch.spec);
              }
            }, holdMs);
            activeHolds.set(evCombo.comboKey, { timer, actionId: holdMatch.actionId, spec: holdMatch.spec });
          }
        }
        return false;
      }

      // Non-modifier key pressed -> taint any standalone modifier tap/hold
      if (modDown) {
        modTainted = true;
        clearHoldFor(modDown.toLowerCase());
      }

      // Update multi-tap streak for this exact combo
      const prev = tapStreaks.get(evCombo.comboKey);
      const count = (prev && (now - prev.ts) <= tapMs) ? (prev.count + 1) : 1;
      tapStreaks.set(evCombo.comboKey, { count, ts: now });

      // Check matching hold bindings for this combo
      const holdMatches = entries.filter(
        (x) => x.spec.mode === "hold" && !x.spec.isStandaloneMod && x.spec.comboKey === evCombo.comboKey
      );
      for (const hm of holdMatches) {
        if (inInput && !canRunInInput(hm.spec)) continue;
        if (!activeHolds.has(evCombo.comboKey)) {
          const timer = setTimeout(() => {
            activeHolds.delete(evCombo.comboKey);
            if (!(opts.isDisabled && opts.isDisabled())) {
              opts.onTrigger(hm.actionId, e, hm.spec);
            }
          }, holdMs);
          activeHolds.set(evCombo.comboKey, { timer, actionId: hm.actionId, spec: hm.spec });
          break;
        }
      }

      // Check matching tap bindings (priority actions like panic are checked first!)
      const tapMatches = entries.filter(
        (x) => x.spec.mode === "tap" && !x.spec.isStandaloneMod && x.spec.comboKey === evCombo.comboKey
      );
      let maxTapsNeeded = 1;
      for (const tm of tapMatches) {
        if (tm.spec.taps > maxTapsNeeded) maxTapsNeeded = tm.spec.taps;
      }

      // Only accumulate multi-tap streaks when a 2x/3x binding actually exists for this combo;
      // otherwise rapid single-tap navigation (ArrowLeft/ArrowRight, Space, etc.) always fires on every press.
      const effectiveCount = maxTapsNeeded > 1 ? count : 1;
      if (maxTapsNeeded <= 1) {
        tapStreaks.delete(evCombo.comboKey);
      }

      // Evaluate higher-tap matches first so a 2x panic fires cleanly before a 1x back on the 2nd press!
      const ordered = tapMatches.slice().sort((a, b) => {
        const pa = ACTION_MAP[a.actionId] && ACTION_MAP[a.actionId].priority ? 0 : 1;
        const pb = ACTION_MAP[b.actionId] && ACTION_MAP[b.actionId].priority ? 0 : 1;
        if (pa !== pb) return pa - pb;
        return b.spec.taps - a.spec.taps;
      });

      let fired = false;
      for (const tm of ordered) {
        if (tm.spec.taps !== effectiveCount) continue;
        if (inInput && !canRunInInput(tm.spec)) continue;
        // Skip 1x non-priority action if count > 1 (already handled by multi-tap or repeat)
        const handled = opts.onTrigger(tm.actionId, e, tm.spec);
        if (handled !== false) {
          fired = true;
          if (tm.spec.taps >= maxTapsNeeded || (ACTION_MAP[tm.actionId] && ACTION_MAP[tm.actionId].priority)) {
            tapStreaks.delete(evCombo.comboKey);
          }
          break;
        }
      }
      if (effectiveCount >= maxTapsNeeded && maxTapsNeeded > 1 && fired) {
        tapStreaks.delete(evCombo.comboKey);
      }
      return fired;
    }

    function handleKeyUp(e) {
      const evCombo = formatEventCombo(e);
      if (!evCombo) return;
      clearHoldFor(evCombo.comboKey);

      if (evCombo.isStandaloneMod) {
        const wasClean = modDown === evCombo.key && !modTainted;
        if (modDown === evCombo.key) {
          modDown = null;
          modTainted = false;
        }
        if (wasClean && !(opts.isDisabled && opts.isDisabled())) {
          const timing = (opts.getTiming && opts.getTiming()) || {};
          const tapMs = Math.max(150, Math.min(1000, Number(timing.tapMs) || 400));
          const now = performance.now();
          const prev = tapStreaks.get(evCombo.comboKey);
          const count = (prev && (now - prev.ts) <= tapMs) ? (prev.count + 1) : 1;
          tapStreaks.set(evCombo.comboKey, { count, ts: now });

          const entries = collectParsedBindings().filter(
            (x) => x.spec.mode === "tap" && x.spec.isStandaloneMod && x.spec.comboKey === evCombo.comboKey
          );
          let maxTaps = 2;
          for (const m of entries) if (m.spec.taps > maxTaps) maxTaps = m.spec.taps;
          for (const m of entries) {
            if (m.spec.taps === count) {
              opts.onTrigger(m.actionId, e, m.spec);
              if (count >= maxTaps) tapStreaks.delete(evCombo.comboKey);
              break;
            }
          }
        }
      }
    }

    function reset() {
      clearAllHolds();
      tapStreaks.clear();
      modDown = null;
      modTainted = false;
    }

    return { handleKeyDown, handleKeyUp, reset };
  }

  // Interactive smart recorder: auto-detects single key, modifier combo, 2x/3x rapid tap, and Hold!
  function startRecording(opts) {
    const tapMs = Math.max(200, Math.min(800, Number(opts.tapMs) || 400));
    const holdMs = Math.max(250, Math.min(1500, Number(opts.holdMs) || 450));
    let commitTimer = null;
    let holdTimer = null;
    let recCombo = null;
    let recCount = 0;
    let modDown = null;
    let modTainted = false;
    let stopped = false;

    function cleanup() {
      if (stopped) return;
      stopped = true;
      clearTimeout(commitTimer);
      clearTimeout(holdTimer);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("keyup", onKeyUp, true);
      window.removeEventListener("blur", onCancel);
    }

    function finish(specStr) {
      cleanup();
      if (opts.onComplete) opts.onComplete(specStr);
    }

    function onCancel() {
      cleanup();
      if (opts.onCancel) opts.onCancel();
    }

    function scheduleCommit() {
      clearTimeout(commitTimer);
      commitTimer = setTimeout(() => {
        if (!recCombo) {
          onCancel();
          return;
        }
        if (recCombo.isStandaloneMod && recCount < 2) {
          if (opts.onUpdate) opts.onUpdate("Tap modifier 2× or combine with a key…");
          recCombo = null;
          recCount = 0;
          return;
        }
        const prefix = recCount > 1 ? (recCount + "x ") : "";
        finish(prefix + recCombo.combo);
      }, tapMs + 60);
    }

    function onKeyDown(ev) {
      ev.preventDefault();
      ev.stopImmediatePropagation();
      if (ev.repeat) return;
      const c = formatEventCombo(ev);
      if (!c) return;

      if (c.isStandaloneMod) {
        if (modDown && modDown !== c.key) {
          modTainted = true;
          clearTimeout(holdTimer);
          return;
        }
        modDown = c.key;
        modTainted = false;
        if (!recCombo || recCombo.comboKey === c.comboKey) {
          clearTimeout(holdTimer);
          holdTimer = setTimeout(() => {
            if (!stopped && modDown === c.key && !modTainted) {
              finish("Hold " + c.combo);
            }
          }, holdMs);
        }
        return;
      }

      if (modDown) {
        modTainted = true;
        clearTimeout(holdTimer);
      }

      if (recCombo && recCombo.comboKey === c.comboKey) {
        recCount = Math.min(3, recCount + 1);
      } else {
        recCombo = c;
        recCount = 1;
      }

      clearTimeout(holdTimer);
      if (recCount === 1) {
        holdTimer = setTimeout(() => {
          if (!stopped && recCombo && recCombo.comboKey === c.comboKey) {
            finish("Hold " + c.combo);
          }
        }, holdMs);
      }

      const pretty = prettySpec((recCount > 1 ? (recCount + "x ") : "") + c.combo).full;
      if (recCount >= 3) {
        finish("3x " + c.combo);
        return;
      }
      if (opts.onUpdate) {
        opts.onUpdate(pretty + (recCount === 1 ? " (tap again for 2×…)" : " (tap again for 3×…)"));
      }
      scheduleCommit();
    }

    function onKeyUp(ev) {
      ev.preventDefault();
      ev.stopImmediatePropagation();
      const c = formatEventCombo(ev);
      clearTimeout(holdTimer);
      if (!c) return;

      if (c.isStandaloneMod) {
        const wasClean = modDown === c.key && !modTainted;
        if (modDown === c.key) {
          modDown = null;
          modTainted = false;
        }
        if (wasClean) {
          if (recCombo && recCombo.comboKey === c.comboKey) {
            recCount = Math.min(3, recCount + 1);
          } else {
            recCombo = c;
            recCount = 1;
          }
          if (recCount >= 3) {
            finish("3x " + c.combo);
            return;
          }
          if (opts.onUpdate) {
            opts.onUpdate(
              recCount === 1
                ? (c.combo + " — tap again for 2×" + c.combo + "…")
                : ("2× " + c.combo + " (tap again for 3×…)")
            );
          }
          scheduleCommit();
        }
      }
    }

    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("keyup", onKeyUp, true);
    window.addEventListener("blur", onCancel);
    if (opts.onUpdate) opts.onUpdate("Press key / combo… (tap 2×/3× or hold)");
    return { cancel: onCancel };
  }

  window.LBHotkeys = {
    ACTIONS,
    ACTION_MAP,
    parseSpec,
    prettySpec,
    formatEventCombo,
    setSpecMode,
    cycleSpecMode,
    getBindingsForAction,
    getAllBindings,
    findConflicts,
    createRuntime,
    startRecording,
  };
})();
