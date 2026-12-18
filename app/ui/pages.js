(function () {
  "use strict";

  let unlistenSetupProgress = null;

  function esc(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  const IS_STANDBY = typeof window !== "undefined" && window.location.search.indexOf("standby=1") >= 0;

  function mediaUrl(prefix, rel) {
    const base = IS_STANDBY ? "http://media.localhost/sb/" : "http://media.localhost/";
    return base + prefix + "/" + encodeURIComponent(rel).replace(/%2F/g, "/");
  }

  // ---- In-Memory Thumbnail Cache & Viewport-Prioritized Fallback Generator ----
  // Prevents untagged videos/high-res images from exhausting Chromium's media/socket pool,
  // prioritizes tiles currently visible in the viewport (never stalls behind off-screen tiles),
  // and persists generated 360px JPEG thumbnails back into .imagetagger/thumbs/<sha>.jpg.
  const MEM_THUMB_CAP = 1200;
  const memThumbCache = new Map(); // thumbSha -> blobUrl
  const knownMissingThumbs = new Set();
  const hoverFramesCache = new Map(); // itemId -> Array<{thumb: string|null, file: string}>
  const imgFallbackQ = [];
  let imgFallbackActive = 0;
  const MAX_IMG_FALLBACKS = 6;
  const activeFallbackAbortFns = new Set();
  const vidFallbackQ = [];
  let vidFallbackActive = 0;
  const MAX_VID_FALLBACKS = 2;
  const vidPool = [];
  const deferredThumbJobs = new WeakMap(); // imgEl -> job
  const queuedThumbEls = new WeakSet();
  let thumbVisibilityObserver = null;
  const persistThumbQ = [];
  let persistThumbActive = 0;
  const MAX_PERSIST_THUMBS = 2;
  const persistThumbInFlight = new Set();
  const persistedThumbShas = new Set();

  function cacheMemThumb(sha, blobUrl) {
    if (!sha || !blobUrl) return;
    if (memThumbCache.has(sha)) {
      const prev = memThumbCache.get(sha);
      memThumbCache.delete(sha);
      if (prev && prev !== blobUrl) {
        try { URL.revokeObjectURL(prev); } catch (_) {}
      }
    }
    memThumbCache.set(sha, blobUrl);
    if (memThumbCache.size > MEM_THUMB_CAP) {
      const oldestKey = memThumbCache.keys().next().value;
      const oldestUrl = memThumbCache.get(oldestKey);
      memThumbCache.delete(oldestKey);
      if (oldestUrl) {
        try { URL.revokeObjectURL(oldestUrl); } catch (_) {}
      }
    }
  }

  function getMemThumb(sha) {
    if (!sha || !memThumbCache.has(sha)) return null;
    const url = memThumbCache.get(sha);
    // Refresh LRU position
    memThumbCache.delete(sha);
    memThumbCache.set(sha, url);
    return url;
  }

  function pumpPersistThumbQueue() {
    const tauriInvoke = window.__TAURI__ && window.__TAURI__.core ? window.__TAURI__.core.invoke : null;
    if (!tauriInvoke || IS_STANDBY) {
      persistThumbQ.length = 0;
      return;
    }
    while (persistThumbActive < MAX_PERSIST_THUMBS && persistThumbQ.length > 0) {
      const item = persistThumbQ.shift();
      if (!item || !item.sha || !item.blob || persistedThumbShas.has(item.sha)) continue;
      persistThumbActive++;
      const finish = () => {
        persistThumbInFlight.delete(item.sha);
        persistThumbActive--;
        pumpPersistThumbQueue();
      };
      try {
        const reader = new FileReader();
        reader.onloadend = () => {
          const dataUrl = typeof reader.result === "string" ? reader.result : "";
          if (!dataUrl) { finish(); return; }
          tauriInvoke("save_thumb_cache", { sha256: item.sha, jpegBase64: dataUrl })
            .then(() => {
              persistedThumbShas.add(item.sha);
              knownMissingThumbs.delete(item.sha);
            })
            .catch(() => {})
            .finally(finish);
        };
        reader.onerror = finish;
        reader.readAsDataURL(item.blob);
      } catch (_) {
        finish();
      }
    }
  }

  function persistGeneratedThumb(sha, blob) {
    if (IS_STANDBY || !sha || sha.length !== 64 || !blob) return;
    if (persistedThumbShas.has(sha) || persistThumbInFlight.has(sha)) return;
    if (!window.__TAURI__ || !window.__TAURI__.core || !window.__TAURI__.core.invoke) return;
    persistThumbInFlight.add(sha);
    persistThumbQ.push({ sha, blob });
    pumpPersistThumbQueue();
  }

  function downscaleToBlobUrl(sourceEl, srcW, srcH, cb) {
    try {
      const maxDim = 360;
      const scale = Math.min(1, maxDim / Math.max(1, srcW, srcH));
      const tw = Math.max(1, Math.round(srcW * scale));
      const th = Math.max(1, Math.round(srcH * scale));
      const c = document.createElement("canvas");
      c.width = tw;
      c.height = th;
      const g = c.getContext("2d");
      if (!g) { cb(null, null); return; }
      g.drawImage(sourceEl, 0, 0, tw, th);
      c.toBlob((blob) => {
        if (!blob) { cb(null, null); return; }
        cb(URL.createObjectURL(blob), blob);
      }, "image/jpeg", 0.82);
    } catch (_) {
      cb(null, null);
    }
  }

  function isNearViewport(el, marginPx) {
    if (!el || !el.isConnected) return false;
    const rect = el.getBoundingClientRect();
    if (rect.width === 0 && rect.height === 0) return false;
    const vh = window.innerHeight || 900;
    return rect.bottom >= -marginPx && rect.top <= vh + marginPx;
  }

  function ensureThumbObserver() {
    if (thumbVisibilityObserver || !window.IntersectionObserver) return thumbVisibilityObserver;
    thumbVisibilityObserver = new IntersectionObserver((entries) => {
      let addedImg = false;
      let addedVid = false;
      for (const entry of entries) {
        if (!entry.isIntersecting) continue;
        const el = entry.target;
        const job = deferredThumbJobs.get(el);
        thumbVisibilityObserver.unobserve(el);
        if (!job) continue;
        deferredThumbJobs.delete(el);
        if (!el.isConnected) continue;
        const hit = getMemThumb(job.sha);
        if (hit) {
          el.src = hit;
          continue;
        }
        if (queuedThumbEls.has(el)) continue;
        queuedThumbEls.add(el);
        if (job.isVideo) {
          vidFallbackQ.push(job);
          addedVid = true;
        } else {
          imgFallbackQ.push(job);
          addedImg = true;
        }
      }
      if (addedImg) { reportThumbActivity(); pumpImgFallbackQueue(); }
      if (addedVid) { reportThumbActivity(); pumpVidFallbackQueue(); }
    }, { root: null, rootMargin: "350px 0px", threshold: 0 });
    return thumbVisibilityObserver;
  }

  function parkDeferredThumb(job) {
    if (!job || !job.imgEl || !job.imgEl.isConnected) return;
    deferredThumbJobs.set(job.imgEl, job);
    const obs = ensureThumbObserver();
    if (obs) {
      obs.observe(job.imgEl);
    } else {
      // Fallback if IntersectionObserver unavailable
      queuedThumbEls.add(job.imgEl);
      if (job.isVideo) vidFallbackQ.push(job);
      else imgFallbackQ.push(job);
    }
  }

  // Picks the tile closest to the viewport center, immediately re-parking any tiles
  // that scrolled far off-screen so rapid scrolling never leaves visible tiles stuck in a FIFO backlog.
  function pickClosestVisibleJob(queue) {
    const vh = window.innerHeight || 900;
    const center = vh * 0.5;
    let bestIdx = -1;
    let bestScore = Infinity;
    for (let i = queue.length - 1; i >= 0; i--) {
      const job = queue[i];
      if (!job || !job.imgEl || !job.imgEl.isConnected) {
        queue.splice(i, 1);
        continue;
      }
      const hit = getMemThumb(job.sha);
      if (hit) {
        job.imgEl.src = hit;
        queuedThumbEls.delete(job.imgEl);
        queue.splice(i, 1);
        continue;
      }
      const rect = job.imgEl.getBoundingClientRect();
      if ((rect.width === 0 && rect.height === 0) || rect.bottom < -500 || rect.top > vh + 500) {
        queuedThumbEls.delete(job.imgEl);
        queue.splice(i, 1);
        parkDeferredThumb(job);
        continue;
      }
      const mid = (rect.top + rect.bottom) * 0.5;
      const dist = Math.abs(mid - center);
      const visible = rect.bottom >= 0 && rect.top <= vh;
      const score = visible ? dist : (10000 + dist);
      if (score < bestScore) {
        bestScore = score;
        bestIdx = i;
      }
    }
    if (bestIdx < 0) return null;
    const picked = queue.splice(bestIdx, 1)[0];
    if (picked && picked.imgEl) queuedThumbEls.delete(picked.imgEl);
    return picked;
  }

  function reportThumbActivity() {
    if (!window.LBSetActivity) return;
    const rem = imgFallbackQ.length + imgFallbackActive + vidFallbackQ.length + vidFallbackActive;
    if (rem > 0) {
      window.LBSetActivity("thumbs", {
        prio: 20,
        text: "Loading thumbnails…",
        meta: rem + " queued",
        pct: null,
      });
    } else {
      window.LBSetActivity("thumbs", null);
    }
  }

  function pumpImgFallbackQueue() {
    while (imgFallbackActive < MAX_IMG_FALLBACKS && imgFallbackQ.length > 0) {
      const job = pickClosestVisibleJob(imgFallbackQ);
      if (!job) break;
      imgFallbackActive++;
      reportThumbActivity();
      const loader = new Image();
      loader.decoding = "async";
      loader.crossOrigin = "anonymous";
      let imgFinished = false;
      const done = (finalUrl) => {
        if (imgFinished) return;
        imgFinished = true;
        activeFallbackAbortFns.delete(abortImg);
        if (finalUrl && job.imgEl.isConnected) {
          job.imgEl.src = finalUrl;
        }
        loader.onload = null;
        loader.onerror = null;
        loader.src = "";
        imgFallbackActive--;
        reportThumbActivity();
        pumpImgFallbackQueue();
      };
      const abortImg = () => done(null);
      activeFallbackAbortFns.add(abortImg);
      loader.onload = () => {
        if (!job.imgEl.isConnected) { done(null); return; }
        const nw = loader.naturalWidth || 0;
        const nh = loader.naturalHeight || 0;
        if (nw > 0 && nh > 0) {
          downscaleToBlobUrl(loader, nw, nh, (blobUrl, blob) => {
            if (blobUrl) {
              cacheMemThumb(job.sha, blobUrl);
              if (blob) persistGeneratedThumb(job.sha, blob);
              done(blobUrl);
            } else {
              done(job.url);
            }
          });
        } else {
          done(job.url);
        }
      };
      loader.onerror = () => done(null);
      loader.src = job.url;
    }
    reportThumbActivity();
  }

  function borrowThumbVideo() {
    if (vidPool.length > 0) return vidPool.pop();
    const v = document.createElement("video");
    v.muted = true;
    v.playsInline = true;
    v.preload = "metadata";
    v.crossOrigin = "anonymous";
    return v;
  }

  function releaseThumbVideo(v) {
    try {
      v.pause();
      v.removeAttribute("src");
      v.load();
    } catch (_) {}
    if (vidPool.length < MAX_VID_FALLBACKS) {
      vidPool.push(v);
    }
  }

  function pumpVidFallbackQueue() {
    while (vidFallbackActive < MAX_VID_FALLBACKS && vidFallbackQ.length > 0) {
      const job = pickClosestVisibleJob(vidFallbackQ);
      if (!job) break;
      vidFallbackActive++;
      reportThumbActivity();
      const v = borrowThumbVideo();
      let finished = false;
      let seekTimer = null;
      const cleanup = (blobUrl, blob) => {
        if (finished) return;
        finished = true;
        activeFallbackAbortFns.delete(abortVid);
        clearTimeout(timer);
        if (seekTimer) clearTimeout(seekTimer);
        v.onloadeddata = null;
        v.onseeked = null;
        v.onerror = null;
        releaseThumbVideo(v);
        if (blobUrl) {
          cacheMemThumb(job.sha, blobUrl);
          if (blob) persistGeneratedThumb(job.sha, blob);
          if (job.imgEl.isConnected) job.imgEl.src = blobUrl;
        }
        vidFallbackActive--;
        reportThumbActivity();
        setTimeout(pumpVidFallbackQueue, 0);
      };
      const abortVid = () => cleanup(null, null);
      activeFallbackAbortFns.add(abortVid);
      const captureFrame = () => {
        if (finished) return;
        if (seekTimer) { clearTimeout(seekTimer); seekTimer = null; }
        const vw = v.videoWidth || 0;
        const vh = v.videoHeight || 0;
        if (vw > 0 && vh > 0) {
          downscaleToBlobUrl(v, vw, vh, (blobUrl, blob) => cleanup(blobUrl, blob));
        } else {
          cleanup(null, null);
        }
      };
      const timer = setTimeout(() => cleanup(null, null), 3500);
      v.onloadeddata = () => {
        if (finished) return;
        if (!job.imgEl.isConnected) { cleanup(null, null); return; }
        const dur = Number(v.duration);
        if (isFinite(dur) && dur > 0.35) {
          v.onseeked = captureFrame;
          // If seeking stalls on a long/unindexed video, fall back quickly to the loaded first frame
          seekTimer = setTimeout(captureFrame, 1200);
          try { v.currentTime = Math.min(0.25, dur * 0.1); } catch (_) { captureFrame(); }
        } else {
          captureFrame();
        }
      };
      v.onerror = () => cleanup(null, null);
      v.src = job.url;
    }
    reportThumbActivity();
  }

  function enqueueFallbackThumb(sha, url, isVideo, imgEl) {
    if (!url || !imgEl || !imgEl.isConnected) return;
    const hit = getMemThumb(sha);
    if (hit) {
      imgEl.src = hit;
      return;
    }
    if (queuedThumbEls.has(imgEl)) return;
    const job = { sha, url, isVideo: !!isVideo, imgEl };
    if (!IS_STANDBY && window.IntersectionObserver && !isNearViewport(imgEl, 350)) {
      parkDeferredThumb(job);
      return;
    }
    queuedThumbEls.add(imgEl);
    if (job.isVideo) {
      vidFallbackQ.push(job);
      reportThumbActivity();
      pumpVidFallbackQueue();
    } else {
      imgFallbackQ.push(job);
      reportThumbActivity();
      pumpImgFallbackQueue();
    }
  }

  function cancelPendingThumbs(containerEl) {
    // Drop queued fallback jobs and deferred viewport observations from the outgoing view
    for (const job of imgFallbackQ) {
      if (job && job.imgEl) queuedThumbEls.delete(job.imgEl);
    }
    for (const job of vidFallbackQ) {
      if (job && job.imgEl) queuedThumbEls.delete(job.imgEl);
    }
    imgFallbackQ.length = 0;
    vidFallbackQ.length = 0;
    // Immediately abort any active in-flight fallback Image/video loaders so Chromium's
    // 6-socket media.localhost pool is 100% free for the incoming page (e.g. Browse).
    for (const abortFn of Array.from(activeFallbackAbortFns)) {
      try { abortFn(); } catch (_) {}
    }
    if (thumbVisibilityObserver) {
      try { thumbVisibilityObserver.disconnect(); } catch (_) {}
      thumbVisibilityObserver = null;
    }
    reportThumbActivity();
    // Abort still-loading images inside the outgoing view so media.localhost sockets free up instantly
    if (containerEl) {
      containerEl.querySelectorAll("img").forEach((im) => {
        if (!im.complete) {
          im.src = "";
        }
      });
    }
  }

  function invalidateThumbCache() {
    knownMissingThumbs.clear();
    persistedThumbShas.clear();
    for (const url of memThumbCache.values()) {
      try { URL.revokeObjectURL(url); } catch (_) {}
    }
    memThumbCache.clear();
  }

  function fmtBytes(n) {
    const v = Number(n || 0);
    if (v >= 1024 * 1024) return (v / (1024 * 1024)).toFixed(1) + " MB";
    if (v >= 1024) return Math.round(v / 1024) + " KB";
    return v + " B";
  }

  function fmtDur(sec) {
    if (!sec || !isFinite(sec) || sec <= 0) return "";
    const s = Math.floor(sec);
    return Math.floor(s / 60) + ":" + String(s % 60).padStart(2, "0");
  }

  function fmtPosts(n) {
    if (!n) return "";
    if (n >= 1_000_000) return (n / 1_000_000).toFixed(1) + "M posts";
    if (n >= 1_000) return Math.round(n / 1_000) + "k posts";
    return n + " posts";
  }

  function baseName(p) {
    const s = String(p || "");
    const i = Math.max(s.lastIndexOf("/"), s.lastIndexOf("\\"));
    return i >= 0 ? s.slice(i + 1) : s;
  }

  function fileExtUpper(p) {
    const nm = baseName(p);
    const dot = nm.lastIndexOf(".");
    return dot > 0 ? nm.slice(dot + 1).toUpperCase() : "FILE";
  }

  function friendlySimilarKind(kind) {
    const map = {
      mirror: "Mirrored copy",
      rot: "Rotated copy",
      aspect: "Aspect ratio match",
      near: "Near-duplicate",
      trim: "Trimmed video",
      crop_a_in_b: "Crop match (A in B)",
      crop_b_in_a: "Crop match (B in A)",
      crop_pair: "Crop / visual match",
      phash: "Near-duplicate",
    };
    return map[kind] || String(kind || "Similar");
  }

  const SITE_SHORT_NAMES = {
    safebooru: "Safebooru",
    "safebooru-donmai": "Safebooru (D)",
    danbooru: "Danbooru",
    gelbooru: "Gelbooru",
    e621: "e621",
    e926: "e926",
    derpibooru: "Derpi",
    konachan: "Konachan",
    yandere: "yande.re",
    mangadex: "MangaDex",
    weebcentral: "WeebCentral",
    ehentai: "E-Hentai",
    asmhentai: "ASMHentai",
    w: "/w/",
    wg: "/wg/",
  };

  function friendlySetAsideReason(reason) {
    const map = {
      auto_dupe: "Auto-deduped",
      owner_choice: "Kept other copy",
      exact_dup: "Exact duplicate",
    };
    return map[reason] || String(reason || "Set aside");
  }

  function formatFolderToken(name) {
    return /\s/.test(name) ? ('folder:"' + name.replace(/"/g, "") + '"') : ("folder:" + name);
  }

  function tokenizeClientQuery(query) {
    const out = [];
    let cur = "";
    let inQ = false;
    for (const ch of String(query || "")) {
      if (ch === '"') { inQ = !inQ; cur += ch; }
      else if (/\s/.test(ch) && !inQ) { if (cur) { out.push(cur); cur = ""; } }
      else { cur += ch; }
    }
    if (cur) out.push(cur);
    return out;
  }

  function replaceKeyToken(query, key, newVal) {
    const prefix = key + ":";
    const tokens = tokenizeClientQuery(query);
    const kept = tokens.filter((t) => !t.toLowerCase().startsWith(prefix));
    if (newVal) kept.push(prefix + newVal);
    return kept.join(" ");
  }

  function getKeyToken(query, key) {
    const prefix = key + ":";
    for (const t of tokenizeClientQuery(query)) {
      if (t.toLowerCase().startsWith(prefix)) return t.slice(prefix.length).replace(/^"|"$/g, "").toLowerCase();
    }
    return "";
  }

  function siteShortLabel(siteId, fallbackLetter) {
    return SITE_SHORT_NAMES[siteId] || (siteId && siteId.length <= 4 ? "/" + siteId + "/" : (siteId || fallbackLetter || "?"));
  }

  function displayTag(name) {
    return String(name || "").replace(/_/g, " ");
  }

  function toggleQueryToken(query, tok) {
    const tokens = tokenizeClientQuery(query);
    const low = tok.toLowerCase();
    const exists = tokens.some((t) => t.toLowerCase() === low);
    if (exists) {
      return tokens.filter((t) => t.toLowerCase() !== low).join(" ");
    }
    return [...tokens, tok].join(" ");
  }

  function mountImageViewer(stageEl, imgSrc, initialRot, icons) {
    let rot = ((initialRot || 0) % 360 + 360) % 360;
    let nw = 0;
    let nh = 0;
    let fitScale = 1;
    let scale = 1;
    let panX = 0;
    let panY = 0;
    let boxMode = false;

    const viewer = document.createElement("div");
    viewer.className = "img-viewer";
    const img = document.createElement("img");
    img.className = "stage-img";
    img.src = imgSrc;
    img.alt = "";
    const marquee = document.createElement("div");
    marquee.className = "zoom-marquee";
    marquee.hidden = true;

    const hint = document.createElement("div");
    hint.className = "zoom-hint";
    hint.textContent = "Click or drag box to zoom · Wheel to adjust";

    const hud = document.createElement("div");
    hud.className = "zoom-hud";
    hud.innerHTML =
      '<button type="button" data-z="out" title="Zoom out">−</button>' +
      '<span class="zoom-pct" id="zv-pct">Fit</span>' +
      '<button type="button" data-z="in" title="Zoom in">+</button>' +
      '<button type="button" data-z="fit" title="Fit to view (0)">Fit</button>' +
      '<button type="button" data-z="one" title="100% native pixels">1:1</button>' +
      '<button type="button" data-z="box" title="Drag-box zoom mode (or Shift+drag)">' + ((icons && icons.boxZoom) || "⊞") + '</button>';

    viewer.appendChild(img);
    viewer.appendChild(marquee);
    viewer.appendChild(hint);
    viewer.appendChild(hud);
    stageEl.innerHTML = "";
    stageEl.appendChild(viewer);

    const pctEl = hud.querySelector("#zv-pct");
    const boxBtn = hud.querySelector('[data-z="box"]');

    function effDims() {
      return (rot % 180 === 90) ? { ew: nh, eh: nw } : { ew: nw, eh: nh };
    }
    function viewDims() {
      const r = viewer.getBoundingClientRect();
      return { vw: Math.max(1, r.width), vh: Math.max(1, r.height) };
    }
    function calcFit() {
      if (!nw || !nh) return 1;
      const { vw, vh } = viewDims();
      const { ew, eh } = effDims();
      return Math.min(vw / ew, vh / eh);
    }
    function isAtFit() {
      return Math.abs(scale - fitScale) <= Math.max(0.015, fitScale * 0.02);
    }
    function clampPan() {
      if (!nw || !nh) return;
      const { vw, vh } = viewDims();
      const { ew, eh } = effDims();
      const dispW = ew * scale;
      const dispH = eh * scale;
      const maxX = Math.max(0, (dispW - vw) / 2);
      const maxY = Math.max(0, (dispH - vh) / 2);
      panX = Math.max(-maxX, Math.min(maxX, panX));
      panY = Math.max(-maxY, Math.min(maxY, panY));
    }
    function apply(smooth) {
      clampPan();
      viewer.classList.toggle("smooth-anim", !!smooth);
      img.style.transform =
        "translate(-50%, -50%) translate(" + panX.toFixed(2) + "px, " + panY.toFixed(2) + "px) scale(" + scale.toFixed(5) + ") rotate(" + rot + "deg)";
      const atFit = isAtFit();
      const zoomed = !atFit && scale > fitScale * 1.02;
      viewer.classList.toggle("is-zoomed", zoomed);
      viewer.classList.toggle("is-box-mode", boxMode);
      boxBtn.classList.toggle("active", boxMode);
      const fitBtn = hud.querySelector('button[data-z="fit"]');
      if (fitBtn) fitBtn.classList.toggle("active", atFit);
      pctEl.textContent = Math.max(1, Math.round(scale * 100)) + "%";
      hint.textContent = zoomed
        ? "Drag to pan · Click to reset · Shift+drag box to zoom"
        : "Click or drag box to zoom · Wheel to adjust";
    }
    function resetToFit(smooth) {
      fitScale = calcFit();
      scale = fitScale;
      panX = 0;
      panY = 0;
      apply(smooth);
    }
    function zoomAt(targetScale, sx, sy, smooth) {
      const { vw, vh } = viewDims();
      const maxScale = Math.max(12, fitScale * 12);
      const minScale = Math.min(fitScale, 0.1);
      const clamped = Math.max(minScale, Math.min(maxScale, targetScale));
      if (clamped <= fitScale * 1.01) {
        resetToFit(smooth);
        return;
      }
      const dx = sx - vw / 2;
      const dy = sy - vh / 2;
      const ratio = clamped / scale;
      panX = dx - (dx - panX) * ratio;
      panY = dy - (dy - panY) * ratio;
      scale = clamped;
      apply(smooth);
    }

    img.addEventListener("load", () => {
      nw = img.naturalWidth || 1;
      nh = img.naturalHeight || 1;
      img.style.width = nw + "px";
      img.style.height = nh + "px";
      resetToFit(false);
    });
    if (img.complete && img.naturalWidth) {
      nw = img.naturalWidth;
      nh = img.naturalHeight;
      img.style.width = nw + "px";
      img.style.height = nh + "px";
      requestAnimationFrame(() => resetToFit(false));
    }

    let ro = null;
    if (window.ResizeObserver) {
      ro = new ResizeObserver(() => {
        if (!nw || !nh) return;
        const wasFit = isAtFit();
        fitScale = calcFit();
        if (wasFit) {
          scale = fitScale;
          panX = 0;
          panY = 0;
        }
        apply(false);
      });
      ro.observe(viewer);
    }

    hud.addEventListener("pointerdown", (e) => e.stopPropagation());
    hud.addEventListener("click", (e) => {
      e.stopPropagation();
      const btn = e.target.closest("button[data-z]");
      if (!btn || !nw) return;
      const { vw, vh } = viewDims();
      const act = btn.dataset.z;
      if (act === "fit") resetToFit(true);
      else if (act === "one") {
        scale = 1; panX = 0; panY = 0; apply(true);
      } else if (act === "in") {
        zoomAt(scale * 1.5, vw / 2, vh / 2, true);
      } else if (act === "out") {
        zoomAt(scale / 1.5, vw / 2, vh / 2, true);
      } else if (act === "box") {
        boxMode = !boxMode;
        apply(false);
      }
    });

    viewer.addEventListener("wheel", (e) => {
      if (!nw) return;
      e.preventDefault();
      const r = viewer.getBoundingClientRect();
      const sx = e.clientX - r.left;
      const sy = e.clientY - r.top;
      const factor = e.deltaY < 0 ? 1.2 : (1 / 1.2);
      zoomAt(scale * factor, sx, sy, false);
    }, { passive: false });

    let drag = null;
    viewer.addEventListener("pointerdown", (e) => {
      if (e.button !== 0 || !nw) return;
      if (e.target.closest(".zoom-hud")) return;
      e.preventDefault();
      try { viewer.setPointerCapture(e.pointerId); } catch (_) {}
      const r = viewer.getBoundingClientRect();
      const sx = e.clientX - r.left;
      const sy = e.clientY - r.top;
      const zoomed = !isAtFit() && scale > fitScale * 1.02;
      const mode = (boxMode || e.shiftKey || !zoomed) ? "box" : "pan";
      drag = { id: e.pointerId, mode, x0: sx, y0: sy, x1: sx, y1: sy, startPanX: panX, startPanY: panY, moved: false };
      if (mode === "pan") viewer.classList.add("is-panning");
    });

    viewer.addEventListener("pointermove", (e) => {
      if (!drag || e.pointerId !== drag.id) return;
      const r = viewer.getBoundingClientRect();
      const sx = Math.max(0, Math.min(r.width, e.clientX - r.left));
      const sy = Math.max(0, Math.min(r.height, e.clientY - r.top));
      const dx = sx - drag.x0;
      const dy = sy - drag.y0;
      if (!drag.moved && Math.hypot(dx, dy) > 5) drag.moved = true;
      drag.x1 = sx;
      drag.y1 = sy;
      if (!drag.moved) return;

      if (drag.mode === "pan") {
        panX = drag.startPanX + dx;
        panY = drag.startPanY + dy;
        apply(false);
      } else {
        viewer.classList.add("is-selecting");
        const left = Math.min(drag.x0, sx);
        const top = Math.min(drag.y0, sy);
        const bw = Math.abs(sx - drag.x0);
        const bh = Math.abs(sy - drag.y0);
        marquee.hidden = false;
        marquee.style.left = left + "px";
        marquee.style.top = top + "px";
        marquee.style.width = bw + "px";
        marquee.style.height = bh + "px";
      }
    });

    function finishDrag(e) {
      if (!drag || e.pointerId !== drag.id) return;
      const d = drag;
      drag = null;
      try { viewer.releasePointerCapture(e.pointerId); } catch (_) {}
      viewer.classList.remove("is-panning", "is-selecting");
      marquee.hidden = true;

      if (!d.moved) {
        // Click-to-zoom toggle centered on clicked pixel
        if (isAtFit() || scale <= fitScale * 1.02) {
          const target = Math.max(fitScale * 2.2, 1.0);
          zoomAt(target, d.x0, d.y0, true);
        } else {
          resetToFit(true);
        }
        return;
      }

      if (d.mode === "box") {
        const bw = Math.abs(d.x1 - d.x0);
        const bh = Math.abs(d.y1 - d.y0);
        if (bw >= 12 && bh >= 12) {
          const { vw, vh } = viewDims();
          const bcx = (d.x0 + d.x1) / 2;
          const bcy = (d.y0 + d.y1) / 2;
          const maxScale = Math.max(12, fitScale * 12);
          const factor = Math.min(vw / bw, vh / bh);
          const newScale = Math.min(maxScale, scale * factor);
          const actualFactor = newScale / scale;
          panX = (panX - (bcx - vw / 2)) * actualFactor;
          panY = (panY - (bcy - vh / 2)) * actualFactor;
          scale = newScale;
          boxMode = false;
          apply(true);
        }
      }
    }
    viewer.addEventListener("pointerup", finishDrag);
    viewer.addEventListener("pointercancel", finishDrag);

    return {
      setRotation(newRot) {
        rot = ((newRot || 0) % 360 + 360) % 360;
        resetToFit(true);
      },
      resetToFit: () => resetToFit(true),
      destroy() { if (ro) ro.disconnect(); },
    };
  }

  function applyTileAspect(tile, w, h, imgEl) {
    const setRatio = (rw, rh) => {
      const ar = (rw > 0 && rh > 0) ? Math.max(0.45, Math.min(2.8, rw / rh)) : 1.0;
      tile.style.setProperty("--ar", ar.toFixed(4));
      tile.style.setProperty("--ar-grow", String(Math.round(ar * 100)));
    };
    setRatio(w || 0, h || 0);
    if (imgEl && !(w > 0 && h > 0)) {
      imgEl.addEventListener("load", () => {
        if (imgEl.naturalWidth && imgEl.naturalHeight) {
          setRatio(imgEl.naturalWidth, imgEl.naturalHeight);
        }
      });
    }
  }

  function gridLayoutClass(layout) {
    if (layout === "packed") return " layout-packed";
    if (layout === "orig") return " aspect-orig";
    return "";
  }

  function attachTileVideoProgress(tile, vid) {
    const bar = document.createElement("div");
    bar.className = "tile-anim-prog";
    const fill = document.createElement("div");
    fill.className = "tile-anim-prog-fill";
    bar.appendChild(fill);
    tile.appendChild(bar);

    let rafId = 0;
    let alive = true;
    const sync = () => {
      if (!alive) return;
      const dur = vid.duration;
      if (Number.isFinite(dur) && dur > 0) {
        const cur = Math.max(0, Math.min(dur, vid.currentTime || 0));
        fill.style.width = ((cur / dur) * 100).toFixed(2) + "%";
        if (!bar.classList.contains("ready")) bar.classList.add("ready");
      }
      if (!vid.paused && !vid.ended) {
        rafId = requestAnimationFrame(sync);
      } else {
        rafId = 0;
      }
    };
    const kick = () => {
      if (!alive) return;
      if (!rafId) rafId = requestAnimationFrame(sync);
    };
    vid.addEventListener("loadedmetadata", sync);
    vid.addEventListener("loadeddata", kick);
    vid.addEventListener("playing", kick);
    vid.addEventListener("timeupdate", sync);

    return () => {
      alive = false;
      if (rafId) cancelAnimationFrame(rafId);
      rafId = 0;
      bar.remove();
    };
  }

  function confirmDeleteItem(ctx, it, opts) {
    const options = opts || {};
    const name = baseName(it.path || "this item");
    const dims = (it.width && it.height) ? (it.width + "×" + it.height) : "";
    const metaBits = [dims, it.size ? fmtBytes(it.size) : "", it.duration ? fmtDur(it.duration) : ""].filter(Boolean).join(" · ");
    ctx.showModal(
      "Remove from Vault?",
      '<div class="col" style="gap:8px;font-size:13px">' +
        '<div>Permanently remove <strong>' + esc(name) + '</strong> from this vault?</div>' +
        (metaBits ? '<div class="muted" style="font-size:12px">' + esc(metaBits) + '</div>' : '') +
        '<div class="muted" style="font-size:12px">This deletes the file, its tags, and bookmarks from the vault and cannot be undone.</div>' +
      '</div>',
      '<button type="button" class="modal-x">Cancel</button><button type="button" id="m-del-confirm" class="danger">Remove Permanently</button>',
      (box) => {
        const btn = box.querySelector("#m-del-confirm");
        btn.addEventListener("click", async () => {
          btn.disabled = true;
          btn.textContent = "Removing…";
          try {
            if (options.beforeDelete) options.beforeDelete();
            await ctx.invoke("delete_item", { itemId: it.id });
            ctx.state.browseCache = {};
            if (ctx.removeFromTray) ctx.removeFromTray(it.id, true);
            if (Array.isArray(ctx.state.lastSessionTrayIds)) {
              ctx.state.lastSessionTrayIds = ctx.state.lastSessionTrayIds.filter((id) => id !== it.id);
            }
            ctx.closeModal();
            ctx.toast("Removed " + name + " from vault");
            ctx.refreshBadges();
            if (options.onDeleted) options.onDeleted();
          } catch (err) {
            ctx.toast(String(err));
            btn.disabled = false;
            btn.textContent = "Remove Permanently";
          }
        });
      }
    );
  }

  let activeCtxMenuClose = null;

  function closeContextMenu() {
    if (activeCtxMenuClose) {
      const fn = activeCtxMenuClose;
      activeCtxMenuClose = null;
      fn();
    }
  }

  function showContextMenu(x, y, items) {
    closeContextMenu();
    const menu = document.createElement("div");
    menu.id = "lb-ctx-menu";
    menu.className = "lb-ctx-menu";
    menu.setAttribute("role", "menu");

    for (const entry of items) {
      if (entry.sep) {
        const hr = document.createElement("div");
        hr.className = "lb-ctx-sep";
        menu.appendChild(hr);
        continue;
      }
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "lb-ctx-item" + (entry.danger ? " is-danger" : "");
      btn.setAttribute("role", "menuitem");
      btn.innerHTML =
        '<span class="lb-ctx-ic">' + (entry.icon || "") + '</span>' +
        '<span class="lb-ctx-lbl">' + esc(entry.label) + '</span>';
      btn.addEventListener("click", (ev) => {
        ev.stopPropagation();
        closeContextMenu();
        if (entry.onClick) entry.onClick();
      });
      menu.appendChild(btn);
    }

    document.body.appendChild(menu);
    const rect = menu.getBoundingClientRect();
    const pad = 8;
    const left = Math.max(pad, Math.min(x, window.innerWidth - rect.width - pad));
    const top = Math.max(pad, Math.min(y, window.innerHeight - rect.height - pad));
    menu.style.left = left + "px";
    menu.style.top = top + "px";

    const onDown = (ev) => { if (!menu.contains(ev.target)) closeContextMenu(); };
    const onKey = (ev) => { if (ev.key === "Escape") closeContextMenu(); };
    const onDismiss = () => closeContextMenu();

    let attached = false;
    const attachTimer = setTimeout(() => {
      attached = true;
      document.addEventListener("mousedown", onDown, true);
      document.addEventListener("contextmenu", onDown, true);
      document.addEventListener("keydown", onKey, true);
      window.addEventListener("scroll", onDismiss, true);
      window.addEventListener("blur", onDismiss);
      window.addEventListener("resize", onDismiss);
    }, 0);

    activeCtxMenuClose = () => {
      clearTimeout(attachTimer);
      if (attached) {
        document.removeEventListener("mousedown", onDown, true);
        document.removeEventListener("contextmenu", onDown, true);
        document.removeEventListener("keydown", onKey, true);
        window.removeEventListener("scroll", onDismiss, true);
        window.removeEventListener("blur", onDismiss);
        window.removeEventListener("resize", onDismiss);
      }
      menu.remove();
    };
  }

  window.LBShowContextMenu = showContextMenu;

  function showItemFoldersModal(ctx, it, onFavChange) {
    Promise.all([
      ctx.invoke("list_folders"),
      ctx.invoke("get_item_detail", { itemId: it.id }),
    ]).then(([folders, detail]) => {
      const curSet = new Set(detail.folders || []);
      ctx.showModal(
        "Folders · " + baseName(it.path),
        '<div id="m-it-fl-list" class="col" style="gap:6px;max-height:52vh;overflow-y:auto"></div>',
        '<button type="button" class="primary modal-x">Done</button>',
        (box) => {
          const list = box.querySelector("#m-it-fl-list");
          if (!folders.length) {
            list.innerHTML = '<div class="muted" style="font-size:12.5px">No folders yet.</div>';
            return;
          }
          for (const fl of folders) {
            const lbl = document.createElement("label");
            lbl.className = "row";
            lbl.style.cursor = "pointer";
            lbl.innerHTML = '<input type="checkbox" ' + (curSet.has(fl.id) ? "checked" : "") + '/> <span>' + esc(fl.name) + '</span>';
            lbl.querySelector("input").addEventListener("change", async (e) => {
              await ctx.invoke("set_item_folder", { folderId: fl.id, itemId: it.id, present: e.target.checked });
              if (fl.name && fl.name.toLowerCase() === "favourites") {
                it.is_fav = e.target.checked;
                if (onFavChange) onFavChange(it.is_fav);
              }
            });
            list.appendChild(lbl);
          }
        }
      );
    }).catch((err) => ctx.toast(String(err)));
  }

  function createTileEl(ctx, it, opts) {
    const options = opts || {};
    const inTrayView = !!options.inTrayView;
    const tile = document.createElement("div");
    const isBundle = it.kind === "bundle";
    const isManga = it.kind === "manga";
    const isVideo = it.kind === "video";
    const isAnim = !isBundle && !isManga && (isVideo || /\.(gif|webp|webm|mp4|mkv)$/i.test(it.path));
    const isMangaPage = !isManga && it.series_id != null;
    const rLow = String(it.rating || "").toLowerCase();
    const isNsfw = rLow === "questionable" || rLow === "explicit" || rLow === "q" || rLow === "e";
    const isSens = rLow === "sensitive" || rLow === "s";
    const isUntagged = it.is_tagged === false && !isNsfw && !isSens;
    tile.dataset.itemId = String(it.id);
    tile.className = "tile" + (isAnim ? " is-animated" : "") + (isBundle ? " is-bundle" : "") + (isManga ? " is-manga" : "") + (isMangaPage ? " is-manga-page" : "") + (isNsfw ? " is-nsfw" : "") + (isSens ? " is-sensitive" : "") + (isUntagged ? " is-untagged" : "") + (!inTrayView && ctx.inTray && ctx.inTray(it.id) ? " in-tray" : "");
    if (isBundle) tile.title = baseName(it.path);
    else if (isManga) tile.title = (it.series_title || baseName(it.path)) + (it.page_count ? (" (" + it.page_count + "p)") : "");
    else if (isMangaPage && it.series_title) tile.title = it.series_title;
    const bust = ctx.state.coverBust && ctx.state.coverBust[it.id];
    const thumbSha = (isManga && it.cover_sha256) ? it.cover_sha256 : it.sha256;
    const thumbUrl = mediaUrl("thumb", thumbSha + ".jpg") + (bust ? ("?v=" + bust) : "");
    const fallbackUrl = isBundle ? "" : (isManga ? (it.cover_path ? mediaUrl("file", it.cover_path) : "") : mediaUrl("file", it.path));
    const cachedMem = (!bust && thumbSha) ? getMemThumb(thumbSha) : null;
    const skipThumbProbe = !bust && !cachedMem && !!fallbackUrl && knownMissingThumbs.has(thumbSha);
    const initialSrc = cachedMem ? cachedMem : (skipThumbProbe ? "" : thumbUrl);
    const dur = isVideo ? fmtDur(it.duration) : "";
    const ic = ctx.icons || {};
    // Minimal border-first overlays: blue border = animated/video, purple = manga, teal = game/bundle.
    // Never stamp redundant "VIDEO" text or permanent title banners over artwork.
    let badgeHtml = "";
    if (isBundle) {
      badgeHtml = '<div class="tile-hover-title">' + esc(baseName(it.path)) + '</div>';
    } else if (isManga) {
      badgeHtml =
        (it.page_count ? '<span class="tile-micro-tag">' + it.page_count + 'p</span>' : '') +
        '<div class="tile-hover-title">' + esc(it.series_title || baseName(it.path)) + '</div>';
    } else if (isVideo && dur) {
      badgeHtml = '<span class="tile-micro-tag">' + dur + '</span>';
    }
    tile.innerHTML =
      '<img loading="' + (IS_STANDBY ? 'eager' : 'lazy') + '" decoding="async" ' + (initialSrc ? ('src="' + initialSrc + '" ') : '') + 'alt="" />' +
      '<button class="heart-btn ' + (it.is_fav ? "fav" : "") + '" title="Toggle Favourites (F)">' + (it.is_fav ? (ic.heartFill || "♥") : (ic.heart || "♡")) + '</button>' +
      badgeHtml;
    const tileImg = tile.querySelector("img");
    if (tileImg && fallbackUrl) {
      if (skipThumbProbe) {
        queueMicrotask(() => enqueueFallbackThumb(thumbSha, fallbackUrl, isVideo, tileImg));
      } else if (!cachedMem) {
        tileImg.addEventListener("error", () => {
          if (tileImg.dataset.fbUsed || !tileImg.isConnected) return;
          tileImg.dataset.fbUsed = "1";
          if (thumbSha) knownMissingThumbs.add(thumbSha);
          tileImg.removeAttribute("src");
          enqueueFallbackThumb(thumbSha, fallbackUrl, isVideo, tileImg);
        });
      }
    }
    applyTileAspect(tile, it.width, it.height, tileImg);

    if (isAnim) {
      let hoverEl = null;
      let cleanProg = null;
      const clearHover = () => {
        if (cleanProg) { cleanProg(); cleanProg = null; }
        if (hoverEl) {
          if (hoverEl.tagName === "VIDEO") {
            hoverEl.pause();
            hoverEl.removeAttribute("src");
            hoverEl.load();
          } else {
            hoverEl.removeAttribute("src");
          }
          hoverEl.remove();
          hoverEl = null;
        }
      };
      const extLow = (String(it.path || "").match(/\.([a-z0-9]+)$/i) || ["", ""])[1].toLowerCase();
      const isNativeVideo = isVideo && (extLow === "webm" || extLow === "mp4" || extLow === "m4v");
      tile.addEventListener("mouseenter", () => {
        if (hoverEl) return;
        if (!isVideo && fallbackUrl) {
          // Animated image (GIF/WebP/AVIF): render directly without needing ffmpeg transcoding
          hoverEl = document.createElement("img");
          hoverEl.className = "tile-hover-vid";
          hoverEl.decoding = "async";
          hoverEl.alt = "";
          const revealImg = () => { if (hoverEl) hoverEl.classList.add("ready"); };
          hoverEl.addEventListener("load", revealImg, { once: true });
          hoverEl.onerror = clearHover;
          hoverEl.src = fallbackUrl;
          tile.appendChild(hoverEl);
          return;
        }
        hoverEl = document.createElement("video");
        hoverEl.className = "tile-hover-vid";
        hoverEl.muted = true;
        hoverEl.loop = true;
        hoverEl.autoplay = true;
        hoverEl.playsInline = true;
        const reveal = () => { if (hoverEl) hoverEl.classList.add("ready"); };
        hoverEl.addEventListener("loadeddata", reveal, { once: true });
        hoverEl.addEventListener("playing", reveal, { once: true });
        if (isNativeVideo && fallbackUrl) {
          hoverEl.src = fallbackUrl;
          hoverEl.onerror = clearHover;
        } else {
          // Non-native video container (mkv/avi/etc.): try generated mp4/webm preview, then raw fallback
          let stage = 0;
          hoverEl.src = mediaUrl("preview", it.sha256 + ".mp4");
          hoverEl.onerror = () => {
            if (!hoverEl) return;
            stage++;
            if (stage === 1) {
              hoverEl.src = mediaUrl("preview", it.sha256 + ".webm");
            } else if (stage === 2 && fallbackUrl) {
              hoverEl.src = fallbackUrl;
            } else {
              clearHover();
            }
          };
        }
        tile.appendChild(hoverEl);
        cleanProg = attachTileVideoProgress(tile, hoverEl);
      });
      tile.addEventListener("mouseleave", clearHover);
    } else if (isManga || isBundle) {
      // Hover-animated slideshow for Manga / Image Collections & Complex Bundles (from screenshot library)
      let delayTimer = null;
      let cycleTimer = null;
      let hoverImg = null;
      let progWrap = null;
      let progFill = null;
      let hovered = false;
      const clearSlide = () => {
        hovered = false;
        if (delayTimer) { clearTimeout(delayTimer); delayTimer = null; }
        if (cycleTimer) { clearInterval(cycleTimer); cycleTimer = null; }
        if (hoverImg) {
          hoverImg.removeAttribute("src");
          hoverImg.remove();
          hoverImg = null;
        }
        if (progWrap) { progWrap.remove(); progWrap = null; progFill = null; }
      };
      tile.addEventListener("mouseenter", () => {
        if (hovered) return;
        hovered = true;
        delayTimer = setTimeout(async () => {
          if (!hovered || !tile.isConnected) return;
          let frames = hoverFramesCache.get(it.id);
          if (!frames) {
            try {
              frames = await ctx.invoke("get_item_hover_frames", { itemId: it.id });
              if (Array.isArray(frames)) hoverFramesCache.set(it.id, frames);
              else frames = [];
            } catch (_) {
              frames = [];
            }
          }
          if (!hovered || !tile.isConnected || !frames || frames.length < 2) return;

          hoverImg = document.createElement("img");
          hoverImg.className = "tile-hover-vid";
          hoverImg.decoding = "async";
          hoverImg.alt = "";
          tile.appendChild(hoverImg);

          progWrap = document.createElement("div");
          progWrap.className = "tile-anim-prog ready";
          progFill = document.createElement("div");
          progFill.className = "tile-anim-prog-fill";
          progWrap.appendChild(progFill);
          tile.appendChild(progWrap);

          let idx = 1 % frames.length;
          const showIdx = (k) => {
            if (!hoverImg || !hovered) return;
            const fr = frames[k];
            const primary = fr.thumb || fr.file;
            const fallback = fr.file;
            hoverImg.onerror = () => {
              if (hoverImg && primary !== fallback && hoverImg.dataset.fb !== "1") {
                hoverImg.dataset.fb = "1";
                hoverImg.src = fallback;
              }
            };
            hoverImg.onload = () => {
              if (hoverImg && hovered) hoverImg.classList.add("ready");
            };
            hoverImg.dataset.fb = "";
            hoverImg.src = primary;
            if (progFill) {
              const pct = ((k + 1) / frames.length) * 100;
              progFill.style.width = pct.toFixed(1) + "%";
            }
          };
          showIdx(idx);
          cycleTimer = setInterval(() => {
            if (!hovered || !tile.isConnected) {
              clearSlide();
              return;
            }
            idx = (idx + 1) % frames.length;
            showIdx(idx);
          }, 760);
        }, 220);
      });
      tile.addEventListener("mouseleave", clearSlide);
    }

    const heartBtn = tile.querySelector(".heart-btn");
    async function toggleTileFav() {
      const fav = await ctx.invoke("toggle_favourite", { itemId: it.id });
      it.is_fav = !!fav;
      heartBtn.classList.toggle("fav", !!fav);
      heartBtn.innerHTML = fav ? (ic.heartFill || "♥") : (ic.heart || "♡");
    }
    heartBtn.addEventListener("click", async (ev) => {
      ev.stopPropagation();
      await toggleTileFav();
    });
    // Suppress Windows middle-click autoscroll icon on thumbnails
    tile.addEventListener("mousedown", (ev) => {
      if (ev.button === 1) ev.preventDefault();
    });
    // Middle-click (wheel click): add to Tray outside Tray view; remove from Tray inside Tray view
    tile.addEventListener("auxclick", (ev) => {
      if (ev.button !== 1) return;
      ev.preventDefault();
      ev.stopPropagation();
      if (inTrayView) {
        if (ctx.removeFromTray) ctx.removeFromTray(it.id);
        tile.remove();
        if (Array.isArray(ctx.state.lastResults)) {
          ctx.state.lastResults = ctx.state.lastResults.filter((id) => id !== it.id);
        }
        if (options.onTrayRemoved) options.onTrayRemoved(it.id);
      } else {
        if (ctx.addToTray) ctx.addToTray(it.id);
      }
    });
    tile.addEventListener("contextmenu", (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      const alreadyInTray = !!(ctx.inTray && ctx.inTray(it.id));
      showContextMenu(ev.clientX, ev.clientY, [
        {
          label: isManga ? "Open in Manga Reader" : "Open",
          icon: isManga ? (ic.book || "📖") : (ic.arrowRight || "→"),
          onClick: () => {
            ctx.state.itemOrigin = inTrayView ? "tray" : "library";
            ctx.state.itemId = it.id;
            ctx.render("item");
          },
        },
        ...(it.series_id != null ? [{
          label: "Open Series in Manga Reader",
          icon: ic.book || "📖",
          onClick: () => {
            ctx.state.itemOrigin = inTrayView ? "tray" : "library";
            ctx.state.mangaJumpPageId = it.id;
            ctx.state.itemId = it.series_id;
            ctx.render("item");
          },
        }] : []),
        {
          label: alreadyInTray ? "Remove from Tray" : "Add to Tray",
          icon: ic.tray || "📥",
          onClick: () => {
            if (alreadyInTray) {
              if (ctx.removeFromTray) ctx.removeFromTray(it.id);
              if (inTrayView) {
                tile.remove();
                if (Array.isArray(ctx.state.lastResults)) {
                  ctx.state.lastResults = ctx.state.lastResults.filter((id) => id !== it.id);
                }
                if (options.onTrayRemoved) options.onTrayRemoved(it.id);
              }
            } else {
              if (ctx.addToTray) ctx.addToTray(it.id);
            }
          },
        },
        {
          label: it.is_fav ? "Remove from Favourites" : "Add to Favourites",
          icon: it.is_fav ? (ic.heartFill || "♥") : (ic.heart || "♡"),
          onClick: () => toggleTileFav(),
        },
        {
          label: "Like",
          icon: ic.thumbUp || "▲",
          onClick: async () => {
            const viewId = "tile_" + it.id + "_" + Date.now() + "_" + Math.random().toString(36).slice(2, 8);
            const likes = await ctx.invoke("record_vote", { itemId: it.id, viewId, value: 1, query: ctx.state.query || "" });
            it.likes = likes;
            ctx.toast("Liked (" + likes + ")");
          },
        },
        {
          label: "Folders…",
          icon: ic.folder || "📁",
          onClick: () => showItemFoldersModal(ctx, it, (fav) => {
            heartBtn.classList.toggle("fav", !!fav);
            heartBtn.innerHTML = fav ? (ic.heartFill || "♥") : (ic.heart || "♡");
          }),
        },
        { sep: true },
        {
          label: "File Details",
          icon: ic.info || "i",
          onClick: () => {
            ctx.showModal(
              "File Details",
              '<div class="col" style="gap:6px;font-size:13px">' +
                '<div><span class="muted">Path:</span> <code>' + esc(it.path) + '</code></div>' +
                '<div><span class="muted">Type:</span> ' + esc(it.kind) + ' · <span class="muted">Style:</span> ' + esc(it.media) + ' · <span class="muted">Rating:</span> ' + esc(it.rating) + '</div>' +
                '<div><span class="muted">Dimensions:</span> ' + it.width + ' × ' + it.height + (it.duration ? (' · ' + fmtDur(it.duration)) : '') + '</div>' +
                '<div><span class="muted">File size:</span> ' + fmtBytes(it.size) + '</div>' +
                '<div><span class="muted">SHA-256:</span> <code style="word-break:break-all">' + esc(it.sha256) + '</code></div>' +
              '</div>',
              '<button type="button" class="primary modal-x">Close</button>'
            );
          },
        },
        { sep: true },
        {
          label: "Remove from Vault",
          icon: ic.trash || "🗑",
          danger: true,
          onClick: () => {
            confirmDeleteItem(ctx, it, {
              beforeDelete: () => {
                tile.querySelectorAll("video").forEach((v) => {
                  v.pause();
                  v.removeAttribute("src");
                  v.load();
                  v.remove();
                });
              },
              onDeleted: () => {
                tile.remove();
                if (Array.isArray(ctx.state.lastResults)) {
                  ctx.state.lastResults = ctx.state.lastResults.filter((id) => id !== it.id);
                }
                const cntEl = document.getElementById("lib-total-cnt");
                if (cntEl) {
                  const cur = parseInt(cntEl.textContent || "0", 10);
                  if (cur > 0) cntEl.textContent = String(cur - 1);
                }
                if (options.onDeleted) options.onDeleted(it.id);
              },
            });
          },
        },
      ]);
    });
    tile.addEventListener("click", () => {
      ctx.state.itemOrigin = inTrayView ? "tray" : "library";
      ctx.state.clickedAnchorItemId = it.id;
      ctx.state.itemId = it.id;
      ctx.render("item");
    });
    return tile;
  }

  window.LBPages = {
    async renderTray(ctx) {
      const root = ctx.pageRoot;
      const prefs = ctx.prefs;
      const ic = ctx.icons || {};
      const trayIds = ctx.state.trayIds || [];
      const lastIds = ctx.state.lastSessionTrayIds || [];
      const gridLayout = prefs.gridLayout || (prefs.aspectOrig ? "orig" : "square");

      let items = [];
      if (trayIds.length) {
        try {
          items = await ctx.invoke("get_items_summary", { itemIds: trayIds });
          // Prune any stale/deleted IDs silently
          const validIds = items.map((it) => it.id);
          if (validIds.length !== trayIds.length) {
            ctx.state.trayIds = validIds;
            ctx.syncTrayBadge();
          }
        } catch (_) {
          items = [];
        }
      }
      if (ctx.isRenderStale && ctx.isRenderStale()) return;
      ctx.state.lastResults = items.map((it) => it.id);

      const renderEmptyHtml = () =>
        '<div class="empty-state">' +
          '<strong>Your Session Tray is empty</strong>' +
          '<p style="margin:6px 0 12px">Middle-click (wheel-click) any thumbnail in Library or any opened image/video to set it aside here for this session.</p>' +
          (lastIds.length
            ? '<button type="button" id="tr-load-last-empty" class="primary">' + (ic.tray || "") + ' Open Last Session\u2019s List (' + lastIds.length + ')</button>'
            : '') +
        '</div>';

      root.innerHTML =
        '<div class="card page-header">' +
          '<div class="row-between">' +
            '<div>' +
              '<div class="row" style="gap:8px"><h2>Session Tray</h2><span id="tr-cnt-badge" class="badge muted-badge">' + items.length + (items.length === 1 ? ' item' : ' items') + '</span></div>' +
              '<div class="muted" style="font-size:12px;margin-top:2px">Middle-click thumbnails or opened items to add · Middle-click below to remove · Clears when vault closes.</div>' +
            '</div>' +
            '<div class="row">' +
              '<select id="tr-size" title="Thumbnail size">' +
                '<option value="S">Small</option><option value="M">Medium</option><option value="L">Large</option><option value="XL">XL</option>' +
              '</select>' +
              '<div class="seg-tabs" id="tr-layout-seg" title="Grid packing style">' +
                '<button type="button" class="seg-tab ' + (gridLayout === "square" ? "active" : "") + '" data-gl="square">Square</button>' +
                '<button type="button" class="seg-tab ' + (gridLayout === "packed" ? "active" : "") + '" data-gl="packed">Packed</button>' +
                '<button type="button" class="seg-tab ' + (gridLayout === "orig" ? "active" : "") + '" data-gl="orig">Original</button>' +
              '</div>' +
              (lastIds.length ? '<button type="button" id="tr-load-last">' + (ic.tray || "") + ' Last Session (' + lastIds.length + ')</button>' : '') +
              (items.filter((x) => x.kind === "image").length >= 2 ? '<button type="button" id="tr-make-manga" title="Group the images in your Tray into an ordered Manga Series">' + (ic.book || "📖") + ' Group as Manga…</button>' : '') +
              '<button type="button" id="tr-clear" class="danger" ' + (items.length ? '' : 'disabled') + '>Clear</button>' +
            '</div>' +
          '</div>' +
        '</div>' +
        '<div id="tr-body">' +
          (items.length
            ? '<div id="tr-grid" class="grid size-' + esc(prefs.size || "M") + gridLayoutClass(gridLayout) + '"></div>'
            : renderEmptyHtml()) +
        '</div>';

      const sizeSel = root.querySelector("#tr-size");
      sizeSel.value = prefs.size || "M";
      sizeSel.addEventListener("change", async () => {
        await ctx.savePrefsPatch({ size: sizeSel.value });
        const g = root.querySelector("#tr-grid");
        if (g) {
          g.className = "grid size-" + sizeSel.value + gridLayoutClass(ctx.prefs.grid_layout || "square");
        }
      });

      root.querySelectorAll("#tr-layout-seg .seg-tab").forEach((b) => {
        b.addEventListener("click", async () => {
          const gl = b.dataset.gl;
          await ctx.savePrefsPatch({ grid_layout: gl, aspectOrig: gl === "orig" });
          root.querySelectorAll("#tr-layout-seg .seg-tab").forEach((x) => x.classList.toggle("active", x === b));
          const g = root.querySelector("#tr-grid");
          if (g) g.className = "grid size-" + (ctx.prefs.size || "M") + gridLayoutClass(gl);
        });
      });

      const loadLastBtn = root.querySelector("#tr-load-last");
      if (loadLastBtn) loadLastBtn.addEventListener("click", () => ctx.loadLastSessionTray());
      const loadLastEmpty = root.querySelector("#tr-load-last-empty");
      if (loadLastEmpty) loadLastEmpty.addEventListener("click", () => ctx.loadLastSessionTray());
      const clearBtn = root.querySelector("#tr-clear");
      if (clearBtn) clearBtn.addEventListener("click", () => ctx.clearTray());
      const makeMangaBtn = root.querySelector("#tr-make-manga");
      if (makeMangaBtn) {
        makeMangaBtn.addEventListener("click", () => {
          const activeSet = new Set(ctx.state.trayIds || []);
          const imgItems = items.filter((x) => x.kind === "image" && activeSet.has(x.id));
          if (imgItems.length < 2) {
            ctx.toast("Add at least 2 images to your Tray to group as a Manga series.");
            return;
          }
          ctx.showModal(
            "Group as Manga Series",
            '<form id="tr-mg-form" class="col" style="gap:10px">' +
              '<div class="muted" style="font-size:12.5px">Creates an ordered manga series from <strong>' + imgItems.length + '</strong> image' + (imgItems.length === 1 ? '' : 's') + ' in your Tray. Tags from all pages will automatically merge onto the series.</div>' +
              '<label class="col" style="gap:4px"><span class="muted" style="font-size:12px">Series Title</span><input id="tr-mg-title" type="text" placeholder="e.g. Chapter 1" required /></label>' +
              '<label class="col" style="gap:4px"><span class="muted" style="font-size:12px">Reading Direction</span><select id="tr-mg-dir"><option value="rtl">Right-to-Left (Japanese Manga)</option><option value="ltr">Left-to-Right (Comic / Western)</option></select></label>' +
            '</form>',
            '<button type="button" class="modal-x">Cancel</button><button type="button" id="tr-mg-ok" class="primary">Create Series</button>',
            (box) => {
              const titleIn = box.querySelector("#tr-mg-title");
              const dirSel = box.querySelector("#tr-mg-dir");
              setTimeout(() => titleIn.focus(), 30);
              const create = async () => {
                const title = titleIn.value.trim();
                if (!title) { titleIn.focus(); return; }
                try {
                  const sid = await ctx.invoke("create_manga_from_items", {
                    title,
                    itemIds: imgItems.map((x) => x.id),
                    readDir: dirSel.value,
                  });
                  ctx.closeModal();
                  ctx.toast("Created manga series '" + title + "'");
                  ctx.state.itemOrigin = "library";
                  ctx.state.itemId = sid;
                  ctx.render("item");
                } catch (err) {
                  ctx.toast(String(err));
                }
              };
              box.querySelector("#tr-mg-form").addEventListener("submit", (e) => { e.preventDefault(); create(); });
              box.querySelector("#tr-mg-ok").addEventListener("click", create);
            }
          );
        });
      }

      const grid = root.querySelector("#tr-grid");
      const updateTrayHeader = () => {
        const n = ctx.state.trayIds.length;
        const badge = root.querySelector("#tr-cnt-badge");
        if (badge) badge.textContent = n + (n === 1 ? " item" : " items");
        if (clearBtn) clearBtn.disabled = n === 0;
        if (makeMangaBtn) {
          const activeSet = new Set(ctx.state.trayIds || []);
          const imgCnt = items.filter((x) => x.kind === "image" && activeSet.has(x.id)).length;
          makeMangaBtn.hidden = imgCnt < 2;
        }
        if (n === 0) {
          const body = root.querySelector("#tr-body");
          if (body) {
            body.innerHTML = renderEmptyHtml();
            const le = body.querySelector("#tr-load-last-empty");
            if (le) le.addEventListener("click", () => ctx.loadLastSessionTray());
          }
        }
      };

      if (grid && items.length) {
        const frag = document.createDocumentFragment();
        for (const it of items) {
          frag.appendChild(createTileEl(ctx, it, {
            inTrayView: true,
            onTrayRemoved: updateTrayHeader,
            onDeleted: updateTrayHeader,
          }));
        }
        grid.appendChild(frag);
      }
    },

    async renderLibrary(ctx) {
      const root = ctx.pageRoot;
      const q = ctx.state.query || "";
      let page = ctx.state.page || 0;
      const prefs = ctx.prefs;
      const isScrollMode = prefs.results === "scroll";
      const BASE_PAGE_SIZE = 60;
      let restorePages = (isScrollMode && page === 0)
        ? Math.max(1, Math.min(33, Number(ctx.state.libLoadedPages || 1)))
        : 1;

      // Item-anchored scroll compensation: if new files were imported at the top while away,
      // look up the anchor item's current rank so we land on its exact page / loaded slice!
      const anchorId = ctx.restoreAnchor && ctx.restoreAnchor.itemId != null ? Number(ctx.restoreAnchor.itemId) : null;
      if (anchorId && Number.isFinite(anchorId)) {
        try {
          const rank = await ctx.invoke("find_item_rank", { query: q, itemId: anchorId });
          if (ctx.isRenderStale && ctx.isRenderStale()) return;
          if (typeof rank === "number" && rank >= 0) {
            const targetPage = Math.floor(rank / BASE_PAGE_SIZE);
            if (isScrollMode && page === 0) {
              restorePages = Math.max(restorePages, Math.min(33, targetPage + 2));
            } else {
              page = targetPage;
              ctx.state.page = targetPage;
            }
          }
        } catch (_) {}
      }

      const fetchSize = BASE_PAGE_SIZE * restorePages;

      let res;
      let queryErr = "";
      try {
        res = await ctx.invoke("search_items", { query: q, page, pageSize: fetchSize });
      } catch (err) {
        queryErr = String(err);
        res = { items: [], total: 0, page: 0, page_size: BASE_PAGE_SIZE, tags: [] };
      }
      if (ctx.isRenderStale && ctx.isRenderStale()) return;
      ctx.state.lastResults = res.items.map((it) => it.id);
      if (!q && ctx.session && res.total !== ctx.session.file_count && ctx.refreshBadges) {
        ctx.refreshBadges();
      }

      const ic = ctx.icons || {};
      const tagsHidden = prefs.tags === "hidden";
      const tagsClass = tagsHidden ? "hidden" : "";
      const layoutClass = prefs.tags === "right" ? "lib-layout tags-right" : "lib-layout";
      const totalPages = Math.max(1, Math.ceil(res.total / BASE_PAGE_SIZE));
      const initialLoadedPage = page + restorePages - 1;
      if (isScrollMode) ctx.state.libLoadedPages = restorePages;
      const activeMedia = getKeyToken(q, "media");
      const activeType = getKeyToken(q, "type");
      const activeOrder = getKeyToken(q, "order") || "date";
      const activeShow = getKeyToken(q, "show");
      const showingPages = activeShow === "pages" || activeShow === "all";
      const gridLayout = prefs.grid_layout || (ctx.state.aspectOrig ? "orig" : "square");
      const activeTokens = new Set(tokenizeClientQuery(q).map((t) => t.toLowerCase()));

      root.innerHTML =
        '<div class="search-bar">' +
          '<div class="search-input-wrap">' +
            '<svg class="search-ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="7"/><line x1="21" y1="21" x2="16.65" y2="16.65"/></svg>' +
            '<input id="lib-search" type="search" placeholder="Search tags, -exclude, rating:g, folder:Favourites (/)" value="' + esc(q) + '" />' +
            (q ? '<button id="lib-clear" type="button" class="search-clear-btn" title="Clear search">' + (ic.x || "×") + '</button>' : '') +
          '</div>' +
          '<button id="lib-syntax-help" class="icon-btn ghost" title="Search syntax help">?</button>' +
          '<select id="lib-order" title="Sort order">' +
            '<option value="date">Newest</option><option value="likes">Most liked</option><option value="score">Top score</option>' +
          '</select>' +
          '<select id="lib-size" title="Thumbnail size">' +
            '<option value="S">Small</option><option value="M">Medium</option><option value="L">Large</option><option value="XL">XL</option>' +
          '</select>' +
          '<select id="lib-paging" title="Layout mode">' +
            '<option value="pages">Pages</option><option value="scroll">Scroll</option><option value="fit">Fit</option>' +
          '</select>' +
        '</div>' +
        '<div class="filter-strip">' +
          '<div class="pill-group">' +
            '<button id="lib-tags-toggle" class="filter-pill ' + (!tagsHidden ? "active" : "") + '" title="Toggle tag sidebar">' + (ic.tag || "") + ' Tags</button>' +
            '<span class="pill-divider"></span>' +
            '<button class="filter-pill ' + (!activeMedia && !activeType ? "active" : "") + '" data-m="" data-t="">All</button>' +
            '<button class="filter-pill ' + (activeMedia === "2d" ? "active" : "") + '" data-m="2d">2D</button>' +
            '<button class="filter-pill ' + (activeMedia === "3d" ? "active" : "") + '" data-m="3d">3D</button>' +
            '<button class="filter-pill ' + (activeMedia === "photo" ? "active" : "") + '" data-m="photo">Photo</button>' +
            '<span class="pill-divider"></span>' +
            '<button class="filter-pill ' + (activeType === "image" ? "active" : "") + '" data-t="image">Images</button>' +
            '<button class="filter-pill ' + (activeType === "video" ? "active" : "") + '" data-t="video">Videos</button>' +
            '<button class="filter-pill ' + (activeType === "manga" ? "active" : "") + '" data-t="manga">' + (ic.book || "📖") + ' Manga</button>' +
            '<button class="filter-pill ' + (activeType === "bundle" ? "active" : "") + '" data-t="bundle">' + (ic.gamepad || "") + ' Games / Apps</button>' +
            '<button id="lib-show-pages" class="filter-pill ' + (showingPages ? "active" : "") + '" title="Expand individual manga pages into the library grid (collapsed by default)">Show pages</button>' +
          '</div>' +
          '<div class="row" style="gap:8px">' +
            '<div class="seg-tabs" id="lib-layout-seg" title="Grid packing style">' +
              '<button type="button" class="seg-tab ' + (gridLayout === "square" ? "active" : "") + '" data-gl="square" title="Equal square tiles">Square</button>' +
              '<button type="button" class="seg-tab ' + (gridLayout === "packed" ? "active" : "") + '" data-gl="packed" title="Aspect-ratio justified packing">Packed</button>' +
              '<button type="button" class="seg-tab ' + (gridLayout === "orig" ? "active" : "") + '" data-gl="orig" title="Original ratio contained">Original</button>' +
            '</div>' +
            '<span class="muted" style="font-size:12.5px">' +
              '<strong id="lib-total-cnt">' + res.total + '</strong> ' + (res.total === 1 ? "item" : "items") +
              (q ? ' matching' : '') +
            '</span>' +
          '</div>' +
        '</div>' +
        (queryErr ? '<div class="card error-text" style="padding:10px 14px">' + esc(queryErr) + '</div>' : '') +
        '<div class="' + layoutClass + '">' +
          '<aside class="tag-sidebar ' + tagsClass + '">' +
            '<div class="row-between">' +
              '<strong style="font-size:12.5px">Tags' + (q ? ' in results' : '') + '</strong>' +
              '<span class="muted" style="font-size:11px">Shift+click: −</span>' +
            '</div>' +
            '<input id="lib-tag-filter" type="search" placeholder="Filter tags…" style="height:28px;font-size:12px" />' +
            '<div id="lib-tag-list" class="tag-sidebar-list"></div>' +
          '</aside>' +
          '<section class="lib-main">' +
            (res.items.length
              ? '<div id="lib-grid" class="grid size-' + esc(prefs.size || "M") + (prefs.results === "fit" ? " mode-fit" : "") + gridLayoutClass(gridLayout) + '"></div>'
              : '<div class="empty-state"><strong>No matching items</strong><p style="margin:6px 0 0">Try clearing a filter or click <strong>Add Files</strong> to import media.</p></div>') +
            (!isScrollMode && totalPages > 1
              ? '<div class="row-between" style="margin-top:14px">' +
                  '<button id="pg-prev" ' + (page <= 0 ? "disabled" : "") + '>← Prev</button>' +
                  '<span class="muted">Page ' + (page + 1) + ' of ' + totalPages + '</span>' +
                  '<button id="pg-next" ' + (page + 1 >= totalPages ? "disabled" : "") + '>Next →</button>' +
                '</div>'
              : '') +
            (isScrollMode && initialLoadedPage + 1 < totalPages
              ? '<div style="text-align:center;margin-top:14px"><button id="pg-load-more">Load more…</button></div>'
              : '') +
          '</section>' +
        '</div>';

      const searchInput = root.querySelector("#lib-search");
      const orderSel = root.querySelector("#lib-order");
      const sizeSel = root.querySelector("#lib-size");
      const pagingSel = root.querySelector("#lib-paging");
      orderSel.value = activeOrder;
      sizeSel.value = prefs.size || "M";
      pagingSel.value = prefs.results || "pages";

      function runSearch() {
        ctx.state.query = searchInput.value.trim();
        ctx.state.page = 0;
        ctx.render("library");
      }
      searchInput.addEventListener("keydown", (e) => { if (e.key === "Enter") runSearch(); });
      root.querySelector("#lib-tags-toggle").addEventListener("click", () => {
        const next = prefs.tags === "hidden" ? "left" : "hidden";
        ctx.savePrefsPatch({ tags: next });
        ctx.render("library");
      });
      root.querySelectorAll("#lib-layout-seg button[data-gl]").forEach((btn) => {
        btn.addEventListener("click", () => {
          const gl = btn.dataset.gl;
          ctx.state.aspectOrig = gl === "orig";
          ctx.savePrefsPatch({ grid_layout: gl });
          const g = root.querySelector("#lib-grid");
          if (g) {
            g.classList.remove("layout-packed", "aspect-orig");
            if (gl === "packed") g.classList.add("layout-packed");
            else if (gl === "orig") g.classList.add("aspect-orig");
          }
          root.querySelectorAll("#lib-layout-seg button[data-gl]").forEach((b) => b.classList.toggle("active", b.dataset.gl === gl));
        });
      });
      const clearBtn = root.querySelector("#lib-clear");
      if (clearBtn) {
        clearBtn.addEventListener("click", () => {
          ctx.state.query = "";
          ctx.state.page = 0;
          ctx.render("library");
        });
      }
      root.querySelector("#lib-syntax-help").addEventListener("click", () => {
        ctx.showModal(
          "Search Syntax Guide",
          '<div class="col" style="gap:8px;font-size:13px">' +
            '<div><code>sky mountain</code> — items with both tags</div>' +
            '<div><code>-blurry</code> — exclude a tag (or Shift+click any tag in the sidebar)</div>' +
            '<div><code>media:2d</code> / <code>media:3d</code> / <code>media:photo</code> — filter by visual style</div>' +
            '<div><code>type:image</code> / <code>type:video</code> / <code>type:manga</code> / <code>type:page</code> / <code>type:bundle</code> — filter by item type</div>' +
            '<div><code>show:pages</code> — expand individual manga pages into the main library grid</div>' +
            '<div><code>rating:g</code> / <code>s</code> / <code>q</code> / <code>e</code> — filter by rating</div>' +
            '<div><code>folder:Favourites</code> or <code>-folder:Videos</code> — include or exclude a folder</div>' +
            '<div><code>order:date</code> / <code>order:likes</code> / <code>order:score</code> — change sort order</div>' +
          '</div>',
          '<button type="button" class="primary modal-x">Got it</button>'
        );
      });

      orderSel.addEventListener("change", () => {
        const val = orderSel.value === "date" ? "" : orderSel.value;
        ctx.state.query = replaceKeyToken(ctx.state.query, "order", val);
        ctx.state.page = 0;
        ctx.render("library");
      });
      sizeSel.addEventListener("change", () => {
        ctx.savePrefsPatch({ size: sizeSel.value });
        ctx.render("library");
      });
      pagingSel.addEventListener("change", () => {
        ctx.savePrefsPatch({ results: pagingSel.value });
        ctx.render("library");
      });

      const showPagesBtn = root.querySelector("#lib-show-pages");
      if (showPagesBtn) {
        showPagesBtn.addEventListener("click", () => {
          ctx.state.query = replaceKeyToken(ctx.state.query || "", "show", showingPages ? "" : "pages");
          ctx.state.page = 0;
          ctx.render("library");
        });
      }

      root.querySelectorAll(".filter-pill[data-m], .filter-pill[data-t]").forEach((btn) => {
        btn.addEventListener("click", () => {
          let nextQ = ctx.state.query || "";
          if (btn.dataset.m !== undefined && btn.dataset.t !== undefined && !btn.dataset.m && !btn.dataset.t) {
            nextQ = replaceKeyToken(replaceKeyToken(nextQ, "media", ""), "type", "");
          } else if (btn.dataset.m !== undefined) {
            const val = activeMedia === btn.dataset.m ? "" : btn.dataset.m;
            nextQ = replaceKeyToken(nextQ, "media", val);
          } else if (btn.dataset.t !== undefined) {
            const val = activeType === btn.dataset.t ? "" : btn.dataset.t;
            nextQ = replaceKeyToken(nextQ, "type", val);
          }
          ctx.state.query = nextQ;
          ctx.state.page = 0;
          ctx.render("library");
        });
      });

      const prevBtn = root.querySelector("#pg-prev");
      if (prevBtn) prevBtn.addEventListener("click", () => { if (ctx.state.page > 0) { ctx.state.page--; ctx.render("library"); } });
      const nextBtn = root.querySelector("#pg-next");
      if (nextBtn) nextBtn.addEventListener("click", () => { if (ctx.state.page + 1 < totalPages) { ctx.state.page++; ctx.render("library"); } });

      const tagList = root.querySelector("#lib-tag-list");
      function renderTagSidebar(flt) {
        tagList.innerHTML = "";
        const frag = document.createDocumentFragment();
        const needle = (flt || "").trim().toLowerCase();
        for (const tg of res.tags) {
          const disp = displayTag(tg.name);
          if (needle && !tg.name.toLowerCase().includes(needle) && !disp.toLowerCase().includes(needle)) continue;
          const isAct = activeTokens.has(tg.name.toLowerCase()) || activeTokens.has("-" + tg.name.toLowerCase());
          const div = document.createElement("div");
          div.className = "tag-row" + (isAct ? " active-tag" : "");
          div.title = (isAct ? "Click to remove '" : "Click to filter by '") + disp + "' · Shift+click to exclude";
          div.innerHTML = '<span class="tag-name cat-' + esc(tg.category) + '">' + esc(disp) + '</span><span class="tag-cnt">' + tg.count + '</span>';
          div.addEventListener("click", (ev) => {
            const tok = ev.shiftKey ? ("-" + tg.name) : tg.name;
            ctx.state.query = toggleQueryToken(ctx.state.query || "", tok);
            ctx.state.page = 0;
            ctx.render("library");
          });
          frag.appendChild(div);
        }
        tagList.appendChild(frag);
      }
      renderTagSidebar("");
      root.querySelector("#lib-tag-filter").addEventListener("input", (e) => renderTagSidebar(e.target.value));

      const grid = root.querySelector("#lib-grid");
      if (grid) {
        const initFrag = document.createDocumentFragment();
        for (const it of res.items) {
          initFrag.appendChild(createTileEl(ctx, it));
        }
        grid.appendChild(initFrag);
        if (res.items.some((it) => it.kind === "bundle") && typeof ctx.scanSwfAutoCovers === "function") {
          setTimeout(() => ctx.scanSwfAutoCovers(), 300);
        }
        // Incremental scroll loading when in Scroll mode
        if (isScrollMode && initialLoadedPage + 1 < totalPages) {
          let loadedPage = initialLoadedPage;
          let loadingMore = false;
          const loadMoreBtn = root.querySelector("#pg-load-more");
          async function loadNextPage() {
            if (loadingMore || loadedPage + 1 >= totalPages) return;
            loadingMore = true;
            if (loadMoreBtn) loadMoreBtn.textContent = "Loading…";
            try {
              const more = await ctx.invoke("search_items", { query: q, page: loadedPage + 1, pageSize: BASE_PAGE_SIZE });
              loadedPage++;
              ctx.state.libLoadedPages = loadedPage + 1;
              const moreFrag = document.createDocumentFragment();
              for (const it of more.items) {
                ctx.state.lastResults.push(it.id);
                moreFrag.appendChild(createTileEl(ctx, it));
              }
              grid.appendChild(moreFrag);
              if (loadedPage + 1 >= totalPages && loadMoreBtn) {
                loadMoreBtn.remove();
              } else if (loadMoreBtn) {
                loadMoreBtn.textContent = "Load more…";
              }
            } finally {
              loadingMore = false;
            }
          }
          if (loadMoreBtn) {
            loadMoreBtn.addEventListener("click", loadNextPage);
            if (window.IntersectionObserver) {
              const armAt = ctx.preserveScroll ? (Date.now() + 260) : 0;
              const io = new IntersectionObserver((entries) => {
                if (Date.now() < armAt) return;
                if (entries.some((e) => e.isIntersecting)) {
                  if (ctx.state.pageName !== "library" || !document.body.contains(loadMoreBtn)) {
                    io.disconnect();
                    return;
                  }
                  loadNextPage();
                }
              }, { root: ctx.pageRoot, rootMargin: "420px" });
              io.observe(loadMoreBtn);
            }
          }
        }
      }
    },

    async renderItem(ctx) {
      const root = ctx.pageRoot;
      const itemId = ctx.state.itemId;
      const [detail, folders] = await Promise.all([
        ctx.invoke("get_item_detail", { itemId }),
        ctx.invoke("list_folders"),
      ]);
      if (ctx.isRenderStale && ctx.isRenderStale()) return;
      const viewId = "v_" + itemId + "_" + Date.now() + "_" + Math.random().toString(36).slice(2, 8);
      const it = detail.item;

      const idx = (ctx.state.lastResults || []).indexOf(itemId);
      const totalRes = (ctx.state.lastResults || []).length;
      const hasPrev = idx > 0;
      const hasNext = idx >= 0 && idx + 1 < totalRes;
      const fromTray = ctx.state.itemOrigin === "tray";

      if (it.kind === "manga" && window.LBManga) {
        await window.LBManga.renderReader(ctx, root, detail, folders, { idx, totalRes, hasPrev, hasNext, fromTray });
        return;
      }

      function showInfoModal() {
        const mnt = (ctx.session && ctx.session.mount_path) ? String(ctx.session.mount_path).replace(/[\\/]+$/, "") : "";
        const relWin = String(it.path || "").replace(/\//g, "\\").replace(/^\\+/, "");
        const fullPath = mnt ? (mnt + "\\" + relWin) : it.path;
        ctx.showModal(
          "File Details",
          '<div class="col" style="gap:8px;font-size:13px">' +
            '<div>' +
              '<div class="row-between" style="margin-bottom:2px">' +
                '<span class="muted">Full path (mounted):</span>' +
                '<button type="button" id="m-copy-fullpath" class="sm ghost">Copy</button>' +
              '</div>' +
              '<code style="display:block;word-break:break-all;user-select:all;padding:6px 8px;border-radius:var(--radius-sm);background:var(--bg);border:1px solid var(--border);font-size:12px">' + esc(fullPath) + '</code>' +
            '</div>' +
            '<div><span class="muted">Vault path:</span> <code style="word-break:break-all;user-select:all">' + esc(it.path) + '</code></div>' +
            '<div><span class="muted">Type:</span> ' + esc(it.kind) + ' · <span class="muted">Style:</span> ' + esc(it.media) + ' · <span class="muted">Rating:</span> ' + esc(it.rating) + '</div>' +
            '<div><span class="muted">Dimensions:</span> ' + it.width + ' × ' + it.height + (it.duration ? (' · ' + fmtDur(it.duration)) : '') + '</div>' +
            '<div><span class="muted">File size:</span> ' + fmtBytes(it.size) + '</div>' +
            '<div><span class="muted">SHA-256:</span> <code style="word-break:break-all;user-select:all">' + esc(it.sha256) + '</code></div>' +
          '</div>',
          '<button type="button" class="primary modal-x">Close</button>',
          (box) => {
            const cpBtn = box.querySelector("#m-copy-fullpath");
            if (cpBtn) {
              cpBtn.addEventListener("click", async () => {
                try {
                  await navigator.clipboard.writeText(fullPath);
                  cpBtn.textContent = "Copied!";
                  setTimeout(() => { cpBtn.textContent = "Copy"; }, 1400);
                } catch (_) {
                  ctx.toast("Copy failed — select and press Ctrl+C.");
                }
              });
            }
          }
        );
      }

      const ic = ctx.icons || {};
      const isBundle = it.kind === "bundle";
      const isVid = it.kind === "video";
      const isGifAnim = !isBundle && !isVid && (/\.(gif|apng)$/i.test(it.path) || (it.duration && it.duration > 0));
      const usePlayer = isVid || isGifAnim;
      let curRot = detail.rotation || 0;
      let bundleInfo = null;
      if (isBundle) {
        try {
          bundleInfo = await ctx.invoke("get_bundle_info", { itemId });
        } catch (_) {}
      }

      const itemInTray = !!(ctx.inTray && ctx.inTray(itemId));
      root.innerHTML =
        '<div class="row-between" style="margin-bottom:12px">' +
          '<div class="row">' +
            '<button id="it-back" title="Back (Esc)">' + (fromTray ? "← Tray" : "← Library") + '</button>' +
            (it.series_id != null
              ? '<button id="it-open-manga" class="soft-accent" title="Open parent manga series at this page">' + (ic.book || "📖") + ' Read in ' + esc(it.series_title || "Manga Reader") + '</button>'
              : '') +
            '<button id="it-prev" ' + (hasPrev ? "" : "disabled") + ' title="Previous item (←)">Prev</button>' +
            '<button id="it-next" ' + (hasNext ? "" : "disabled") + ' title="Next item (→)">Next</button>' +
            (idx >= 0 ? '<span class="muted" style="font-size:12.5px">' + (idx + 1) + ' / ' + totalRes + (fromTray ? ' · Session Tray' : (ctx.state.query ? (' · <code>' + esc(ctx.state.query) + '</code>') : '')) + '</span>' : '') +
          '</div>' +
          '<div class="row">' +
            '<button id="it-tray" class="' + (itemInTray ? "tray-active" : "") + '" title="Add to / remove from Session Tray (Middle-click media)">' + (ic.tray || "") + (itemInTray ? ' In Tray' : ' Tray') + '</button>' +
            '<button id="it-fav" class="' + (it.is_fav ? "fav-active" : "") + '" title="Toggle Favourites (F)">' + (it.is_fav ? (ic.heartFill || "♥") : (ic.heart || "♡")) + ' Favourite</button>' +
            '<button id="it-like" title="Upvote for Most Liked sorting">' + (ic.thumbUp || "▲") + ' Like <span id="it-likes" class="badge muted-badge">' + it.likes + '</span></button>' +
            (usePlayer && !isBundle ? '<button id="it-edit-clip" title="Cut / trim segments from this clip & auto-retag">' + (ic.scissors || "✂") + ' Edit</button>' : '') +
            (!usePlayer && !isBundle ? '<button id="it-rot" title="Rotate 90° clockwise">' + (ic.rotate || "⟳") + ' Rotate</button>' : '') +
            '<button id="it-tools" title="Item utilities">' + (ic.sliders || "⚙") + ' Tools ▾</button>' +
            '<button id="it-info" title="File details">' + (ic.info || "i") + ' Info</button>' +
            '<button id="it-delete" class="danger" title="Remove permanently from vault">' + (ic.trash || "🗑") + ' Remove</button>' +
            '<button id="it-toggle-insp" class="icon-btn ' + (ctx.state.inspectorCollapsed ? "ghost" : "soft-accent") + '" style="width:34px;height:34px" title="Toggle inspector sidebar (I)">' + (ic.sidebar || "◧") + '</button>' +
            (detail.similar_count > 0 ? '<button id="it-sim" class="warn">Similar (' + detail.similar_count + ')</button>' : '') +
          '</div>' +
        '</div>' +
        '<div id="it-layout" class="item-layout' + (ctx.state.inspectorCollapsed ? " inspector-collapsed" : "") + '">' +
          '<aside class="card col item-inspector">' +
            '<div style="border-bottom:1px solid var(--border);padding-bottom:10px">' +
              '<div style="font-weight:600;font-size:13px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap" title="' + esc(it.path) + '">' + esc(baseName(it.path)) + '</div>' +
              '<div class="muted" style="font-size:12px;margin-top:2px">' +
                it.width + '×' + it.height + ' · ' + fmtBytes(it.size) + (it.duration ? (' · ' + fmtDur(it.duration)) : '') +
              '</div>' +
              '<div class="meta-grid" style="margin-top:8px">' +
                '<label class="meta-field">Style<select id="it-media-sel"><option value="2d">2D</option><option value="3d">3D</option><option value="photo">Photo</option></select></label>' +
                '<label class="meta-field">Rating<select id="it-rating-sel"><option value="general">General</option><option value="sensitive">Sensitive</option><option value="questionable">Questionable</option><option value="explicit">Explicit</option></select></label>' +
              '</div>' +
            '</div>' +
            '<div style="border-bottom:1px solid var(--border);padding-bottom:10px">' +
              '<strong style="font-size:12.5px">Folders</strong>' +
              '<div id="it-folders" class="col item-folders-scroll" style="margin-top:6px;gap:5px"></div>' +
            '</div>' +
            '<div class="item-tags-wrap">' +
              '<div class="row-between" style="margin-bottom:6px">' +
                '<strong id="it-tags-title" style="font-size:12.5px">Tags (' + detail.tags.length + ')</strong>' +
                '<span class="muted" style="font-size:11px" title="Hover any tag to star or remove">Click to filter</span>' +
              '</div>' +
              '<div class="row" style="gap:5px;margin-bottom:8px;flex-wrap:nowrap">' +
                '<input id="it-tag-add" type="text" placeholder="+ Add tag (Enter)" style="flex:1;min-width:0;height:28px;font-size:12.5px" />' +
                '<select id="it-tag-cat" class="sm" title="Tag category" style="width:94px">' +
                  '<option value="general">General</option><option value="character">Character</option><option value="copyright">Copyright</option><option value="artist">Artist</option>' +
                '</select>' +
              '</div>' +
              '<div id="it-tags" class="item-tags-scroll"></div>' +
            '</div>' +
            (detail.site_posts.length ? '<div><strong style="font-size:12.5px">Source</strong><div id="it-sources" class="col" style="margin-top:4px"></div></div>' : '') +
            (detail.set_aside.length ? '<div><strong style="font-size:12.5px">Set-aside copies</strong><div id="it-aside" class="col" style="margin-top:4px"></div></div>' : '') +
          '</aside>' +
          '<section class="item-stage" id="it-stage"></section>' +
        '</div>';

      const mediaSel = root.querySelector("#it-media-sel");
      const ratingSel = root.querySelector("#it-rating-sel");
      mediaSel.value = it.media || "2d";
      ratingSel.value = it.rating || "general";

      const favBtn = root.querySelector("#it-fav");
      const fBox = root.querySelector("#it-folders");
      function renderFoldersList(curFolderIds) {
        fBox.innerHTML = "";
        for (const fl of folders) {
          const checked = curFolderIds.includes(fl.id);
          const lbl = document.createElement("label");
          lbl.className = "row";
          lbl.style.cursor = "pointer";
          lbl.innerHTML = '<input type="checkbox" ' + (checked ? "checked" : "") + '/> <span>' + esc(fl.name) + '</span>';
          lbl.querySelector("input").addEventListener("change", async (e) => {
            await ctx.invoke("set_item_folder", { folderId: fl.id, itemId, present: e.target.checked });
            if (fl.name && fl.name.toLowerCase() === "favourites" && favBtn) {
              favBtn.classList.toggle("fav-active", e.target.checked);
              favBtn.innerHTML = (e.target.checked ? (ic.heartFill || "♥") : (ic.heart || "♡")) + " Favourite";
            }
          });
          fBox.appendChild(lbl);
        }
      }
      renderFoldersList(detail.folders);

      const tBox = root.querySelector("#it-tags");
      const tTitle = root.querySelector("#it-tags-title");
      function renderTagsList(curTags) {
        tTitle.textContent = "Tags (" + curTags.length + ")";
        tBox.innerHTML = "";
        if (!curTags.length) {
          tBox.innerHTML = '<div class="muted" style="font-size:12px;padding:4px 0">No tags yet. Run AI Tagger or add one above.</div>';
          return;
        }
        for (const tg of curTags) {
          const row = document.createElement("div");
          row.className = "tag-chip";
          const starTxt = "★".repeat(tg.stars) + "☆".repeat(3 - tg.stars);
          row.innerHTML =
            '<span class="tag-link cat-' + esc(tg.category) + '" title="Search library for \'' + esc(displayTag(tg.name)) + '\'">' +
              esc(displayTag(tg.name)) + ' <span class="muted" style="font-size:11px">' + Math.round(tg.score * 100) + '%</span>' +
            '</span>' +
            '<span class="row" style="gap:4px;flex-shrink:0">' +
              '<span class="stars ' + (tg.stars ? "" : "dim") + '" title="Click to cycle emphasis (0–3 stars)">' + starTxt + '</span>' +
              '<button class="sm tag-del" title="Remove tag">' + (ic.x || "×") + '</button>' +
            '</span>';
          row.querySelector(".tag-link").addEventListener("click", () => {
            ctx.state.query = tg.name;
            ctx.state.page = 0;
            ctx.render("library");
          });
          row.querySelector(".stars").addEventListener("click", async () => {
            const next = (tg.stars + 1) % 4;
            await ctx.invoke("set_emphasis", { itemId, tagId: tg.tag_id, level: next });
            tg.stars = next;
            renderTagsList(curTags);
          });
          row.querySelector(".tag-del").addEventListener("click", async () => {
            await ctx.invoke("remove_tag", { itemId, tagName: tg.name });
            const fresh = await ctx.invoke("get_item_detail", { itemId });
            renderTagsList(fresh.tags);
            renderFoldersList(fresh.folders);
          });
          tBox.appendChild(row);
        }
      }
      renderTagsList(detail.tags);

      mediaSel.addEventListener("change", async () => {
        await ctx.invoke("set_item_meta", { itemId, rating: null, media: mediaSel.value });
        ctx.toast("Updated style to " + mediaSel.value.toUpperCase());
        const fresh = await ctx.invoke("get_item_detail", { itemId });
        renderFoldersList(fresh.folders);
      });
      ratingSel.addEventListener("change", async () => {
        await ctx.invoke("set_item_meta", { itemId, rating: ratingSel.value, media: null });
        ctx.toast("Updated rating to " + ratingSel.value);
        const fresh = await ctx.invoke("get_item_detail", { itemId });
        renderFoldersList(fresh.folders);
      });

      root.querySelector("#it-back").addEventListener("click", () => {
        const dest = fromTray ? "tray" : "library";
        if (ctx.state.histIndex > 0 && ctx.state.history[ctx.state.histIndex - 1].pageName === dest) {
          ctx.goBack();
        } else {
          if (dest === "library" && ctx.state.pageLoadedPages && ctx.state.pageLoadedPages[dest]) {
            ctx.state.libLoadedPages = ctx.state.pageLoadedPages[dest];
          }
          ctx.render(dest, {
            restoreScrollTop: (ctx.state.pageScroll && ctx.state.pageScroll[dest]) || 0,
            restoreAnchor: (ctx.state.pageAnchor && ctx.state.pageAnchor[dest]) || null,
          });
        }
      });
      const openMangaBtn = root.querySelector("#it-open-manga");
      if (openMangaBtn && it.series_id != null) {
        openMangaBtn.addEventListener("click", () => {
          ctx.state.mangaJumpPageId = itemId;
          ctx.state.itemId = it.series_id;
          ctx.render("item");
        });
      }
      root.querySelector("#it-prev").addEventListener("click", () => {
        if (hasPrev) { ctx.state.itemId = ctx.state.lastResults[idx - 1]; ctx.render("item"); }
      });
      root.querySelector("#it-next").addEventListener("click", () => {
        if (hasNext) { ctx.state.itemId = ctx.state.lastResults[idx + 1]; ctx.render("item"); }
      });
      const trayBtn = root.querySelector("#it-tray");
      const syncTrayBtn = () => {
        const active = !!(ctx.inTray && ctx.inTray(itemId));
        trayBtn.classList.toggle("tray-active", active);
        trayBtn.innerHTML = (ic.tray || "") + (active ? " In Tray" : " Tray");
      };
      trayBtn.addEventListener("click", () => {
        if (ctx.inTray && ctx.inTray(itemId)) {
          ctx.removeFromTray(itemId);
        } else if (ctx.addToTray) {
          ctx.addToTray(itemId);
        }
        syncTrayBtn();
      });
      favBtn.addEventListener("click", async () => {
        const fav = await ctx.invoke("toggle_favourite", { itemId });
        favBtn.classList.toggle("fav-active", !!fav);
        favBtn.innerHTML = (fav ? (ic.heartFill || "♥") : (ic.heart || "♡")) + " Favourite";
        const fresh = await ctx.invoke("get_item_detail", { itemId }).catch(() => null);
        if (fresh) renderFoldersList(fresh.folders);
      });
      root.querySelector("#it-like").addEventListener("click", async () => {
        const likes = await ctx.invoke("record_vote", { itemId, viewId, value: 1, query: ctx.state.query || "" });
        root.querySelector("#it-likes").textContent = String(likes);
      });
      let imgViewer = null;
      function openClipEditorModal() {
        const mediaSrc = mediaUrl("file", it.path) + "?v=" + Date.now();
        const isGifEdit = !isVid;
        ctx.showModal(
          "Edit Clip · " + baseName(it.path),
          '<div class="ce-wrap">' +
            '<div class="ce-stage">' +
              (isGifEdit
                ? '<img id="ce-media" src="' + mediaSrc + '" alt="" />'
                : '<video id="ce-media" src="' + mediaSrc + '" playsinline preload="auto"></video>') +
            '</div>' +
            '<div class="ce-controls">' +
              '<div class="row-between" style="flex-wrap:wrap;gap:8px">' +
                '<div class="row" style="gap:6px">' +
                  (!isGifEdit
                    ? '<button type="button" id="ce-play" class="sm primary">Play</button>' +
                      '<button type="button" id="ce-back" class="sm" title="Step back 0.1s">-0.1s</button>' +
                      '<button type="button" id="ce-fwd" class="sm" title="Step forward 0.1s">+0.1s</button>' +
                      '<button type="button" id="ce-mute" class="sm ghost">Mute</button>'
                    : '<span class="muted" style="font-size:12px">Animated GIF · drag or set start/end times to cut segments</span>') +
                  '<span id="ce-time" class="ce-time-readout">0:00.0 / 0:00.0</span>' +
                '</div>' +
                '<div class="row" style="gap:8px">' +
                  (!isGifEdit ? '<label class="row" style="font-size:12px;cursor:pointer" title="Automatically skip over red cut segments during playback"><input id="ce-preview-cuts" type="checkbox" checked /> Preview cuts</label>' : '') +
                  '<span id="ce-kept-summary" class="badge accent-soft-badge">Kept: —</span>' +
                '</div>' +
              '</div>' +
              '<div id="ce-timeline" class="ce-timeline" title="Click to seek · Drag to mark a cut region">' +
                '<div id="ce-cuts-layer" class="ce-cuts-layer"></div>' +
                '<div id="ce-draft-seg" class="ce-draft-seg" hidden></div>' +
                '<div id="ce-playhead" class="ce-playhead"></div>' +
              '</div>' +
              '<div class="row-between" style="flex-wrap:wrap;gap:8px">' +
                '<div class="row" style="gap:6px;flex-wrap:wrap">' +
                  '<label class="row" style="gap:4px;font-size:12px"><span class="muted">From</span><input id="ce-in" type="number" step="0.1" min="0" value="0" style="width:74px;height:28px" />s</label>' +
                  '<label class="row" style="gap:4px;font-size:12px"><span class="muted">To</span><input id="ce-out" type="number" step="0.1" min="0" value="0" style="width:74px;height:28px" />s</label>' +
                  (!isGifEdit ? '<button type="button" id="ce-mark-in" class="sm ghost" title="Set From to current playhead">Mark Start</button>' : '') +
                  (!isGifEdit ? '<button type="button" id="ce-mark-out" class="sm ghost" title="Set To to current playhead">Mark End</button>' : '') +
                  '<button type="button" id="ce-add-cut" class="sm danger">+ Cut Out Region</button>' +
                  '<button type="button" id="ce-keep-only" class="sm" title="Cut everything outside From..To">Keep Only Region</button>' +
                  '<button type="button" id="ce-reset" class="sm ghost">Reset</button>' +
                '</div>' +
              '</div>' +
              '<div id="ce-chips" class="ce-chips"></div>' +
              '<div class="row-between" style="border-top:1px solid var(--border);padding-top:10px;margin-top:2px;flex-wrap:wrap;gap:8px">' +
                '<div class="row" style="gap:12px;font-size:12.5px">' +
                  '<label class="row" style="cursor:pointer"><input type="radio" name="ce-mode" value="replace" checked /> Replace original &amp; auto-retag</label>' +
                  '<label class="row" style="cursor:pointer"><input type="radio" name="ce-mode" value="copy" /> Save as new copy &amp; auto-tag</label>' +
                '</div>' +
                '<div id="ce-status" class="muted" style="font-size:12px"></div>' +
              '</div>' +
            '</div>' +
          '</div>',
          '<button type="button" class="modal-x">Cancel</button><button type="button" id="ce-apply" class="primary" disabled>Apply Cut &amp; Retag</button>',
          (box) => {
            const mediaEl = box.querySelector("#ce-media");
            const tl = box.querySelector("#ce-timeline");
            const cutsLayer = box.querySelector("#ce-cuts-layer");
            const draftEl = box.querySelector("#ce-draft-seg");
            const playhead = box.querySelector("#ce-playhead");
            const timeEl = box.querySelector("#ce-time");
            const keptEl = box.querySelector("#ce-kept-summary");
            const inEl = box.querySelector("#ce-in");
            const outEl = box.querySelector("#ce-out");
            const chipsEl = box.querySelector("#ce-chips");
            const applyBtn = box.querySelector("#ce-apply");
            const statusEl = box.querySelector("#ce-status");
            const previewCb = box.querySelector("#ce-preview-cuts");

            let dur = Number(it.duration || 0);
            let cuts = [];
            let dragStartT = null;

            const fmtT = (sec) => {
              const s = Math.max(0, Number(sec || 0));
              const m = Math.floor(s / 60);
              const rem = (s - m * 60).toFixed(1).padStart(4, "0");
              return m + ":" + rem;
            };

            function computeKeepSegments() {
              if (dur <= 0.05) return [];
              const sorted = cuts
                .map((c) => ({ start: Math.max(0, Math.min(dur, c.start)), end: Math.max(0, Math.min(dur, c.end)) }))
                .filter((c) => c.end - c.start >= 0.04)
                .sort((a, b) => a.start - b.start);
              const merged = [];
              for (const c of sorted) {
                if (merged.length && c.start <= merged[merged.length - 1].end + 0.02) {
                  merged[merged.length - 1].end = Math.max(merged[merged.length - 1].end, c.end);
                } else {
                  merged.push({ start: c.start, end: c.end });
                }
              }
              const keep = [];
              let cursor = 0;
              for (const c of merged) {
                if (c.start - cursor >= 0.04) keep.push({ start: cursor, end: c.start });
                cursor = Math.max(cursor, c.end);
              }
              if (dur - cursor >= 0.04) keep.push({ start: cursor, end: dur });
              return keep;
            }

            function renderTimeline() {
              cutsLayer.innerHTML = "";
              chipsEl.innerHTML = "";
              const keep = computeKeepSegments();
              const keptDur = keep.reduce((acc, s) => acc + (s.end - s.start), 0);
              keptEl.textContent = dur > 0 ? ("Kept: " + fmtT(keptDur) + " / " + fmtT(dur)) : "Kept: —";
              applyBtn.disabled = !(dur > 0.05 && cuts.length > 0 && keptDur >= 0.08);
              if (dur <= 0) return;

              cuts.forEach((c, idx) => {
                const seg = document.createElement("div");
                seg.className = "ce-cut-seg";
                seg.style.left = ((c.start / dur) * 100).toFixed(3) + "%";
                seg.style.width = (((c.end - c.start) / dur) * 100).toFixed(3) + "%";
                seg.title = "Cut out: " + fmtT(c.start) + " – " + fmtT(c.end);
                cutsLayer.appendChild(seg);

                const chip = document.createElement("span");
                chip.className = "ce-chip";
                chip.innerHTML = '<span>Cut ' + fmtT(c.start) + ' – ' + fmtT(c.end) + '</span><button type="button" title="Remove cut">×</button>';
                chip.querySelector("button").addEventListener("click", () => {
                  cuts.splice(idx, 1);
                  renderTimeline();
                });
                chipsEl.appendChild(chip);
              });
              if (!cuts.length) {
                chipsEl.innerHTML = '<span class="muted" style="font-size:11.5px">Drag across the timeline or enter From/To times and click <strong>+ Cut Out Region</strong>.</span>';
              }
            }

            function syncDraftBar() {
              if (dur <= 0) { draftEl.hidden = true; return; }
              const a = Math.max(0, Math.min(dur, parseFloat(inEl.value) || 0));
              const b = Math.max(0, Math.min(dur, parseFloat(outEl.value) || 0));
              const lo = Math.min(a, b);
              const hi = Math.max(a, b);
              if (hi - lo < 0.04) { draftEl.hidden = true; return; }
              draftEl.hidden = false;
              draftEl.style.left = ((lo / dur) * 100).toFixed(3) + "%";
              draftEl.style.width = (((hi - lo) / dur) * 100).toFixed(3) + "%";
            }

            function initDuration(d) {
              if (!d || !isFinite(d) || d <= 0) return;
              dur = d;
              inEl.max = dur.toFixed(2);
              outEl.max = dur.toFixed(2);
              if (parseFloat(outEl.value) <= 0) outEl.value = Math.min(dur, Math.max(0.5, dur * 0.25)).toFixed(1);
              timeEl.textContent = fmtT(!isGifEdit && mediaEl ? mediaEl.currentTime : 0) + " / " + fmtT(dur);
              renderTimeline();
              syncDraftBar();
            }

            if (dur > 0) initDuration(dur);
            ctx.invoke("probe_item_media", { itemId }).then((info) => {
              if (info && info.duration > 0) initDuration(info.duration);
            }).catch(() => {});

            if (!isGifEdit && mediaEl) {
              const playBtn = box.querySelector("#ce-play");
              const muteBtn = box.querySelector("#ce-mute");
              mediaEl.addEventListener("loadedmetadata", () => {
                if (mediaEl.duration && isFinite(mediaEl.duration)) initDuration(mediaEl.duration);
              });
              mediaEl.addEventListener("play", () => { if (playBtn) playBtn.textContent = "Pause"; });
              mediaEl.addEventListener("pause", () => { if (playBtn) playBtn.textContent = "Play"; });
              mediaEl.addEventListener("timeupdate", () => {
                if (dur <= 0) return;
                const t = mediaEl.currentTime;
                if (previewCb && previewCb.checked && !mediaEl.paused) {
                  for (const c of cuts) {
                    if (t >= c.start && t < c.end - 0.03) {
                      if (c.end >= dur - 0.05) {
                        const keep = computeKeepSegments();
                        mediaEl.currentTime = keep.length ? keep[0].start : 0;
                      } else {
                        mediaEl.currentTime = c.end;
                      }
                      break;
                    }
                  }
                }
                timeEl.textContent = fmtT(mediaEl.currentTime) + " / " + fmtT(dur);
                playhead.style.left = ((Math.min(dur, mediaEl.currentTime) / dur) * 100).toFixed(3) + "%";
              });
              playBtn.addEventListener("click", () => {
                if (mediaEl.paused) mediaEl.play().catch(() => {});
                else mediaEl.pause();
              });
              box.querySelector("#ce-back").addEventListener("click", () => {
                mediaEl.pause();
                mediaEl.currentTime = Math.max(0, mediaEl.currentTime - 0.1);
              });
              box.querySelector("#ce-fwd").addEventListener("click", () => {
                mediaEl.pause();
                mediaEl.currentTime = Math.min(dur || 9999, mediaEl.currentTime + 0.1);
              });
              muteBtn.addEventListener("click", () => {
                mediaEl.muted = !mediaEl.muted;
                muteBtn.textContent = mediaEl.muted ? "Unmute" : "Mute";
              });
              box.querySelector("#ce-mark-in").addEventListener("click", () => {
                inEl.value = mediaEl.currentTime.toFixed(2);
                syncDraftBar();
              });
              box.querySelector("#ce-mark-out").addEventListener("click", () => {
                outEl.value = mediaEl.currentTime.toFixed(2);
                syncDraftBar();
              });
            }

            const posToTime = (clientX) => {
              const rect = tl.getBoundingClientRect();
              const ratio = Math.max(0, Math.min(1, (clientX - rect.left) / Math.max(1, rect.width)));
              return ratio * dur;
            };
            tl.addEventListener("mousedown", (e) => {
              if (dur <= 0) return;
              dragStartT = posToTime(e.clientX);
              inEl.value = dragStartT.toFixed(2);
              outEl.value = dragStartT.toFixed(2);
              if (!isGifEdit && mediaEl) mediaEl.currentTime = dragStartT;
              playhead.style.left = ((dragStartT / dur) * 100).toFixed(3) + "%";
              syncDraftBar();
            });
            const onMove = (e) => {
              if (!tl.isConnected) {
                window.removeEventListener("mousemove", onMove);
                window.removeEventListener("mouseup", onUp);
                return;
              }
              if (dragStartT == null || dur <= 0) return;
              const curT = posToTime(e.clientX);
              inEl.value = Math.min(dragStartT, curT).toFixed(2);
              outEl.value = Math.max(dragStartT, curT).toFixed(2);
              syncDraftBar();
            };
            const onUp = () => {
              dragStartT = null;
              if (!tl.isConnected) {
                window.removeEventListener("mousemove", onMove);
                window.removeEventListener("mouseup", onUp);
              }
            };
            window.addEventListener("mousemove", onMove);
            window.addEventListener("mouseup", onUp);
            inEl.addEventListener("input", syncDraftBar);
            outEl.addEventListener("input", syncDraftBar);

            box.querySelector("#ce-add-cut").addEventListener("click", () => {
              const a = Math.max(0, Math.min(dur, parseFloat(inEl.value) || 0));
              const b = Math.max(0, Math.min(dur, parseFloat(outEl.value) || 0));
              const lo = Math.min(a, b);
              const hi = Math.max(a, b);
              if (hi - lo < 0.05) {
                ctx.toast("Select a region of at least 0.1s to cut.");
                return;
              }
              cuts.push({ start: lo, end: hi });
              draftEl.hidden = true;
              renderTimeline();
            });
            box.querySelector("#ce-keep-only").addEventListener("click", () => {
              const a = Math.max(0, Math.min(dur, parseFloat(inEl.value) || 0));
              const b = Math.max(0, Math.min(dur, parseFloat(outEl.value) || 0));
              const lo = Math.min(a, b);
              const hi = Math.max(a, b);
              if (hi - lo < 0.1) {
                ctx.toast("Select a region of at least 0.1s to keep.");
                return;
              }
              cuts = [];
              if (lo > 0.04) cuts.push({ start: 0, end: lo });
              if (dur - hi > 0.04) cuts.push({ start: hi, end: dur });
              draftEl.hidden = true;
              renderTimeline();
            });
            box.querySelector("#ce-reset").addEventListener("click", () => {
              cuts = [];
              draftEl.hidden = true;
              renderTimeline();
            });

            applyBtn.addEventListener("click", async () => {
              const keep = computeKeepSegments();
              if (!keep.length) return;
              const modeEl = box.querySelector('input[name="ce-mode"]:checked');
              const replaceOriginal = !modeEl || modeEl.value === "replace";
              applyBtn.disabled = true;
              applyBtn.textContent = "Trimming…";
              statusEl.textContent = "Rendering edited clip with ffmpeg…";
              if (!isGifEdit && mediaEl) mediaEl.pause();
              try {
                const res = await ctx.invoke("trim_animated_item", {
                  itemId,
                  keepSegments: keep,
                  replaceOriginal,
                });
                window.removeEventListener("mousemove", onMove);
                window.removeEventListener("mouseup", onUp);
                knownMissingThumbs.delete(it.sha256);
                if (res && res.sha256) knownMissingThumbs.delete(res.sha256);
                ctx.closeModal();
                ctx.toast(
                  (replaceOriginal ? "Clip trimmed" : "Saved trimmed copy") +
                  (res && res.retag_started ? " — AI retagging started" : "")
                );
                ctx.refreshBadges();
                if (res && res.item_id) ctx.state.itemId = res.item_id;
                ctx.render("item");
              } catch (err) {
                applyBtn.disabled = false;
                applyBtn.textContent = "Apply Cut & Retag";
                statusEl.textContent = String(err);
                ctx.toast(String(err));
              }
            });
          }
        );
      }

      const editClipBtn = root.querySelector("#it-edit-clip");
      if (editClipBtn) {
        editClipBtn.addEventListener("click", openClipEditorModal);
      }
      const rotBtn = root.querySelector("#it-rot");
      if (rotBtn) {
        rotBtn.addEventListener("click", async () => {
          curRot = (curRot + 90) % 360;
          await ctx.invoke("set_rotation", { itemId, deg: curRot });
          if (imgViewer) imgViewer.setRotation(curRot);
        });
      }
      root.querySelector("#it-info").addEventListener("click", showInfoModal);
      const toolsBtn = root.querySelector("#it-tools");
      toolsBtn.addEventListener("click", (ev) => {
        ev.stopPropagation();
        const r = toolsBtn.getBoundingClientRect();
        const menuItems = [];
        menuItems.push({
          label: isBundle ? "AI Tag from Screenshots" : "Retag Item",
          icon: ic.tag || "🏷",
          onClick: async () => {
            try {
              await ctx.invoke("start_item_job", { kind: "tag", itemId });
              ctx.toast((isBundle ? "AI-tagging " : "Retagging ") + baseName(it.path) + "…");
            } catch (err) {
              ctx.toast(String(err));
            }
          },
        });
        menuItems.push({
          label: "Clear Tags",
          icon: ic.x || "×",
          danger: true,
          onClick: () => {
            ctx.showModal(
              "Clear Tags?",
              '<div class="col" style="gap:6px;font-size:13px">' +
                '<div>Clear all tags on <strong>' + esc(baseName(it.path)) + '</strong>?</div>' +
                (!isBundle ? '<div class="muted" style="font-size:12px">You can re-run <strong>Retag Item</strong> at any time to regenerate AI tags.</div>' : '') +
              '</div>',
              '<button type="button" class="modal-x">Cancel</button><button type="button" id="m-clr-tags-ok" class="danger">Clear All Tags</button>',
              (box) => {
                box.querySelector("#m-clr-tags-ok").addEventListener("click", async () => {
                  try {
                    const n = await ctx.invoke("clear_item_tags", { itemId });
                    ctx.closeModal();
                    renderTagsList([]);
                    ctx.toast("Cleared " + n + " tag" + (n === 1 ? "" : "s"));
                  } catch (err) {
                    ctx.toast(String(err));
                  }
                });
              }
            );
          },
        });
        if (isVid) {
          menuItems.push(
            { sep: true },
            {
              label: "Rechapter Video",
              icon: ic.play || "▶",
              onClick: async () => {
                try {
                  await ctx.invoke("start_item_job", { kind: "chapter", itemId });
                  ctx.toast("Rechaptering " + baseName(it.path) + "…");
                } catch (err) {
                  ctx.toast(String(err));
                }
              },
            },
            {
              label: "Clear Chapters",
              icon: ic.x || "×",
              danger: true,
              onClick: async () => {
                try {
                  const n = await ctx.invoke("clear_item_chapters", { itemId });
                  ctx.toast(n > 0 ? ("Cleared " + n + " auto-chapter" + (n === 1 ? "" : "s")) : "Cleared chapter curve (no auto-chapters)");
                  ctx.render("item", { fromHistory: true });
                } catch (err) {
                  ctx.toast(String(err));
                }
              },
            }
          );
        }
        showContextMenu(r.left, r.bottom + 6, menuItems);
      });
      root.querySelector("#it-delete").addEventListener("click", () => {
        confirmDeleteItem(ctx, it, {
          beforeDelete: () => {
            const stg = root.querySelector("#it-stage");
            if (stg) {
              stg.querySelectorAll("video").forEach((v) => {
                v.pause();
                v.removeAttribute("src");
                v.load();
              });
              stg.innerHTML = "";
            }
          },
          onDeleted: () => {
            const list = Array.isArray(ctx.state.lastResults) ? ctx.state.lastResults : [];
            const curPos = list.indexOf(itemId);
            if (curPos >= 0) list.splice(curPos, 1);
            if (list.length > 0 && curPos >= 0) {
              const nextIdx = Math.min(curPos, list.length - 1);
              ctx.state.itemId = list[nextIdx];
              ctx.render("item");
            } else {
              ctx.render(fromTray ? "tray" : "library");
            }
          },
        });
      });
      const togInsp = root.querySelector("#it-toggle-insp");
      togInsp.addEventListener("click", () => {
        ctx.state.inspectorCollapsed = !ctx.state.inspectorCollapsed;
        root.querySelector("#it-layout").classList.toggle("inspector-collapsed", ctx.state.inspectorCollapsed);
        togInsp.classList.toggle("soft-accent", !ctx.state.inspectorCollapsed);
        togInsp.classList.toggle("ghost", ctx.state.inspectorCollapsed);
      });
      const simBtn = root.querySelector("#it-sim");
      if (simBtn) simBtn.addEventListener("click", () => ctx.render("similar"));

      const tagAdd = root.querySelector("#it-tag-add");
      const tagCat = root.querySelector("#it-tag-cat");
      tagAdd.addEventListener("keydown", async (e) => {
        if (e.key === "Enter" && tagAdd.value.trim()) {
          const val = tagAdd.value.trim();
          tagAdd.value = "";
          await ctx.invoke("add_manual_tag", { itemId, tag: val, category: tagCat.value });
          const fresh = await ctx.invoke("get_item_detail", { itemId });
          renderTagsList(fresh.tags);
          renderFoldersList(fresh.folders);
        }
      });

      const srcBox = root.querySelector("#it-sources");
      if (srcBox) {
        for (const sp of detail.site_posts) {
          const b = document.createElement("button");
          b.className = "sm";
          b.textContent = sp.site + " #" + sp.post;
          b.addEventListener("click", () => ctx.toast("Post: " + sp.site + " #" + sp.post));
          srcBox.appendChild(b);
        }
      }

      const asideBox = root.querySelector("#it-aside");
      if (asideBox) {
        for (const sa of detail.set_aside) {
          const b = document.createElement("button");
          b.className = "sm";
          b.textContent = "Restore set-aside copy (" + friendlySetAsideReason(sa.reason) + ")";
          b.addEventListener("click", async () => {
            await ctx.invoke("restore_set_aside", { setAsideId: sa.id });
            ctx.toast("Copy restored inside vault");
            ctx.refreshBadges();
            ctx.render("item");
          });
          asideBox.appendChild(b);
        }
      }

      const stage = root.querySelector("#it-stage");
      // Middle-click (wheel click) on opened image/video/GIF adds it to the Session Tray
      stage.addEventListener("mousedown", (ev) => {
        if (ev.button === 1) ev.preventDefault();
      }, true);
      stage.addEventListener("auxclick", (ev) => {
        if (ev.button !== 1) return;
        ev.preventDefault();
        ev.stopPropagation();
        if (ctx.addToTray) ctx.addToTray(itemId);
        syncTrayBtn();
      });
      if (isBundle) {
        let embedOpen = false;
        let curBundleInfo = bundleInfo;

        async function refreshBundleCard(keepEmbed) {
          try {
            const fresh = await ctx.invoke("get_bundle_info", { itemId });
            curBundleInfo = fresh;
            if (!keepEmbed) renderBundleStage(fresh, false);
            else {
              const cntBadge = stage.querySelector("#bn-shot-cnt");
              if (cntBadge) {
                const n = (fresh.screenshots || []).length;
                cntBadge.textContent = n > 0 ? String(n) : "";
                cntBadge.hidden = n === 0;
              }
            }
          } catch (_) {}
        }
        ctx.onBundleScreenshotsUpdated = (targetId) => {
          if (targetId === itemId && stage.isConnected) {
            refreshBundleCard(embedOpen);
          }
        };

        ctx.onBundleAutoCoverSaved = (targetId) => {
          if (targetId === itemId && stage.isConnected) {
            if (curBundleInfo) curBundleInfo.has_cover = true;
            ctx.toast("Auto-captured cover screenshot");
            refreshBundleCard(embedOpen);
          }
        };
        ctx.onBundleAutoCoverFallback = async (targetId) => {
          if (targetId !== itemId || !stage.isConnected || !embedOpen) return;
          if (curBundleInfo && curBundleInfo.has_cover) return;
          const frame = stage.querySelector("#bn-frame");
          if (!frame) return;
          try {
            const r = frame.getBoundingClientRect();
            if (r.width < 20 || r.height < 20) return;
            await ctx.invoke("capture_bundle_screenshot", {
              itemId,
              cropRect: { x: r.left, y: r.top, w: r.width, h: r.height, vw: window.innerWidth, vh: window.innerHeight },
              setAsCoverIfMissing: true,
            });
            if (curBundleInfo) curBundleInfo.has_cover = true;
            if (ctx.bumpTileCover) ctx.bumpTileCover(itemId);
            ctx.toast("Auto-captured cover screenshot");
            refreshBundleCard(embedOpen);
          } catch (_) {}
        };

        function requestSwfCanvasPng(frame, timeoutMs) {
          return new Promise((resolve) => {
            if (!frame || !frame.contentWindow) { resolve(null); return; }
            const reqId = "cap_" + Date.now() + "_" + Math.random().toString(36).slice(2, 7);
            const timer = setTimeout(() => {
              window.removeEventListener("message", onMsg);
              resolve(null);
            }, timeoutMs || 900);
            function onMsg(ev) {
              if (ev && ev.data && ev.data.type === "lb-swf-capture-reply" && ev.data.reqId === reqId) {
                clearTimeout(timer);
                window.removeEventListener("message", onMsg);
                resolve(ev.data.ok && ev.data.pngBase64 ? ev.data.pngBase64 : null);
              }
            }
            window.addEventListener("message", onMsg);
            try {
              frame.contentWindow.postMessage({ type: "lb-swf-capture-now", reqId }, "*");
            } catch (_) {
              clearTimeout(timer);
              window.removeEventListener("message", onMsg);
              resolve(null);
            }
          });
        }

        function renderBundleStage(info, embeddedActive) {
          embedOpen = !!embeddedActive;
          const b = info || {
            title: baseName(it.path),
            runtime: "exe",
            entry: "",
            entries: [],
            file_count: 0,
            total_size: it.size,
            running: false,
            has_cover: false,
            entry_rel_url: "",
            screenshots: [],
          };
          curBundleInfo = b;
          const shots = Array.isArray(b.screenshots) ? b.screenshots : [];
          const rtLabel = b.runtime === "html" ? "HTML5 Game" : (b.runtime === "swf" ? "Flash · SWF" : "Windows App (.exe)");
          const thumbSrc = mediaUrl("thumb", it.sha256 + ".jpg") + "?v=" + Date.now();

          if (embeddedActive && (b.runtime === "html" || b.runtime === "swf")) {
            if (b.runtime === "swf" && ctx.cancelBgSwfAutoCover) {
              ctx.cancelBgSwfAutoCover(itemId);
            }
            ctx.invoke("set_bundle_embed_active", { itemId }).catch(() => {});
            const mediaEntryUrl = mediaUrl("file", b.entry_rel_url);
            const needAutoCover = b.runtime === "swf" && !b.has_cover;
            const iframeSrc = b.runtime === "swf"
              ? ("swf_player.html?src=" + encodeURIComponent(mediaEntryUrl) + (needAutoCover ? ("&autocover=1&token=" + encodeURIComponent("item:" + itemId)) : ""))
              : mediaEntryUrl;
            stage.innerHTML =
              '<div class="bundle-embed-wrap">' +
                '<div class="bundle-embed-bar">' +
                  '<div class="row" style="gap:8px">' +
                    '<span class="badge accent-soft-badge">' + esc(rtLabel) + '</span>' +
                    '<strong style="font-size:13px">' + esc(b.title) + '</strong>' +
                  '</div>' +
                  '<div class="row" style="gap:6px">' +
                    '<button type="button" id="bn-shot" class="sm" title="Save screenshot to vault for tagging (Ctrl+Shift+F12)">' +
                      (ic.camera || "📷") + ' Screenshot <span id="bn-shot-cnt" class="badge muted-badge"' + (shots.length ? '' : ' hidden') + '>' + shots.length + '</span>' +
                    '</button>' +
                    '<button type="button" id="bn-reload" class="sm">Reload</button>' +
                    '<button type="button" id="bn-fs" class="sm">Fullscreen</button>' +
                    '<button type="button" id="bn-stop-embed" class="sm">Details &amp; Cover</button>' +
                  '</div>' +
                '</div>' +
                '<iframe id="bn-frame" class="bundle-embed-frame" src="' + esc(iframeSrc) + '" sandbox="allow-scripts allow-pointer-lock allow-same-origin" allow="autoplay; fullscreen; gamepad" allowfullscreen></iframe>' +
              '</div>';
            const frame = stage.querySelector("#bn-frame");
            const shotBtn = stage.querySelector("#bn-shot");
            shotBtn.addEventListener("click", async () => {
              shotBtn.disabled = true;
              try {
                let savedViaCanvas = false;
                if (b.runtime === "swf") {
                  const pngB64 = await requestSwfCanvasPng(frame, 900);
                  if (pngB64) {
                    await ctx.invoke("save_bundle_screenshot_png_b64", {
                      itemId,
                      pngBase64: pngB64,
                      setAsCoverIfMissing: true,
                      onlyIfMissingCover: false,
                    });
                    savedViaCanvas = true;
                  }
                }
                if (!savedViaCanvas) {
                  const r = frame.getBoundingClientRect();
                  await ctx.invoke("capture_bundle_screenshot", {
                    itemId,
                    cropRect: {
                      x: r.left,
                      y: r.top,
                      w: r.width,
                      h: r.height,
                      vw: window.innerWidth,
                      vh: window.innerHeight,
                    },
                    setAsCoverIfMissing: true,
                  });
                }
                const fresh = await ctx.invoke("get_bundle_info", { itemId });
                curBundleInfo = fresh;
                if (ctx.bumpTileCover) ctx.bumpTileCover(itemId);
                const n = (fresh.screenshots || []).length;
                const cntBadge = stage.querySelector("#bn-shot-cnt");
                if (cntBadge) {
                  cntBadge.textContent = String(n);
                  cntBadge.hidden = n === 0;
                }
                ctx.toast("Saved screenshot (" + n + ") — open Details & Cover to AI-tag");
              } catch (err) {
                ctx.toast("Screenshot failed: " + String(err));
              } finally {
                shotBtn.disabled = false;
              }
            });
            stage.querySelector("#bn-reload").addEventListener("click", () => { frame.src = iframeSrc; });
            stage.querySelector("#bn-fs").addEventListener("click", () => {
              const wrap = stage.querySelector(".bundle-embed-wrap");
              if (document.fullscreenElement) document.exitFullscreen();
              else if (wrap && wrap.requestFullscreen) wrap.requestFullscreen();
            });
            stage.querySelector("#bn-stop-embed").addEventListener("click", async () => {
              ctx.invoke("set_bundle_embed_active", { itemId: null }).catch(() => {});
              await refreshBundleCard(false);
            });
            return;
          }

          ctx.invoke("set_bundle_embed_active", { itemId: null }).catch(() => {});
          const entriesSelHtml = b.entries && b.entries.length > 1
            ? '<label class="row" style="gap:8px;font-size:12px"><span class="muted">Entry file:</span><select id="bn-entry-sel" class="sm">' +
                b.entries.map((e) => '<option value="' + esc(e) + '"' + (e === b.entry ? ' selected' : '') + '>' + esc(e) + '</option>').join("") +
              '</select></label>'
            : (b.entry ? '<div class="muted" style="font-size:12px">Entry: <code>' + esc(b.entry) + '</code></div>' : '');

          const primaryBtnHtml = b.runtime === "exe"
            ? (b.running
                ? '<button type="button" id="bn-shot" class="primary" title="Capture game window screenshot (Global hotkey: Ctrl+Shift+F12)">' + (ic.camera || "📷") + ' Screenshot</button>' +
                  '<button type="button" id="bn-stop" class="danger">' + (ic.x || "■") + ' Stop Running App</button>'
                : '<button type="button" id="bn-launch" class="primary">' + (ic.play || "▶") + ' Launch from Vault</button>')
            : '<button type="button" id="bn-play-embed" class="primary">' + (ic.play || "▶") + ' Play in Booru</button>';

          const shotsHtml = shots.length
            ? '<div class="bundle-shots-grid">' +
                shots.map((s) => {
                  const surl = mediaUrl("bundle-shot", s.url_path);
                  return (
                    '<div class="bundle-shot-card" data-shot="' + esc(s.filename) + '">' +
                      '<img src="' + surl + '" alt="" loading="lazy" />' +
                      '<div class="bundle-shot-actions">' +
                        '<button type="button" class="sm bn-shot-cover" title="Use as cover thumbnail">Cover</button>' +
                        '<button type="button" class="sm danger bn-shot-del" title="Delete screenshot">' + (ic.x || "×") + '</button>' +
                      '</div>' +
                    '</div>'
                  );
                }).join("") +
              '</div>'
            : '<div class="muted" style="font-size:12px;padding:8px 2px">No screenshots yet. ' +
                (b.runtime === "exe"
                  ? 'Launch the app and press <kbd>Ctrl+Shift+F12</kbd> (or click <strong>Screenshot</strong>) while playing to capture frames for AI tagging.'
                  : 'Click <strong>Play in Booru</strong> and press <kbd>Ctrl+Shift+F12</kbd> (or click <strong>Screenshot</strong>) to capture frames for AI tagging.') +
              '</div>';

          stage.innerHTML =
            '<div class="bundle-stage-scroll">' +
              '<div class="bundle-card">' +
                '<div class="bundle-cover-wrap"><img class="bundle-cover" src="' + thumbSrc + '" alt="" /></div>' +
                '<div class="bundle-meta">' +
                  '<div class="row" style="gap:8px">' +
                    '<span class="badge accent-soft-badge">' + esc(rtLabel) + '</span>' +
                    (b.running ? '<span class="badge ok-badge">● Running</span>' : '') +
                  '</div>' +
                  '<h2 style="font-size:20px;margin-top:6px">' + esc(b.title) + '</h2>' +
                  '<div class="muted" style="font-size:12.5px">' + b.file_count + ' file' + (b.file_count === 1 ? '' : 's') + ' · ' + fmtBytes(b.total_size) + ' encrypted inside vault</div>' +
                  entriesSelHtml +
                  '<div class="row" style="gap:8px;margin-top:10px;flex-wrap:wrap">' +
                    primaryBtnHtml +
                    '<button type="button" id="bn-cover">Set Cover…</button>' +
                    '<button type="button" id="bn-folder">' + (ic.folder || "") + ' Open Folder</button>' +
                  '</div>' +
                  (b.runtime === "exe"
                    ? '<div class="muted" style="font-size:11.5px;margin-top:8px;line-height:1.45">Streams directly from the encrypted WinFsp mount without extracting to disk. Press <kbd>Ctrl+Shift+F12</kbd> in-game to save screenshots for AI tagging.</div>'
                    : '<div class="muted" style="font-size:11.5px;margin-top:8px;line-height:1.45">Runs directly inside Personal Booru with zero external processes. Press <kbd>Ctrl+Shift+F12</kbd> while playing to save screenshots for AI tagging.</div>') +
                '</div>' +
              '</div>' +
              '<div class="bundle-shots-panel">' +
                '<div class="row-between" style="gap:8px;margin-bottom:8px;flex-wrap:wrap">' +
                  '<div class="row" style="gap:8px">' +
                    '<strong style="font-size:13px">' + (ic.camera || "") + ' Screenshots (' + shots.length + ')</strong>' +
                    '<span class="muted" style="font-size:11.5px">Stored encrypted in vault · Hotkey <kbd>Ctrl+Shift+F12</kbd></span>' +
                  '</div>' +
                  '<button type="button" id="bn-ai-tag" class="sm' + (shots.length ? ' primary' : '') + '"' + (shots.length ? '' : ' disabled title="Capture at least one screenshot first"') + '>' +
                    (ic.sparkles || "✨") + ' AI Tag from Screenshots' +
                  '</button>' +
                '</div>' +
                shotsHtml +
              '</div>' +
            '</div>';

          const playEmbed = stage.querySelector("#bn-play-embed");
          if (playEmbed) playEmbed.addEventListener("click", () => renderBundleStage(b, true));

          const shotExeBtn = stage.querySelector("#bn-shot");
          if (shotExeBtn) {
            shotExeBtn.addEventListener("click", async () => {
              shotExeBtn.disabled = true;
              try {
                await ctx.invoke("capture_bundle_screenshot", { itemId, cropRect: null });
                const fresh = await ctx.invoke("get_bundle_info", { itemId });
                ctx.toast("Saved screenshot of " + b.title + " (" + (fresh.screenshots || []).length + ")");
                renderBundleStage(fresh, false);
              } catch (err) {
                ctx.toast("Screenshot failed: " + String(err));
                shotExeBtn.disabled = false;
              }
            });
          }

          const aiTagBtn = stage.querySelector("#bn-ai-tag");
          if (aiTagBtn) {
            aiTagBtn.addEventListener("click", async () => {
              aiTagBtn.disabled = true;
              try {
                await ctx.invoke("start_item_job", { kind: "tag", itemId });
                ctx.toast("AI-tagging " + b.title + " from " + shots.length + " screenshot" + (shots.length === 1 ? "" : "s") + "…");
              } catch (err) {
                ctx.toast(String(err));
                aiTagBtn.disabled = false;
              }
            });
          }

          stage.querySelectorAll(".bundle-shot-card").forEach((card) => {
            const fname = card.dataset.shot;
            const img = card.querySelector("img");
            if (img) {
              img.addEventListener("click", () => {
                const surl = mediaUrl("bundle-shot", it.sha256 + "/" + fname);
                ctx.showModal(
                  (b.title || "Game") + " · Screenshot",
                  '<div style="display:flex;justify-content:center;align-items:center;background:#080a0f;border-radius:6px;padding:6px;max-height:72vh">' +
                    '<img src="' + surl + '" style="max-width:100%;max-height:68vh;object-fit:contain;border-radius:4px" alt="" />' +
                  '</div>',
                  '<button type="button" id="m-shot-cover">Set as Cover</button>' +
                  '<button type="button" id="m-shot-del" class="danger">Delete</button>' +
                  '<button type="button" class="primary modal-x">Close</button>',
                  (box) => {
                    box.querySelector("#m-shot-cover").addEventListener("click", async () => {
                      await ctx.invoke("set_bundle_cover_from_screenshot", { itemId, filename: fname });
                      if (ctx.bumpTileCover) ctx.bumpTileCover(itemId);
                      ctx.closeModal();
                      ctx.toast("Updated cover thumbnail");
                      refreshBundleCard(false);
                    });
                    box.querySelector("#m-shot-del").addEventListener("click", async () => {
                      await ctx.invoke("delete_bundle_screenshot", { itemId, filename: fname });
                      ctx.closeModal();
                      ctx.toast("Deleted screenshot");
                      refreshBundleCard(false);
                    });
                  }
                );
              });
            }
            const covBtn = card.querySelector(".bn-shot-cover");
            if (covBtn) {
              covBtn.addEventListener("click", async (ev) => {
                ev.stopPropagation();
                try {
                  await ctx.invoke("set_bundle_cover_from_screenshot", { itemId, filename: fname });
                  if (ctx.bumpTileCover) ctx.bumpTileCover(itemId);
                  ctx.toast("Updated cover thumbnail");
                  refreshBundleCard(false);
                } catch (err) { ctx.toast(String(err)); }
              });
            }
            const delBtn = card.querySelector(".bn-shot-del");
            if (delBtn) {
              delBtn.addEventListener("click", async (ev) => {
                ev.stopPropagation();
                try {
                  await ctx.invoke("delete_bundle_screenshot", { itemId, filename: fname });
                  ctx.toast("Deleted screenshot");
                  refreshBundleCard(false);
                } catch (err) { ctx.toast(String(err)); }
              });
            }
          });

          const launchBtn = stage.querySelector("#bn-launch");
          if (launchBtn) {
            launchBtn.addEventListener("click", async () => {
              launchBtn.disabled = true;
              try {
                await ctx.invoke("launch_bundle", { itemId });
                ctx.toast("Launched " + b.title + " — press Ctrl+Shift+F12 to capture screenshots");
                const fresh = await ctx.invoke("get_bundle_info", { itemId });
                renderBundleStage(fresh, false);
                pollRunning();
              } catch (err) {
                ctx.toast(String(err));
                launchBtn.disabled = false;
              }
            });
          }
          const stopBtn = stage.querySelector("#bn-stop");
          if (stopBtn) {
            stopBtn.addEventListener("click", async () => {
              await ctx.invoke("stop_bundle", { itemId });
              ctx.toast("Stopped " + b.title);
              const fresh = await ctx.invoke("get_bundle_info", { itemId });
              renderBundleStage(fresh, false);
            });
          }
          const folderBtn = stage.querySelector("#bn-folder");
          if (folderBtn) {
            folderBtn.addEventListener("click", async () => {
              try { await ctx.invoke("open_bundle_folder", { itemId }); } catch (err) { ctx.toast(String(err)); }
            });
          }
          const coverBtn = stage.querySelector("#bn-cover");
          if (coverBtn) {
            coverBtn.addEventListener("click", async () => {
              try {
                const ok = await ctx.invoke("set_bundle_cover_dialog", { itemId });
                if (ok) {
                  if (ctx.bumpTileCover) ctx.bumpTileCover(itemId);
                  ctx.toast("Updated cover image");
                  refreshBundleCard(false);
                }
              } catch (err) {
                ctx.toast(String(err));
              }
            });
          }
          const entrySel = stage.querySelector("#bn-entry-sel");
          if (entrySel) {
            entrySel.addEventListener("change", async () => {
              try {
                const updated = await ctx.invoke("set_bundle_entry", { itemId, entry: entrySel.value });
                ctx.toast("Entry set to " + updated.entry);
                renderBundleStage(updated, false);
              } catch (err) {
                ctx.toast(String(err));
              }
            });
          }
        }
        function pollRunning() {
          setTimeout(async () => {
            if (!stage.isConnected || ctx.state.pageName !== "item" || ctx.state.itemId !== itemId) return;
            try {
              const fresh = await ctx.invoke("get_bundle_info", { itemId });
              if (!fresh.running) {
                renderBundleStage(fresh, false);
              } else {
                pollRunning();
              }
            } catch (_) {}
          }, 2000);
        }
        const autoStartEmbed = !!(bundleInfo && bundleInfo.runtime === "swf");
        renderBundleStage(bundleInfo, autoStartEmbed);
        if (bundleInfo && bundleInfo.running) pollRunning();
      } else if (usePlayer) {
        window.LBPlayer.mount(stage, detail, ctx.prefs, {
          onPrefPatch: (p) => ctx.savePrefsPatch(p),
          onNext: () => { if (hasNext) { ctx.state.itemId = ctx.state.lastResults[idx + 1]; ctx.render("item"); } },
          onSetLoop: (a, b) => ctx.invoke("set_loop", { itemId, a, b }),
          onClearLoop: () => ctx.invoke("clear_loop", { itemId }),
          onRotate: (deg) => ctx.invoke("set_rotation", { itemId, deg }),
          onAddBookmark: async (t, label) => await ctx.invoke("add_bookmark", { itemId, t, label }),
          onDeleteBookmark: async (id) => { await ctx.invoke("delete_bookmark", { bookmarkId: id }); },
          onSaveFrame: async (pngB64, t) => {
            await ctx.invoke("save_frame_inside_container", { itemId, pngBase64: pngB64, t });
            ctx.toast("Frame captured & queued for tagging");
          },
          onToast: (m) => ctx.toast(m),
          onShowInfo: showInfoModal,
          onShowShortcuts: () => ctx.showShortcutsModal(),
        }, {
          isGif: isGifAnim,
          mimeType: /\.webp$/i.test(it.path) ? "image/webp" : (/\.apng$/i.test(it.path) ? "image/png" : "image/gif"),
          onSingleFrameFallback: () => {
            imgViewer = mountImageViewer(stage, mediaUrl("file", it.path), curRot, ic);
          },
        });
      } else {
        imgViewer = mountImageViewer(stage, mediaUrl("file", it.path), curRot, ic);
      }
    },

    async renderFolders(ctx) {
      const root = ctx.pageRoot;
      const ic = ctx.icons || {};
      const folders = await ctx.invoke("list_folders");
      if (ctx.isRenderStale && ctx.isRenderStale()) return;
      root.innerHTML =
        '<div class="card page-header">' +
          '<div class="row-between">' +
            '<div><h2>Folders</h2><div class="muted" style="font-size:12px">Click any collection to browse it, or organize automatically with search rules.</div></div>' +
            '<button id="fl-new-btn" class="primary">+ New Folder</button>' +
          '</div>' +
        '</div>' +
        '<div id="fl-list" class="folder-grid"></div>';

      root.querySelector("#fl-new-btn").addEventListener("click", () => {
        ctx.showModal(
          "New Folder",
          '<form id="m-new-fl-form" class="col" style="gap:10px">' +
            '<label class="col" style="gap:4px"><span class="muted" style="font-size:12px">Folder name</span><input id="m-fl-name" type="text" maxlength="64" placeholder="e.g. Wallpapers" required /></label>' +
            '<label class="col" style="gap:4px"><span class="muted" style="font-size:12px">Auto-add rule (optional)</span><input id="m-fl-rule" type="text" placeholder="e.g. media:2d scenery -night" /></label>' +
          '</form>',
          '<button type="button" class="modal-x">Cancel</button><button id="m-fl-save" class="primary">Create Folder</button>',
          (box) => {
            const nameIn = box.querySelector("#m-fl-name");
            const ruleIn = box.querySelector("#m-fl-rule");
            setTimeout(() => nameIn.focus(), 30);
            const submit = async () => {
              try {
                await ctx.invoke("create_folder", { name: nameIn.value, rule: ruleIn.value });
                ctx.closeModal();
                ctx.render("folders");
              } catch (err) {
                ctx.toast(String(err));
              }
            };
            box.querySelector("#m-new-fl-form").addEventListener("submit", (e) => { e.preventDefault(); submit(); });
            box.querySelector("#m-fl-save").addEventListener("click", submit);
          }
        );
      });

      const list = root.querySelector("#fl-list");
      for (const fl of folders) {
        const card = document.createElement("div");
        card.className = "folder-card";
        const shas = fl.preview_shas || [];
        const paths = fl.preview_paths || [];
        let mosaicHtml = '<div class="mosaic-empty">' + (ic.folder || "") + '</div>';
        if (shas.length > 0) {
          mosaicHtml = shas.slice(0, 4).map((s, idx) => '<img loading="lazy" data-fb-idx="' + idx + '" src="' + mediaUrl("thumb", s + ".jpg") + '" alt="" />').join("");
        }
        const mosaicCls = shas.length === 1 ? " single" : (shas.length === 2 ? " pair" : "");
        card.innerHTML =
          '<div class="folder-mosaic' + mosaicCls + '">' + mosaicHtml + '</div>' +
          '<div class="folder-info">' +
            '<div class="row-between" style="flex-wrap:nowrap">' +
              '<strong style="font-size:14px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">' + esc(fl.name) + '</strong>' +
              '<div class="row" style="gap:5px;flex-shrink:0">' +
                (!fl.builtin
                  ? '<div class="folder-card-actions">' +
                      '<button class="sm icon-btn ghost fl-rule-btn" title="' + (fl.rule ? "Edit auto-add rule" : "Add auto-add rule") + '">' + (ic.sliders || "⚙") + '</button>' +
                      '<button class="sm icon-btn ghost fl-ren" title="Rename folder">' + (ic.edit || "✎") + '</button>' +
                      '<button class="sm icon-btn danger fl-del" title="Delete folder">' + (ic.trash || "×") + '</button>' +
                    '</div>'
                  : '') +
                '<span class="badge muted-badge">' + fl.count + '</span>' +
              '</div>' +
            '</div>' +
            (fl.rule
              ? '<div class="muted" style="font-size:12px;margin-top:5px">Rule: <code>' + esc(fl.rule) + '</code></div>'
              : '<div class="muted" style="font-size:12px;margin-top:5px">' + (fl.builtin ? "Built-in favourites collection" : "Manual collection") + '</div>') +
          '</div>';

        card.querySelectorAll(".folder-mosaic img").forEach((im) => {
          const pIdx = parseInt(im.dataset.fbIdx || "0", 10);
          const fbPath = paths[pIdx] || "";
          im.addEventListener("error", () => {
            if (!im.dataset.fbUsed && fbPath) {
              im.dataset.fbUsed = "1";
              im.src = mediaUrl("file", fbPath);
            } else {
              im.style.display = "none";
            }
          });
        });
        card.addEventListener("click", (e) => {
          if (e.target.closest("button")) return;
          ctx.state.query = formatFolderToken(fl.name);
          ctx.state.page = 0;
          ctx.render("library");
        });
        if (!fl.builtin) {
          card.querySelector(".fl-rule-btn").addEventListener("click", () => {
            ctx.showModal(
              "Auto-add rule — " + (fl.name || ""),
              '<form id="m-rule-form">' +
                '<p class="muted" style="margin:0 0 10px;font-size:12.5px">Matching items are added automatically (including existing items). Removing an item manually stays sticky.</p>' +
                '<input id="m-rule" type="text" value="' + esc(fl.rule) + '" placeholder="e.g. media:2d scenery -night" style="width:100%" />' +
              '</form>',
              '<button type="button" class="modal-x">Cancel</button><button id="m-rule-save" class="primary">Save Rule</button>',
              (box) => {
                const inp = box.querySelector("#m-rule");
                setTimeout(() => inp.focus(), 30);
                const save = async () => {
                  try {
                    await ctx.invoke("set_folder_rule", { folderId: fl.id, rule: inp.value });
                    ctx.closeModal();
                    ctx.render("folders");
                  } catch (err) {
                    ctx.toast(String(err));
                  }
                };
                box.querySelector("#m-rule-form").addEventListener("submit", (e) => { e.preventDefault(); save(); });
                box.querySelector("#m-rule-save").addEventListener("click", save);
              }
            );
          });
          card.querySelector(".fl-ren").addEventListener("click", () => {
            ctx.showModal(
              "Rename Folder",
              '<form id="m-ren-form"><input id="m-ren" type="text" value="' + esc(fl.name) + '" maxlength="64" style="width:100%" required /></form>',
              '<button type="button" class="modal-x">Cancel</button><button id="m-ren-save" class="primary">Rename</button>',
              (box) => {
                const inp = box.querySelector("#m-ren");
                setTimeout(() => { inp.focus(); inp.select(); }, 30);
                const save = async () => {
                  try {
                    await ctx.invoke("rename_folder", { folderId: fl.id, newName: inp.value });
                    ctx.closeModal();
                    ctx.render("folders");
                  } catch (err) {
                    ctx.toast(String(err));
                  }
                };
                box.querySelector("#m-ren-form").addEventListener("submit", (e) => { e.preventDefault(); save(); });
                box.querySelector("#m-ren-save").addEventListener("click", save);
              }
            );
          });
          card.querySelector(".fl-del").addEventListener("click", () => {
            ctx.showModal(
              "Delete Folder",
              '<p style="margin:0">Delete folder <strong>' + esc(fl.name) + '</strong>? Your media files inside the vault are not affected.</p>',
              '<button type="button" class="modal-x">Cancel</button><button id="m-del-ok" class="danger">Delete Folder</button>',
              (box) => {
                box.querySelector("#m-del-ok").addEventListener("click", async () => {
                  ctx.closeModal();
                  await ctx.invoke("delete_folder", { folderId: fl.id });
                  ctx.toast("Deleted folder " + fl.name);
                  ctx.render("folders");
                });
              }
            );
          });
        }
        list.appendChild(card);
      }
    },

    updateTaggerLive(ctx, snap, refreshRecent) {
      const root = ctx.pageRoot;
      const fmtElapsed = (ms) => {
        const s = Math.max(0, Math.round((ms || 0) / 1000));
        if (s < 60) return s + "s";
        const m = Math.floor(s / 60);
        const rem = s % 60;
        return m + "m " + (rem < 10 ? "0" : "") + rem + "s";
      };
      const overallKnown = snap.overall_total > 0;
      const overallPct = overallKnown ? Math.min(100, Math.round((snap.overall_done / snap.overall_total) * 100)) : 0;
      const itemKnown = snap.file_total > 0;
      const itemPct = itemKnown ? Math.min(100, Math.round((snap.file_done / snap.file_total) * 100)) : 0;
      const ovUnit = snap.overall_unit || (snap.job_kind === "chapter" ? "videos" : (snap.job_kind === "dupes" ? "phases" : "files"));
      const fileUnit = snap.file_unit || "frames";

      let etaTxt = "";
      if (snap.running && overallKnown && snap.overall_done > 0 && snap.elapsed_ms > 1500) {
        const ratePerMin = (snap.overall_done / snap.elapsed_ms) * 60000;
        const rateStr = ratePerMin >= 10 ? Math.round(ratePerMin) : ratePerMin.toFixed(1);
        etaTxt = " · " + rateStr + "/min";
        if (snap.overall_done < snap.overall_total) {
          const msPer = snap.elapsed_ms / snap.overall_done;
          const remMs = msPer * (snap.overall_total - snap.overall_done);
          etaTxt += " · ~" + fmtElapsed(remMs) + " left";
        }
      }

      const setTxt = (el, val) => { if (el && el.textContent !== val) el.textContent = val; };
      setTxt(root.querySelector("#tj-stage-txt"), snap.stage || (snap.running ? "Working…" : "Ready to tag new files"));
      const dtEl = root.querySelector("#tj-detail-txt");
      if (dtEl) {
        const waitInfo = snap.wait_cause ? ("Waiting (" + snap.wait_cause + ") · ") : "";
        setTxt(dtEl, waitInfo + (snap.detail || (snap.running ? "Working in background…" : "Select an action above to run AI tagging, video chaptering, or duplicate scanning.")));
      }

      setTxt(
        root.querySelector("#tj-ov-lbl"),
        overallKnown
          ? ("Overall · " + snap.overall_done + " / " + snap.overall_total + " " + ovUnit)
          : (snap.running ? "Overall · Preparing…" : "Overall (0 / 0)")
      );
      setTxt(
        root.querySelector("#tj-ov-pct"),
        overallKnown
          ? (overallPct + "%" + etaTxt)
          : (snap.running ? "Working…" : "0%")
      );
      const ovBar = root.querySelector("#tj-ov-bar");
      if (ovBar) {
        const indet = !!(snap.running && !overallKnown);
        ovBar.classList.toggle("indeterminate", indet);
        const w = overallPct + "%";
        if (!indet && ovBar.style.width !== w) ovBar.style.width = w;
      }

      const curLbl = root.querySelector("#tj-cur-lbl");
      if (curLbl) {
        const curName = snap.current_rel ? baseName(snap.current_rel) : "—";
        setTxt(
          curLbl,
          "Current: " + curName +
          (snap.current_kind ? " [" + snap.current_kind + "]" : "") +
          (itemKnown ? (" · " + snap.file_done + " / " + snap.file_total + " " + fileUnit) : (snap.running ? " · Loading / preparing…" : ""))
        );
      }
      setTxt(
        root.querySelector("#tj-cur-pct"),
        itemKnown ? (itemPct + "%") : (snap.running ? "Active…" : "")
      );
      const curBar = root.querySelector("#tj-cur-bar");
      if (curBar) {
        const indet = !!(snap.running && !itemKnown);
        curBar.classList.toggle("indeterminate", indet);
        const w = itemPct + "%";
        if (!indet && curBar.style.width !== w) curBar.style.width = w;
      }

      const errEl = root.querySelector("#tj-c-errors");
      const unrFloor = errEl ? parseInt(errEl.dataset.unrCount || "0", 10) : 0;
      const untEl = root.querySelector("#tj-c-untagged");
      if (untEl && snap.job_kind === "tag") {
        if (snap.overall_total > 0) {
          untEl.textContent = Math.max(0, snap.overall_total - snap.overall_done).toLocaleString();
        } else if (untEl.dataset.initUntagged != null && untEl.dataset.initUntagged !== "") {
          const initU = parseInt(untEl.dataset.initUntagged || "0", 10);
          const rem = Math.max(0, initU - Number((snap.counters && snap.counters.scanned) || 0));
          untEl.textContent = rem.toLocaleString();
        }
      }
      const map = {
        scanned: snap.counters.scanned,
        errors: Math.max(snap.counters.errors, unrFloor),
        set_aside: snap.counters.set_aside,
        elapsed: fmtElapsed(snap.elapsed_ms),
      };
      for (const [k, v] of Object.entries(map)) {
        const el = root.querySelector('#tj-c-' + k);
        if (el) el.textContent = String(v);
      }
      if (refreshRecent && snap.recent_item_ids && snap.recent_item_ids.length) {
        const recBox = root.querySelector("#tj-recent");
        const recCnt = root.querySelector("#tj-recent-cnt");
        if (recBox) {
          ctx.invoke("get_items_summary", { itemIds: snap.recent_item_ids.slice(0, 12) })
            .then((recItems) => {
              if (!document.body.contains(recBox)) return;
              recBox.innerHTML = "";
              if (recCnt) recCnt.textContent = recItems.length + " shown";
              const frag = document.createDocumentFragment();
              for (const it of recItems) frag.appendChild(createTileEl(ctx, it));
              recBox.appendChild(frag);
            })
            .catch(() => {});
        }
      }
      const subEl = root.querySelector("#tj-telemetry");
      if (subEl) {
        subEl.textContent =
          snap.counters.skipped + " already tagged · " +
          snap.counters.videos + " videos · " +
          snap.counters.frames_scored + " frames scored · " +
          snap.counters.hashed + " hashed";
      }
      const logBox = root.querySelector("#tj-log");
      if (logBox && Array.isArray(snap.activity_log)) {
        const lines = snap.activity_log;
        if (lines.length) {
          const rawKey = lines.join("\n");
          if (logBox.dataset.lastLogKey !== rawKey) {
            logBox.dataset.lastLogKey = rawKey;
            logBox.innerHTML = lines.map((ln) => '<div class="tj-log-line">' + esc(ln) + '</div>').join("");
            logBox.scrollTop = logBox.scrollHeight;
          }
          const wrap = root.querySelector("#tj-log-wrap");
          if (wrap) wrap.hidden = false;
        }
      }
    },

    async renderTagger(ctx) {
      const root = ctx.pageRoot;
      const snap = await ctx.invoke("get_job_status");
      if (ctx.isRenderStale && ctx.isRenderStale()) return;
      // ALWAYS paint Tagger instantaneously from pure RAM (`get_job_status`) so tab switching
      // never blocks behind imports or SQLite/WinFsp queries — hydrate untagged & unreadable async!
      const untagged = { total_indexed: 0, untagged_indexed: 0, unindexed_files: 0, total_untagged: 0 };
      const unreadable = [];
      const fmtElapsed = (ms) => {
        const s = Math.max(0, Math.round((ms || 0) / 1000));
        if (s < 60) return s + "s";
        const m = Math.floor(s / 60);
        const rem = s % 60;
        if (m >= 60) {
          const h = Math.floor(m / 60);
          return h + "h " + (m % 60) + "m";
        }
        return m + "m " + (rem < 10 ? "0" : "") + rem + "s";
      };
      const overallKnown = snap.overall_total > 0;
      const overallPct = overallKnown ? Math.min(100, Math.round((snap.overall_done / snap.overall_total) * 100)) : 0;
      const itemKnown = snap.file_total > 0;
      const itemPct = itemKnown ? Math.min(100, Math.round((snap.file_done / snap.file_total) * 100)) : 0;
      const ovUnit = snap.overall_unit || (snap.job_kind === "chapter" ? "videos" : (snap.job_kind === "dupes" ? "phases" : "files"));
      const fileUnit = snap.file_unit || "frames";
      const isDone = !snap.running && snap.last_outcome === "ok" && (snap.overall_total > 0 || snap.elapsed_ms > 0);
      const isStopped = !snap.running && snap.last_outcome === "stopped";
      const isError = !snap.running && snap.last_outcome === "error";
      const statusBadge = snap.running
        ? '<span class="badge">Running</span>'
        : isError
          ? '<span class="badge danger-badge">Error</span>'
          : isDone
            ? '<span class="badge ok-badge">✓ Completed</span>'
            : isStopped
              ? '<span class="badge warn-badge">Paused / Stopped</span>'
              : '<span class="badge muted-badge">Idle</span>';
      const ovIndet = snap.running && !overallKnown;
      const curIndet = snap.running && !itemKnown;
      const logLines = Array.isArray(snap.activity_log) ? snap.activity_log : [];
      const remUntagged = snap.running
        ? (snap.job_kind === "tag" && snap.overall_total > 0 ? Math.max(0, snap.overall_total - snap.overall_done) : null)
        : null;
      const untaggedDisplay = remUntagged == null ? "…" : remUntagged.toLocaleString();
      const untaggedInitAttr = remUntagged == null ? "" : String(remUntagged);
      const unrList = Array.isArray(unreadable) ? unreadable : [];
      const classifyUnreadable = (errStr) => {
        const low = String(errStr || "").toLowerCase();
        if (low.includes("unsupported") || low.includes("unrecognized") || low.includes("format")) {
          return { label: "Unsupported format", cls: "warn-badge" };
        }
        if (low.includes("empty") || low.includes("0-byte") || low.includes("zero byte")) {
          return { label: "Empty file", cls: "warn-badge" };
        }
        if (low.includes("corrupt") || low.includes("decode") || low.includes("invalid") || low.includes("ffprobe") || low.includes("pil")) {
          return { label: "Corrupted media", cls: "danger-badge" };
        }
        return { label: "Read error", cls: "danger-badge" };
      };
      const tagBtnLabel = isStopped && remUntagged > 0
        ? ("Resume Tagging (" + remUntagged.toLocaleString() + " left)")
        : remUntagged > 0
          ? ("Tag All Untagged (" + remUntagged.toLocaleString() + ")")
          : "Tag All Untagged";

      root.innerHTML =
        '<div class="card">' +
          '<div class="row-between" style="flex-wrap:wrap;gap:8px">' +
            '<div class="row"><h2>AI Tagger</h2>' + statusBadge + '</div>' +
            '<div class="row" style="flex-wrap:wrap">' +
              '<button id="tj-tag" class="primary" ' + (snap.running ? "disabled" : "") + '>' + esc(tagBtnLabel) + '</button>' +
              '<button id="tj-chap" ' + (snap.running ? "disabled" : "") + '>Chapter Videos</button>' +
              '<button id="tj-dupes" ' + (snap.running ? "disabled" : "") + '>Scan for Duplicates</button>' +
              (snap.running && snap.stoppable ? '<button id="tj-stop" class="danger" title="Safely stops after the current batch — all completed progress is saved and resumable">Stop (saves progress)</button>' : '') +
            '</div>' +
          '</div>' +
          '<div class="tj-status-box ' + (snap.running ? "running" : "") + '">' +
            '<div class="tj-status-head">' +
              (snap.running ? '<span class="pulse-dot"></span>' : '') +
              '<span id="tj-stage-txt">' + esc(snap.stage || (remUntagged > 0 ? (remUntagged.toLocaleString() + " untagged file" + (remUntagged === 1 ? "" : "s") + " ready") : "All files tagged")) + '</span>' +
            '</div>' +
            '<div id="tj-detail-txt" class="tj-status-detail">' +
              esc(snap.detail || (snap.running
                ? "Working in background — progress is checkpointed after every batch so you can safely stop and resume anytime."
                : (isStopped && remUntagged > 0
                    ? ("Paused with " + remUntagged.toLocaleString() + " untagged file" + (remUntagged === 1 ? "" : "s") + " remaining. Click Resume Tagging to pick up right where you left off.")
                    : "Tagging saves after every GPU batch — interrupting, locking, or closing the app never loses completed work."))) +
            '</div>' +
          '</div>' +
          '<div class="tj-prog-row">' +
            '<span id="tj-ov-lbl">' + (overallKnown ? ("Overall · " + snap.overall_done + " / " + snap.overall_total + " " + esc(ovUnit)) : (snap.running ? "Overall · Preparing…" : "Overall (0 / 0)")) + '</span>' +
            '<span id="tj-ov-pct" class="tj-prog-pct">' + (overallKnown ? (overallPct + "%") : (snap.running ? "Working…" : "0%")) + '</span>' +
          '</div>' +
          '<div class="progress-bar" style="margin:4px 0 10px"><div id="tj-ov-bar" class="progress-fill ' + (isDone ? "done" : "") + (ovIndet ? " indeterminate" : "") + '" style="width:' + overallPct + '%"></div></div>' +
          (snap.running
            ? '<div class="tj-prog-row">' +
                '<span id="tj-cur-lbl">Current: ' + esc(snap.current_rel ? baseName(snap.current_rel) : "—") + (snap.current_kind ? " [" + esc(snap.current_kind) + "]" : "") + (itemKnown ? (" · " + snap.file_done + " / " + snap.file_total + " " + esc(fileUnit)) : " · Loading / preparing…") + '</span>' +
                '<span id="tj-cur-pct" class="tj-prog-pct">' + (itemKnown ? (itemPct + "%") : "Active…") + '</span>' +
              '</div>' +
              '<div class="progress-bar" style="margin-top:4px"><div id="tj-cur-bar" class="progress-fill' + (curIndet ? " indeterminate" : "") + '" style="width:' + itemPct + '%"></div></div>'
            : '') +
          '<div class="counters-grid">' +
            '<div class="counter-box"><div id="tj-c-scanned" class="num">' + snap.counters.scanned + '</div><div class="lbl">Processed</div></div>' +
            '<div class="counter-box"><div id="tj-c-untagged" class="num" data-init-untagged="' + untaggedInitAttr + '">' + untaggedDisplay + '</div><div class="lbl">Untagged</div></div>' +
            '<div class="counter-box clickable" id="tj-aside-box" title="Review or restore set-aside duplicates">' +
              '<div id="tj-c-set_aside" class="num">' + snap.counters.set_aside + '</div>' +
              '<div class="lbl" style="color:var(--accent-hover)">Set aside ↗</div>' +
            '</div>' +
            '<div class="counter-box' + (unrList.length ? ' clickable' : '') + '" id="tj-err-box" title="' + (unrList.length ? 'Jump to skipped & unreadable files' : 'Errors in current job') + '">' +
              '<div id="tj-c-errors" class="num" data-unr-count="' + unrList.length + '">' + Math.max(snap.counters.errors, unrList.length) + '</div>' +
              '<div class="lbl"' + (unrList.length ? ' style="color:#f6cf7f"' : '') + '>' + (unrList.length ? 'Skipped / Errors ↓' : 'Errors') + '</div>' +
            '</div>' +
            '<div class="counter-box"><div id="tj-c-elapsed" class="num">' + fmtElapsed(snap.elapsed_ms) + '</div><div class="lbl">Elapsed</div></div>' +
          '</div>' +
          '<div id="tj-telemetry" class="muted" style="font-size:12px;margin-top:10px">' +
            snap.counters.skipped + ' already tagged · ' +
            snap.counters.videos + ' videos · ' +
            snap.counters.frames_scored + ' frames scored · ' +
            snap.counters.hashed + ' hashed' +
          '</div>' +
          '<div id="tj-log-wrap" class="tj-activity-wrap"' + (logLines.length ? '' : ' hidden') + '>' +
            '<div class="muted" style="font-size:11.5px;font-weight:600;text-transform:uppercase;letter-spacing:0.04em">Activity Log</div>' +
            '<div id="tj-log" class="tj-activity-log">' +
              logLines.map((ln) => '<div class="tj-log-line">' + esc(ln) + '</div>').join("") +
            '</div>' +
          '</div>' +
        '</div>' +
        '<div class="card" id="tj-unreadable-card" hidden>' +
          '<div class="row-between" style="flex-wrap:wrap;gap:8px;margin-bottom:10px">' +
            '<div>' +
              '<div class="row" style="gap:8px"><h3>Skipped &amp; Unreadable Files</h3><span id="tj-unr-badge" class="badge warn-badge">0</span></div>' +
              '<div class="muted" style="font-size:12px;margin-top:2px">Safely skipped without crashing. Originals are never deleted, even in Move mode.</div>' +
            '</div>' +
            '<button type="button" id="tj-unr-clear-all" class="sm danger">Clear All</button>' +
          '</div>' +
          '<div id="tj-unr-list" class="col" style="gap:6px;max-height:320px;overflow-y:auto"></div>' +
        '</div>' +
        '<div class="card"><div class="row-between"><h3>Recently Finished</h3><span id="tj-recent-cnt" class="muted" style="font-size:12px"></span></div><div id="tj-recent" class="recent-grid" style="margin-top:10px"></div></div>';

      root.querySelector("#tj-tag").addEventListener("click", () => ctx.startJob("tag"));
      root.querySelector("#tj-chap").addEventListener("click", () => ctx.startJob("chapter"));
      root.querySelector("#tj-dupes").addEventListener("click", () => ctx.startJob("dupes"));
      const stopBtn = root.querySelector("#tj-stop");
      if (stopBtn) stopBtn.addEventListener("click", () => ctx.invoke("stop_job"));

      root.querySelector("#tj-aside-box").addEventListener("click", () => {
        ctx.state.similarTab = "aside";
        ctx.render("similar");
      });

      const errBox = root.querySelector("#tj-err-box");
      const unrCard = root.querySelector("#tj-unreadable-card");
      const unrBadge = root.querySelector("#tj-unr-badge");
      const unrListEl = root.querySelector("#tj-unr-list");
      const unrClearAll = root.querySelector("#tj-unr-clear-all");
      if (errBox) {
        errBox.addEventListener("click", () => {
          if (unrCard && !unrCard.hidden) unrCard.scrollIntoView({ behavior: "smooth", block: "start" });
        });
      }
      if (unrClearAll) {
        unrClearAll.addEventListener("click", async () => {
          try {
            await ctx.invoke("clear_all_unreadable");
            ctx.toast("Cleared skipped & unreadable file list");
            ctx.render("tagger");
          } catch (err) {
            ctx.toast(String(err));
          }
        });
      }

      // Hydrate untagged count & unreadable files asynchronously after the page is already painted!
      if (!snap.running) {
        ctx.invoke("get_untagged_stats").then((uStats) => {
          if (ctx.isRenderStale && ctx.isRenderStale()) return;
          const cnt = Number((uStats && uStats.total_untagged) || 0);
          const uEl = root.querySelector("#tj-c-untagged");
          if (uEl) {
            uEl.dataset.initUntagged = String(cnt);
            uEl.textContent = cnt.toLocaleString();
          }
          const tBtn = root.querySelector("#tj-tag");
          if (tBtn) {
            tBtn.textContent = isStopped && cnt > 0
              ? ("Resume Tagging (" + cnt.toLocaleString() + " left)")
              : cnt > 0
                ? ("Tag All Untagged (" + cnt.toLocaleString() + ")")
                : "Tag All Untagged";
          }
          const stEl = root.querySelector("#tj-stage-txt");
          if (stEl && !snap.stage) {
            stEl.textContent = cnt > 0 ? (cnt.toLocaleString() + " untagged file" + (cnt === 1 ? "" : "s") + " ready") : "All files tagged";
          }
        }).catch(() => {});

        ctx.invoke("list_unreadable").then((list) => {
          if (ctx.isRenderStale && ctx.isRenderStale()) return;
          const arr = Array.isArray(list) ? list : [];
          if (!arr.length || !unrListEl || !unrCard) return;
          unrCard.hidden = false;
          if (unrBadge) unrBadge.textContent = String(arr.length);
          const errEl = root.querySelector("#tj-c-errors");
          if (errEl) {
            errEl.dataset.unrCount = String(arr.length);
            errEl.textContent = String(Math.max(snap.counters.errors, arr.length));
          }
          if (errBox) {
            errBox.classList.add("clickable");
            const lbl = errBox.querySelector(".lbl");
            if (lbl) { lbl.textContent = "Skipped / Errors ↓"; lbl.style.color = "#f6cf7f"; }
          }
          unrListEl.innerHTML = "";
          for (const u of arr) {
            const info = classifyUnreadable(u.error);
            const fn = baseName(u.path);
            const slashIdx = Math.max(String(u.path || "").lastIndexOf("/"), String(u.path || "").lastIndexOf("\\"));
            const dirPart = slashIdx > 0 ? String(u.path).slice(0, slashIdx) : "";
            const isExternalPath = /^[a-zA-Z]:[\\/]/.test(String(u.path || "")) || String(u.path || "").startsWith("\\\\") || String(u.path || "").startsWith("/");
            const row = document.createElement("div");
            row.className = "unr-row";
            row.innerHTML =
              '<div style="min-width:0;flex:1">' +
                '<div class="row" style="gap:6px;flex-wrap:wrap">' +
                  '<span class="badge ' + info.cls + '">' + esc(info.label) + '</span>' +
                  '<strong style="font-size:12.5px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;max-width:340px" title="' + esc(u.path) + '">' + esc(fn) + '</strong>' +
                  '<span class="muted" style="font-size:11.5px">' + fmtBytes(u.size) + '</span>' +
                '</div>' +
                '<div class="muted" style="font-size:11.5px;margin-top:2px;word-break:break-word">' + esc(u.error || "Could not read file") + '</div>' +
                (dirPart ? '<div class="muted" style="font-size:11px;opacity:0.75;overflow:hidden;text-overflow:ellipsis;white-space:nowrap" title="' + esc(dirPart) + '">' + esc(dirPart) + '</div>' : '') +
              '</div>' +
              '<div class="row" style="gap:6px;flex-shrink:0">' +
                '<button type="button" class="sm unr-retry" title="' + (isExternalPath ? 'Retry importing this file' : 'Clear error and retry tagging') + '">Retry</button>' +
                '<button type="button" class="sm ghost unr-dismiss" title="Dismiss from list">Dismiss</button>' +
              '</div>';
            row.querySelector(".unr-retry").addEventListener("click", async () => {
              try {
                await ctx.invoke("dismiss_unreadable", { path: u.path });
                if (isExternalPath) {
                  const n = await ctx.invoke("add_paths", { paths: [u.path], moveFiles: false });
                  ctx.toast(n > 0 ? ("Imported " + fn) : ("File still could not be imported — see skipped list"));
                } else {
                  await ctx.startJob("tag");
                  return;
                }
                ctx.render("tagger");
              } catch (err) {
                ctx.toast(String(err));
                ctx.render("tagger");
              }
            });
            row.querySelector(".unr-dismiss").addEventListener("click", async () => {
              try {
                await ctx.invoke("dismiss_unreadable", { path: u.path });
                ctx.render("tagger");
              } catch (err) {
                ctx.toast(String(err));
              }
            });
            unrListEl.appendChild(row);
          }
        }).catch(() => {});
      }

      const recentBox = root.querySelector("#tj-recent");
      const ids = (snap.recent_item_ids || []).slice(0, 10);
      if (ids.length) {
        try {
          const items = await ctx.invoke("get_items_summary", { itemIds: ids });
          const rc = root.querySelector("#tj-recent-cnt");
          if (rc) rc.textContent = "Showing " + items.length + (snap.counters.scanned > items.length ? (" of " + snap.counters.scanned) : "");
          for (const it of items) {
            recentBox.appendChild(createTileEl(ctx, it));
          }
        } catch (_) {}
      } else {
        recentBox.innerHTML = '<div class="muted" style="font-size:12.5px">No recently tagged items in this session yet.</div>';
      }
    },

    async renderSimilar(ctx) {
      const root = ctx.pageRoot;
      const [pairs, setAside] = await Promise.all([
        ctx.invoke("list_open_similar"),
        ctx.invoke("list_all_set_aside"),
      ]);
      if (ctx.isRenderStale && ctx.isRenderStale()) return;
      const tab = ctx.state.similarTab || "pairs";

      const subtitle = tab === "aside"
        ? "Safely archived duplicate copies inside your vault. Restore any file back into your library at any time."
        : "Choosing Keep A or Keep B merges tags & folders and moves the other copy to recoverable Set-Aside.";

      root.innerHTML =
        '<div class="card">' +
          '<div class="row-between">' +
            '<div>' +
              '<h2>Similar & Duplicates</h2>' +
              '<div class="muted" style="font-size:12px">' + subtitle + '</div>' +
            '</div>' +
            '<div class="row">' +
              '<div class="seg-tabs">' +
                '<button id="sim-tab-pairs" class="seg-tab ' + (tab === "pairs" ? "active" : "") + '">Similar Pairs (' + pairs.length + ')</button>' +
                '<button id="sim-tab-aside" class="seg-tab ' + (tab === "aside" ? "active" : "") + '">Set-Aside Copies (' + setAside.length + ')</button>' +
              '</div>' +
              (tab === "aside" && setAside.length > 1 ? '<button id="sim-restore-all" class="sm">Restore All</button>' : '') +
              '<button id="sim-scan" class="sm primary">Scan for Duplicates</button>' +
            '</div>' +
          '</div>' +
        '</div>' +
        '<div id="sim-content" class="col"></div>';

      root.querySelector("#sim-tab-pairs").addEventListener("click", () => { ctx.state.similarTab = "pairs"; ctx.render("similar"); });
      root.querySelector("#sim-tab-aside").addEventListener("click", () => { ctx.state.similarTab = "aside"; ctx.render("similar"); });
      root.querySelector("#sim-scan").addEventListener("click", () => ctx.startJob("dupes"));
      const restoreAllBtn = root.querySelector("#sim-restore-all");
      if (restoreAllBtn) {
        restoreAllBtn.addEventListener("click", async () => {
          for (const sa of setAside) {
            await ctx.invoke("restore_set_aside", { setAsideId: sa.id });
          }
          ctx.toast("Restored " + setAside.length + " files inside vault");
          ctx.refreshBadges();
          ctx.render("similar");
        });
      }

      const ic = ctx.icons || {};
      const box = root.querySelector("#sim-content");
      if (tab === "aside") {
        if (!setAside.length) {
          box.innerHTML = '<div class="empty-state"><strong>No set-aside copies</strong><p style="margin:6px 0 0">Files moved aside during duplicate resolution appear here and can be restored at any time.</p></div>';
          return;
        }
        for (const sa of setAside) {
          const card = document.createElement("div");
          card.className = "card row-between";
          const fname = baseName(sa.orig_path);
          const dirPart = sa.orig_path.includes("/") ? sa.orig_path.slice(0, sa.orig_path.lastIndexOf("/")) : "";
          card.innerHTML =
            '<div class="row" style="gap:14px">' +
              '<div class="sa-pair-thumbs">' +
                '<div class="sa-thumb-col">' +
                  '<img class="sa-thumb-img" src="' + mediaUrl("thumb", sa.sha256 + ".jpg") + '" style="width:52px;height:52px;object-fit:cover;border-radius:6px;border:1px solid var(--border)" alt="" />' +
                  '<span>Archived</span>' +
                '</div>' +
                (sa.kept_sha256
                  ? '<span class="muted">' + (ic.arrowRight || "→") + '</span>' +
                    '<div class="sa-thumb-col">' +
                      '<img class="sa-thumb-img" src="' + mediaUrl("thumb", sa.kept_sha256 + ".jpg") + '" title="Kept copy: ' + esc(baseName(sa.kept_path)) + '" style="width:52px;height:52px;object-fit:cover;border-radius:6px;border:1px solid rgba(61,187,120,0.45)" alt="" />' +
                      '<span style="color:#83e6ad">Kept</span>' +
                    '</div>'
                  : '') +
              '</div>' +
              '<div>' +
                '<div class="row" style="gap:6px"><strong>' + esc(fname) + '</strong><span class="badge muted-badge">' + esc(friendlySetAsideReason(sa.reason)) + '</span></div>' +
                (dirPart ? '<div class="muted" style="font-size:12px;margin-top:2px">Folder: ' + esc(dirPart) + '</div>' : '') +
                (sa.kept_path ? '<div class="muted" style="font-size:12px;margin-top:2px">Kept copy: <strong>' + esc(baseName(sa.kept_path)) + '</strong></div>' : '') +
              '</div>' +
            '</div>' +
            '<button class="sm sa-restore">Restore</button>';
          card.querySelectorAll("img.sa-thumb-img").forEach((im) => {
            im.addEventListener("error", () => { im.style.display = "none"; });
          });
          card.querySelector(".sa-restore").addEventListener("click", async () => {
            await ctx.invoke("restore_set_aside", { setAsideId: sa.id });
            ctx.toast("Restored " + fname + " to Library");
            ctx.refreshBadges();
            ctx.render("similar");
          });
          box.appendChild(card);
        }
        return;
      }

      if (!pairs.length) {
        box.innerHTML = '<div class="empty-state"><strong>No open similar pairs</strong><p style="margin:6px 0 0">Your library has no unresolved near-duplicates. Click <strong>Scan for Duplicates</strong> to re-check.</p></div>';
        return;
      }

      const openLightbox = (title, filePath) => {
        ctx.showModal(
          title,
          '<div id="lb-zoom-stage" style="width:100%;flex:1;min-height:0;border-radius:8px;overflow:hidden"></div>',
          '<button type="button" class="primary modal-x">Close</button>',
          (box) => {
            box.classList.add("modal-wide");
            mountImageViewer(box.querySelector("#lb-zoom-stage"), mediaUrl("file", filePath), 0, ctx.icons);
          }
        );
      };

      const isLosslessExt = (p) => /\.(png|bmp|tif|tiff)$/i.test(String(p || ""));
      for (const p of pairs) {
        const pixA = (p.a_width || 0) * (p.a_height || 0);
        const pixB = (p.b_width || 0) * (p.b_height || 0);
        const lossA = isLosslessExt(p.a_path);
        const lossB = isLosslessExt(p.b_path);
        const szA = p.a_size || 0;
        const szB = p.b_size || 0;
        const aBetter = pixA > pixB || (pixA === pixB && lossA && !lossB) || (pixA === pixB && lossA === lossB && szB > 0 && szA >= szB * 1.25);
        const bBetter = pixB > pixA || (pixA === pixB && lossB && !lossA) || (pixA === pixB && lossA === lossB && szA > 0 && szB >= szA * 1.25);

        const card = document.createElement("div");
        card.className = "card sim-pair";
        card.innerHTML =
          '<div class="sim-img-box ' + (aBetter ? "recommended" : "") + '">' +
            '<span class="sim-corner-badge">A</span>' +
            (aBetter ? '<span class="sim-best-badge">Higher quality</span>' : '') +
            '<img class="sim-img-a" loading="lazy" src="' + mediaUrl("thumb", p.a_sha256 + ".jpg") + '" title="Click to inspect full resolution" alt="" />' +
            '<div class="sim-meta">' +
              '<span class="sim-fname" title="' + esc(p.a_path) + '">' + esc(baseName(p.a_path)) + '</span>' +
              '<span>' + p.a_width + '×' + p.a_height + ' · ' + esc(fileExtUpper(p.a_path)) + (p.a_size ? (' · ' + fmtBytes(p.a_size)) : '') + '</span>' +
            '</div>' +
          '</div>' +
          '<div class="sim-img-box ' + (bBetter ? "recommended" : "") + '">' +
            '<span class="sim-corner-badge">B</span>' +
            (bBetter ? '<span class="sim-best-badge">Higher quality</span>' : '') +
            '<img class="sim-img-b" loading="lazy" src="' + mediaUrl("thumb", p.b_sha256 + ".jpg") + '" title="Click to inspect full resolution" alt="" />' +
            '<div class="sim-meta">' +
              '<span class="sim-fname" title="' + esc(p.b_path) + '">' + esc(baseName(p.b_path)) + '</span>' +
              '<span>' + p.b_width + '×' + p.b_height + ' · ' + esc(fileExtUpper(p.b_path)) + (p.b_size ? (' · ' + fmtBytes(p.b_size)) : '') + '</span>' +
            '</div>' +
          '</div>' +
          '<div class="col" style="justify-content:center">' +
            '<div style="margin-bottom:4px"><span class="badge accent-soft-badge">' + esc(friendlySimilarKind(p.kind)) + '</span></div>' +
            '<button class="sm ' + (aBetter ? "soft-accent" : "") + '" data-act="keep_a" title="Keep A, merge tags/folders, archive B to Set-Aside">Keep A</button>' +
            '<button class="sm ' + (bBetter ? "soft-accent" : "") + '" data-act="keep_b" title="Keep B, merge tags/folders, archive A to Set-Aside">Keep B</button>' +
            '<button class="sm ghost" data-act="both" title="Keep both as intentional variants">Keep Both</button>' +
            '<button class="sm ghost" data-act="not_dup" title="Dismiss as unrelated match">Not Similar</button>' +
          '</div>';
        card.querySelector(".sim-img-a").addEventListener("click", () => openLightbox("Copy A — " + baseName(p.a_path), p.a_path));
        card.querySelector(".sim-img-b").addEventListener("click", () => openLightbox("Copy B — " + baseName(p.b_path), p.b_path));
        card.querySelectorAll("button[data-act]").forEach((b) =>
          b.addEventListener("click", async () => {
            await ctx.invoke("resolve_similar", { similarId: p.id, action: b.dataset.act });
            ctx.toast("Resolved pair (" + b.textContent + ")");
            ctx.refreshBadges();
            ctx.render("similar");
          })
        );
        box.appendChild(card);
      }
    },

    async renderBrowse(ctx) {
      const root = ctx.pageRoot;
      const [feeds, sites] = await Promise.all([
        ctx.invoke("list_feeds"),
        ctx.state.feedSites
          ? Promise.resolve(ctx.state.feedSites)
          : ctx.invoke("list_feed_sites", { filter: "" }).then((s) => { ctx.state.feedSites = s; return s; }),
      ]);
      if (ctx.isRenderStale && ctx.isRenderStale()) return;
      const activeId = ctx.state.browseFeedId || (feeds[0] && feeds[0].id) || null;
      const activeFeed = feeds.find((f) => f.id === activeId) || null;

      const ic = ctx.icons || {};
      const brLayout = ctx.prefs.grid_layout || "square";
      const brMode = ctx.prefs.results || "pages";
      const brSize = ctx.prefs.size || "M";
      root.innerHTML =
        '<div class="tab-bar" id="br-tabs"></div>' +
        (!ctx.prefs.feeds_network
          ? '<div class="card row-between"><div><strong>Live feeds are paused.</strong><span class="muted" style="margin-left:8px">Enable network browsing while unlocked to stream feeds directly (zero AI tagging until you save).</span></div><button id="br-enable-net" class="sm primary">Enable Live Feeds</button></div>'
          : '') +
        (activeFeed
          ? '<div class="card">' +
              '<div class="row">' +
                '<input id="br-query" type="search" value="' + esc(activeFeed.query) + '" placeholder="Tags or filters (e.g. scenery score:>50 order:score type:video -sketch)…" style="flex:1;min-width:160px" />' +
                '<button id="br-query-help" class="icon-btn ghost" title="Unified Browse search syntax &amp; live per-site translator">?</button>' +
                '<label class="row" style="cursor:pointer"><input id="br-sfw" type="checkbox" ' + (activeFeed.sfw ? "checked" : "") + '/> SFW only</label>' +
                '<div class="seg-tabs" id="br-layout-seg" title="Grid packing style">' +
                  '<button type="button" class="seg-tab ' + (brLayout === "square" ? "active" : "") + '" data-gl="square">Square</button>' +
                  '<button type="button" class="seg-tab ' + (brLayout === "packed" ? "active" : "") + '" data-gl="packed">Packed</button>' +
                  '<button type="button" class="seg-tab ' + (brLayout === "orig" ? "active" : "") + '" data-gl="orig">Original</button>' +
                '</div>' +
                '<select id="br-size" title="Thumbnail size">' +
                  '<option value="S">Small</option><option value="M">Medium</option><option value="L">Large</option><option value="XL">XL</option>' +
                '</select>' +
                '<select id="br-paging" title="Pagination mode">' +
                  '<option value="pages">Pages</option><option value="scroll">Scroll</option><option value="fit">Fit</option>' +
                '</select>' +
                '<button id="br-sites-btn">Sources (' + activeFeed.sources.length + ')</button>' +
                '<button id="br-ingest-btn" title="Automatically download &amp; tag matching posts from supported sites">' + (ic.download || "↓") + ' Auto-Ingest…</button>' +
                '<button id="br-go" class="primary">Refresh</button>' +
              '</div>' +
            '</div><div id="br-grid" class="grid size-' + esc(brSize) + (brMode === "fit" ? " mode-fit" : "") + gridLayoutClass(brLayout) + '"></div>'
          : '<div class="empty-state"><strong>No feed tabs yet</strong><p style="margin:6px 0 0">Click <strong>+ New Feed</strong> above to browse boorus and save posts directly into your vault.</p></div>');

      const enableNetBtn = root.querySelector("#br-enable-net");
      if (enableNetBtn) {
        enableNetBtn.addEventListener("click", async () => {
          enableNetBtn.disabled = true;
          await ctx.invoke("set_feeds_network", { enabled: true });
          ctx.prefs.feeds_network = true;
          ctx.render("browse");
        });
      }

      const tabBar = root.querySelector("#br-tabs");
      for (const f of feeds) {
        const chip = document.createElement("div");
        chip.className = "tab-chip" + (activeFeed && f.id === activeFeed.id ? " active" : "");
        chip.title = "Click to open · Double-click to rename";
        chip.innerHTML = '<span>' + esc(f.name) + '</span>' + (feeds.length > 1 ? '<button class="tab-close" title="Delete feed tab">' + (ic.x || "×") + '</button>' : '');
        const labelSpan = chip.querySelector("span");
        labelSpan.addEventListener("click", () => {
          ctx.state.browseFeedId = f.id;
          ctx.render("browse");
        });
        labelSpan.addEventListener("dblclick", (ev) => {
          ev.stopPropagation();
          ctx.showModal(
            "Rename Feed",
            '<form id="br-ren-form"><input id="br-ren-in" type="text" value="' + esc(f.name) + '" maxlength="48" style="width:100%" required /></form>',
            '<button type="button" class="modal-x">Cancel</button><button id="br-ren-ok" class="primary">Rename</button>',
            (box) => {
              const inp = box.querySelector("#br-ren-in");
              setTimeout(() => { inp.focus(); inp.select(); }, 30);
              const save = async () => {
                if (!inp.value.trim()) return;
                await ctx.invoke("upsert_feed", { id: f.id, name: inp.value.trim(), sfw: f.sfw, sources: f.sources, query: f.query });
                ctx.closeModal();
                ctx.render("browse");
              };
              box.querySelector("#br-ren-form").addEventListener("submit", (e) => { e.preventDefault(); save(); });
              box.querySelector("#br-ren-ok").addEventListener("click", save);
            }
          );
        });
        const delTab = chip.querySelector("button");
        if (delTab) {
          delTab.addEventListener("click", async (ev) => {
            ev.stopPropagation();
            await ctx.invoke("delete_feed", { feedId: f.id });
            ctx.state.browseFeedId = null;
            ctx.render("browse");
          });
        }
        tabBar.appendChild(chip);
      }
      const addTab = document.createElement("button");
      addTab.className = "sm ghost";
      addTab.textContent = "+ New Feed";
      addTab.addEventListener("click", async () => {
        const id = await ctx.invoke("upsert_feed", {
          id: null,
          name: "Feed " + (feeds.length + 1),
          sfw: true,
          sources: ["safebooru"],
          query: "",
        });
        ctx.state.browseFeedId = id;
        ctx.render("browse");
      });
      tabBar.appendChild(addTab);

      if (activeFeed) {
        root.querySelector("#br-sites-btn").addEventListener("click", () => {
          const picked = new Set(activeFeed.sources);
          ctx.showModal(
            "Select Feed Sources",
            '<div class="br-src-filters">' +
              '<div class="br-src-filters-row">' +
                '<div class="seg-tabs" id="sp-cat-seg">' +
                  '<button type="button" class="seg-tab active" data-cat="all">All</button>' +
                  '<button type="button" class="seg-tab" data-cat="booru">Boorus</button>' +
                  '<button type="button" class="seg-tab" data-cat="manga">' + (ic.book || "📖") + ' Manga</button>' +
                  '<button type="button" class="seg-tab" data-cat="4chan">4chan</button>' +
                '</div>' +
                '<div class="row" style="gap:6px">' +
                  '<button type="button" id="sp-sfw-only" class="sm">Select SFW</button>' +
                  '<button type="button" id="sp-clear" class="sm ghost">Clear</button>' +
                '</div>' +
              '</div>' +
              '<input id="sp-filter" type="search" placeholder="Filter sites by name, id, or board…" style="width:100%" />' +
            '</div>' +
            '<div id="sp-list" class="col" style="max-height:340px;overflow-y:auto;gap:6px"></div>',
            '<button type="button" class="modal-x">Cancel</button><button id="sp-save" class="primary">Save Sources (' + picked.size + ')</button>',
            (box) => {
              const spList = box.querySelector("#sp-list");
              const saveBtn = box.querySelector("#sp-save");
              let spCat = "all";
              function matchesCategory(s) {
                if (spCat === "manga") return !!s.is_manga;
                if (spCat === "4chan") return !!s.board;
                if (spCat === "booru") return !s.is_manga && !s.board;
                return true;
              }
              function updateCount() {
                saveBtn.textContent = "Save Sources (" + picked.size + ")";
              }
              function draw(flt) {
                spList.innerHTML = "";
                const qf = (flt || "").toLowerCase();
                for (const s of sites) {
                  if (!matchesCategory(s)) continue;
                  if (qf && !s.id.toLowerCase().includes(qf) && !s.name.toLowerCase().includes(qf) && !(s.is_manga && "manga".includes(qf))) continue;
                  const lbl = document.createElement("label");
                  lbl.className = "row-between";
                  lbl.style.padding = "6px 8px";
                  lbl.style.borderRadius = "6px";
                  lbl.style.background = "var(--panel-2)";
                  lbl.style.cursor = "pointer";
                  const nsfwOnlyManga = s.is_manga && (s.id === "asmhentai" || s.id === "ehentai");
                  const modeBadge = s.is_sfw_only
                    ? '<span class="badge ok-badge">SFW</span>'
                    : (nsfwOnlyManga
                        ? '<span class="badge danger-badge">NSFW</span>'
                        : (s.is_manga ? '<span class="badge accent-soft-badge">SFW + NSFW</span>' : ''));
                  const ltr = esc(s.icon_letter || "?");
                  lbl.innerHTML =
                    '<span class="row" style="gap:8px;flex-wrap:wrap">' +
                      '<input type="checkbox" ' + (picked.has(s.id) ? "checked" : "") + '/> ' +
                      (s.icon_key
                        ? '<img class="site-fav-img" width="14" height="14" data-ltr="' + ltr + '" src="http://media.localhost/feed/' + esc(s.icon_key) + '" alt="" />'
                        : '<span class="site-fav-letter">' + ltr + '</span>') +
                      '<strong>' + esc(s.name) + '</strong>' +
                      (s.board ? '<span class="board-denom">/' + esc(s.board) + '/</span>' : '') +
                      (s.is_manga ? '<span class="badge manga-pill-badge">Manga</span>' : '') +
                      modeBadge +
                    '</span>' +
                    '<span class="muted" style="font-size:11.5px;flex-shrink:0">' + esc(fmtPosts(s.approx_posts)) + '</span>';
                  const fi = lbl.querySelector("img.site-fav-img");
                  if (fi) {
                    fi.addEventListener("error", () => {
                      const sp = document.createElement("span");
                      sp.className = "site-fav-letter";
                      sp.textContent = fi.dataset.ltr || "?";
                      fi.replaceWith(sp);
                    });
                  }
                  lbl.querySelector("input").addEventListener("change", (e) => {
                    if (e.target.checked) picked.add(s.id); else picked.delete(s.id);
                    updateCount();
                  });
                  spList.appendChild(lbl);
                }
              }
              draw("");
              box.querySelectorAll("#sp-cat-seg .seg-tab").forEach((b) => {
                b.addEventListener("click", () => {
                  spCat = b.dataset.cat;
                  box.querySelectorAll("#sp-cat-seg .seg-tab").forEach((x) => x.classList.toggle("active", x === b));
                  draw(box.querySelector("#sp-filter").value);
                });
              });
              box.querySelector("#sp-filter").addEventListener("input", (e) => draw(e.target.value));
              box.querySelector("#sp-sfw-only").addEventListener("click", () => {
                picked.clear();
                for (const s of sites) {
                  if (!matchesCategory(s)) continue;
                  if (s.is_sfw_only || (spCat === "manga" && s.id === "mangadex")) {
                    picked.add(s.id);
                  }
                }
                updateCount();
                draw(box.querySelector("#sp-filter").value);
              });
              box.querySelector("#sp-clear").addEventListener("click", () => {
                picked.clear();
                updateCount();
                draw(box.querySelector("#sp-filter").value);
              });
              saveBtn.addEventListener("click", async () => {
                await ctx.invoke("upsert_feed", {
                  id: activeFeed.id,
                  name: activeFeed.name,
                  sfw: root.querySelector("#br-sfw").checked,
                  sources: Array.from(picked),
                  query: root.querySelector("#br-query").value,
                });
                delete ctx.state.browseCache[activeFeed.id];
                ctx.closeModal();
                ctx.render("browse");
              });
            }
          );
        });

        root.querySelector("#br-ingest-btn").addEventListener("click", async () => {
          const curQuery = (root.querySelector("#br-query") && root.querySelector("#br-query").value || "").trim();
          const curSfw = !!(root.querySelector("#br-sfw") && root.querySelector("#br-sfw").checked);
          const booruSites = (sites || []).filter((s) => !s.is_manga);
          const picked = new Set(activeFeed.sources.filter((id) => booruSites.some((s) => s.id === id)));
          if (!picked.size) {
            const dan = booruSites.find((s) => s.id === "danbooru") || booruSites[0];
            if (dan) picked.add(dan.id);
          }
          const folders = await ctx.invoke("list_folders").catch(() => []);
          const folderOpts =
            '<option value="">None (Library only)</option>' +
            folders.map((fl) => '<option value="' + fl.id + '">' + esc(fl.name) + '</option>').join("");

          ctx.showModal(
            "Auto-Ingest Search to Vault",
            '<div class="col" style="gap:10px">' +
              '<div class="muted" style="font-size:12px">Automatically downloads matching posts in the background, skips items you already own, preserves booru tags, and runs AI tagging automatically.</div>' +
              '<label class="col" style="gap:4px">' +
                '<span class="muted" style="font-size:12px">Search tags / query</span>' +
                '<input id="ing-q" type="text" value="' + esc(curQuery) + '" placeholder="e.g. scenery solo (leave blank for latest posts)" />' +
              '</label>' +
              '<div class="col" style="gap:6px">' +
                '<div class="row-between">' +
                  '<span class="muted" style="font-size:12px">Sites to pull from</span>' +
                  '<input id="ing-site-flt" type="search" placeholder="Filter sites…" style="width:180px;height:26px;font-size:12px" />' +
                '</div>' +
                '<div id="ing-sites" class="ing-site-grid"></div>' +
              '</div>' +
              '<div class="row-between" style="flex-wrap:wrap;gap:8px">' +
                '<label class="row" style="gap:6px;font-size:12.5px">' +
                  '<span class="muted">Max posts</span>' +
                  '<input id="ing-max" type="number" min="1" max="2000" value="100" style="width:86px;height:28px" />' +
                '</label>' +
                '<div class="ing-presets">' +
                  [25, 50, 100, 250, 500, 1000].map((n) => '<button type="button" class="sm ghost ing-pre" data-n="' + n + '">' + n + '</button>').join("") +
                '</div>' +
              '</div>' +
              '<div class="row-between" style="flex-wrap:wrap;gap:8px">' +
                '<label class="row" style="gap:6px;font-size:12.5px"><span class="muted">Add to folder</span><select id="ing-folder" style="height:28px">' + folderOpts + '</select></label>' +
                '<label class="row" style="cursor:pointer;font-size:12.5px"><input id="ing-sfw" type="checkbox" ' + (curSfw ? "checked" : "") + '/> SFW only</label>' +
              '</div>' +
              '<div class="row" style="gap:14px;flex-wrap:wrap;font-size:12.5px">' +
                '<label class="row" style="cursor:pointer"><input id="ing-skip" type="checkbox" checked /> Skip duplicates already in library</label>' +
                '<label class="row" style="cursor:pointer"><input id="ing-tag" type="checkbox" checked /> Auto-tag downloaded posts</label>' +
              '</div>' +
            '</div>',
            '<button type="button" class="modal-x">Cancel</button><button type="button" id="ing-start" class="primary">Start Background Ingest</button>',
            (box) => {
              const gridEl = box.querySelector("#ing-sites");
              const fltEl = box.querySelector("#ing-site-flt");
              const maxEl = box.querySelector("#ing-max");
              const startBtn = box.querySelector("#ing-start");

              function drawSites(flt) {
                gridEl.innerHTML = "";
                const qf = (flt || "").toLowerCase();
                for (const s of booruSites) {
                  if (qf && !s.id.toLowerCase().includes(qf) && !s.name.toLowerCase().includes(qf)) continue;
                  const lbl = document.createElement("label");
                  lbl.className = "ing-site-item";
                  const ltr = esc(s.icon_letter || "?");
                  lbl.innerHTML =
                    '<input type="checkbox" ' + (picked.has(s.id) ? "checked" : "") + '/>' +
                    (s.icon_key
                      ? '<img class="site-fav-img" width="12" height="12" data-ltr="' + ltr + '" src="http://media.localhost/feed/' + esc(s.icon_key) + '" alt="" />'
                      : '<span class="site-fav-letter">' + ltr + '</span>') +
                    '<span class="ing-site-name">' + esc(s.name) + (s.board ? (' /' + esc(s.board) + '/') : '') + '</span>';
                  lbl.querySelector("input").addEventListener("change", (e) => {
                    if (e.target.checked) picked.add(s.id);
                    else picked.delete(s.id);
                    startBtn.disabled = picked.size === 0;
                  });
                  gridEl.appendChild(lbl);
                }
              }
              drawSites("");
              fltEl.addEventListener("input", () => drawSites(fltEl.value));
              box.querySelectorAll(".ing-pre").forEach((b) => {
                b.addEventListener("click", () => { maxEl.value = b.dataset.n; });
              });

              startBtn.addEventListener("click", async () => {
                const sourcesArr = Array.from(picked);
                if (!sourcesArr.length) {
                  ctx.toast("Select at least one site.");
                  return;
                }
                const maxPosts = Math.max(1, Math.min(2000, parseInt(maxEl.value || "100", 10) || 100));
                const fidRaw = box.querySelector("#ing-folder").value;
                const folderId = fidRaw ? parseInt(fidRaw, 10) : null;
                startBtn.disabled = true;
                try {
                  await ctx.invoke("start_feed_ingest", {
                    req: {
                      sources: sourcesArr,
                      query: (box.querySelector("#ing-q").value || "").trim(),
                      sfw: !!box.querySelector("#ing-sfw").checked,
                      max_posts: maxPosts,
                      skip_existing: !!box.querySelector("#ing-skip").checked,
                      auto_tag: !!box.querySelector("#ing-tag").checked,
                      folder_id: folderId,
                    },
                  });
                  ctx.prefs.feeds_network = true;
                  ctx.closeModal();
                  ctx.toast("Background auto-ingest started — watch progress in the bottom bar.");
                } catch (err) {
                  startBtn.disabled = false;
                  ctx.toast(String(err));
                }
              });
            }
          );
        });

        const brSizeSel = root.querySelector("#br-size");
        const brPagingSel = root.querySelector("#br-paging");
        brSizeSel.value = brSize;
        brPagingSel.value = brMode;

        let feedPage = 1; // Current displayed page (1-based)
        let fetchSeq = 0;
        let scrollIo = null;
        let scrollLoading = false;
        let reachedEnd = false;

        function disconnectScrollIo() {
          if (scrollIo) { scrollIo.disconnect(); scrollIo = null; }
        }

        function calcFitCapacity() {
          const grid = root.querySelector("#br-grid");
          const w = (grid && grid.clientWidth) ? grid.clientWidth : Math.max(400, root.clientWidth - 36);
          const availH = Math.max(300, root.clientHeight - 210);
          const curSz = ctx.prefs.size || "M";
          const cellMap = { S: 138, M: 192, L: 254, XL: 330 };
          const cell = cellMap[curSz] || 192;
          const cols = Math.max(1, Math.floor((w + 10) / cell));
          const rows = Math.max(1, Math.floor((availH + 10) / cell));
          return Math.max(4, cols * rows);
        }

        function currentCacheKey() {
          const curQuery = root.querySelector("#br-query").value;
          const curSfw = root.querySelector("#br-sfw").checked;
          return curQuery + "|" + curSfw + "|" + activeFeed.sources.join(",");
        }

        function ensureFeedCache() {
          const k = currentCacheKey();
          let entry = ctx.state.browseCache[activeFeed.id];
          if (!entry || entry.key !== k) {
            entry = { key: k, apiPages: {}, flatPosts: [], highestApiPage: 0, page: 1, reachedEnd: false };
            ctx.state.browseCache[activeFeed.id] = entry;
          }
          return entry;
        }

        async function getApiPage(apiPage) {
          const entry = ensureFeedCache();
          if (entry.apiPages[apiPage]) return entry.apiPages[apiPage];
          const posts = await ctx.invoke("fetch_feed_page", { feedId: activeFeed.id, page: apiPage });
          entry.apiPages[apiPage] = posts;
          if (apiPage > entry.highestApiPage) {
            entry.highestApiPage = apiPage;
            // Deduplicate by site+post_id when building flat list for scroll/fit
            const seen = new Set(entry.flatPosts.map((p) => p.site + ":" + p.post_id));
            for (const p of posts) {
              const idKey = p.site + ":" + p.post_id;
              if (!seen.has(idKey)) {
                seen.add(idKey);
                entry.flatPosts.push(p);
              }
            }
          }
          if (!posts.length) entry.reachedEnd = true;
          return posts;
        }

        function buildFeedTagsHtml(tags) {
          if (!tags) return "";
          const groups = [
            ["artist", tags.artist || []],
            ["copyright", tags.copyright || []],
            ["character", tags.character || []],
            ["general", tags.general || []],
          ];
          const pills = [];
          for (const [cat, list] of groups) {
            for (const raw of list) {
              if (pills.length >= 45) break;
              pills.push(
                '<button type="button" class="feed-tag-pill cat-' + cat + '" data-tag="' + esc(raw) + '" title="Search feed for \'' + esc(displayTag(raw)) + '\'">' +
                  esc(displayTag(raw)) +
                '</button>'
              );
            }
          }
          if (!pills.length) return "";
          return '<div class="feed-tags-wrap">' + pills.join("") + '</div>';
        }

        function markTileSaved(tile, post) {
          post.in_library = true;
          tile.classList.remove("match-upgrade", "match-check");
          tile.classList.add("match-exact");
          tile.title = "Already in your library";
          const qs = tile.querySelector(".feed-quick-save");
          if (qs) qs.remove();
        }

        function renderFaviconBadgeHtml(srcs, fallbackSite) {
          const list = (srcs && srcs.length) ? srcs : [{ site_id: fallbackSite, icon_letter: (fallbackSite || "?")[0].toUpperCase(), icon_key: null, board: null }];
          const allLabels = list.map((b) => {
            const nm = siteShortLabel(b.site_id || b.site, b.icon_letter);
            return b.board ? (nm + " /" + b.board + "/") : nm;
          }).join(", ");
          const parts = [];
          for (const b of list.slice(0, 2)) {
            const ltr = esc(b.icon_letter || (b.site_id || "?")[0].toUpperCase());
            if (b.icon_key) {
              parts.push(
                '<img class="site-fav-img" width="14" height="14" data-ltr="' + ltr + '" src="http://media.localhost/feed/' + esc(b.icon_key) + '" alt="" />'
              );
            } else {
              parts.push('<span class="site-fav-letter">' + ltr + '</span>');
            }
            if (b.board) {
              parts.push('<span class="board-denom">/' + esc(b.board) + '/</span>');
            }
          }
          if (list.length > 2) {
            parts.push('<span class="muted" style="font-size:10px">+' + (list.length - 2) + '</span>');
          }
          return {
            allLabels,
            html: '<span class="site-fav-pill" title="' + esc(allLabels) + '">' + parts.join("") + '</span>',
          };
        }

        function matchBorderClass(post) {
          const m = post.library_match;
          if (post.in_library || (m && m.status === "exact")) return " match-exact";
          if (m && m.status === "upgrade") return " match-upgrade";
          if (m && m.status === "check") return " match-check";
          return "";
        }

        function renderFeedPosts(posts, append) {
          const grid = root.querySelector("#br-grid");
          if (!append) grid.innerHTML = "";
          const frag = document.createDocumentFragment();
          for (const post of posts) {
            const isFeedManga = !!post.is_manga;
            const extLow = (post.file_ext || "").toLowerCase();
            const isFeedVideo = !isFeedManga && /^(mp4|webm|mkv)$/.test(extLow);
            const isFeedGif = !isFeedManga && /^(gif|apng)$/.test(extLow);
            const isFeedAnim = isFeedVideo || isFeedGif;
            const tile = document.createElement("div");
            const brR = String(post.rating || "").toLowerCase();
            const brNsfw = brR === "q" || brR === "e" || brR === "questionable" || brR === "explicit";
            const brSens = brR === "s" || brR === "sensitive";
            tile.className = "tile" + (isFeedManga ? " is-manga" : "") + (isFeedAnim ? " is-animated" : "") + (brNsfw ? " is-nsfw" : "") + (brSens ? " is-sensitive" : "") + matchBorderClass(post);
            const m = post.library_match;
            if (isFeedManga && post.title) tile.title = post.title + (post.page_count ? (" (" + post.page_count + "p)") : "");
            else if (m && m.reason) tile.title = m.reason;
            else if (post.in_library) tile.title = "Already in your library";
            const srcs = post.sources || [];
            const favInfo = renderFaviconBadgeHtml(srcs, post.site);
            const allLabels = favInfo.allLabels;
            const tooBig = post.file_size > 300 * 1024 * 1024 && isFeedVideo;
            const imgKey = post.preview_key || post.sample_key;
            const saveTitle = isFeedManga
              ? "Save manga to vault"
              : ((m && m.status === "upgrade") ? "Save higher quality to vault" : "Save to vault");
            const mangaOverlay = isFeedManga
              ? '<div class="feed-manga-caption">' +
                  (post.page_count ? '<span class="feed-manga-pg">' + post.page_count + 'p</span>' : '<span class="feed-manga-pg">Manga</span>') +
                  '<span class="feed-manga-title">' + esc(post.title || post.post_id) + '</span>' +
                '</div>'
              : '';
            tile.innerHTML =
              (imgKey ? '<img loading="lazy" decoding="async" src="http://media.localhost/feed/' + esc(imgKey) + '" alt="" />' : '<div class="muted" style="padding:10px">' + esc(post.title || post.site) + '</div>') +
              '<div class="tile-badges">' + favInfo.html + '</div>' +
              mangaOverlay +
              (!post.in_library && !tooBig
                ? '<div class="tile-hover-cta"><button type="button" class="feed-quick-save" title="' + esc(saveTitle) + '">+</button></div>'
                : '');
            tile.querySelectorAll("img.site-fav-img").forEach((fi) => {
              fi.addEventListener("error", () => {
                const sp = document.createElement("span");
                sp.className = "site-fav-letter";
                sp.textContent = fi.dataset.ltr || "?";
                fi.replaceWith(sp);
              });
            });
            applyTileAspect(tile, post.width, post.height, tile.querySelector("img:not(.site-fav-img)"));

            // On-the-fly animated thumbnail hover preview for video & GIF posts
            if (post.anim_key && (isFeedVideo || isFeedGif)) {
              let hoverTimer = null;
              let hoverEl = null;
              let cleanProg = null;
              const clearHover = () => {
                clearTimeout(hoverTimer);
                hoverTimer = null;
                if (cleanProg) { cleanProg(); cleanProg = null; }
                if (hoverEl) {
                  if (hoverEl.tagName === "VIDEO") {
                    hoverEl.pause();
                    hoverEl.removeAttribute("src");
                    hoverEl.load();
                  }
                  hoverEl.remove();
                  hoverEl = null;
                }
              };
              tile.addEventListener("mouseenter", () => {
                hoverTimer = setTimeout(() => {
                  if (hoverEl) return;
                  if (isFeedVideo) {
                    const v = document.createElement("video");
                    v.className = "tile-hover-vid";
                    v.src = "http://media.localhost/feed/" + post.anim_key;
                    v.muted = true;
                    v.loop = true;
                    v.autoplay = true;
                    v.playsInline = true;
                    v.preload = "auto";
                    const reveal = () => { if (hoverEl === v) v.classList.add("ready"); };
                    v.addEventListener("loadeddata", reveal, { once: true });
                    v.addEventListener("playing", reveal, { once: true });
                    v.onerror = () => { if (hoverEl === v) clearHover(); };
                    v.play().catch(() => {});
                    hoverEl = v;
                    tile.appendChild(hoverEl);
                    cleanProg = attachTileVideoProgress(tile, v);
                  } else {
                    const im = document.createElement("img");
                    im.className = "tile-hover-vid";
                    im.src = "http://media.localhost/feed/" + post.anim_key;
                    im.addEventListener("load", () => { if (hoverEl === im) im.classList.add("ready"); }, { once: true });
                    im.onerror = () => { if (hoverEl === im) clearHover(); };
                    hoverEl = im;
                    tile.appendChild(hoverEl);
                  }
                }, 180);
              });
              tile.addEventListener("mouseleave", clearHover);
            }

            const qSave = tile.querySelector(".feed-quick-save");
            if (qSave) {
              qSave.addEventListener("click", async (ev) => {
                ev.stopPropagation();
                qSave.disabled = true;
                qSave.textContent = "…";
                try {
                  if (isFeedManga) {
                    ctx.toast("Downloading manga pages into vault…");
                    await ctx.invoke("save_feed_manga_to_vault", { post, chapterId: null, chapterLabel: null });
                    markTileSaved(tile, post);
                    ctx.toast("Saved manga series to vault!");
                  } else {
                    await ctx.invoke("add_feed_post", { post });
                    markTileSaved(tile, post);
                    ctx.toast("Saved post to vault");
                  }
                  ctx.refreshBadges();
                } catch (err) {
                  ctx.toast(String(err));
                  qSave.disabled = false;
                  qSave.textContent = "+";
                }
              });
            }

            tile.addEventListener("click", () => {
              if (isFeedManga) {
                const tagsHtml = buildFeedTagsHtml(post.tags);
                const coverKey = post.sample_key || post.preview_key;
                ctx.showModal(
                  (allLabels || siteShortLabel(post.site)) + " · " + (post.title || post.post_id),
                  '<div class="row-between" style="gap:8px;margin-bottom:8px;flex-wrap:wrap;flex-shrink:0">' +
                    '<div class="row" style="gap:8px;flex-wrap:wrap">' +
                      '<span class="badge manga-pill-badge">' + (ic.book || "📖") + ' Manga</span>' +
                      '<span id="fm-pg-info" class="muted" style="font-size:12px">Loading chapters &amp; pages…</span>' +
                      '<select id="fm-chap-sel" class="sm" style="max-width:260px" hidden></select>' +
                    '</div>' +
                    '<div class="row" style="gap:6px">' +
                      '<button type="button" id="fm-prev" class="sm" disabled>← Prev</button>' +
                      '<span id="fm-cur-lbl" class="muted" style="font-size:12px;min-width:56px;text-align:center">Cover</span>' +
                      '<button type="button" id="fm-next" class="sm" disabled>Next →</button>' +
                    '</div>' +
                  '</div>' +
                  '<div id="fm-stage" style="width:100%;flex:1;min-height:0;background:#080a0f;border-radius:8px;overflow:hidden;display:flex;align-items:center;justify-content:center">' +
                    (coverKey ? '<img id="fm-img" src="http://media.localhost/feed/' + esc(coverKey) + '" style="max-width:100%;max-height:100%;object-fit:contain" alt="" />' : '<span class="muted">Loading…</span>') +
                  '</div>' +
                  tagsHtml,
                  '<button type="button" class="modal-x">Close</button>' +
                  (post.post_url ? '<button type="button" id="fm-open-src">Open Source</button>' : '') +
                  '<button type="button" id="fm-save-manga" class="primary" disabled>' + (ic.book || "📖") + ' Loading…</button>',
                  (box) => {
                    box.classList.add("modal-wide");
                    const pgInfo = box.querySelector("#fm-pg-info");
                    const chapSel = box.querySelector("#fm-chap-sel");
                    const prevBtn = box.querySelector("#fm-prev");
                    const nextBtn = box.querySelector("#fm-next");
                    const curLbl = box.querySelector("#fm-cur-lbl");
                    const stage = box.querySelector("#fm-stage");
                    const saveBtn = box.querySelector("#fm-save-manga");
                    let pageKeys = [];
                    let pgIdx = 0;
                    let selectedChapId = null;
                    let selectedChapLabel = null;
                    let savedSeriesId = null;
                    let chapReqSeq = 0;

                    function showPreviewPage() {
                      if (!pageKeys.length) {
                        prevBtn.disabled = true;
                        nextBtn.disabled = true;
                        return;
                      }
                      pgIdx = Math.max(0, Math.min(pageKeys.length - 1, pgIdx));
                      curLbl.textContent = (pgIdx + 1) + " / " + pageKeys.length;
                      prevBtn.disabled = pgIdx <= 0;
                      nextBtn.disabled = pgIdx >= pageKeys.length - 1;
                      stage.innerHTML =
                        '<div id="fm-loading" class="muted" style="position:absolute;font-size:12px">Loading page ' + (pgIdx + 1) + '…</div>' +
                        '<img id="fm-page-img" src="http://media.localhost/feed/' + esc(pageKeys[pgIdx]) + '" style="max-width:100%;max-height:100%;object-fit:contain;cursor:pointer;position:relative;z-index:1" alt="" />';
                      stage.style.position = "relative";
                      const im = stage.querySelector("#fm-page-img");
                      const ld = stage.querySelector("#fm-loading");
                      if (im) {
                        im.addEventListener("load", () => { if (ld) ld.remove(); });
                        im.addEventListener("error", () => {
                          if (ld) ld.textContent = "Could not load page " + (pgIdx + 1) + " preview (you can still save or skip).";
                          im.style.display = "none";
                        });
                        im.addEventListener("click", () => {
                          if (pgIdx + 1 < pageKeys.length) { pgIdx++; showPreviewPage(); }
                        });
                      }
                    }

                    const onModalKey = (ev) => {
                      if (!document.body.contains(box)) {
                        window.removeEventListener("keydown", onModalKey, true);
                        return;
                      }
                      if (ev.target && ["INPUT", "TEXTAREA", "SELECT"].includes(ev.target.tagName)) return;
                      if (ev.key === "ArrowLeft" && pgIdx > 0) {
                        ev.preventDefault();
                        pgIdx--;
                        showPreviewPage();
                      } else if (ev.key === "ArrowRight" && pgIdx + 1 < pageKeys.length) {
                        ev.preventDefault();
                        pgIdx++;
                        showPreviewPage();
                      }
                    };
                    window.addEventListener("keydown", onModalKey, true);

                    async function loadChapter(cid) {
                      const mySeq = ++chapReqSeq;
                      pgInfo.textContent = "Loading pages…";
                      saveBtn.disabled = true;
                      saveBtn.innerHTML = (ic.book || "📖") + " Loading…";
                      try {
                        const det = await ctx.invoke("fetch_feed_manga_detail", {
                          site: post.site,
                          postId: post.post_id,
                          chapterId: cid || null,
                        });
                        if (mySeq !== chapReqSeq || !document.body.contains(box)) return;
                        pageKeys = det.page_keys || [];
                        pgIdx = 0;
                        if (det.chapters && det.chapters.length && chapSel.hidden) {
                          chapSel.hidden = false;
                          chapSel.innerHTML = det.chapters.map((c) => '<option value="' + esc(c.id) + '">' + esc(c.label) + '</option>').join("");
                          selectedChapId = det.chapters[0].id;
                          selectedChapLabel = det.chapters[0].label;
                        }
                        pgInfo.textContent = pageKeys.length
                          ? (pageKeys.length + " pages ready to preview or save")
                          : "Cover preview only (no direct pages returned)";
                        saveBtn.disabled = !pageKeys.length;
                        saveBtn.innerHTML = (ic.book || "📖") + " Save to Vault as Manga";
                        if (pageKeys.length) showPreviewPage();
                      } catch (err) {
                        if (mySeq === chapReqSeq && document.body.contains(box)) {
                          pgInfo.textContent = "Preview note: " + String(err);
                          saveBtn.disabled = false;
                          saveBtn.innerHTML = (ic.book || "📖") + " Save to Vault as Manga";
                        }
                      }
                    }

                    chapSel.addEventListener("change", () => {
                      selectedChapId = chapSel.value;
                      selectedChapLabel = chapSel.options[chapSel.selectedIndex]?.text || "";
                      loadChapter(selectedChapId);
                    });
                    prevBtn.addEventListener("click", () => { if (pgIdx > 0) { pgIdx--; showPreviewPage(); } });
                    nextBtn.addEventListener("click", () => { if (pgIdx + 1 < pageKeys.length) { pgIdx++; showPreviewPage(); } });

                    const openSrcBtn = box.querySelector("#fm-open-src");
                    if (openSrcBtn && post.post_url) {
                      openSrcBtn.addEventListener("click", () => ctx.invoke("open_external_url", { url: post.post_url }).catch((e) => ctx.toast(String(e))));
                    }
                    box.querySelectorAll(".feed-tag-pill").forEach((tb) => {
                      tb.addEventListener("click", () => {
                        const t = tb.dataset.tag;
                        ctx.closeModal();
                        const qEl = root.querySelector("#br-query");
                        if (qEl) { qEl.value = t; loadFeedView(1, true); }
                      });
                    });
                    saveBtn.addEventListener("click", async () => {
                      if (savedSeriesId != null) {
                        ctx.closeModal();
                        ctx.state.itemOrigin = "library";
                        ctx.state.itemId = savedSeriesId;
                        ctx.render("item");
                        return;
                      }
                      saveBtn.disabled = true;
                      saveBtn.textContent = "Downloading & encrypting pages…";
                      try {
                        const sid = await ctx.invoke("save_feed_manga_to_vault", {
                          post,
                          chapterId: selectedChapId,
                          chapterLabel: selectedChapLabel,
                        });
                        savedSeriesId = sid;
                        markTileSaved(tile, post);
                        saveBtn.disabled = false;
                        saveBtn.classList.add("saved-ok");
                        saveBtn.textContent = "✓ Saved · Open in Manga Reader →";
                        box.classList.add("save-success");
                        ctx.toast("Saved manga series to vault!");
                        ctx.refreshBadges();
                      } catch (err) {
                        ctx.toast("Manga save failed: " + String(err));
                        saveBtn.disabled = false;
                        saveBtn.innerHTML = (ic.book || "📖") + " Save to Vault as Manga";
                      }
                    });

                    loadChapter(null);
                  }
                );
                return;
              }
              const previewSrcKey = (isFeedVideo || isFeedGif) ? (post.anim_key || post.sample_key || post.preview_key) : (post.sample_key || post.anim_key || post.preview_key);
              const tagsHtml = buildFeedTagsHtml(post.tags);
              const m = post.library_match;
              let matchBarHtml = "";
              if (m) {
                const badgeCls = m.status === "upgrade" ? "accent-soft-badge" : (m.status === "check" ? "warn-badge" : "ok-badge");
                const badgeTxt = m.status === "upgrade" ? "↑ Higher Quality Available" : (m.status === "check" ? "? Possible Duplicate" : "✓ In Your Library");
                matchBarHtml =
                  '<div class="feed-match-bar is-' + esc(m.status) + '">' +
                    '<div class="row" style="gap:10px;min-width:0">' +
                      '<img class="fp-match-thumb" src="' + mediaUrl("thumb", m.local_sha256 + ".jpg") + '" style="width:36px;height:36px;object-fit:cover;border-radius:5px;border:1px solid var(--border);flex-shrink:0" alt="" />' +
                      '<div style="min-width:0">' +
                        '<div class="row" style="gap:6px"><span class="badge ' + badgeCls + '">' + badgeTxt + '</span><span class="muted" style="font-size:11.5px">Yours: ' + m.local_width + '×' + m.local_height + ' · ' + fmtBytes(m.local_size) + '</span></div>' +
                        '<div class="muted" style="font-size:11.5px;margin-top:2px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">' + esc(m.reason) + '</div>' +
                      '</div>' +
                    '</div>' +
                    '<div class="row" style="gap:6px;flex-shrink:0">' +
                      '<button type="button" id="fp-compare-btn" class="sm">Compare Side-by-Side</button>' +
                      '<button type="button" id="fp-open-local" class="sm ghost">Open Mine</button>' +
                    '</div>' +
                  '</div>';
              } else if (post.in_library) {
                matchBarHtml = '<div style="margin-bottom:6px;flex-shrink:0"><span class="badge ok-badge">✓ Already in your library</span></div>';
              }

              const addBtnLabel = post.in_library ? "Saved ✓" : (m && m.status === "upgrade" ? "Save Higher Quality" : "Save to Vault");
              ctx.showModal(
                (allLabels || siteShortLabel(post.site)) + " #" + post.post_id,
                matchBarHtml +
                '<div id="fp-stage-wrap" style="width:100%;flex:1;min-height:0;display:flex">' +
                  (previewSrcKey
                    ? (isFeedVideo
                        ? '<div style="width:100%;flex:1;min-height:0;background:#000;border-radius:8px;overflow:hidden;display:flex;align-items:center;justify-content:center"><video src="http://media.localhost/feed/' + esc(previewSrcKey) + '" controls autoplay loop playsinline style="width:100%;height:100%;object-fit:contain"></video></div>'
                        : '<div id="fp-zoom-stage" style="width:100%;flex:1;min-height:0;border-radius:8px;overflow:hidden"></div>')
                    : '') +
                '</div>' +
                '<div class="muted" style="font-size:12px;margin-top:6px;flex-shrink:0">' +
                  post.width + '×' + post.height +
                  (post.file_size ? (' · ' + fmtBytes(post.file_size)) : '') +
                  (post.file_ext ? (' · ' + esc(post.file_ext.toUpperCase())) : '') +
                  (srcs.length > 1 ? (' · Sources: ' + esc(allLabels)) : '') +
                '</div>' +
                tagsHtml,
                '<button type="button" class="modal-x">Close</button>' +
                (post.post_url ? '<button type="button" id="fp-open-src">Open Source</button>' : '') +
                (!tooBig ? '<button id="fp-add" class="primary">' + addBtnLabel + '</button>' : '<span class="muted">Video > 300 MB</span>'),
                (box) => {
                  box.classList.add("modal-wide");
                  const mThumb = box.querySelector("img.fp-match-thumb");
                  if (mThumb) mThumb.addEventListener("error", () => { mThumb.style.display = "none"; });
                  const stageWrap = box.querySelector("#fp-stage-wrap");
                  let comparing = false;
                  function mountSingle() {
                    if (!previewSrcKey) return;
                    if (isFeedVideo || isFeedGif) {
                      stageWrap.innerHTML = '<div id="fp-player-stage" style="width:100%;flex:1;min-height:0;border-radius:8px;overflow:hidden"></div>';
                      const pSlot = stageWrap.querySelector("#fp-player-stage");
                      const mediaSrc = "http://media.localhost/feed/" + previewSrcKey;
                      window.LBPlayer.mount(
                        pSlot,
                        { item: { width: post.width, height: post.height, duration: 0, path: "feed." + extLow }, bookmarks: [] },
                        ctx.prefs,
                        { onPrefPatch: (p) => ctx.savePrefsPatch(p), onToast: (msg) => ctx.toast(msg) },
                        {
                          isGif: isFeedGif,
                          modalMode: true,
                          srcUrl: mediaSrc,
                          mimeType: extLow === "webp" ? "image/webp" : (extLow === "apng" ? "image/png" : "image/gif"),
                          onSingleFrameFallback: () => {
                            pSlot.innerHTML = "";
                            mountImageViewer(pSlot, mediaSrc, 0, ic);
                          },
                        }
                      );
                    } else {
                      stageWrap.innerHTML = '<div id="fp-zoom-stage" style="width:100%;flex:1;min-height:0;border-radius:8px;overflow:hidden"></div>';
                      mountImageViewer(stageWrap.querySelector("#fp-zoom-stage"), "http://media.localhost/feed/" + previewSrcKey, 0, ic);
                    }
                  }
                  function mountCompare() {
                    if (!m) return;
                    stageWrap.innerHTML =
                      '<div class="feed-compare-split">' +
                        '<div class="feed-compare-pane">' +
                          '<div class="feed-compare-head"><strong>Feed Version</strong><span class="muted">' + post.width + '×' + post.height + (post.file_size ? (' · ' + fmtBytes(post.file_size)) : '') + '</span></div>' +
                          '<div id="fp-cmp-feed" style="flex:1;min-height:0;position:relative"></div>' +
                        '</div>' +
                        '<div class="feed-compare-pane">' +
                          '<div class="feed-compare-head"><strong>Your Library Copy</strong><span class="muted">' + m.local_width + '×' + m.local_height + ' · ' + fmtBytes(m.local_size) + '</span></div>' +
                          '<div id="fp-cmp-local" style="flex:1;min-height:0;position:relative"></div>' +
                        '</div>' +
                      '</div>';
                    const fSlot = stageWrap.querySelector("#fp-cmp-feed");
                    const lSlot = stageWrap.querySelector("#fp-cmp-local");
                    if (isFeedVideo && previewSrcKey) {
                      fSlot.innerHTML = '<video src="http://media.localhost/feed/' + esc(previewSrcKey) + '" controls autoplay loop muted playsinline style="width:100%;height:100%;object-fit:contain"></video>';
                    } else if (previewSrcKey) {
                      mountImageViewer(fSlot, "http://media.localhost/feed/" + previewSrcKey, 0, ic);
                    }
                    if (/\.(mp4|webm|mkv)$/i.test(m.local_path)) {
                      lSlot.innerHTML = '<video src="' + mediaUrl("file", m.local_path) + '" controls autoplay loop muted playsinline style="width:100%;height:100%;object-fit:contain"></video>';
                    } else {
                      mountImageViewer(lSlot, mediaUrl("file", m.local_path), 0, ic);
                    }
                  }
                  mountSingle();

                  const cmpBtn = box.querySelector("#fp-compare-btn");
                  if (cmpBtn) {
                    cmpBtn.addEventListener("click", () => {
                      comparing = !comparing;
                      cmpBtn.textContent = comparing ? "Single View" : "Compare Side-by-Side";
                      cmpBtn.classList.toggle("soft-accent", comparing);
                      if (comparing) mountCompare(); else mountSingle();
                    });
                  }
                  const openLocBtn = box.querySelector("#fp-open-local");
                  if (openLocBtn && m) {
                    openLocBtn.addEventListener("click", () => {
                      ctx.closeModal();
                      ctx.state.itemId = m.item_id;
                      ctx.render("item");
                    });
                  }
                  const openSrcBtn = box.querySelector("#fp-open-src");
                  if (openSrcBtn && post.post_url) {
                    openSrcBtn.addEventListener("click", async () => {
                      try {
                        await ctx.invoke("open_external_url", { url: post.post_url });
                      } catch (err) {
                        ctx.toast(String(err));
                      }
                    });
                  }
                  box.querySelectorAll(".feed-tag-pill").forEach((tb) => {
                    tb.addEventListener("click", () => {
                      const t = tb.dataset.tag;
                      ctx.closeModal();
                      const qEl = root.querySelector("#br-query");
                      if (qEl) {
                        qEl.value = t;
                        fetchFirstPage();
                      }
                    });
                  });
                  const addBtn = box.querySelector("#fp-add");
                  if (addBtn) {
                    if (post.in_library) addBtn.disabled = true;
                    addBtn.addEventListener("click", async () => {
                      addBtn.disabled = true;
                      addBtn.textContent = "Saving…";
                      try {
                        await ctx.invoke("add_feed_post", { post });
                        markTileSaved(tile, post);
                        addBtn.textContent = "✓ Saved";
                        addBtn.classList.add("saved-ok");
                        box.classList.add("save-success");
                        ctx.toast("Saved post to vault");
                        ctx.refreshBadges();
                        setTimeout(() => {
                          if (document.body.contains(addBtn)) {
                            ctx.closeModal({ animate: true });
                          }
                        }, 420);
                      } catch (err) {
                        ctx.toast(String(err));
                        addBtn.disabled = false;
                        addBtn.textContent = addBtnLabel;
                      }
                    });
                  }
                }
              );
            });
            frag.appendChild(tile);
          }
          grid.appendChild(frag);

          disconnectScrollIo();
          let footer = root.querySelector("#br-pager");
          if (footer) footer.remove();

          const mode = ctx.prefs.results || "pages";
          const entry = ensureFeedCache();
          const FEED_PAGE_SIZE = 60;
          if (!append && !posts.length) {
            grid.innerHTML = '<div class="empty-state"><strong>No posts returned</strong><p style="margin:6px 0 0">Try broader tags or add more feed sources.</p></div>';
            return;
          }

          footer = document.createElement("div");
          footer.id = "br-pager";
          footer.style.marginTop = "14px";

          if (mode === "scroll") {
            const shownCount = grid.querySelectorAll(".tile").length;
            const noMore = (reachedEnd || entry.reachedEnd) && shownCount >= entry.flatPosts.length;
            footer.style.textAlign = "center";
            if (noMore) {
              footer.innerHTML = '<span class="muted" style="font-size:12px">End of feed</span>';
            } else {
              footer.innerHTML = '<button id="br-more-btn">Load More…</button>';
              const moreBtn = footer.querySelector("#br-more-btn");
              const loadNextScroll = async () => {
                if (scrollLoading) return;
                scrollLoading = true;
                moreBtn.disabled = true;
                moreBtn.textContent = "Loading…";
                const mySeq = fetchSeq;
                try {
                  const curShown = grid.querySelectorAll(".tile").length;
                  // Serve next 60 buffered posts instantly from RAM before hitting network!
                  if (curShown < entry.flatPosts.length) {
                    const nextChunk = entry.flatPosts.slice(curShown, curShown + FEED_PAGE_SIZE);
                    renderFeedPosts(nextChunk, true);
                    return;
                  }
                  if (reachedEnd || entry.reachedEnd) {
                    renderFeedPosts([], true);
                    return;
                  }
                  const nextApi = Math.max(feedPage, entry.highestApiPage) + 1;
                  const nextPosts = await getApiPage(nextApi);
                  if (mySeq !== fetchSeq || ctx.state.pageName !== "browse") return;
                  feedPage = nextApi;
                  entry.page = feedPage;
                  if (!nextPosts.length) {
                    reachedEnd = true;
                    entry.reachedEnd = true;
                    renderFeedPosts([], true);
                  } else {
                    const nextChunk = entry.flatPosts.slice(curShown, curShown + FEED_PAGE_SIZE);
                    renderFeedPosts(nextChunk, true);
                  }
                } catch (err) {
                  ctx.toast(String(err));
                  moreBtn.disabled = false;
                  moreBtn.textContent = "Load More…";
                } finally {
                  scrollLoading = false;
                }
              };
              moreBtn.addEventListener("click", loadNextScroll);
              if (window.IntersectionObserver) {
                scrollIo = new IntersectionObserver((entries) => {
                  if (entries.some((e) => e.isIntersecting)) {
                    if (ctx.state.pageName !== "browse" || !document.body.contains(moreBtn)) {
                      disconnectScrollIo();
                      return;
                    }
                    loadNextScroll();
                  }
                }, { root: ctx.pageRoot, rootMargin: "420px" });
                scrollIo.observe(moreBtn);
              }
            }
          } else {
            // Pages mode (60/page) or Fit-screen mode: ← Prev | Page N | Next →
            footer.className = "row-between";
            const perPage = mode === "fit" ? calcFitCapacity() : FEED_PAGE_SIZE;
            const disableNext = entry.reachedEnd && feedPage * perPage >= entry.flatPosts.length;
            footer.innerHTML =
              '<button id="br-pg-prev" ' + (feedPage <= 1 ? "disabled" : "") + '>← Prev</button>' +
              '<span class="muted">Page ' + feedPage + (mode === "fit" ? " (Fit screen)" : "") + '</span>' +
              '<button id="br-pg-next" ' + (disableNext ? "disabled" : "") + '>Next →</button>';
            footer.querySelector("#br-pg-prev").addEventListener("click", () => {
              if (feedPage > 1) loadFeedView(feedPage - 1, false);
            });
            footer.querySelector("#br-pg-next").addEventListener("click", () => {
              if (!disableNext) loadFeedView(feedPage + 1, false);
            });
          }
          root.appendChild(footer);
        }

        async function loadFeedView(targetPage, forceRefresh, viewOpts) {
          const mySeq = ++fetchSeq;
          disconnectScrollIo();
          const curQuery = root.querySelector("#br-query").value;
          const curSfw = root.querySelector("#br-sfw").checked;
          const changed = curQuery !== activeFeed.query || curSfw !== activeFeed.sfw;
          activeFeed.query = curQuery;
          activeFeed.sfw = curSfw;
          if (changed || forceRefresh) {
            await ctx.invoke("upsert_feed", {
              id: activeFeed.id,
              name: activeFeed.name,
              sfw: curSfw,
              sources: activeFeed.sources,
              query: curQuery,
            });
          }
          if (forceRefresh) {
            delete ctx.state.browseCache[activeFeed.id];
          }
          const grid = root.querySelector("#br-grid");
          if (!ctx.prefs.feeds_network) {
            grid.innerHTML = '<div class="empty-state"><strong>Live feeds are paused</strong><p style="margin:6px 0 0">Click <strong>Enable Live Feeds</strong> above to load posts.</p></div>';
            return;
          }

          const entry = ensureFeedCache();
          const mode = ctx.prefs.results || "pages";
          const FEED_PAGE_SIZE = 60;
          feedPage = Math.max(1, targetPage || 1);
          entry.page = feedPage;
          reachedEnd = entry.reachedEnd;

          if (mode === "scroll") {
            if (!forceRefresh && entry.flatPosts.length > 0) {
              renderFeedPosts(entry.flatPosts.slice(0, FEED_PAGE_SIZE), false);
              return;
            }
            grid.innerHTML = '<div class="muted" style="padding:12px">Loading feed…</div>';
            try {
              await getApiPage(1);
              if (mySeq !== fetchSeq || ctx.state.pageName !== "browse") return;
              feedPage = 1;
              renderFeedPosts(entry.flatPosts.slice(0, FEED_PAGE_SIZE), false);
            } catch (err) {
              if (mySeq !== fetchSeq || ctx.state.pageName !== "browse") return;
              grid.innerHTML = '<div class="error-text">' + esc(err) + '</div>';
            }
            return;
          }

          // Pages (60/page) or Fit-screen mode: slice cleanly from flatPosts & fetch API pages only as needed
          const perPage = mode === "fit" ? calcFitCapacity() : FEED_PAGE_SIZE;
          const needed = feedPage * perPage;
          if (entry.flatPosts.length < needed && !entry.reachedEnd) {
            grid.innerHTML = '<div class="muted" style="padding:12px">Loading page ' + feedPage + '…</div>';
            try {
              while (entry.flatPosts.length < needed && !entry.reachedEnd) {
                const beforeLen = entry.flatPosts.length;
                const nextApi = entry.highestApiPage + 1;
                const batch = await getApiPage(nextApi);
                if (mySeq !== fetchSeq || ctx.state.pageName !== "browse") return;
                if (!batch.length || entry.flatPosts.length === beforeLen) {
                  entry.reachedEnd = true;
                  break;
                }
              }
            } catch (err) {
              if (mySeq !== fetchSeq || ctx.state.pageName !== "browse") return;
              grid.innerHTML = '<div class="error-text">' + esc(err) + '</div>';
              return;
            }
          }
          const slice = entry.flatPosts.slice((feedPage - 1) * perPage, feedPage * perPage);
          renderFeedPosts(slice, false);
          if (!(viewOpts && viewOpts.preserveScroll)) {
            ctx.pageRoot.scrollTo({ top: 0, behavior: "instant" });
          }
        }

        function fetchFirstPage() {
          return loadFeedView(1, true);
        }

        root.querySelector("#br-go").addEventListener("click", fetchFirstPage);
        root.querySelector("#br-sfw").addEventListener("change", fetchFirstPage);
        root.querySelector("#br-query").addEventListener("keydown", (e) => { if (e.key === "Enter") fetchFirstPage(); });
        const brQueryHelpBtn = root.querySelector("#br-query-help");
        if (brQueryHelpBtn) {
          brQueryHelpBtn.addEventListener("click", () => {
            const curQ = (root.querySelector("#br-query") && root.querySelector("#br-query").value) || "";
            const curSfw = !!(root.querySelector("#br-sfw") && root.querySelector("#br-sfw").checked);
            const examples = [
              "score:>50 order:score",
              "order:favs type:video",
              "width:>=1920 ratio:>1.5 -sketch",
              "artist:wlop score:>=20",
              "rating:g order:random",
              "pages:>20 order:popular",
            ];
            ctx.showModal(
              "Unified Browse Query & Live Translator",
              '<div class="col" style="gap:10px;font-size:12.5px">' +
                '<p class="muted" style="margin:0">Write one query — Personal Booru automatically translates it into each site\u2019s native syntax (<code>sort:score:desc</code> on Gelbooru, <code>score.gt:50</code> + URL sort on Derpibooru, <code>type:webm</code> on e621, <code>order[rating]</code> on MangaDex, etc.) and filters unsupported constraints locally.</p>' +
                '<div style="display:grid;grid-template-columns:1fr 1fr;gap:6px 14px;background:var(--bg-soft);border:1px solid var(--border);border-radius:var(--radius-sm);padding:8px 10px;font-size:12px">' +
                  '<div><strong>Sort</strong>: <code>order:score</code> <code>order:favs</code> <code>order:popular</code> <code>order:newest</code> <code>order:oldest</code> <code>order:random</code></div>' +
                  '<div><strong>Score / Favs</strong>: <code>score:&gt;50</code> <code>score:10..100</code> <code>favs:&gt;=25</code></div>' +
                  '<div><strong>Media</strong>: <code>type:video</code> <code>type:gif</code> <code>type:animated</code> <code>type:image</code> <code>type:mp4</code> <code>type:webm</code></div>' +
                  '<div><strong>Dimensions / Manga</strong>: <code>width:&gt;=1920</code> <code>height:&gt;=1080</code> <code>ratio:&gt;1.5</code> <code>pages:&gt;20</code></div>' +
                  '<div><strong>Rating</strong>: <code>rating:g</code> <code>rating:s</code> <code>rating:q</code> <code>rating:e</code> <code>-rating:e</code></div>' +
                  '<div><strong>Tags</strong>: <code>blue_sky</code> <code>-sketch</code> <code>artist:name</code> <em>(site aliases like <code>sort:score</code> also work)</em></div>' +
                '</div>' +
                '<div class="row" style="gap:6px;flex-wrap:wrap">' +
                  '<span class="muted" style="font-size:11.5px">Examples:</span>' +
                  examples.map((ex) => '<button type="button" class="sm br-q-ex" data-q="' + esc(ex) + '" style="font-family:var(--mono);font-size:11px">' + esc(ex) + '</button>').join("") +
                '</div>' +
                '<div class="row" style="gap:8px">' +
                  '<input id="br-qh-input" type="search" value="' + esc(curQ) + '" placeholder="Type a query to see live per-site translations…" style="flex:1;font-family:var(--mono);font-size:12.5px" />' +
                  '<label class="row" style="cursor:pointer;white-space:nowrap;font-size:12px"><input id="br-qh-sfw" type="checkbox" ' + (curSfw ? "checked" : "") + '/> SFW</label>' +
                '</div>' +
                '<div id="br-qh-table" style="max-height:240px;overflow-y:auto;border:1px solid var(--border);border-radius:var(--radius-sm);background:var(--bg)"></div>' +
              '</div>',
              '<button type="button" class="modal-x">Close</button>' +
              '<button id="br-qh-apply" type="button" class="primary">Apply to Search</button>',
              (box) => {
                const inp = box.querySelector("#br-qh-input");
                const sfwEl = box.querySelector("#br-qh-sfw");
                const tbl = box.querySelector("#br-qh-table");
                let reqSeq = 0;
                async function refreshPreview() {
                  const seq = ++reqSeq;
                  const sources = (activeFeed.sources && activeFeed.sources.length)
                    ? activeFeed.sources
                    : ["danbooru", "gelbooru", "e621", "derpibooru", "mangadex"];
                  try {
                    const rows = await ctx.invoke("preview_browse_query", {
                      sources,
                      query: inp.value,
                      sfw: !!sfwEl.checked,
                    });
                    if (seq !== reqSeq) return;
                    if (!rows || !rows.length) {
                      tbl.innerHTML = '<div class="muted" style="padding:10px;font-size:12px">Add one or more sources to preview translations.</div>';
                      return;
                    }
                    tbl.innerHTML = rows.map((r) => {
                      const paramsStr = (r.extra_params || []).map((kv) => kv[0] + "=" + kv[1]).join("&");
                      const notesStr = (r.notes || []).join(" · ");
                      return (
                        '<div style="padding:7px 10px;border-bottom:1px solid var(--border);display:grid;grid-template-columns:130px 1fr;gap:8px;align-items:start">' +
                          '<div>' +
                            '<strong style="font-size:12px;display:block">' + esc(r.site_name) + '</strong>' +
                            '<span class="muted" style="font-size:10.5px">' + esc(r.engine) + '</span>' +
                          '</div>' +
                          '<div style="min-width:0">' +
                            (r.skipped_sfw
                              ? '<span class="muted" style="font-size:11.5px;font-style:italic">Skipped (NSFW site while SFW mode is active)</span>'
                              : '<code style="font-size:11.5px;word-break:break-word;display:block">' + esc(r.query || "(all posts)") + '</code>' +
                                (paramsStr ? '<div class="muted" style="font-size:10.5px;font-family:var(--mono);margin-top:2px">+ ' + esc(paramsStr) + '</div>' : '') +
                                (notesStr ? '<div style="font-size:10.5px;color:#f6cf7f;margin-top:2px">' + esc(notesStr) + '</div>' : '')) +
                          '</div>' +
                        '</div>'
                      );
                    }).join("");
                  } catch (err) {
                    tbl.innerHTML = '<div class="error-text" style="padding:10px">' + esc(err) + '</div>';
                  }
                }
                inp.addEventListener("input", refreshPreview);
                sfwEl.addEventListener("change", refreshPreview);
                box.querySelectorAll(".br-q-ex").forEach((b) => {
                  b.addEventListener("click", () => {
                    inp.value = b.dataset.q || "";
                    refreshPreview();
                    inp.focus();
                  });
                });
                box.querySelector("#br-qh-apply").addEventListener("click", () => {
                  const qEl = root.querySelector("#br-query");
                  const sEl = root.querySelector("#br-sfw");
                  if (qEl) qEl.value = inp.value;
                  if (sEl) sEl.checked = !!sfwEl.checked;
                  ctx.closeModal();
                  fetchFirstPage();
                });
                refreshPreview();
                inp.focus();
              }
            );
          });
        }
        brSizeSel.addEventListener("change", () => {
          const sz = brSizeSel.value;
          ctx.savePrefsPatch({ size: sz });
          const g = root.querySelector("#br-grid");
          if (g) {
            g.classList.remove("size-S", "size-M", "size-L", "size-XL");
            g.classList.add("size-" + sz);
          }
          if ((ctx.prefs.results || "pages") === "fit") loadFeedView(1, false);
        });
        brPagingSel.addEventListener("change", () => {
          const m = brPagingSel.value;
          ctx.savePrefsPatch({ results: m });
          const g = root.querySelector("#br-grid");
          if (g) g.classList.toggle("mode-fit", m === "fit");
          loadFeedView(1, false);
        });
        root.querySelectorAll("#br-layout-seg button[data-gl]").forEach((btn) => {
          btn.addEventListener("click", () => {
            const gl = btn.dataset.gl;
            ctx.savePrefsPatch({ grid_layout: gl });
            const g = root.querySelector("#br-grid");
            if (g) {
              g.classList.remove("layout-packed", "aspect-orig");
              if (gl === "packed") g.classList.add("layout-packed");
              else if (gl === "orig") g.classList.add("aspect-orig");
            }
            root.querySelectorAll("#br-layout-seg button[data-gl]").forEach((b) => b.classList.toggle("active", b.dataset.gl === gl));
          });
        });

        // Instant auto-populate (from cache if unchanged, or live fetch immediately)
        const cached = ctx.state.browseCache[activeFeed.id];
        if (cached && cached.key === currentCacheKey() && cached.flatPosts.length) {
          await loadFeedView(cached.page || 1, false, { preserveScroll: !!ctx.preserveScroll });
        } else if (ctx.prefs.feeds_network) {
          loadFeedView(1, false);
        }
      }
    },

    async renderSettings(ctx) {
      const root = ctx.pageRoot;
      const p = ctx.prefs;
      const accounts = await ctx.invoke("list_site_accounts");
      if (ctx.isRenderStale && ctx.isRenderStale()) return;
      root.innerHTML =
        '<div class="card page-header">' +
          '<div class="row-between">' +
            '<div><h2>Settings</h2><div class="muted" style="font-size:12px">Layout preferences, background tagging, online accounts, and vault security.</div></div>' +
            '<button id="s-show-keys" class="sm ghost">? Shortcuts</button>' +
          '</div>' +
        '</div>' +
        '<div class="settings-grid">' +
          '<div class="card col">' +
            '<h3>Display &amp; Layout</h3>' +
            '<div class="prefs-2x2">' +
              '<label>Navigation side<select id="s-nav"><option value="left">Left</option><option value="right">Right</option></select></label>' +
              '<label>Tag sidebar<select id="s-tags"><option value="left">Left</option><option value="right">Right</option><option value="hidden">Hidden</option></select></label>' +
              '<label>Library view<select id="s-res"><option value="pages">Pages</option><option value="scroll">Scroll</option><option value="fit">Fit</option></select></label>' +
              '<label>Default tile size<select id="s-size"><option value="S">Small</option><option value="M">Medium</option><option value="L">Large</option><option value="XL">Extra Large</option></select></label>' +
            '</div>' +
            '<div style="border-top:1px solid var(--border);padding-top:10px;margin-top:4px" class="col">' +
              '<div class="row-between">' +
                '<label class="row" style="cursor:pointer;font-weight:500"><input id="s-nsfw-blur" type="checkbox" ' + (p.nsfw_blur !== false ? "checked" : "") + '/> Blur thumbnails on unlock</label>' +
                '<div style="width:42px;height:24px;border-radius:4px;overflow:hidden;border:1px solid var(--border);flex-shrink:0" title="Live blur preview">' +
                  '<div id="s-nsfw-preview" style="width:100%;height:100%;background:linear-gradient(135deg,#f43f5e 0%,#fb923c 35%,#38bdf8 70%,#a855f7 100%);filter:' + (p.nsfw_blur !== false ? ('blur(' + (p.nsfw_blur_px || 28) + 'px)') : 'none') + ';transform:' + (p.nsfw_blur !== false ? 'scale(1.25)' : 'scale(1)') + '"></div>' +
                '</div>' +
              '</div>' +
              '<div class="muted" style="font-size:11.5px;margin-top:2px">Vaults always open blurred. Click any blurred thumbnail to unblur, and use <strong>Reblur</strong> in the sidebar or <kbd>Ctrl+B</kbd> to blur again.</div>' +
              '<div id="s-nsfw-opts" class="col" style="gap:8px;margin-top:6px;' + (p.nsfw_blur !== false ? '' : 'opacity:0.45') + '">' +
                '<label class="row-between" style="gap:10px"><span class="muted" style="font-size:12px;white-space:nowrap">Blur scope</span><select id="s-nsfw-scope" ' + (p.nsfw_blur !== false ? '' : 'disabled') + ' style="flex:1"><option value="all"' + (p.nsfw_blur_scope !== "nsfw" ? ' selected' : '') + '>All thumbnails (safest — includes untagged)</option><option value="nsfw"' + (p.nsfw_blur_scope === "nsfw" ? ' selected' : '') + '>NSFW &amp; untagged only</option></select></label>' +
                '<label class="row-between" style="gap:10px"><span class="muted" style="font-size:12px;white-space:nowrap">Blur strength</span><input id="s-nsfw-px" type="range" min="2" max="48" step="1" value="' + (p.nsfw_blur_px || 28) + '" ' + (p.nsfw_blur !== false ? '' : 'disabled') + ' style="flex:1" /><span id="s-nsfw-px-val" class="muted" style="font-size:12px;font-family:var(--mono);width:36px;text-align:right">' + (p.nsfw_blur_px || 28) + 'px</span></label>' +
                '<div class="row-between" style="gap:8px;flex-wrap:wrap">' +
                  '<label class="row" style="gap:8px"><span class="muted" style="font-size:12px;white-space:nowrap">Auto-reblur after inactivity (sec)</span><input id="s-nsfw-idle" type="number" min="0" max="3600" step="5" value="' + (p.nsfw_reblur_idle_sec || 0) + '" placeholder="0 (off)" ' + (p.nsfw_blur !== false ? '' : 'disabled') + ' style="width:82px" /></label>' +
                  '<div class="row nsfw-idle-presets" style="gap:4px">' +
                    '<button type="button" class="sm ghost nsfw-idle-btn" data-sec="0" ' + (p.nsfw_blur !== false ? '' : 'disabled') + '>Off</button>' +
                    '<button type="button" class="sm ghost nsfw-idle-btn" data-sec="30" ' + (p.nsfw_blur !== false ? '' : 'disabled') + '>30s</button>' +
                    '<button type="button" class="sm ghost nsfw-idle-btn" data-sec="60" ' + (p.nsfw_blur !== false ? '' : 'disabled') + '>60s</button>' +
                    '<button type="button" class="sm ghost nsfw-idle-btn" data-sec="300" ' + (p.nsfw_blur !== false ? '' : 'disabled') + '>5m</button>' +
                  '</div>' +
                '</div>' +
                '<div class="row" style="gap:14px;flex-wrap:wrap">' +
                  '<label class="row" style="cursor:pointer;font-size:12px"><input id="s-nsfw-sens" type="checkbox" ' + (p.nsfw_blur_sensitive ? "checked" : "") + ' ' + (p.nsfw_blur !== false ? '' : 'disabled') + '/> Also blur Sensitive (s)</label>' +
                  '<label class="row" style="cursor:pointer;font-size:12px"><input id="s-nsfw-hover" type="checkbox" ' + (p.nsfw_blur_hover_reveal ? "checked" : "") + ' ' + (p.nsfw_blur !== false ? '' : 'disabled') + '/> Unblur on hover</label>' +
                '</div>' +
              '</div>' +
            '</div>' +
          '</div>' +
          '<div class="card col">' +
            '<h3>AI Tagging &amp; Background Queue</h3>' +
            '<p class="muted" style="margin:0;font-size:12px">Controls automatic tagging on unlock and background pre-tagging while locked. Tagging is always resumable if stopped.</p>' +
            '<label class="row" style="cursor:pointer"><input id="s-auto-unlock" type="checkbox" ' + (p.auto_tag_on_unlock !== false ? "checked" : "") + '/> Automatically tag new files on unlock &amp; import</label>' +
            '<label class="row" style="cursor:pointer"><input id="s-toa" type="checkbox" ' + (p.tag_on_add ? "checked" : "") + '/> Enable background tagging while locked</label>' +
            '<label id="s-quiet-wrap" class="row-between" style="' + (p.tag_on_add ? "" : "opacity:0.45") + '"><span class="muted" style="font-size:12.5px">Quiet delay before tagging (seconds)</span><input id="s-quiet" type="number" min="5" max="3600" style="width:92px" value="' + (p.tag_quiet_sec || 120) + '" ' + (p.tag_on_add ? "" : "disabled") + ' /></label>' +
          '</div>' +
          '<div class="card col">' +
            '<h3>Browse Network &amp; Site Accounts</h3>' +
            '<label class="row" style="cursor:pointer"><input id="s-net" type="checkbox" ' + (p.feeds_network ? "checked" : "") + '/> Allow live feed browsing while unlocked (cleared automatically on lock)</label>' +
            '<div class="col" style="gap:6px">' +
              '<div class="row" style="gap:6px">' +
                '<select id="ac-site" style="width:136px">' +
                  '<option value="danbooru">Danbooru</option><option value="gelbooru">Gelbooru</option><option value="e621">e621</option><option value="safebooru">Safebooru</option><option value="derpibooru">Derpibooru</option>' +
                '</select>' +
                '<input id="ac-user" type="text" placeholder="Username" style="flex:1;min-width:120px" />' +
              '</div>' +
              '<div class="row" style="gap:6px">' +
                '<input id="ac-key" type="password" placeholder="API key" style="flex:1;min-width:120px" />' +
                '<button id="ac-save" class="primary" disabled>Save Account</button>' +
              '</div>' +
            '</div>' +
            '<div id="ac-list" class="col" style="gap:4px"></div>' +
          '</div>' +
          '<div class="card col">' +
            '<h3>AI Engine &amp; GPU Diagnostics</h3>' +
            '<p class="muted" style="margin:0;font-size:12px">Checks your local AI tagging engine and NVIDIA CUDA GPU acceleration.</p>' +
            '<div class="col" style="gap:8px">' +
              '<div><button id="s-check-py">Check Engine &amp; GPU</button></div>' +
              '<div id="s-py-out" class="row" style="gap:6px"></div>' +
            '</div>' +
          '</div>' +
          '<div class="card col span-full">' +
            '<h3>Vault Management</h3>' +
            '<div class="row-between" style="flex-wrap:nowrap;gap:12px">' +
              '<div><strong style="font-size:13px">Vault Password</strong><div class="muted" style="font-size:12px">Update your password without re-encrypting media.</div></div>' +
              '<button id="s-change-pw" class="sm" style="flex-shrink:0">Change Password…</button>' +
            '</div>' +
            (ctx.session && ctx.session.can_manage_decoy
              ? '<hr style="border:0;border-top:1px solid var(--border);margin:4px 0" />' +
                '<div class="row-between" style="flex-wrap:nowrap;gap:12px">' +
                  '<div><div class="row" style="gap:6px"><strong style="font-size:13px">Decoy Vault (Alternate Password)</strong>' + (p.decoy_theme ? '<span class="badge ok-badge">Enabled · ' + esc(p.decoy_theme) + '</span>' : '<span class="badge muted-badge">Off</span>') + '</div><div class="muted" style="font-size:12px;margin-top:2px">Set an alternate password that opens a themed SFW decoy vault instead of this vault.</div></div>' +
                  '<button id="s-decoy-cfg" class="sm" style="flex-shrink:0">Configure Decoy…</button>' +
                '</div>' +
                '<hr style="border:0;border-top:1px solid var(--border);margin:4px 0" />' +
                '<div class="row-between" style="flex-wrap:nowrap;gap:12px">' +
                  '<div><strong style="font-size:13px">Vault Storage &amp; Compaction</strong><div id="s-storage-info" class="muted" style="font-size:12px">Checking container size…</div></div>' +
                  '<button id="s-compact" class="sm" style="flex-shrink:0" disabled>Compact Vault</button>' +
                '</div>'
              : '') +
            '<hr style="border:0;border-top:1px solid var(--border);margin:4px 0" />' +
            '<div class="row-between" style="flex-wrap:nowrap;gap:12px">' +
              '<div><strong style="font-size:13px">Reset Index</strong><div class="muted" style="font-size:12px">Clear tags &amp; thumbnails to re-tag from scratch. Media is kept.</div></div>' +
              '<button id="s-startover" class="sm danger" style="flex-shrink:0">Start Over…</button>' +
            '</div>' +
          '</div>' +
          '<div class="card col hk-card" id="s-hotkeys-card">' +
            '<div class="hk-head">' +
              '<div>' +
                '<h3>Keyboard &amp; Hotkeys</h3>' +
                '<div class="muted" style="font-size:12px">Click any key chip to record a key, modifier combo (Ctrl+Shift+K), double/triple tap, or hold. Click the left mode badge to cycle 1× / 2× / 3× / Hold.</div>' +
              '</div>' +
              '<div class="hk-timing-bar">' +
                '<label class="hk-timing-field" title="Maximum gap between taps for 2× and 3× hotkeys"><span>Tap window</span><input id="s-hk-tap-ms" type="number" min="150" max="1000" step="25" value="' + (p.hotkey_tap_ms || 400) + '" /><span>ms</span></label>' +
                '<label class="hk-timing-field" title="How long a key must be held for Hold hotkeys"><span>Hold</span><input id="s-hk-hold-ms" type="number" min="200" max="2000" step="50" value="' + (p.hotkey_hold_ms || 450) + '" /><span>ms</span></label>' +
                '<button id="s-hk-reset-all" type="button" class="sm ghost">Reset Defaults</button>' +
              '</div>' +
            '</div>' +
            '<div id="s-hotkeys-body" class="col" style="gap:12px"></div>' +
          '</div>' +
          '<div class="card col" style="gap:10px;grid-column:1 / -1">' +
            '<div class="row-between" style="flex-wrap:wrap;gap:8px">' +
              '<div>' +
                '<div class="row" style="gap:8px">' +
                  '<strong style="font-size:14px">Components &amp; One-Click Setup</strong>' +
                  '<span id="s-env-mode" class="badge muted-badge" hidden></span>' +
                '</div>' +
                '<div id="s-env-status" class="muted" style="font-size:12px;margin-top:2px">Optional tools stay out of the main .exe so updates stay small and fast.</div>' +
              '</div>' +
              '<button id="s-env-refresh" type="button" class="sm ghost">Refresh</button>' +
            '</div>' +
            '<div id="s-env-prog" class="card" style="margin:0;padding:8px 10px;font-size:12px;background:var(--bg-soft);color:#7dd3fc" hidden></div>' +
            '<div id="s-env-list" class="col" style="gap:8px"><div class="muted" style="font-size:12px">Checking installed components…</div></div>' +
          '</div>' +
          '<div class="card col" style="gap:10px;grid-column:1 / -1">' +
            '<div class="row-between" style="flex-wrap:wrap;gap:8px">' +
              '<div>' +
                '<div class="row" style="gap:8px">' +
                  '<strong style="font-size:14px">Auto-Update</strong>' +
                  '<span id="s-upd-ver" class="badge">v…</span>' +
                  '<span id="s-upd-badge" class="badge" hidden></span>' +
                '</div>' +
                '<div id="s-upd-status" class="muted" style="font-size:12px;margin-top:2px">Checks GitHub Releases (or any custom HTTPS / Tailscale manifest URL) only when you ask or enable auto-check.</div>' +
              '</div>' +
              '<div class="row" style="gap:6px">' +
                '<button id="s-upd-spec" type="button" class="sm ghost">Manifest Format</button>' +
                '<button id="s-upd-check" type="button" class="sm">Check for Updates</button>' +
                '<button id="s-upd-dl" type="button" class="sm primary" hidden>Download Update</button>' +
                '<button id="s-upd-install" type="button" class="sm primary" hidden>Install &amp; Restart</button>' +
              '</div>' +
            '</div>' +
            '<div id="s-upd-notes" class="card" style="margin:0;padding:8px 10px;font-size:12px;background:var(--bg-soft)" hidden></div>' +
            '<div class="row" style="gap:8px;flex-wrap:wrap">' +
              '<input id="s-upd-url" type="url" value="' + esc(p.update_url || "") + '" placeholder="https://github.com/Nallek/personal-booru/releases/latest/download/latest.json" style="flex:1;min-width:260px;font-family:var(--mono);font-size:12px" />' +
              '<select id="s-upd-ch" title="Release channel">' +
                '<option value="stable">Stable channel</option>' +
                '<option value="beta">Beta channel</option>' +
              '</select>' +
              '<label class="row" style="cursor:pointer;font-size:12px;white-space:nowrap"><input id="s-upd-auto" type="checkbox" ' + (p.auto_check_updates ? "checked" : "") + '/> Auto-check on launch</label>' +
            '</div>' +
          '</div>' +
        '</div>';

      root.querySelector("#s-show-keys").addEventListener("click", () => ctx.showShortcutsModal());
      root.querySelector("#s-nav").value = p.nav || "left";
      root.querySelector("#s-tags").value = p.tags || "left";
      root.querySelector("#s-res").value = p.results || "pages";
      root.querySelector("#s-size").value = p.size || "M";

      root.querySelector("#s-nav").addEventListener("change", (e) => ctx.savePrefsPatch({ nav: e.target.value }));
      root.querySelector("#s-tags").addEventListener("change", (e) => ctx.savePrefsPatch({ tags: e.target.value }));
      root.querySelector("#s-res").addEventListener("change", (e) => ctx.savePrefsPatch({ results: e.target.value }));
      root.querySelector("#s-size").addEventListener("change", (e) => ctx.savePrefsPatch({ size: e.target.value }));
      const nsfwBlurCb = root.querySelector("#s-nsfw-blur");
      const nsfwOpts = root.querySelector("#s-nsfw-opts");
      const nsfwScopeSel = root.querySelector("#s-nsfw-scope");
      const nsfwPxIn = root.querySelector("#s-nsfw-px");
      const nsfwPxVal = root.querySelector("#s-nsfw-px-val");
      const nsfwIdleIn = root.querySelector("#s-nsfw-idle");
      const nsfwIdleBtns = Array.from(root.querySelectorAll(".nsfw-idle-btn"));
      const nsfwSensCb = root.querySelector("#s-nsfw-sens");
      const nsfwHoverCb = root.querySelector("#s-nsfw-hover");
      const nsfwPrev = root.querySelector("#s-nsfw-preview");
      if (nsfwBlurCb) {
        const syncIdleBtns = () => {
          const cur = Math.max(0, Math.min(3600, parseInt(nsfwIdleIn.value, 10) || 0));
          for (const b of nsfwIdleBtns) {
            const sec = parseInt(b.dataset.sec, 10);
            b.classList.toggle("soft-accent", sec === cur);
            b.classList.toggle("ghost", sec !== cur);
          }
        };
        const syncNsfwPreview = () => {
          const on = !!nsfwBlurCb.checked;
          const px = Math.max(2, Math.min(48, parseInt(nsfwPxIn.value, 10) || 28));
          if (nsfwOpts) nsfwOpts.style.opacity = on ? "1" : "0.45";
          if (nsfwScopeSel) nsfwScopeSel.disabled = !on;
          nsfwPxIn.disabled = !on;
          nsfwIdleIn.disabled = !on;
          for (const b of nsfwIdleBtns) b.disabled = !on;
          nsfwSensCb.disabled = !on;
          nsfwHoverCb.disabled = !on;
          if (nsfwPxVal) nsfwPxVal.textContent = px + "px";
          if (nsfwPrev) {
            nsfwPrev.style.filter = on ? ("blur(" + px + "px)") : "none";
            nsfwPrev.style.transform = on ? "scale(1.25)" : "scale(1)";
          }
          document.documentElement.style.setProperty("--nsfw-blur-px", px + "px");
          syncIdleBtns();
        };
        syncIdleBtns();
        nsfwBlurCb.addEventListener("change", () => {
          if (nsfwBlurCb.checked) ctx.state.nsfwBlurActive = true;
          syncNsfwPreview();
          ctx.savePrefsPatch({ nsfw_blur: !!nsfwBlurCb.checked });
        });
        if (nsfwScopeSel) {
          nsfwScopeSel.addEventListener("change", () => {
            ctx.savePrefsPatch({ nsfw_blur_scope: nsfwScopeSel.value === "nsfw" ? "nsfw" : "all" });
          });
        }
        nsfwPxIn.addEventListener("input", syncNsfwPreview);
        nsfwPxIn.addEventListener("change", () => {
          syncNsfwPreview();
          ctx.savePrefsPatch({ nsfw_blur_px: Math.max(2, Math.min(48, parseInt(nsfwPxIn.value, 10) || 28)) });
        });
        const commitIdle = (val) => {
          const sec = Math.max(0, Math.min(3600, parseInt(val, 10) || 0));
          nsfwIdleIn.value = String(sec);
          syncIdleBtns();
          ctx.savePrefsPatch({ nsfw_reblur_idle_sec: sec });
        };
        nsfwIdleIn.addEventListener("change", () => commitIdle(nsfwIdleIn.value));
        for (const b of nsfwIdleBtns) {
          b.addEventListener("click", () => commitIdle(b.dataset.sec));
        }
        nsfwSensCb.addEventListener("change", () => ctx.savePrefsPatch({ nsfw_blur_sensitive: !!nsfwSensCb.checked }));
        nsfwHoverCb.addEventListener("change", () => ctx.savePrefsPatch({ nsfw_blur_hover_reveal: !!nsfwHoverCb.checked }));
      }
      const quietEl = root.querySelector("#s-quiet");
      const quietWrap = root.querySelector("#s-quiet-wrap");
      const autoUnlockEl = root.querySelector("#s-auto-unlock");
      if (autoUnlockEl) {
        autoUnlockEl.addEventListener("change", (e) => {
          ctx.savePrefsPatch({ auto_tag_on_unlock: e.target.checked });
        });
      }
      root.querySelector("#s-toa").addEventListener("change", (e) => {
        const on = e.target.checked;
        quietEl.disabled = !on;
        quietWrap.style.opacity = on ? "1" : "0.45";
        ctx.savePrefsPatch({ tag_on_add: on });
      });
      quietEl.addEventListener("change", (e) => ctx.savePrefsPatch({ tag_quiet_sec: parseInt(e.target.value, 10) || 120 }));
      root.querySelector("#s-net").addEventListener("change", async (e) => {
        await ctx.invoke("set_feeds_network", { enabled: e.target.checked });
        ctx.prefs.feeds_network = e.target.checked;
      });

      const acList = root.querySelector("#ac-list");
      if (!accounts.length) {
        acList.innerHTML = '<div class="muted" style="font-size:12px">No site API accounts saved yet.</div>';
      } else {
        for (const ac of accounts) {
          const row = document.createElement("div");
          row.className = "row-between";
          row.innerHTML = '<span><strong>' + esc(ac.site) + '</strong> — ' + esc(ac.user) + '</span><button class="sm danger">Remove</button>';
          row.querySelector("button").addEventListener("click", async () => {
            await ctx.invoke("delete_site_account", { site: ac.site });
            ctx.render("settings");
          });
          acList.appendChild(row);
        }
      }
      const acUser = root.querySelector("#ac-user");
      const acKey = root.querySelector("#ac-key");
      const acSave = root.querySelector("#ac-save");
      const syncAcBtn = () => { acSave.disabled = !(acUser.value.trim() && acKey.value.trim()); };
      acUser.addEventListener("input", syncAcBtn);
      acKey.addEventListener("input", syncAcBtn);
      acSave.addEventListener("click", async () => {
        if (acSave.disabled) return;
        await ctx.invoke("upsert_site_account", {
          site: root.querySelector("#ac-site").value,
          user: acUser.value,
          key: acKey.value,
        });
        ctx.toast("Saved account");
        ctx.render("settings");
      });

      root.querySelector("#s-check-py").addEventListener("click", async () => {
        const out = root.querySelector("#s-py-out");
        out.innerHTML = '<span class="muted">Checking…</span>';
        const info = await ctx.invoke("check_python_env");
        if (info.ok) {
          out.innerHTML =
            '<span class="badge ok-badge">✓ Python ' + esc(info.python_version) + '</span>' +
            (info.cuda_available
              ? '<span class="badge ok-badge">✓ CUDA · ' + esc(info.gpu_name) + '</span>'
              : '<span class="badge warn-badge">CPU only</span>');
        } else {
          out.innerHTML = '<span class="badge danger-badge">Error: ' + esc(info.error) + '</span>';
        }
      });

      root.querySelector("#s-change-pw").addEventListener("click", () => {
        ctx.showModal(
          "Change Vault Password",
          '<form id="cp-form" class="col" style="gap:10px" autocomplete="off">' +
            '<label class="col" style="gap:4px"><span class="muted" style="font-size:12px">Current password</span><input id="cp-cur" type="password" autocomplete="current-password" required /></label>' +
            '<label class="col" style="gap:4px"><span class="muted" style="font-size:12px">New password</span><input id="cp-new" type="password" autocomplete="new-password" required /></label>' +
            '<label class="col" style="gap:4px"><span class="muted" style="font-size:12px">Confirm new password</span><input id="cp-cfm" type="password" autocomplete="new-password" required /></label>' +
            '<div class="row-between">' +
              '<label class="row" style="cursor:pointer;font-size:12px;color:var(--muted)"><input id="cp-show" type="checkbox" /> Show passwords</label>' +
              '<span id="cp-caps" style="font-size:12px;color:#f6cf7f" hidden>Caps Lock is on</span>' +
            '</div>' +
            '<div id="cp-err" class="error-text" style="font-size:12px;min-height:16px"></div>' +
          '</form>',
          '<button type="button" class="modal-x">Cancel</button><button id="cp-submit" class="primary" disabled>Update Password</button>',
          (box) => {
            const formEl = box.querySelector("#cp-form");
            const curEl = box.querySelector("#cp-cur");
            const newEl = box.querySelector("#cp-new");
            const cfmEl = box.querySelector("#cp-cfm");
            const showEl = box.querySelector("#cp-show");
            const capsEl = box.querySelector("#cp-caps");
            const errEl = box.querySelector("#cp-err");
            const subBtn = box.querySelector("#cp-submit");
            const sync = () => {
              const ok = curEl.value.length > 0 && newEl.value.length > 0 && newEl.value === cfmEl.value;
              subBtn.disabled = !ok;
              if (cfmEl.value.length > 0 && newEl.value !== cfmEl.value) {
                errEl.textContent = "New passwords do not match.";
              } else {
                errEl.textContent = "";
              }
            };
            const checkCaps = (e) => {
              if (e.getModifierState) capsEl.hidden = !e.getModifierState("CapsLock");
            };
            [curEl, newEl, cfmEl].forEach((el) => {
              el.addEventListener("input", sync);
              el.addEventListener("keydown", checkCaps);
              el.addEventListener("keyup", checkCaps);
            });
            showEl.addEventListener("change", () => {
              const t = showEl.checked ? "text" : "password";
              curEl.type = t; newEl.type = t; cfmEl.type = t;
            });
            setTimeout(() => curEl.focus(), 30);
            const doSubmit = async () => {
              if (subBtn.disabled) return;
              subBtn.disabled = true;
              errEl.textContent = "";
              try {
                await ctx.invoke("change_password", {
                  currentPassword: curEl.value,
                  newPassword: newEl.value,
                });
                curEl.value = "";
                newEl.value = "";
                cfmEl.value = "";
                ctx.closeModal();
                ctx.toast("Vault password updated.");
              } catch (e) {
                const msg = String(e || "");
                errEl.textContent = msg.includes("bad_password")
                  ? "Current password is incorrect."
                  : ("Failed to update password: " + msg);
                subBtn.disabled = false;
              }
            };
            formEl.addEventListener("submit", (e) => { e.preventDefault(); doSubmit(); });
            subBtn.addEventListener("click", doSubmit);
          }
        );
      });

      const decoyCfgBtn = root.querySelector("#s-decoy-cfg");
      if (decoyCfgBtn) {
        decoyCfgBtn.addEventListener("click", () => {
          ctx.showModal(
            "Decoy Vault (Alternate Password)",
            '<form id="dc-form" class="col" style="gap:10px" autocomplete="off">' +
              '<p class="muted" style="margin:0;font-size:12px">Entering the decoy password on the unlock screen opens a separate SFW vault with the chosen theme while keeping your real vault untouched.</p>' +
              '<label class="col" style="gap:4px"><span class="muted" style="font-size:12px">Real vault password (required to confirm)</span><input id="dc-cur" type="password" required /></label>' +
              '<label class="col" style="gap:4px"><span class="muted" style="font-size:12px">Decoy password (leave blank to disable decoy)</span><input id="dc-pw" type="password" placeholder="Alternate password" /></label>' +
              '<label class="col" style="gap:4px"><span class="muted" style="font-size:12px">Confirm decoy password</span><input id="dc-cfm" type="password" placeholder="Confirm decoy password" /></label>' +
              '<label class="col" style="gap:4px"><span class="muted" style="font-size:12px">Decoy theme</span>' +
                '<select id="dc-theme">' +
                  '<option value="cats">Cats</option>' +
                  '<option value="nature">Nature</option>' +
                  '<option value="sfw-assorted">SFW Assorted</option>' +
                  '<option value="sfw-anime">SFW Anime / Manga</option>' +
                '</select>' +
              '</label>' +
              '<div id="dc-err" class="error-text" style="font-size:12px;min-height:16px"></div>' +
            '</form>',
            '<button type="button" class="modal-x">Cancel</button>' +
            '<button type="button" id="dc-clear" class="danger">Disable Decoy</button>' +
            '<button type="button" id="dc-save" class="primary">Save Decoy</button>',
            (box) => {
              const curEl = box.querySelector("#dc-cur");
              const pwEl = box.querySelector("#dc-pw");
              const cfmEl = box.querySelector("#dc-cfm");
              const thEl = box.querySelector("#dc-theme");
              if (thEl && ctx.prefs.decoy_theme) thEl.value = ctx.prefs.decoy_theme;
              const errEl = box.querySelector("#dc-err");
              const saveBtn = box.querySelector("#dc-save");
              const clearBtn = box.querySelector("#dc-clear");
              setTimeout(() => curEl.focus(), 30);

              async function submitDecoy(clearOnly) {
                errEl.textContent = "";
                if (!curEl.value) {
                  errEl.textContent = "Enter your current real vault password to confirm.";
                  return;
                }
                if (!clearOnly) {
                  if (!pwEl.value) {
                    errEl.textContent = "Enter a decoy password (or click Disable Decoy).";
                    return;
                  }
                  if (pwEl.value !== cfmEl.value) {
                    errEl.textContent = "Decoy passwords do not match.";
                    return;
                  }
                  if (pwEl.value === curEl.value) {
                    errEl.textContent = "Decoy password must differ from your real password.";
                    return;
                  }
                }
                saveBtn.disabled = true;
                clearBtn.disabled = true;
                try {
                  await ctx.invoke("set_vault_decoy", {
                    currentPassword: curEl.value,
                    decoyPassword: clearOnly ? null : pwEl.value,
                    decoyTheme: clearOnly ? null : thEl.value,
                  });
                  ctx.prefs.decoy_theme = clearOnly ? "" : thEl.value;
                  curEl.value = "";
                  pwEl.value = "";
                  cfmEl.value = "";
                  ctx.closeModal();
                  ctx.toast(clearOnly ? "Decoy vault disabled." : ("Decoy vault configured (" + thEl.options[thEl.selectedIndex].text + ")."));
                  ctx.render("settings");
                } catch (err) {
                  const msg = String(err || "");
                  errEl.textContent = msg.includes("bad_password")
                    ? "Real vault password is incorrect."
                    : ("Failed to update decoy: " + msg);
                  saveBtn.disabled = false;
                  clearBtn.disabled = false;
                }
              }
              saveBtn.addEventListener("click", () => submitDecoy(false));
              clearBtn.addEventListener("click", () => submitDecoy(true));
              box.querySelector("#dc-form").addEventListener("submit", (e) => { e.preventDefault(); submitDecoy(false); });
            }
          );
        });
      }

      // ---- Interactive Keyboard & Hotkeys Configurator ----
      const hk = window.LBHotkeys;
      const hkBody = root.querySelector("#s-hotkeys-body");
      const hkTapIn = root.querySelector("#s-hk-tap-ms");
      const hkHoldIn = root.querySelector("#s-hk-hold-ms");
      const hkResetAllBtn = root.querySelector("#s-hk-reset-all");
      let activeRecorder = null;

      function cancelActiveRecorder() {
        if (activeRecorder) {
          const r = activeRecorder;
          activeRecorder = null;
          r.cancel();
        }
        ctx.state.recordingPanicKey = false;
      }
      ctx.cancelHotkeyRecorder = cancelActiveRecorder;

      async function saveActionBindings(actionId, nextList) {
        const deduped = [];
        const seen = new Set();
        for (const s of nextList) {
          const parsed = hk.parseSpec(s);
          if (!parsed) continue;
          const k = parsed.canonical.toLowerCase();
          if (!seen.has(k)) {
            seen.add(k);
            deduped.push(parsed.canonical);
          }
        }
        const nextMap = Object.assign({}, ctx.prefs.hotkeys || {});
        nextMap[actionId] = deduped.slice(0, 5);
        const patch = { hotkeys: nextMap };
        if (actionId === "panic") {
          patch.panic_hotkey = deduped[0] || "";
        }
        ctx.prefs = Object.assign({}, ctx.prefs, patch);
        if (ctx.resetHotkeyRuntime) ctx.resetHotkeyRuntime();
        renderHotkeysSection();
        await ctx.savePrefsPatch(patch);
      }

      function buildChipEl(actionId, specStr, idx, list) {
        const pretty = hk.prettySpec(specStr);
        const parsed = pretty.parsed;
        const chip = document.createElement("span");
        chip.className = "hk-chip";
        chip.dataset.action = actionId;
        chip.dataset.spec = specStr;

        const modeBtn = document.createElement("button");
        modeBtn.type = "button";
        const isHold = parsed && parsed.mode === "hold";
        const taps = parsed ? parsed.taps : 1;
        modeBtn.className = "hk-mode-btn" + (isHold ? " mode-hold" : (taps === 1 ? " mode-1x" : ""));
        modeBtn.textContent = isHold ? "Hold" : (taps + "×");
        modeBtn.title = "Click to cycle trigger style (1× / 2× / 3× / Hold)";
        modeBtn.addEventListener("click", async () => {
          cancelActiveRecorder();
          const cycled = hk.cycleSpecMode(specStr);
          const updated = list.slice();
          updated[idx] = cycled;
          await saveActionBindings(actionId, updated);
          ctx.toast((hk.ACTION_MAP[actionId]?.label || actionId) + " → " + hk.prettySpec(cycled).full);
        });

        const keyBtn = document.createElement("button");
        keyBtn.type = "button";
        keyBtn.className = "hk-key-btn";
        keyBtn.textContent = pretty.comboText;
        keyBtn.title = "Click to record a new key, combo, double/triple tap, or hold";
        keyBtn.addEventListener("click", () => {
          if (activeRecorder) {
            cancelActiveRecorder();
            renderHotkeysSection();
            return;
          }
          ctx.state.recordingPanicKey = true;
          chip.classList.add("is-recording");
          activeRecorder = hk.startRecording({
            tapMs: ctx.prefs.hotkey_tap_ms || 400,
            holdMs: ctx.prefs.hotkey_hold_ms || 450,
            onUpdate(msg) {
              keyBtn.textContent = msg;
            },
            async onComplete(newSpec) {
              activeRecorder = null;
              ctx.state.recordingPanicKey = false;
              const updated = list.slice();
              updated[idx] = newSpec;
              await saveActionBindings(actionId, updated);
              ctx.toast((hk.ACTION_MAP[actionId]?.label || actionId) + " set to " + hk.prettySpec(newSpec).full);
            },
            onCancel() {
              activeRecorder = null;
              ctx.state.recordingPanicKey = false;
              renderHotkeysSection();
            },
          });
        });

        const delBtn = document.createElement("button");
        delBtn.type = "button";
        delBtn.className = "hk-del-btn";
        delBtn.textContent = "×";
        delBtn.title = "Remove this binding";
        delBtn.addEventListener("click", async () => {
          cancelActiveRecorder();
          const updated = list.filter((_, i) => i !== idx);
          await saveActionBindings(actionId, updated);
        });

        chip.appendChild(modeBtn);
        chip.appendChild(keyBtn);
        chip.appendChild(delBtn);
        return chip;
      }

      function buildAddBtn(actionId, list, labelText) {
        const addBtn = document.createElement("button");
        addBtn.type = "button";
        addBtn.className = "hk-add-btn";
        addBtn.textContent = labelText || "+";
        addBtn.title = "Record an additional key, combo, repeat tap, or hold trigger";
        addBtn.addEventListener("click", () => {
          if (activeRecorder) {
            cancelActiveRecorder();
            renderHotkeysSection();
            return;
          }
          ctx.state.recordingPanicKey = true;
          addBtn.classList.add("is-recording");
          activeRecorder = hk.startRecording({
            tapMs: ctx.prefs.hotkey_tap_ms || 400,
            holdMs: ctx.prefs.hotkey_hold_ms || 450,
            onUpdate(msg) {
              addBtn.textContent = msg;
            },
            async onComplete(newSpec) {
              activeRecorder = null;
              ctx.state.recordingPanicKey = false;
              await saveActionBindings(actionId, list.concat([newSpec]));
              ctx.toast("Added " + hk.prettySpec(newSpec).full + " to " + (hk.ACTION_MAP[actionId]?.label || actionId));
            },
            onCancel() {
              activeRecorder = null;
              ctx.state.recordingPanicKey = false;
              renderHotkeysSection();
            },
          });
        });
        return addBtn;
      }

      function renderHotkeysSection() {
        if (!hk || !hkBody) return;
        const canPanic = !!(ctx.session && ctx.session.can_manage_decoy);
        const allBindings = hk.getAllBindings(ctx.prefs, canPanic);
        const conflicts = hk.findConflicts(ctx.prefs, canPanic);
        hkBody.innerHTML = "";

        // 1. Highlighted Quick-Lock / Boss Key band (real vault only — completely absent in decoy mode!)
        if (canPanic) {
          const panicList = allBindings.panic || [];
          const band = document.createElement("div");
          band.className = "hk-panic-band";
          band.id = "s-panic-band";
          band.innerHTML =
            '<div class="row-between" style="flex-wrap:wrap;gap:10px">' +
              '<div>' +
                '<strong style="font-size:13.5px">Quick-Lock / Boss Key</strong>' +
                '<div class="muted" style="font-size:12px">Instantly hides &amp; locks this vault. Default <strong>2× Esc</strong> avoids exiting fullscreen video by accident.</div>' +
              '</div>' +
              '<label class="row" style="gap:8px;flex-shrink:0">' +
                '<span class="muted" style="font-size:12px">When triggered</span>' +
                '<select id="s-panic-action" class="sm" style="max-width:265px">' +
                  '<option value="lock_close">Lock &amp; close Personal Booru</option>' +
                  '<option value="switch_decoy">Lock &amp; switch to decoy vault' + (ctx.prefs.decoy_theme ? (' (' + esc(ctx.prefs.decoy_theme) + ')') : ' (needs decoy)') + '</option>' +
                '</select>' +
              '</label>' +
            '</div>' +
            '<div class="row-between" style="flex-wrap:wrap;gap:8px">' +
              '<div id="s-panic-chips" class="hk-chips" style="justify-content:flex-start"></div>' +
              '<div class="hk-presets">' +
                '<span class="muted" style="font-size:11.5px">Presets:</span>' +
                '<button type="button" class="hk-preset-btn" data-preset="2x Escape">2× Esc</button>' +
                '<button type="button" class="hk-preset-btn" data-preset="3x Escape">3× Esc</button>' +
                '<button type="button" class="hk-preset-btn" data-preset="Hold Escape">Hold Esc</button>' +
                '<button type="button" class="hk-preset-btn" data-preset="2x Shift">2× Shift</button>' +
                '<button type="button" class="hk-preset-btn" data-preset="Ctrl+Shift+Q">Ctrl+Shift+Q</button>' +
                '<button type="button" class="hk-preset-btn" data-preset="">Off</button>' +
              '</div>' +
            '</div>' +
            ((conflicts.panic && conflicts.panic.length)
              ? '<div class="hk-conflict">⚠ ' + esc(conflicts.panic.join(" · ")) + '</div>'
              : '') +
            '<div id="s-panic-note" class="muted" style="font-size:11.5px"' + ((ctx.prefs.panic_action === "switch_decoy" && !ctx.prefs.decoy_theme) ? '' : ' hidden') + '>No decoy vault configured yet — configure one in Vault Management above, or this will lock &amp; close as a fallback.</div>';

          const chipsWrap = band.querySelector("#s-panic-chips");
          if (panicList.length === 0) {
            const dis = document.createElement("span");
            dis.className = "muted";
            dis.style.fontSize = "12px";
            dis.textContent = "Disabled";
            chipsWrap.appendChild(dis);
          } else {
            panicList.forEach((spec, idx) => {
              const chip = buildChipEl("panic", spec, idx, panicList);
              if (idx === 0) chip.querySelector(".hk-key-btn").id = "s-panic-key";
              chipsWrap.appendChild(chip);
            });
          }
          if (panicList.length < 4) {
            chipsWrap.appendChild(buildAddBtn("panic", panicList, "+ Add trigger"));
          }

          const actSel = band.querySelector("#s-panic-action");
          actSel.value = ctx.prefs.panic_action || "lock_close";
          actSel.addEventListener("change", async () => {
            await ctx.savePrefsPatch({ panic_action: actSel.value });
            const note = band.querySelector("#s-panic-note");
            if (note) note.hidden = !(ctx.prefs.panic_action === "switch_decoy" && !ctx.prefs.decoy_theme);
            ctx.toast(
              actSel.value === "switch_decoy"
                ? "Quick-lock will switch straight to your decoy vault"
                : "Quick-lock will lock and close Personal Booru"
            );
          });

          band.querySelectorAll(".hk-preset-btn").forEach((pb) => {
            pb.addEventListener("click", async () => {
              cancelActiveRecorder();
              const val = pb.dataset.preset || "";
              await saveActionBindings("panic", val ? [val] : []);
              ctx.toast(val ? ("Quick-lock hotkey set to " + hk.prettySpec(val).full) : "Quick-lock hotkey disabled");
            });
          });
          hkBody.appendChild(band);
        }

        // 2. Categorized App Shortcuts (2-column grid)
        const cols = document.createElement("div");
        cols.className = "hk-cols";
        const groups = [
          { id: "nav", title: "Navigation & View" },
          { id: "media", title: "Media Player & Actions" },
        ];
        for (const grp of groups) {
          const colEl = document.createElement("div");
          colEl.className = "col";
          colEl.style.gap = "2px";
          colEl.innerHTML = '<div class="hk-group-title">' + grp.title + '</div>';
          for (const act of hk.ACTIONS.filter((a) => a.group === grp.id)) {
            const list = allBindings[act.id] || [];
            const row = document.createElement("div");
            row.className = "hk-row";
            row.dataset.actionRow = act.id;
            const info = document.createElement("div");
            info.className = "hk-row-info";
            info.innerHTML =
              '<span class="hk-row-label">' + esc(act.label) + '</span>' +
              ((conflicts[act.id] && conflicts[act.id].length)
                ? '<span class="hk-conflict">⚠ ' + esc(conflicts[act.id].join(" · ")) + '</span>'
                : '');
            const chips = document.createElement("div");
            chips.className = "hk-chips";
            list.forEach((spec, idx) => chips.appendChild(buildChipEl(act.id, spec, idx, list)));
            if (list.length < 3) {
              chips.appendChild(buildAddBtn(act.id, list, list.length === 0 ? "+ Bind" : "+"));
            }
            row.appendChild(info);
            row.appendChild(chips);
            colEl.appendChild(row);
          }
          cols.appendChild(colEl);
        }
        hkBody.appendChild(cols);
      }

      if (hkTapIn) {
        hkTapIn.addEventListener("change", async () => {
          const v = Math.max(150, Math.min(1000, parseInt(hkTapIn.value, 10) || 400));
          hkTapIn.value = String(v);
          await ctx.savePrefsPatch({ hotkey_tap_ms: v });
          ctx.toast("Multi-tap window set to " + v + " ms");
        });
      }
      if (hkHoldIn) {
        hkHoldIn.addEventListener("change", async () => {
          const v = Math.max(200, Math.min(2000, parseInt(hkHoldIn.value, 10) || 450));
          hkHoldIn.value = String(v);
          await ctx.savePrefsPatch({ hotkey_hold_ms: v });
          ctx.toast("Hold duration set to " + v + " ms");
        });
      }
      if (hkResetAllBtn) {
        hkResetAllBtn.addEventListener("click", async () => {
          cancelActiveRecorder();
          const canPanic = !!(ctx.session && ctx.session.can_manage_decoy);
          const patch = {
            hotkeys: {},
            hotkey_tap_ms: 400,
            hotkey_hold_ms: 450,
          };
          if (canPanic) patch.panic_hotkey = "2x Escape";
          await ctx.savePrefsPatch(patch);
          if (hkTapIn) hkTapIn.value = "400";
          if (hkHoldIn) hkHoldIn.value = "450";
          if (ctx.resetHotkeyRuntime) ctx.resetHotkeyRuntime();
          renderHotkeysSection();
          ctx.toast("All hotkeys reset to defaults");
        });
      }
      renderHotkeysSection();

      // ---- Components & One-Click Setup section ----
      const envListEl = root.querySelector("#s-env-list");
      const envProgEl = root.querySelector("#s-env-prog");
      const envModeEl = root.querySelector("#s-env-mode");
      const envRefreshBtn = root.querySelector("#s-env-refresh");
      let envBusy = false;

      if (unlistenSetupProgress) {
        try { unlistenSetupProgress(); } catch (_) {}
        unlistenSetupProgress = null;
      }
      if (window.__TAURI__ && window.__TAURI__.event && window.__TAURI__.event.listen) {
        window.__TAURI__.event.listen("setup-progress", (ev) => {
          const d = ev && ev.payload;
          if (!d || !envProgEl || !document.body.contains(envProgEl)) return;
          const pct = d.total_bytes > 0 ? (" (" + Math.min(100, Math.round((d.done_bytes / d.total_bytes) * 100)) + "%)") : "";
          envProgEl.textContent = (d.stage || "Working…") + pct;
          envProgEl.hidden = false;
        }).then((fn) => { unlistenSetupProgress = fn; }).catch(() => {});
      }

      const loadEnvStatus = async () => {
        if (!envListEl) return;
        try {
          const env = await ctx.invoke("check_environment");
          if (ctx.isRenderStale && ctx.isRenderStale()) return;
          if (envModeEl) {
            envModeEl.textContent = env.single_file_embedded ? "Single-file bundle" : "Dev build";
            envModeEl.hidden = false;
          }
          const decoyThemes = [
            { id: "cats", label: "Cats" },
            { id: "nature", label: "Nature" },
            { id: "sfw-assorted", label: "SFW Assorted" },
            { id: "sfw-anime", label: "SFW Anime" },
          ];
          const installedDecoys = new Set(env.installed_decoys || []);
          const decoyBtns = decoyThemes.map((t) => {
            const has = installedDecoys.has(t.id);
            return '<button type="button" class="sm ' + (has ? 'ghost' : 'soft-accent') + ' s-env-decoy" data-theme="' + t.id + '"' + (has ? ' title="Installed — click to redownload"' : ' title="Download decoy pack from GitHub Releases"') + '>' + (has ? '✓ ' : '↓ ') + t.label + '</button>';
          }).join("");

          envListEl.innerHTML =
            '<div class="row-between" style="flex-wrap:wrap;gap:8px;padding:6px 0;border-bottom:1px solid var(--border)">' +
              '<div><div class="row" style="gap:6px"><strong style="font-size:12.5px">WinFsp Virtual Drive</strong>' + (env.winfsp_installed ? '<span class="badge ok-badge">Installed</span>' : '<span class="badge" style="color:#fcd34d">Missing</span>') + '</div><div class="muted" style="font-size:11.5px">Required once to mount encrypted .lfb vaults.</div></div>' +
              (env.winfsp_installed ? '' : '<button type="button" id="s-inst-winfsp" class="sm primary">Install WinFsp</button>') +
            '</div>' +
            '<div class="row-between" style="flex-wrap:wrap;gap:8px;padding:6px 0;border-bottom:1px solid var(--border)">' +
              '<div><div class="row" style="gap:6px"><strong style="font-size:12.5px">FFmpeg Media Tools</strong>' + (env.ffmpeg_installed ? '<span class="badge ok-badge">Installed</span>' : '<span class="badge muted-badge">Not installed</span>') + '</div><div class="muted" style="font-size:11.5px">Used for video tagging, thumbnails, and the animated clip editor (~40 MB).</div></div>' +
              '<button type="button" id="s-inst-ffmpeg" class="sm ' + (env.ffmpeg_installed ? 'ghost' : 'primary') + '">' + (env.ffmpeg_installed ? 'Reinstall FFmpeg' : 'Install FFmpeg') + '</button>' +
            '</div>' +
            '<div class="row-between" style="flex-wrap:wrap;gap:8px;padding:6px 0;border-bottom:1px solid var(--border)">' +
              '<div><div class="row" style="gap:6px"><strong style="font-size:12.5px">Local AI Tagger (WD-EVA02 + SigLIP2)</strong>' +
                (env.ai_ready
                  ? ('<span class="badge ok-badge">' + (env.ai_cuda ? ('Ready · ' + esc(env.ai_gpu_name || "CUDA")) : 'Ready · CPU') + '</span>')
                  : '<span class="badge muted-badge">Not installed</span>') +
              '</div><div class="muted" style="font-size:11.5px">' +
                (env.nvidia_gpu_detected ? ('Detected GPU: ' + esc(env.nvidia_gpu_name) + ' (CUDA recommended)') : 'No NVIDIA GPU detected — CPU mode available') +
              '</div></div>' +
              '<div class="row" style="gap:6px">' +
                (env.nvidia_gpu_detected ? '<button type="button" id="s-inst-ai-cuda" class="sm ' + (env.ai_ready && env.ai_cuda ? 'ghost' : 'primary') + '">Install (CUDA)</button>' : '') +
                '<button type="button" id="s-inst-ai-cpu" class="sm ' + (!env.nvidia_gpu_detected && !env.ai_ready ? 'primary' : 'ghost') + '">Install (CPU)</button>' +
              '</div>' +
            '</div>' +
            '<div class="row-between" style="flex-wrap:wrap;gap:8px;padding:6px 0;border-bottom:1px solid var(--border)">' +
              '<div><strong style="font-size:12.5px">Decoy Vault Packs</strong><div class="muted" style="font-size:11.5px">Optional prebuilt SFW decoy vaults (~15 MB each) for alternate-password / boss-key switching.</div></div>' +
              '<div class="row" style="gap:5px;flex-wrap:wrap">' + decoyBtns + '</div>' +
            '</div>' +
            '<div class="row-between" style="flex-wrap:wrap;gap:8px;padding:6px 0">' +
              '<div><div class="row" style="gap:6px"><strong style="font-size:12.5px">Windows .lfb File Association</strong>' + (env.lfb_registered ? '<span class="badge ok-badge">Registered</span>' : '<span class="badge muted-badge">Off</span>') + '</div><div class="muted" style="font-size:11.5px">Double-click any .lfb file to open Quick Unlock (no admin required).</div></div>' +
              '<button type="button" id="s-lfb-assoc" class="sm ' + (env.lfb_registered ? 'ghost' : '') + '">' + (env.lfb_registered ? 'Unregister .lfb' : 'Register .lfb') + '</button>' +
            '</div>';

          const runInstall = async (label, fn) => {
            if (envBusy) { ctx.toast("Another setup task is already running."); return; }
            envBusy = true;
            if (envProgEl) { envProgEl.textContent = label + "…"; envProgEl.hidden = false; }
            try {
              await fn();
              ctx.toast(label + " complete!");
              await loadEnvStatus();
            } catch (err) {
              ctx.toast(String(err));
              if (envProgEl) { envProgEl.textContent = "Error: " + String(err); envProgEl.hidden = false; }
            } finally {
              envBusy = false;
            }
          };

          const wfBtn = envListEl.querySelector("#s-inst-winfsp");
          if (wfBtn) wfBtn.addEventListener("click", () => runInstall("WinFsp install", () => ctx.invoke("install_winfsp")));
          const ffBtn = envListEl.querySelector("#s-inst-ffmpeg");
          if (ffBtn) ffBtn.addEventListener("click", () => runInstall("FFmpeg install", () => ctx.invoke("install_ffmpeg")));
          const aiCuda = envListEl.querySelector("#s-inst-ai-cuda");
          if (aiCuda) aiCuda.addEventListener("click", () => runInstall("AI Tagger (CUDA) setup", () => ctx.invoke("install_ai_tagger", { useCuda: true })));
          const aiCpu = envListEl.querySelector("#s-inst-ai-cpu");
          if (aiCpu) aiCpu.addEventListener("click", () => runInstall("AI Tagger (CPU) setup", () => ctx.invoke("install_ai_tagger", { useCuda: false })));
          envListEl.querySelectorAll(".s-env-decoy").forEach((b) => {
            b.addEventListener("click", () => runInstall("Decoy pack (" + b.dataset.theme + ")", () => ctx.invoke("download_decoy_pack", { theme: b.dataset.theme })));
          });
          const assocBtn = envListEl.querySelector("#s-lfb-assoc");
          if (assocBtn) {
            assocBtn.addEventListener("click", async () => {
              try {
                await ctx.invoke("set_lfb_association", { enable: !env.lfb_registered });
                ctx.toast(!env.lfb_registered ? "Registered .lfb double-click association" : "Removed .lfb association");
                await loadEnvStatus();
              } catch (err) {
                ctx.toast(String(err));
              }
            });
          }
        } catch (err) {
          envListEl.innerHTML = '<div class="muted" style="font-size:12px">Could not check environment: ' + esc(String(err)) + '</div>';
        }
      };
      if (envRefreshBtn) envRefreshBtn.addEventListener("click", loadEnvStatus);
      loadEnvStatus();

      // ---- Auto-Update section ----
      const updVerEl = root.querySelector("#s-upd-ver");
      const updBadgeEl = root.querySelector("#s-upd-badge");
      const updStatusEl = root.querySelector("#s-upd-status");
      const updNotesEl = root.querySelector("#s-upd-notes");
      const updUrlIn = root.querySelector("#s-upd-url");
      const updChSel = root.querySelector("#s-upd-ch");
      const updAutoCb = root.querySelector("#s-upd-auto");
      const updCheckBtn = root.querySelector("#s-upd-check");
      const updDlBtn = root.querySelector("#s-upd-dl");
      const updInstBtn = root.querySelector("#s-upd-install");
      const updSpecBtn = root.querySelector("#s-upd-spec");
      if (updChSel) updChSel.value = p.update_channel || "stable";

      const renderUpdateState = (st) => {
        if (!st) return;
        if (updVerEl) updVerEl.textContent = "v" + st.current_version;
        const hasUrl = !!(updUrlIn && updUrlIn.value.trim());
        if (updBadgeEl) {
          if (st.state === "ready") {
            updBadgeEl.textContent = "Ready: v" + (st.available_version || "");
            updBadgeEl.style.color = "#5ad694";
            updBadgeEl.hidden = false;
          } else if (st.state === "available") {
            updBadgeEl.textContent = "Update: v" + (st.available_version || "");
            updBadgeEl.style.color = "#6ea8ff";
            updBadgeEl.hidden = false;
          } else if (st.state === "up_to_date") {
            updBadgeEl.textContent = "Up to date";
            updBadgeEl.style.color = "#5ad694";
            updBadgeEl.hidden = false;
          } else {
            updBadgeEl.hidden = true;
          }
        }
        if (updStatusEl) {
          if (st.state === "checking") {
            updStatusEl.textContent = "Checking update server…";
          } else if (st.state === "downloading") {
            const pct = st.total_bytes > 0 ? Math.min(100, Math.round((st.download_bytes / st.total_bytes) * 100)) : null;
            updStatusEl.textContent = "Downloading & verifying SHA-256… " + fmtBytes(st.download_bytes) + (pct != null ? (" (" + pct + "%)") : "");
          } else if (st.state === "ready") {
            updStatusEl.textContent = "v" + st.available_version + " verified (SHA-256 OK) and staged. Click Install & Restart to cleanly lock your vault and update.";
          } else if (st.state === "available") {
            updStatusEl.textContent = "Version v" + st.available_version + (st.pub_date ? (" (" + st.pub_date + ")") : "") + " is available.";
          } else if (st.state === "up_to_date") {
            updStatusEl.textContent = "Personal Booru v" + st.current_version + " is up to date.";
          } else if (st.state === "error") {
            updStatusEl.textContent = st.error || "Update check failed.";
          } else {
            updStatusEl.textContent = hasUrl
              ? "Ready — click Check for Updates to poll your configured server."
              : "No update server configured yet. Enter an HTTPS or Tailscale manifest JSON URL when ready.";
          }
        }
        if (updNotesEl) {
          if (st.release_notes && (st.state === "available" || st.state === "ready" || st.state === "downloading")) {
            updNotesEl.textContent = st.release_notes;
            updNotesEl.hidden = false;
          } else {
            updNotesEl.hidden = true;
          }
        }
        if (updCheckBtn) updCheckBtn.disabled = st.state === "checking" || st.state === "downloading";
        if (updDlBtn) {
          updDlBtn.hidden = st.state !== "available";
          updDlBtn.disabled = st.state === "downloading";
        }
        if (updInstBtn) updInstBtn.hidden = !(st.state === "ready" && st.staged_ready);
      };

      if (updVerEl) {
        ctx.invoke("get_update_status").then(renderUpdateState).catch(() => {});
        const saveUpdPrefs = async () => {
          await ctx.savePrefsPatch({
            update_url: (updUrlIn.value || "").trim(),
            update_channel: updChSel.value || "stable",
            auto_check_updates: !!updAutoCb.checked,
          });
        };
        updUrlIn.addEventListener("change", saveUpdPrefs);
        updChSel.addEventListener("change", saveUpdPrefs);
        updAutoCb.addEventListener("change", saveUpdPrefs);
        updCheckBtn.addEventListener("click", async () => {
          await saveUpdPrefs();
          const u = (updUrlIn.value || "").trim();
          if (!u) {
            ctx.toast("Enter an update server manifest URL first.");
            updUrlIn.focus();
            return;
          }
          updCheckBtn.disabled = true;
          updStatusEl.textContent = "Checking update server…";
          try {
            const st = await ctx.invoke("check_for_updates", { url: u, channel: updChSel.value });
            renderUpdateState(st);
            if (st.state === "available") ctx.toast("Update available: v" + st.available_version);
            else if (st.state === "up_to_date") ctx.toast("You\u2019re on the latest version (v" + st.current_version + ").");
          } catch (err) {
            renderUpdateState({ current_version: (updVerEl.textContent || "").replace(/^v/, ""), state: "error", error: String(err) });
            ctx.toast(String(err));
          }
        });
        updDlBtn.addEventListener("click", async () => {
          updDlBtn.disabled = true;
          let pollId = setInterval(() => {
            ctx.invoke("get_update_status").then(renderUpdateState).catch(() => {});
          }, 300);
          try {
            const st = await ctx.invoke("download_update");
            renderUpdateState(st);
            ctx.toast("Update v" + st.available_version + " verified & ready to install.");
          } catch (err) {
            ctx.toast(String(err));
            ctx.invoke("get_update_status").then(renderUpdateState).catch(() => {});
          } finally {
            clearInterval(pollId);
          }
        });
        updInstBtn.addEventListener("click", () => {
          ctx.showModal(
            "Install Update & Restart",
            '<p style="margin:0">Personal Booru will cleanly lock and unmount your vault, swap in the verified update binary, and relaunch automatically.</p>',
            '<button type="button" class="modal-x">Later</button><button id="s-upd-go" type="button" class="primary">Lock &amp; Update Now</button>',
            (box) => {
              box.querySelector("#s-upd-go").addEventListener("click", async () => {
                ctx.closeModal();
                try {
                  await ctx.invoke("install_and_restart_update");
                } catch (err) {
                  ctx.toast("Update install failed: " + String(err));
                }
              });
            }
          );
        });
        updSpecBtn.addEventListener("click", () => {
          const sample = JSON.stringify({
            stable: {
              version: "0.7.0",
              pub_date: "2026-12-20",
              notes: "What\u2019s new in this release...",
              url: "https://your-server.example/releases/locked-booru-0.7.0.exe",
              sha256: "<64-hex-sha256-of-locked-booru.exe>",
              mount_host_url: "https://your-server.example/releases/lb-mount-host-0.7.0.exe",
              mount_host_sha256: "<optional-64-hex-sha256>"
            }
          }, null, 2);
          ctx.showModal(
            "Update Server Manifest Format",
            '<div class="col" style="gap:8px;font-size:12.5px">' +
              '<p class="muted" style="margin:0">Host a static JSON file over <code>https://</code> (or Tailscale <code>*.ts.net</code> / <code>100.64.x.x</code>). Both single-release objects and <code>{"stable": …, "beta": …}</code> multi-channel objects are supported. SHA-256 verification is mandatory before installing.</p>' +
              '<pre style="margin:0;padding:10px;border-radius:var(--radius-sm);background:var(--bg);border:1px solid var(--border);font-size:11.5px;overflow:auto">' + esc(sample) + '</pre>' +
            '</div>',
            '<button type="button" class="modal-x primary">Got it</button>'
          );
        });
      }

      const storageInfoEl = root.querySelector("#s-storage-info");
      const compactBtn = root.querySelector("#s-compact");
      if (storageInfoEl && compactBtn) {
        const refreshStorage = async () => {
          try {
            const st = await ctx.invoke("get_vault_storage_stats");
            const fmtSz = (b) => b >= 1024 * 1024 * 1024 ? ((b / (1024 * 1024 * 1024)).toFixed(2) + " GB") : fmtBytes(b);
            storageInfoEl.textContent =
              "Size: " + fmtSz(st.file_len) + " · Reclaimable: " + fmtSz(st.dead_bytes) + " (" + st.dead_pct.toFixed(1) + "%)";
            compactBtn.disabled = !st.can_compact;
          } catch (_) {
            storageInfoEl.textContent = "Storage stats unavailable.";
          }
        };
        refreshStorage();
        compactBtn.addEventListener("click", async () => {
          compactBtn.disabled = true;
          compactBtn.textContent = "Compacting…";
          if (ctx.setActivity) ctx.setActivity("compact", { prio: 90, text: "Compacting vault…", pct: null });
          try {
            const did = await ctx.invoke("compact_vault");
            ctx.toast(did ? "Vault compacted — dead space reclaimed." : "Vault is already compact.");
          } catch (err) {
            ctx.toast("Compaction failed: " + String(err));
          } finally {
            if (ctx.setActivity) ctx.setActivity("compact", null);
            compactBtn.textContent = "Compact Vault";
            refreshStorage();
          }
        });
      }

      root.querySelector("#s-startover").addEventListener("click", () => {
        ctx.showModal(
          "Start Over (Step 1 of 2)",
          '<p style="margin:0">This resets all tags, thumbnails, previews, bookmarks, and folders (except Favourites). This cannot be undone.</p>',
          '<button type="button" class="modal-x">Cancel</button><button id="so-1" class="danger">Continue</button>',
          (box) => {
            box.querySelector("#so-1").addEventListener("click", () => {
              ctx.showModal(
                "Confirm Start Over (Step 2 of 2)",
                '<p style="margin:0">Final confirmation: your media files, feeds, and site accounts are kept, and a fresh tagging pass will begin.</p>',
                '<button type="button" class="modal-x">Cancel</button><button id="so-2" class="danger">Yes, Start Over</button>',
                (box2) => {
                  box2.querySelector("#so-2").addEventListener("click", async () => {
                    ctx.closeModal();
                    invalidateThumbCache();
                    await ctx.invoke("start_over");
                    ctx.toast("Reset complete — tagging started.");
                    ctx.render("tagger");
                  });
                }
              );
            });
          }
        );
      });
    },
    cancelPendingThumbs,
    invalidateThumbCache,
  };
})();
