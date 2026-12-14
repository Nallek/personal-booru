(function () {
  "use strict";

  // Ensure Ruffle's WebGL canvas preserves its drawing buffer so clean native-resolution
  // screenshots and automatic cover captures work reliably (including offscreen/muted).
  try {
    const origGetCtx = HTMLCanvasElement.prototype.getContext;
    HTMLCanvasElement.prototype.getContext = function (type, attrs) {
      if (type === "webgl" || type === "webgl2" || type === "experimental-webgl") {
        attrs = Object.assign({}, attrs || {}, { preserveDrawingBuffer: true });
      }
      return origGetCtx.call(this, type, attrs);
    };
  } catch (_) {}

  const stage = document.getElementById("stage");
  const params = new URLSearchParams(location.search);
  const swfUrl = params.get("src");
  const wantMuted = params.get("muted") === "1";
  const wantAutoCover = params.get("autocover") === "1";
  const token = params.get("token") || "";

  if (
    !swfUrl ||
    (!swfUrl.startsWith("http://media.localhost/file/") &&
      !swfUrl.startsWith("http://media.localhost/sb/file/"))
  ) {
    stage.innerHTML = '<div class="msg"><strong>Invalid SWF source</strong></div>';
    if (wantAutoCover) {
      try { window.parent.postMessage({ type: "lb-swf-autocover", token, ok: false, reason: "invalid_src" }, "*"); } catch (_) {}
    }
    return;
  }
  if (!window.RufflePlayer) {
    stage.innerHTML =
      '<div class="msg"><strong>Ruffle Flash runtime not installed</strong>' +
      'Bundle Ruffle self-hosted files in <code>app/ui/vendor/ruffle/</code> to run .swf games offline inside Personal Booru.</div>';
    if (wantAutoCover) {
      try { window.parent.postMessage({ type: "lb-swf-autocover", token, ok: false, reason: "no_ruffle" }, "*"); } catch (_) {}
    }
    return;
  }

  const ruffle = window.RufflePlayer.newest();
  const player = ruffle.createPlayer();
  stage.innerHTML = "";
  stage.appendChild(player);

  // Ensure Ruffle's Shadow DOM stylesheet applies even under strict CSP nonces
  try {
    const sr = player.shadowRoot;
    if (sr && "adoptedStyleSheets" in sr) {
      const styleEls = Array.from(sr.querySelectorAll("style"));
      const needAdopt = styleEls.some((el) => {
        try { return !el.sheet || !el.sheet.cssRules || el.sheet.cssRules.length === 0; }
        catch (_) { return true; }
      });
      if (needAdopt) {
        const sheets = [];
        for (const el of styleEls) {
          if (el.textContent && el.textContent.trim()) {
            const ss = new CSSStyleSheet();
            ss.replaceSync(el.textContent);
            sheets.push(ss);
          }
        }
        if (sheets.length) sr.adoptedStyleSheets = sheets;
      }
    }
  } catch (_) {}

  function findRuffleCanvas() {
    if (player && player.shadowRoot) {
      const c = player.shadowRoot.querySelector("canvas");
      if (c) return c;
    }
    return document.querySelector("canvas");
  }

  function getStageCropRect(canvas) {
    let sx = 0, sy = 0, sw = canvas.width, sh = canvas.height;
    try {
      const meta = player && player.metadata;
      if (meta && meta.width > 0 && meta.height > 0) {
        const stageAspect = meta.width / meta.height;
        const canvasAspect = canvas.width / canvas.height;
        if (Math.abs(stageAspect - canvasAspect) > 0.02) {
          if (stageAspect < canvasAspect) {
            sw = Math.max(16, Math.round(canvas.height * stageAspect));
            sx = Math.max(0, Math.round((canvas.width - sw) / 2));
          } else {
            sh = Math.max(16, Math.round(canvas.width / stageAspect));
            sy = Math.max(0, Math.round((canvas.height - sh) / 2));
          }
        }
      }
    } catch (_) {}
    return { sx, sy, sw, sh };
  }

  function sampleCanvasVariance(canvas, crop) {
    const sw = 64;
    const sh = 64;
    const scratch = document.createElement("canvas");
    scratch.width = sw;
    scratch.height = sh;
    const ctx = scratch.getContext("2d", { willReadFrequently: true });
    if (!ctx) return { nonBlank: false, distinct: 0, std: 0, score: 0 };
    ctx.drawImage(canvas, crop.sx, crop.sy, crop.sw, crop.sh, 0, 0, sw, sh);
    const data = ctx.getImageData(0, 0, sw, sh).data;
    const buckets = new Set();
    let sum = 0;
    let sumSq = 0;
    let nonZeroAlpha = 0;
    const n = sw * sh;
    for (let i = 0; i < data.length; i += 4) {
      const r = data[i];
      const g = data[i + 1];
      const b = data[i + 2];
      const a = data[i + 3];
      if (a > 8) nonZeroAlpha++;
      const luma = 0.299 * r + 0.587 * g + 0.114 * b;
      sum += luma;
      sumSq += luma * luma;
      buckets.add(((r >> 4) << 8) | ((g >> 4) << 4) | (b >> 4));
    }
    const mean = sum / n;
    const std = Math.sqrt(Math.max(0, sumSq / n - mean * mean));
    const nonBlank = nonZeroAlpha > n * 0.1 && (buckets.size >= 6 || std >= 6.0);
    const score = buckets.size + std * 1.5;
    return { nonBlank, distinct: buckets.size, std, score };
  }

  function captureRufflePng(requireNonBlank) {
    const canvas = findRuffleCanvas();
    if (!canvas || canvas.width < 16 || canvas.height < 16) {
      return { ok: false, reason: "no_canvas" };
    }
    try {
      const crop = getStageCropRect(canvas);
      const stats = sampleCanvasVariance(canvas, crop);
      if (requireNonBlank && !stats.nonBlank) {
        return { ok: false, reason: "blank", stats };
      }
      const maxSide = 1280;
      const longest = Math.max(crop.sw, crop.sh);
      const scale = longest > maxSide ? (maxSide / longest) : 1;
      const outW = Math.max(1, Math.round(crop.sw * scale));
      const outH = Math.max(1, Math.round(crop.sh * scale));
      const out = document.createElement("canvas");
      out.width = outW;
      out.height = outH;
      const ctx = out.getContext("2d");
      if (!ctx) return { ok: false, reason: "no_2d_ctx" };
      ctx.fillStyle = "#080a0f";
      ctx.fillRect(0, 0, outW, outH);
      ctx.drawImage(canvas, crop.sx, crop.sy, crop.sw, crop.sh, 0, 0, outW, outH);
      const dataUrl = out.toDataURL("image/png");
      if (!dataUrl || !dataUrl.startsWith("data:image/png;base64,")) {
        return { ok: false, reason: "encode_failed" };
      }
      return { ok: true, pngBase64: dataUrl, width: outW, height: outH, stats };
    } catch (err) {
      return { ok: false, reason: String(err || "capture_error") };
    }
  }

  let autoCoverDone = false;
  function scheduleAutoCover() {
    if (!wantAutoCover || autoCoverDone) return;
    let bestFrame = null;
    let attempt = 0;
    const maxAttempts = 5;

    function emitFrame(res) {
      if (autoCoverDone) return;
      autoCoverDone = true;
      try {
        window.parent.postMessage({
          type: "lb-swf-autocover",
          token,
          ok: !!(res && res.ok),
          pngBase64: (res && res.pngBase64) || "",
          width: (res && res.width) || 0,
          height: (res && res.height) || 0,
          reason: (res && res.reason) || "",
        }, "*");
      } catch (_) {}
    }

    function tryGrab() {
      if (autoCoverDone) return;
      attempt += 1;
      const isLast = attempt >= maxAttempts;
      requestAnimationFrame(() => {
        if (autoCoverDone) return;
        const res = captureRufflePng(!isLast);
        if (res.ok) {
          const score = (res.stats && res.stats.score) || 0;
          const prevScore = (bestFrame && bestFrame.stats && bestFrame.stats.score) || 0;
          const improved = !bestFrame || score > prevScore * 1.15;
          if (!bestFrame || score >= prevScore) bestFrame = res;
          // After attempt >= 2, if the frame has stabilized (no longer transitioning from a splash), commit!
          if ((attempt >= 2 && !improved) || isLast) {
            emitFrame(bestFrame);
            return;
          }
        } else if (isLast) {
          emitFrame(bestFrame || res);
          return;
        }
        setTimeout(tryGrab, 1400);
      });
    }

    // Let Flash preloaders & intro splash animations settle before grabbing the cover frame
    setTimeout(tryGrab, 3000);
  }

  if (wantMuted) {
    try { player.volume = 0; } catch (_) {}
  }

  player.load({
    url: swfUrl,
    autoplay: "on",
    unmuteOverlay: "hidden",
    backgroundColor: "#080a0f",
    letterbox: "on",
  }).then(() => {
    if (wantMuted) {
      try { player.volume = 0; } catch (_) {}
    }
    try { window.parent.postMessage({ type: "lb-swf-ready", token }, "*"); } catch (_) {}
    scheduleAutoCover();
  }).catch((err) => {
    stage.textContent = "";
    const box = document.createElement("div");
    box.className = "msg";
    const strong = document.createElement("strong");
    strong.textContent = "Could not load SWF";
    box.appendChild(strong);
    box.appendChild(document.createTextNode(String(err)));
    stage.appendChild(box);
    if (wantAutoCover && !autoCoverDone) {
      autoCoverDone = true;
      try { window.parent.postMessage({ type: "lb-swf-autocover", token, ok: false, reason: String(err) }, "*"); } catch (_) {}
    }
  });

  // Allow parent to request a crisp native-resolution SWF screenshot on demand
  window.addEventListener("message", (ev) => {
    if (!ev || !ev.data) return;
    if (ev.data.type === "lb-swf-capture-now") {
      const reqId = ev.data.reqId;
      requestAnimationFrame(() => {
        const res = captureRufflePng(false);
        try {
          window.parent.postMessage({
            type: "lb-swf-capture-reply",
            reqId,
            ok: !!res.ok,
            pngBase64: res.pngBase64 || "",
            reason: res.reason || "",
          }, "*");
        } catch (_) {}
      });
    }
  });

  function shouldForwardKey(e) {
    const k = e.key || "";
    return (
      k === "Escape" ||
      k === "Shift" ||
      k === "Control" ||
      k === "Alt" ||
      k === "Pause" ||
      e.ctrlKey ||
      e.altKey ||
      /^F\d{1,2}$/.test(k)
    );
  }

  window.addEventListener("keydown", (e) => {
    if (e.ctrlKey && e.shiftKey && e.key === "F12") {
      e.preventDefault();
      try { window.parent.postMessage({ type: "lb-bundle-screenshot" }, "*"); } catch (_) {}
      return;
    }
    if (shouldForwardKey(e)) {
      try {
        window.parent.postMessage({
          type: "lb-iframe-keydown",
          key: e.key,
          ctrlKey: e.ctrlKey,
          altKey: e.altKey,
          shiftKey: e.shiftKey,
          metaKey: e.metaKey,
          repeat: !!e.repeat,
        }, "*");
      } catch (_) {}
    }
  }, true);

  window.addEventListener("keyup", (e) => {
    if (shouldForwardKey(e)) {
      try {
        window.parent.postMessage({
          type: "lb-iframe-keyup",
          key: e.key,
          ctrlKey: e.ctrlKey,
          altKey: e.altKey,
          shiftKey: e.shiftKey,
          metaKey: e.metaKey,
        }, "*");
      } catch (_) {}
    }
  }, true);
})();
