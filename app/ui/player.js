(function () {
  "use strict";

  const P_ICONS = {
    play: '<svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor"><polygon points="6 4 20 12 6 20 6 4"/></svg>',
    pause: '<svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor"><rect x="6" y="4" width="4" height="16" rx="1"/><rect x="14" y="4" width="4" height="16" rx="1"/></svg>',
    stepBack: '<svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor"><rect x="5" y="5" width="2.2" height="14" rx="0.8"/><polygon points="19 5 9 12 19 19 19 5"/></svg>',
    stepFwd: '<svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor"><rect x="16.8" y="5" width="2.2" height="14" rx="0.8"/><polygon points="5 5 15 12 5 19 5 5"/></svg>',
    vol: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" fill="currentColor"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/></svg>',
    mute: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" fill="currentColor"/><line x1="22" y1="9" x2="16" y2="15"/><line x1="16" y1="9" x2="22" y2="15"/></svg>',
    loop: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="17 2 21 6 17 10"/><path d="M3 11V9a3 3 0 0 1 3-3h15"/><polyline points="7 22 3 18 7 14"/><path d="M21 13v2a3 3 0 0 1-3 3H3"/></svg>',
    bookmark: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M19 21l-7-5-7 5V5a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2z"/></svg>',
    rotCcw: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 1 0 3-6.7L3 8"/><path d="M3 3v5h5"/></svg>',
    rotCw: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12a9 9 0 1 1-3-6.7L21 8"/><path d="M21 3v5h-5"/></svg>',
    menu: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><line x1="4" y1="7" x2="20" y2="7"/><line x1="4" y1="12" x2="20" y2="12"/><line x1="4" y1="17" x2="20" y2="17"/></svg>',
    fs: '<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M8 3H5a2 2 0 0 0-2 2v3"/><path d="M21 8V5a2 2 0 0 0-2-2h-3"/><path d="M3 16v3a2 2 0 0 0 2 2h3"/><path d="M16 21h3a2 2 0 0 0 2-2v-3"/></svg>',
    x: '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>',
  };

  const SPEEDS = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 2];

  function fmtTime(sec) {
    if (!isFinite(sec) || sec < 0) return "0:00";
    const s = Math.floor(sec);
    const m = Math.floor(s / 60);
    const r = s % 60;
    return m + ":" + String(r).padStart(2, "0");
  }

  function escHtml(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  const activeGifEntries = new Set();

  function pruneDisconnectedGifAdapters() {
    for (const entry of Array.from(activeGifEntries)) {
      if (!entry.canvas.isConnected) {
        activeGifEntries.delete(entry);
        try { entry.cleanup(); } catch (_) {}
      }
    }
  }

  function createGifMediaAdapter(canvas, srcUrl, mimeType, onFallback) {
    pruneDisconnectedGifAdapters();
    const c2d = canvas.getContext("2d");
    const listeners = {};
    let frames = []; // { bitmap, start, dur }
    let totalDur = 0;
    let curTime = 0;
    let curIdx = -1;
    let isPaused = true;
    let rate = 1;
    let rafId = 0;
    let lastTs = 0;
    let destroyed = false;
    let ready = false;
    let vidW = 0;
    let vidH = 0;

    function emit(ev) {
      const list = listeners[ev];
      if (!list) return;
      for (const fn of list.slice()) {
        try { fn(); } catch (_) {}
      }
    }

    function findFrameIdx(t) {
      if (!frames.length) return -1;
      const wrapped = totalDur > 0 ? ((t % totalDur) + totalDur) % totalDur : 0;
      let lo = 0, hi = frames.length - 1;
      while (lo < hi) {
        const mid = (lo + hi + 1) >> 1;
        if (frames[mid].start <= wrapped) lo = mid;
        else hi = mid - 1;
      }
      return lo;
    }

    function paintIndex(idx) {
      if (idx < 0 || idx >= frames.length || idx === curIdx) return;
      curIdx = idx;
      const f = frames[idx];
      if (f && f.bitmap) {
        c2d.clearRect(0, 0, canvas.width, canvas.height);
        c2d.drawImage(f.bitmap, 0, 0, canvas.width, canvas.height);
      }
    }

    function cleanup() {
      if (destroyed) return;
      destroyed = true;
      activeGifEntries.delete(entry);
      if (rafId) cancelAnimationFrame(rafId);
      rafId = 0;
      for (const f of frames) {
        try { if (f.bitmap && f.bitmap.close) f.bitmap.close(); } catch (_) {}
      }
      frames = [];
    }
    const entry = { canvas, cleanup };
    activeGifEntries.add(entry);

    function tick(ts) {
      if (destroyed || !canvas.isConnected) {
        cleanup();
        return;
      }
      if (isPaused) {
        rafId = 0;
        return;
      }
      if (lastTs > 0 && totalDur > 0) {
        const dt = Math.min(0.25, Math.max(0, (ts - lastTs) / 1000)) * rate;
        curTime += dt;
        if (curTime >= totalDur) {
          curTime = curTime % totalDur;
        }
        const nextIdx = findFrameIdx(curTime);
        paintIndex(nextIdx);
        emit("timeupdate");
      }
      lastTs = ts;
      rafId = requestAnimationFrame(tick);
    }

    const adapter = {
      isGifAdapter: true,
      style: canvas.style,
      get videoWidth() { return vidW; },
      get videoHeight() { return vidH; },
      get duration() { return totalDur > 0 ? totalDur : NaN; },
      get paused() { return isPaused; },
      get muted() { return true; },
      set muted(_) {},
      get volume() { return 0; },
      set volume(_) {},
      get playbackRate() { return rate; },
      set playbackRate(v) { rate = Math.max(0.1, Number(v) || 1); },
      get currentTime() { return curTime; },
      set currentTime(t) {
        if (!isFinite(t)) return;
        curTime = totalDur > 0 ? Math.max(0, Math.min(totalDur, t)) : Math.max(0, t);
        if (frames.length) {
          const idx = findFrameIdx(curTime);
          curIdx = -1;
          paintIndex(idx);
        }
        emit("timeupdate");
      },
      stepFrame(dir) {
        adapter.pause();
        if (!frames.length) return;
        const base = curIdx >= 0 ? curIdx : findFrameIdx(curTime);
        const next = Math.max(0, Math.min(frames.length - 1, base + (dir >= 0 ? 1 : -1)));
        curTime = frames[next].start;
        curIdx = -1;
        paintIndex(next);
        emit("timeupdate");
      },
      play() {
        if (destroyed) return Promise.resolve();
        isPaused = false;
        lastTs = 0;
        emit("play");
        if (!rafId) rafId = requestAnimationFrame(tick);
        return Promise.resolve();
      },
      pause() {
        if (isPaused) return;
        isPaused = true;
        if (rafId) cancelAnimationFrame(rafId);
        rafId = 0;
        emit("pause");
      },
      drawToCanvas(targetCtx, w, h) {
        targetCtx.drawImage(canvas, 0, 0, w, h);
      },
      addEventListener(ev, fn) {
        if (ev === "click" || ev === "dblclick") {
          canvas.addEventListener(ev, fn);
          return;
        }
        if (!listeners[ev]) listeners[ev] = [];
        listeners[ev].push(fn);
      },
      destroy: cleanup,
    };

    (async () => {
      if (typeof window.ImageDecoder !== "function") {
        if (onFallback) onFallback();
        return;
      }
      try {
        const resp = await fetch(srcUrl);
        if (!resp.ok) throw new Error("fetch_failed_" + resp.status);
        const respCt = (resp.headers.get("content-type") || "").split(";")[0].trim().toLowerCase();
        const decType = (respCt && respCt.startsWith("image/")) ? respCt : (mimeType || "image/gif");
        if (window.ImageDecoder.isTypeSupported) {
          const supported = await window.ImageDecoder.isTypeSupported(decType);
          if (!supported) throw new Error("unsupported_type_" + decType);
        }
        const buf = await resp.arrayBuffer();
        if (destroyed || !canvas.isConnected) return;
        const dec = new window.ImageDecoder({ data: buf, type: decType });
        await dec.tracks.ready;
        const track = dec.tracks.selectedTrack;
        const count = track ? track.frameCount : 1;
        if (count <= 1) {
          try { dec.close(); } catch (_) {}
          if (onFallback) onFallback();
          return;
        }

        let accum = 0;
        for (let i = 0; i < count; i++) {
          if (destroyed || !canvas.isConnected) {
            try { dec.close(); } catch (_) {}
            cleanup();
            return;
          }
          const res = await dec.decode({ frameIndex: i });
          const vf = res.image;
          // GIFs commonly encode 0ms or 10ms as browser-default 100ms
          const rawUs = vf.duration || 0;
          const durS = rawUs <= 15000 ? 0.1 : (rawUs / 1e6);
          if (i === 0) {
            vidW = vf.displayWidth || vf.codedWidth || 1;
            vidH = vf.displayHeight || vf.codedHeight || 1;
            canvas.width = vidW;
            canvas.height = vidH;
          }
          const bmp = await createImageBitmap(vf);
          vf.close();
          frames.push({ bitmap: bmp, start: accum, dur: durS });
          accum += durS;
          totalDur = accum;
          if (i === 0) {
            paintIndex(0);
            ready = true;
            emit("loadedmetadata");
          } else if (i % 12 === 0) {
            emit("timeupdate");
            // Yield to browser paint loop so huge multi-hundred-frame GIFs never jank UI
            await new Promise((r) => setTimeout(r, 0));
          }
        }
        try { dec.close(); } catch (_) {}
        if (!destroyed && ready) {
          emit("loadedmetadata");
          emit("timeupdate");
        }
      } catch (err) {
        console.warn("[LBPlayer] GIF decode fallback:", err);
        if (!destroyed && onFallback) onFallback();
      }
    })();

    return adapter;
  }

  window.LBPlayer = {
    fmtTime,
    mount(container, detail, prefs, callbacks, opts) {
      const options = opts || {};
      const isGif = !!options.isGif;
      const modalMode = !!options.modalMode;
      const item = detail.item || {};
      let bookmarks = (detail.bookmarks || []).slice().sort((a, b) => a.t - b.t);
      let loop = detail.loop_range ? Object.assign({}, detail.loop_range) : null;
      let curRot = ((detail.rotation || 0) % 360 + 360) % 360;
      let fitMode = "fit";
      let mirrored = false;
      let drawerMode = null; // "chapters" | "more" | null
      let loopExpanded = !!(loop && loop.b > loop.a);
      let pendingA = null;
      let hideTimer = null;
      let curSpeed = 1;

      const srcUrl = options.srcUrl || ("http://media.localhost/file/" + encodeURIComponent(item.path).replace(/%2F/g, "/"));
      const mediaTag = isGif
        ? '<canvas id="lb-video" class="lb-gif-canvas"></canvas>'
        : '<video id="lb-video" preload="metadata" playsinline' + (modalMode ? ' loop' : '') + '></video>';
      container.innerHTML =
        '<div class="player-wrap" id="lb-player-wrap">' +
          mediaTag +
          '<div class="player-drawer" id="lb-player-drawer" hidden></div>' +
          '<div class="player-overlay">' +
            '<div class="vp-timeline-wrap">' +
              '<canvas class="curve-canvas" id="lb-curve-canvas" height="18" ' + (!modalMode && prefs.curve !== false ? "" : "hidden") + '></canvas>' +
              '<div class="seek-track" id="lb-seek">' +
                '<div class="seek-bar-bg"></div>' +
                '<div class="seek-loop" id="lb-seek-loop" hidden></div>' +
                '<div class="seek-fill" id="lb-seek-fill"></div>' +
                '<div class="seek-thumb" id="lb-seek-thumb"></div>' +
                '<div class="seek-tooltip" id="lb-seek-tip" hidden></div>' +
              '</div>' +
            '</div>' +
            '<div class="player-controls">' +
              '<div class="vp-group vp-left">' +
                '<button id="p-step-back" class="vp-icon-btn" title="Previous chapter / frame (,)">' + P_ICONS.stepBack + '</button>' +
                '<button id="p-step-fwd" class="vp-icon-btn" title="Next chapter / frame (.)">' + P_ICONS.stepFwd + '</button>' +
                '<button id="p-play" class="vp-icon-btn" title="Play / Pause (Space)">' + P_ICONS.play + '</button>' +
                '<span class="vp-vol-wrap"' + (isGif ? ' hidden' : '') + '>' +
                  '<button id="p-mute" class="vp-icon-btn" title="Mute / Unmute (M)">' + (prefs.muted ? P_ICONS.mute : P_ICONS.vol) + '</button>' +
                  '<input id="p-vol" class="vp-vol-slider ' + (prefs.muted ? "muted-vol" : "") + '" type="range" min="0" max="1" step="0.05" value="' + (prefs.vol ?? 0.8) + '" title="Volume" />' +
                '</span>' +
                '<span id="p-time" class="vp-time">0:00 / ' + fmtTime(item.duration || 0) + '</span>' +
                '<button id="p-chapters" class="vp-chap-title" title="Chapters & Bookmarks"' + (modalMode ? ' hidden' : '') + '></button>' +
              '</div>' +
              '<div class="vp-group vp-right">' +
                '<span id="p-loop-grp" class="vp-loop-pills"' + (loopExpanded ? "" : " hidden") + '>' +
                  '<button id="p-loop-a" class="vp-pill ' + (loop ? "active" : "") + '" title="Mark loop start A">' + (loop ? ("A " + fmtTime(loop.a)) : "A") + '</button>' +
                  '<button id="p-loop-b" class="vp-pill ' + (loop ? "active" : "") + '" title="Mark loop end B">' + (loop ? ("B " + fmtTime(loop.b)) : "B") + '</button>' +
                  '<button id="p-loop-clear" class="vp-icon-btn" style="width:22px;height:22px" title="Clear A–B loop" ' + (loop ? "" : "hidden") + '>' + P_ICONS.x + '</button>' +
                '</span>' +
                '<button id="p-loop-toggle" class="vp-icon-btn ' + (loopExpanded ? "active" : "") + '" title="A–B Loop">' + P_ICONS.loop + '</button>' +
                (!modalMode ? '<button id="p-bm-add" class="vp-icon-btn" title="Add bookmark at current time">' + P_ICONS.bookmark + '</button>' : '') +
                '<button id="p-rot-ccw" class="vp-icon-btn" title="Rotate left 90°">' + P_ICONS.rotCcw + '</button>' +
                '<button id="p-rot-cw" class="vp-icon-btn" title="Rotate right 90°">' + P_ICONS.rotCw + '</button>' +
                '<button id="p-speed-btn" class="vp-text-btn" title="Click to cycle playback speed">1x</button>' +
                '<button id="p-more" class="vp-icon-btn" title="Player options' + (modalMode ? '' : ' & chapters') + '">' + P_ICONS.menu + '</button>' +
                '<button id="p-fs" class="vp-icon-btn" title="Fullscreen (Shift+F)">' + P_ICONS.fs + '</button>' +
              '</div>' +
            '</div>' +
          '</div>' +
        '</div>';

      const wrap = container.querySelector("#lb-player-wrap");
      const rawMediaEl = container.querySelector("#lb-video");
      const video = isGif
        ? createGifMediaAdapter(
            rawMediaEl,
            srcUrl,
            options.mimeType || (/\.webp$/i.test(item.path || srcUrl) ? "image/webp" : "image/gif"),
            () => {
              if (options.onSingleFrameFallback) {
                options.onSingleFrameFallback();
              } else {
                wrap.innerHTML = '<img src="' + escHtml(srcUrl) + '" style="width:100%;height:100%;object-fit:contain" alt="" />';
              }
            }
          )
        : rawMediaEl;
      const overlay = container.querySelector(".player-overlay");
      const drawer = container.querySelector("#lb-player-drawer");
      const seek = container.querySelector("#lb-seek");
      const seekFill = container.querySelector("#lb-seek-fill");
      const seekThumb = container.querySelector("#lb-seek-thumb");
      const seekLoop = container.querySelector("#lb-seek-loop");
      const seekTip = container.querySelector("#lb-seek-tip");
      const timeEl = container.querySelector("#p-time");
      const playBtn = container.querySelector("#p-play");
      const muteBtn = container.querySelector("#p-mute");
      const volInput = container.querySelector("#p-vol");
      const chapBtn = container.querySelector("#p-chapters");
      const loopToggle = container.querySelector("#p-loop-toggle");
      const loopGrp = container.querySelector("#p-loop-grp");
      const loopABtn = container.querySelector("#p-loop-a");
      const loopBBtn = container.querySelector("#p-loop-b");
      const loopClearBtn = container.querySelector("#p-loop-clear");
      const speedBtn = container.querySelector("#p-speed-btn");
      const curveCanvas = container.querySelector("#lb-curve-canvas");

      function applyVideoTransform() {
        const parts = [];
        if (mirrored) parts.push("scaleX(-1)");
        if (curRot) parts.push("rotate(" + curRot + "deg)");
        if (curRot % 180 === 90 && wrap.clientWidth && wrap.clientHeight) {
          const vw = video.videoWidth || item.width || 16;
          const vh = video.videoHeight || item.height || 9;
          const cw = wrap.clientWidth;
          const ch = wrap.clientHeight;
          // Fit rotated video inside container cleanly
          const unrotScale = Math.min(cw / vw, ch / vh);
          const dispW = vw * unrotScale;
          const dispH = vh * unrotScale;
          const fitScale = Math.min(cw / dispH, ch / dispW);
          if (fitScale < 0.999) parts.push("scale(" + fitScale.toFixed(4) + ")");
        }
        video.style.transform = parts.join(" ");
      }

      if (!isGif) {
        video.src = srcUrl;
        video.muted = !!prefs.muted;
        video.volume = typeof prefs.vol === "number" ? prefs.vol : 0.8;
      }
      applyVideoTransform();

      function duration() {
        return isFinite(video.duration) && video.duration > 0 ? video.duration : (item.duration || 1);
      }

      function wakeControls() {
        wrap.classList.remove("controls-hidden");
        clearTimeout(hideTimer);
        if (!video.paused && !drawerMode) {
          hideTimer = setTimeout(() => {
            if (!video.paused && !drawerMode && !overlay.matches(":hover")) {
              wrap.classList.add("controls-hidden");
            }
          }, 2500);
        }
      }
      wrap.addEventListener("mousemove", wakeControls);
      wrap.addEventListener("mousedown", wakeControls);
      overlay.addEventListener("mouseenter", () => { clearTimeout(hideTimer); wrap.classList.remove("controls-hidden"); });
      overlay.addEventListener("mouseleave", wakeControls);

      function chapterAt(t) {
        let cur = null;
        for (const bm of bookmarks) {
          if (bm.t <= t + 0.05) cur = bm;
        }
        return cur;
      }

      function syncChapterLabel(t) {
        const ch = chapterAt(t);
        if (ch && ch.label) {
          chapBtn.textContent = ch.label;
          chapBtn.title = ch.label + " — Click for all chapters & bookmarks (" + bookmarks.length + ")";
        } else if (bookmarks.length) {
          chapBtn.textContent = bookmarks.length + " chapters";
          chapBtn.title = "Click to view chapters & bookmarks";
        } else {
          chapBtn.textContent = "";
          chapBtn.title = "No chapters yet — click to view";
        }
      }

      function syncLoopButtons(pA) {
        const active = !!(loop && loop.b > loop.a);
        loopABtn.classList.toggle("active", active || pA != null);
        loopBBtn.classList.toggle("active", active);
        loopABtn.textContent = pA != null ? ("A " + fmtTime(pA)) : (active ? ("A " + fmtTime(loop.a)) : "A");
        loopBBtn.textContent = active ? ("B " + fmtTime(loop.b)) : "B";
        loopClearBtn.hidden = !active;
        loopToggle.classList.toggle("active", active || loopExpanded);
      }

      function renderMarkers() {
        seek.querySelectorAll(".seek-dot").forEach((n) => n.remove());
        const dur = duration();
        for (const bm of bookmarks) {
          const pct = Math.max(0, Math.min(100, (bm.t / dur) * 100));
          const el = document.createElement("div");
          el.className = "seek-dot" + (bm.auto ? " is-chapter" : " is-bookmark");
          el.style.left = pct + "%";
          el.title = (bm.auto ? "Chapter: " : "Bookmark: ") + bm.label + " (" + fmtTime(bm.t) + ")";
          el.addEventListener("pointerdown", (ev) => ev.stopPropagation());
          el.addEventListener("click", (ev) => {
            ev.stopPropagation();
            video.currentTime = bm.t;
            updateProgressUI(bm.t);
          });
          seek.appendChild(el);
        }
        if (loop && loop.b > loop.a) {
          seekLoop.hidden = false;
          seekLoop.style.left = ((loop.a / dur) * 100) + "%";
          seekLoop.style.width = (((loop.b - loop.a) / dur) * 100) + "%";
        } else {
          seekLoop.hidden = true;
        }
        syncChapterLabel(video.currentTime || 0);
        syncLoopButtons(pendingA);
      }

      function drawCurve() {
        if (!detail.curve || !detail.curve[1] || !detail.curve[1].length) return;
        const vals = detail.curve[1];
        const c2d = curveCanvas.getContext("2d");
        const w = curveCanvas.width = curveCanvas.clientWidth || 600;
        const h = curveCanvas.height = 18;
        c2d.clearRect(0, 0, w, h);
        const maxV = Math.max(0.05, ...vals);

        c2d.beginPath();
        for (let i = 0; i < vals.length; i++) {
          const x = (i / Math.max(1, vals.length - 1)) * w;
          const y = h - 2 - (vals[i] / maxV) * (h - 5);
          if (i === 0) c2d.moveTo(x, y); else c2d.lineTo(x, y);
        }
        c2d.strokeStyle = "rgba(255, 255, 255, 0.28)";
        c2d.lineWidth = 1.1;
        c2d.stroke();
      }

      function updateProgressUI(t) {
        const dur = duration();
        const pct = Math.max(0, Math.min(100, (t / dur) * 100));
        seekFill.style.width = pct + "%";
        seekThumb.style.left = pct + "%";
        timeEl.textContent = fmtTime(t) + " / " + fmtTime(dur);
        syncChapterLabel(t);
      }

      renderMarkers();
      updateProgressUI(0);

      video.addEventListener("loadedmetadata", () => {
        applyVideoTransform();
        renderMarkers();
        drawCurve();
        updateProgressUI(video.currentTime);
      });

      video.addEventListener("timeupdate", () => {
        if (loop && loop.b > loop.a && video.currentTime >= loop.b) {
          video.currentTime = loop.a;
        }
        updateProgressUI(video.currentTime);
      });

      video.addEventListener("play", () => { playBtn.innerHTML = P_ICONS.pause; wakeControls(); });
      video.addEventListener("pause", () => { playBtn.innerHTML = P_ICONS.play; clearTimeout(hideTimer); wrap.classList.remove("controls-hidden"); });
      video.addEventListener("ended", () => {
        wrap.classList.remove("controls-hidden");
        if (prefs.autoplay && callbacks.onNext) callbacks.onNext();
      });
      video.addEventListener("click", () => {
        if (video.paused) video.play(); else video.pause();
      });
      video.addEventListener("dblclick", () => {
        if (document.fullscreenElement) document.exitFullscreen(); else wrap.requestFullscreen();
      });
      if (prefs.auto || isGif || modalMode) {
        video.play().catch(() => {});
      }

      playBtn.addEventListener("click", () => {
        if (video.paused) video.play(); else video.pause();
      });
      container.querySelector("#p-step-back").addEventListener("click", (e) => {
        if (!e.shiftKey && bookmarks.length && !video.paused) {
          const prev = bookmarks.slice().reverse().find((b) => b.t < video.currentTime - 1.0);
          video.currentTime = prev ? prev.t : 0;
          updateProgressUI(video.currentTime);
        } else if (video.stepFrame) {
          video.stepFrame(-1);
          updateProgressUI(video.currentTime);
        } else {
          video.pause();
          video.currentTime = Math.max(0, video.currentTime - 1 / 30);
          updateProgressUI(video.currentTime);
        }
      });
      container.querySelector("#p-step-fwd").addEventListener("click", (e) => {
        if (!e.shiftKey && bookmarks.length && !video.paused) {
          const next = bookmarks.find((b) => b.t > video.currentTime + 0.5);
          if (next) {
            video.currentTime = next.t;
            updateProgressUI(video.currentTime);
          }
        } else if (video.stepFrame) {
          video.stepFrame(1);
          updateProgressUI(video.currentTime);
        } else {
          video.pause();
          video.currentTime = Math.min(duration(), video.currentTime + 1 / 30);
          updateProgressUI(video.currentTime);
        }
      });
      muteBtn.addEventListener("click", () => {
        video.muted = !video.muted;
        muteBtn.innerHTML = video.muted ? P_ICONS.mute : P_ICONS.vol;
        volInput.classList.toggle("muted-vol", video.muted);
        callbacks.onPrefPatch({ muted: video.muted });
      });
      volInput.addEventListener("input", () => {
        video.volume = parseFloat(volInput.value);
        if (video.muted && video.volume > 0) {
          video.muted = false;
          muteBtn.innerHTML = P_ICONS.vol;
          volInput.classList.remove("muted-vol");
        }
        callbacks.onPrefPatch({ vol: video.volume, muted: video.muted });
      });
      container.querySelector("#p-rot-ccw").addEventListener("click", async () => {
        curRot = (curRot + 270) % 360;
        applyVideoTransform();
        if (callbacks.onRotate) await callbacks.onRotate(curRot);
      });
      container.querySelector("#p-rot-cw").addEventListener("click", async () => {
        curRot = (curRot + 90) % 360;
        applyVideoTransform();
        if (callbacks.onRotate) await callbacks.onRotate(curRot);
      });
      speedBtn.addEventListener("click", () => {
        const i = SPEEDS.indexOf(curSpeed);
        curSpeed = SPEEDS[(i + 1) % SPEEDS.length];
        video.playbackRate = curSpeed;
        speedBtn.textContent = curSpeed + "x";
      });
      container.querySelector("#p-fs").addEventListener("click", () => {
        if (document.fullscreenElement) document.exitFullscreen(); else wrap.requestFullscreen();
      });

      // Click + drag scrubbing on seek bar
      let scrubbing = false;
      function scrubToClientX(clientX) {
        const rect = seek.getBoundingClientRect();
        const frac = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
        const t = frac * duration();
        video.currentTime = t;
        updateProgressUI(t);
      }
      seek.addEventListener("pointerdown", (e) => {
        scrubbing = true;
        if (seek.setPointerCapture) seek.setPointerCapture(e.pointerId);
        scrubToClientX(e.clientX);
      });
      seek.addEventListener("pointermove", (e) => {
        const rect = seek.getBoundingClientRect();
        const frac = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
        const t = frac * duration();
        const ch = chapterAt(t);
        seekTip.hidden = false;
        seekTip.style.left = Math.min(Math.max(0, rect.width - 110), Math.max(0, e.clientX - rect.left)) + "px";
        seekTip.textContent = fmtTime(t) + (ch ? " · " + ch.label : "");
        if (scrubbing) scrubToClientX(e.clientX);
      });
      seek.addEventListener("pointerup", () => { scrubbing = false; });
      seek.addEventListener("pointercancel", () => { scrubbing = false; });
      seek.addEventListener("mouseleave", () => { if (!scrubbing) seekTip.hidden = true; });

      loopToggle.addEventListener("click", () => {
        loopExpanded = !loopExpanded;
        loopGrp.hidden = !loopExpanded;
        syncLoopButtons(pendingA);
      });
      loopABtn.addEventListener("click", () => {
        pendingA = video.currentTime;
        syncLoopButtons(pendingA);
        callbacks.onToast("Loop start A = " + fmtTime(pendingA));
      });
      loopBBtn.addEventListener("click", async () => {
        const a = pendingA != null ? pendingA : 0;
        const b = video.currentTime;
        if (b > a) {
          loop = { a, b };
          pendingA = null;
          renderMarkers();
          if (callbacks.onSetLoop) await callbacks.onSetLoop(a, b);
          if (callbacks.onToast) callbacks.onToast("Looping " + fmtTime(a) + " – " + fmtTime(b));
        } else {
          loop = null;
          pendingA = null;
          renderMarkers();
          if (callbacks.onClearLoop) await callbacks.onClearLoop();
          if (callbacks.onToast) callbacks.onToast("Loop cleared");
        }
      });
      loopClearBtn.addEventListener("click", async () => {
        loop = null;
        pendingA = null;
        renderMarkers();
        if (callbacks.onClearLoop) await callbacks.onClearLoop();
        if (callbacks.onToast) callbacks.onToast("Loop cleared");
      });
      const bmAddBtn = container.querySelector("#p-bm-add");
      if (bmAddBtn) {
        bmAddBtn.addEventListener("click", async () => {
          const t = video.currentTime;
          const label = "Bookmark " + fmtTime(t);
          const newId = callbacks.onAddBookmark ? await callbacks.onAddBookmark(t, label) : null;
          if (newId != null) {
            bookmarks.push({ id: newId, item_id: item.id, t, label, auto: false });
            bookmarks.sort((a, b) => a.t - b.t);
            renderMarkers();
            if (drawerMode === "chapters") renderDrawer("chapters");
            if (callbacks.onToast) callbacks.onToast("Added bookmark at " + fmtTime(t));
          }
        });
      }

      function closeDrawer() {
        drawerMode = null;
        drawer.hidden = true;
        wakeControls();
      }

      function renderDrawer(mode) {
        drawerMode = mode;
        drawer.hidden = false;
        clearTimeout(hideTimer);
        wrap.classList.remove("controls-hidden");
        const headerTabs =
          '<div class="row-between" style="margin-bottom:8px;padding-bottom:6px;border-bottom:1px solid var(--border)">' +
            '<div class="seg-tabs">' +
              '<button id="d-tab-chap" class="seg-tab ' + (mode === "chapters" ? "active" : "") + '">Chapters (' + bookmarks.length + ')</button>' +
              '<button id="d-tab-more" class="seg-tab ' + (mode === "more" ? "active" : "") + '">Options</button>' +
            '</div>' +
            '<button id="d-close" class="sm ghost" style="width:26px;padding:0" title="Close">' + P_ICONS.x + '</button>' +
          '</div>';

        if (mode === "chapters") {
          const hasLoop = !!(loop && loop.b > loop.a);
          let html = headerTabs;
          if (hasLoop) {
            html += '<div class="row-between" style="margin-bottom:6px"><span class="muted" style="font-size:12px">Active loop: ' + fmtTime(loop.a) + ' – ' + fmtTime(loop.b) + '</span><button id="d-clear-loop" class="sm">Clear loop</button></div>';
          }
          if (!bookmarks.length) {
            html += '<div class="muted" style="font-size:12px">No chapters or bookmarks yet. Click the bookmark icon or run <strong>Chapter Videos</strong> in Tagger.</div>';
          }
          for (let i = 0; i < bookmarks.length; i++) {
            const bm = bookmarks[i];
            const nextT = i + 1 < bookmarks.length ? bookmarks[i + 1].t : duration();
            const isLooped = !!(loop && Math.abs(loop.a - bm.t) < 0.25 && Math.abs(loop.b - nextT) < 0.35);
            const badgeHtml = bm.auto
              ? '<span class="badge accent-soft-badge" style="font-size:10px;padding:0 5px;flex-shrink:0">CH</span>'
              : '<span class="badge warn-badge" style="font-size:10px;padding:0 5px;flex-shrink:0">BM</span>';
            html +=
              '<div class="chap-row ' + (isLooped ? "active-loop" : "") + '">' +
                '<button class="sm chap-jump-btn ch-jump" data-t="' + bm.t + '" title="' + escHtml(bm.label) + '">' +
                  badgeHtml +
                  '<span class="muted" style="font-variant-numeric:tabular-nums;flex-shrink:0">' + fmtTime(bm.t) + '</span>' +
                  '<span class="chap-text">' + escHtml(bm.label) + '</span>' +
                '</button>' +
                '<div class="row" style="gap:4px;flex-shrink:0">' +
                  '<button class="sm ' + (isLooped ? "active-pill" : "") + ' ch-loop" data-a="' + bm.t + '" data-b="' + nextT + '">' + (isLooped ? "Looping" : "Loop") + '</button>' +
                  '<button class="sm ghost ch-del" style="width:24px;padding:0" data-id="' + bm.id + '" title="Delete">' + P_ICONS.x + '</button>' +
                '</div>' +
              '</div>';
          }
          drawer.innerHTML = html;
          drawer.querySelector("#d-tab-chap").addEventListener("click", () => renderDrawer("chapters"));
          drawer.querySelector("#d-tab-more").addEventListener("click", () => renderDrawer("more"));
          drawer.querySelector("#d-close").addEventListener("click", closeDrawer);
          const clrBtn = drawer.querySelector("#d-clear-loop");
          if (clrBtn) {
            clrBtn.addEventListener("click", async () => {
              loop = null;
              pendingA = null;
              renderMarkers();
              await callbacks.onClearLoop();
              renderDrawer("chapters");
            });
          }
          drawer.querySelectorAll(".ch-jump").forEach((b) =>
            b.addEventListener("click", () => { video.currentTime = parseFloat(b.dataset.t); updateProgressUI(video.currentTime); })
          );
          drawer.querySelectorAll(".ch-loop").forEach((b) =>
            b.addEventListener("click", async () => {
              const a = parseFloat(b.dataset.a), end = parseFloat(b.dataset.b);
              if (end > a) {
                loop = { a, b: end };
                loopExpanded = true;
                loopGrp.hidden = false;
                video.currentTime = a;
                renderMarkers();
                await callbacks.onSetLoop(a, end);
                renderDrawer("chapters");
                callbacks.onToast("Looping " + fmtTime(a) + " – " + fmtTime(end));
              }
            })
          );
          drawer.querySelectorAll(".ch-del").forEach((b) =>
            b.addEventListener("click", async () => {
              const delId = parseInt(b.dataset.id, 10);
              await callbacks.onDeleteBookmark(delId);
              bookmarks = bookmarks.filter((x) => x.id !== delId);
              renderMarkers();
              renderDrawer("chapters");
            })
          );
        } else if (mode === "more") {
          drawer.innerHTML =
            (modalMode
              ? '<div class="row-between" style="margin-bottom:8px;padding-bottom:6px;border-bottom:1px solid var(--border)"><strong style="font-size:12.5px">Playback Options</strong><button id="d-close" class="sm ghost" style="width:26px;padding:0" title="Close">' + P_ICONS.x + '</button></div>'
              : headerTabs) +
            '<div class="col" style="gap:8px">' +
              (!modalMode ? '<label class="row" style="cursor:pointer"><input type="checkbox" id="m-autonext" ' + (prefs.autoplay ? "checked" : "") + '/> Autoplay next item</label>' : '') +
              (!modalMode ? '<label class="row" style="cursor:pointer"><input type="checkbox" id="m-curve" ' + (prefs.curve !== false ? "checked" : "") + '/> Timeline activity curve</label>' : '') +
              '<label class="row" style="cursor:pointer"><input type="checkbox" id="m-mirror" ' + (mirrored ? "checked" : "") + '/> Mirror horizontally</label>' +
              '<div class="row-between"><span style="color:var(--fg-soft);font-size:12.5px">Scaling</span><select id="m-fit" class="sm"><option value="fit">Fit to frame</option><option value="fill">Fill (crop)</option><option value="1to1">Original 1:1</option></select></div>' +
              (!modalMode
                ? '<hr style="border:0;border-top:1px solid var(--border);margin:2px 0" />' +
                  (!isGif ? '<button id="m-pip" class="sm">Picture-in-Picture</button>' : '') +
                  '<button id="m-save-frame" class="sm">Capture frame to library</button>' +
                  '<button id="m-copy-link" class="sm">Copy timestamp link</button>' +
                  '<button id="m-keys" class="sm">Keyboard shortcuts</button>'
                : '') +
            '</div>';
          const tabCh = drawer.querySelector("#d-tab-chap");
          const tabMo = drawer.querySelector("#d-tab-more");
          if (tabCh) tabCh.addEventListener("click", () => renderDrawer("chapters"));
          if (tabMo) tabMo.addEventListener("click", () => renderDrawer("more"));
          drawer.querySelector("#d-close").addEventListener("click", closeDrawer);
          drawer.querySelector("#m-fit").value = fitMode;
          const autoEl = drawer.querySelector("#m-autonext");
          if (autoEl) {
            autoEl.addEventListener("change", (e) => {
              prefs.autoplay = e.target.checked;
              if (callbacks.onPrefPatch) callbacks.onPrefPatch({ autoplay: e.target.checked });
            });
          }
          const curveEl = drawer.querySelector("#m-curve");
          if (curveEl) {
            curveEl.addEventListener("change", (e) => {
              prefs.curve = e.target.checked;
              curveCanvas.hidden = !e.target.checked;
              if (e.target.checked) drawCurve();
              if (callbacks.onPrefPatch) callbacks.onPrefPatch({ curve: e.target.checked });
            });
          }
          drawer.querySelector("#m-mirror").addEventListener("change", (e) => {
            mirrored = e.target.checked;
            applyVideoTransform();
          });
          drawer.querySelector("#m-fit").addEventListener("change", (e) => {
            fitMode = e.target.value;
            wrap.classList.remove("fit-fill", "fit-1to1");
            if (fitMode === "fill") wrap.classList.add("fit-fill");
            if (fitMode === "1to1") wrap.classList.add("fit-1to1");
          });
          const pipBtn = drawer.querySelector("#m-pip");
          if (pipBtn) {
            pipBtn.addEventListener("click", () => {
              if (document.pictureInPictureElement) document.exitPictureInPicture();
              else if (video.requestPictureInPicture) video.requestPictureInPicture();
            });
          }
          const sfBtn = drawer.querySelector("#m-save-frame");
          if (sfBtn) {
            sfBtn.addEventListener("click", async () => {
              const c = document.createElement("canvas");
              c.width = video.videoWidth || item.width || 640;
              c.height = video.videoHeight || item.height || 360;
              const c2d = c.getContext("2d");
              if (video.drawToCanvas) video.drawToCanvas(c2d, c.width, c.height);
              else c2d.drawImage(video, 0, 0, c.width, c.height);
              const dataUrl = c.toDataURL("image/png");
              if (callbacks.onSaveFrame) await callbacks.onSaveFrame(dataUrl.split(",")[1], video.currentTime);
            });
          }
          const clBtn = drawer.querySelector("#m-copy-link");
          if (clBtn) {
            clBtn.addEventListener("click", async () => {
              const link = "lb://item/" + item.id + "?t=" + video.currentTime.toFixed(2);
              await navigator.clipboard.writeText(link);
              if (callbacks.onToast) callbacks.onToast("Copied " + link);
            });
          }
          const keysBtn = drawer.querySelector("#m-keys");
          if (keysBtn) keysBtn.addEventListener("click", () => callbacks.onShowShortcuts && callbacks.onShowShortcuts());
        }
      }

      function toggleDrawer(mode) {
        if (drawerMode === mode) closeDrawer();
        else renderDrawer(mode);
      }

      chapBtn.addEventListener("click", () => toggleDrawer("chapters"));
      container.querySelector("#p-more").addEventListener("click", () => toggleDrawer("more"));
    },
    pruneDisconnected: pruneDisconnectedGifAdapters,
  };
})();
