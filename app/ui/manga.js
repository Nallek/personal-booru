(function () {
  "use strict";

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

  function fmtBytes(n) {
    const v = Number(n || 0);
    if (v >= 1024 * 1024 * 1024) return (v / (1024 * 1024 * 1024)).toFixed(2) + " GB";
    if (v >= 1024 * 1024) return (v / (1024 * 1024)).toFixed(1) + " MB";
    if (v >= 1024) return Math.round(v / 1024) + " KB";
    return v + " B";
  }

  function baseName(p) {
    const s = String(p || "");
    const i = Math.max(s.lastIndexOf("/"), s.lastIndexOf("\\"));
    return i >= 0 ? s.slice(i + 1) : s;
  }

  function displayTag(name) {
    return String(name || "").replace(/_/g, " ");
  }

  function isWideSpreadPage(pg) {
    return pg && pg.width > 0 && pg.height > 0 && pg.width > pg.height * 1.18;
  }

  let activeKeyHandler = null;
  function clearKeyHandler() {
    if (activeKeyHandler) {
      window.removeEventListener("keydown", activeKeyHandler, true);
      activeKeyHandler = null;
    }
  }

  window.LBManga = {
    async renderReader(ctx, root, detail, folders, navInfo) {
      clearKeyHandler();
      const seriesId = detail.item.id;
      const ic = ctx.icons || {};
      let manga = await ctx.invoke("get_manga_detail", { seriesId });
      let pages = Array.isArray(manga.pages) ? manga.pages : [];

      let curIdx = Math.max(0, Math.min(pages.length - 1, Number(manga.last_page || 0)));
      if (ctx.state.mangaJumpPageId) {
        const jumpIdx = pages.findIndex((p) => p.item_id === ctx.state.mangaJumpPageId);
        if (jumpIdx >= 0) curIdx = jumpIdx;
        ctx.state.mangaJumpPageId = null;
      }

      let readMode = manga.read_mode || "single"; // "single" | "spread" | "webtoon"
      let readDir = manga.read_dir || "rtl"; // "rtl" | "ltr"
      let coverOffset = manga.cover_offset !== false;
      let fitMode = "height"; // "height" | "width"
      let inspTab = "series"; // "series" | "page"
      let thumbsOpen = false;
      let seriesFav = !!detail.item.is_fav;
      let seriesFolders = Array.isArray(detail.folders) ? detail.folders.slice() : [];
      let mergedTags = Array.isArray(manga.merged_tags) ? manga.merged_tags : (detail.tags || []);
      const pageDetailCache = new Map();
      let saveMetaTimer = null;
      let inspTimer = null;
      let sliderTimer = null;

      function schedulePageInspector() {
        clearTimeout(inspTimer);
        inspTimer = setTimeout(() => {
          if (inspTab === "page") renderInspector();
        }, 120);
      }

      // Extract distinct chapters in order
      let chapters = [];
      function rebuildChapters() {
        chapters = [];
        let lastChap = null;
        pages.forEach((p, i) => {
          const ch = (p.chapter || "").trim();
          if (ch && ch !== lastChap) {
            chapters.push({ label: ch, pageIndex: i });
            lastChap = ch;
          }
        });
      }
      rebuildChapters();

      let metaDirty = false;
      function flushMetaSaveNow() {
        clearTimeout(saveMetaTimer);
        saveMetaTimer = null;
        if (!metaDirty) return;
        metaDirty = false;
        ctx.invoke("update_manga_meta", {
          seriesId,
          lastPage: curIdx,
          readMode,
          readDir,
          coverOffset,
          coverItemId: null,
          title: null,
        }).catch(() => {});
      }

      function scheduleMetaSave() {
        metaDirty = true;
        clearTimeout(saveMetaTimer);
        saveMetaTimer = setTimeout(flushMetaSaveNow, 1200);
      }

      // Build spread groupings respecting coverOffset and wide landscape pages
      function buildSpreads() {
        const spreads = [];
        let i = 0;
        while (i < pages.length) {
          if (i === 0 && coverOffset) {
            spreads.push([0]);
            i += 1;
            continue;
          }
          if (isWideSpreadPage(pages[i])) {
            spreads.push([i]);
            i += 1;
            continue;
          }
          if (i + 1 < pages.length && !isWideSpreadPage(pages[i + 1])) {
            spreads.push([i, i + 1]);
            i += 2;
          } else {
            spreads.push([i]);
            i += 1;
          }
        }
        return spreads;
      }

      function spreadForIndex(idx) {
        const spreads = buildSpreads();
        for (let s = 0; s < spreads.length; s++) {
          if (spreads[s].includes(idx)) return { spreads, sIdx: s, pair: spreads[s] };
        }
        return { spreads, sIdx: 0, pair: spreads[0] || [] };
      }

      // Chapters already extracted via rebuildChapters() above

      const fromTray = !!(navInfo && navInfo.fromTray);
      const hasPrevItem = !!(navInfo && navInfo.hasPrev);
      const hasNextItem = !!(navInfo && navInfo.hasNext);
      const libIdx = navInfo ? navInfo.idx : -1;
      const totalRes = navInfo ? navInfo.totalRes : 0;
      const totalBytes = pages.reduce((acc, p) => acc + Number(p.size || 0), 0);

      root.innerHTML =
        '<div class="mg-topbar">' +
          '<div class="row" style="gap:6px;min-width:0;flex-wrap:wrap">' +
            '<button id="mg-back" class="sm" title="Back">' + (fromTray ? "← Tray" : "← Library") + '</button>' +
            (hasPrevItem || hasNextItem
              ? '<button id="mg-item-prev" class="sm" ' + (hasPrevItem ? "" : "disabled") + ' title="Previous library item">‹ Item</button>' +
                '<button id="mg-item-next" class="sm" ' + (hasNextItem ? "" : "disabled") + ' title="Next library item">Item ›</button>'
              : '') +
            '<span class="mg-title" id="mg-title-el" title="' + esc(manga.title) + '">' + (ic.book || "📖") + ' ' + esc(manga.title) + '</span>' +
            '<span class="badge muted-badge" id="mg-page-badge"></span>' +
            (chapters.length
              ? '<select id="mg-chap-sel" class="sm" title="Jump to chapter" style="max-width:170px">' +
                  chapters.map((c) => '<option value="' + c.pageIndex + '">' + esc(c.label) + '</option>').join("") +
                '</select>'
              : '') +
          '</div>' +
          '<div class="row" style="gap:6px;flex-wrap:wrap">' +
            '<div class="seg-tabs" id="mg-mode-seg" title="Reading layout">' +
              '<button type="button" class="seg-tab" data-rm="single">Single</button>' +
              '<button type="button" class="seg-tab" data-rm="spread">Spread</button>' +
              '<button type="button" class="seg-tab" data-rm="webtoon">Webtoon</button>' +
            '</div>' +
            '<button type="button" id="mg-dir-btn" class="sm" title="Toggle reading direction (Right-to-Left Japanese Manga vs Left-to-Right Comic)"></button>' +
            '<button type="button" id="mg-cover-off" class="sm" title="Show page 1 alone as cover before pairing 2–3, 4–5…">Cover solo</button>' +
            '<button type="button" id="mg-fit-btn" class="sm" title="Toggle fit height vs fit width">Fit H</button>' +
            '<button type="button" id="mg-fav-series" class="sm ' + (seriesFav ? "fav-active" : "") + '" title="Favourite entire series">' +
              (seriesFav ? (ic.heartFill || "♥") : (ic.heart || "♡")) + ' Series' +
            '</button>' +
            '<button type="button" id="mg-fav-page" class="sm" title="Favourite current page (F)"></button>' +
            '<button type="button" id="mg-tools" class="sm">' + (ic.sliders || "⚙") + ' Tools ▾</button>' +
            '<button type="button" id="mg-fs" class="sm" title="Fullscreen reader">Fullscreen</button>' +
            '<button type="button" id="mg-toggle-insp" class="icon-btn ' + (ctx.state.inspectorCollapsed ? "ghost" : "soft-accent") + '" title="Toggle inspector sidebar (I)">' + (ic.sidebar || "◧") + '</button>' +
          '</div>' +
        '</div>' +
        '<div id="mg-layout" class="item-layout mg-layout' + (ctx.state.inspectorCollapsed ? " inspector-collapsed" : "") + '">' +
          '<aside class="card col item-inspector mg-inspector">' +
            '<div class="seg-tabs" id="mg-insp-tabs" style="width:100%">' +
              '<button type="button" class="seg-tab active" data-it="series" style="flex:1">Series (Merged)</button>' +
              '<button type="button" class="seg-tab" data-it="page" id="mg-insp-page-tab" style="flex:1">Page 1</button>' +
            '</div>' +
            '<div id="mg-insp-body" class="col" style="gap:10px;flex:1;min-height:0;overflow:hidden"></div>' +
          '</aside>' +
          '<section class="mg-stage-col">' +
            '<div class="mg-stage" id="mg-stage"></div>' +
            '<div class="mg-thumbs-bar" id="mg-thumbs-bar" hidden></div>' +
            '<div class="mg-scrubber">' +
              '<button type="button" id="mg-prev-pg" class="sm" title="Previous page">←</button>' +
              '<input type="range" id="mg-slider" min="0" max="' + Math.max(0, pages.length - 1) + '" value="' + curIdx + '" />' +
              '<button type="button" id="mg-next-pg" class="sm" title="Next page">→</button>' +
              '<span id="mg-scrub-lbl" class="muted" style="font-size:12px;min-width:68px;text-align:right"></span>' +
              '<button type="button" id="mg-thumbs-toggle" class="sm ghost" title="Toggle page thumbnail strip">Pages</button>' +
            '</div>' +
          '</section>' +
        '</div>';

      const stageEl = root.querySelector("#mg-stage");
      const thumbsBar = root.querySelector("#mg-thumbs-bar");
      const sliderEl = root.querySelector("#mg-slider");
      const scrubLbl = root.querySelector("#mg-scrub-lbl");
      const pageBadge = root.querySelector("#mg-page-badge");
      const favPageBtn = root.querySelector("#mg-fav-page");
      const favSeriesBtn = root.querySelector("#mg-fav-series");
      const dirBtn = root.querySelector("#mg-dir-btn");
      const coverOffBtn = root.querySelector("#mg-cover-off");
      const fitBtn = root.querySelector("#mg-fit-btn");
      const chapSel = root.querySelector("#mg-chap-sel");
      const inspBody = root.querySelector("#mg-insp-body");
      const inspPageTab = root.querySelector("#mg-insp-page-tab");
      const layoutEl = root.querySelector("#mg-layout");

      function preloadAround(idx) {
        const toPreload = [idx - 1, idx + 1, idx + 2, idx + 3];
        for (const pIdx of toPreload) {
          if (pIdx >= 0 && pIdx < pages.length) {
            const im = new Image();
            im.src = mediaUrl("file", pages[pIdx].path);
          }
        }
      }

      function syncHeaderControls() {
        root.querySelectorAll("#mg-mode-seg .seg-tab").forEach((b) => {
          b.classList.toggle("active", b.dataset.rm === readMode);
        });
        dirBtn.textContent = readDir === "rtl" ? "RTL ←" : "LTR →";
        dirBtn.hidden = readMode === "webtoon";
        coverOffBtn.hidden = readMode !== "spread";
        coverOffBtn.classList.toggle("soft-accent", coverOffset);
        fitBtn.textContent = fitMode === "height" ? "Fit H" : "Fit W";
        fitBtn.hidden = readMode === "webtoon";

        const curPg = pages[curIdx];
        let badgeTxt = pages.length ? ((curIdx + 1) + " / " + pages.length) : "0 pages";
        if (readMode === "spread" && pages.length) {
          const { pair } = spreadForIndex(curIdx);
          if (pair.length === 2) {
            badgeTxt = "p." + (pair[0] + 1) + "–" + (pair[1] + 1) + " / " + pages.length;
          }
        }
        pageBadge.textContent = badgeTxt;
        scrubLbl.textContent = (curIdx + 1) + " / " + Math.max(1, pages.length);
        sliderEl.max = String(Math.max(0, pages.length - 1));
        sliderEl.value = String(curIdx);
        inspPageTab.textContent = "Page " + (curIdx + 1);

        if (curPg) {
          favPageBtn.disabled = false;
          favPageBtn.classList.toggle("fav-active", !!curPg.is_fav);
          favPageBtn.innerHTML = (curPg.is_fav ? (ic.heartFill || "♥") : (ic.heart || "♡")) + " Page " + (curIdx + 1);
        } else {
          favPageBtn.disabled = true;
          favPageBtn.innerHTML = (ic.heart || "♡") + " Page";
        }

        if (chapSel && curPg && curPg.chapter) {
          let matched = chapters[0] ? chapters[0].pageIndex : 0;
          for (const c of chapters) {
            if (c.pageIndex <= curIdx) matched = c.pageIndex;
          }
          chapSel.value = String(matched);
        }

        if (thumbsOpen) {
          const activeSet = readMode === "spread" ? spreadForIndex(curIdx).pair : [curIdx];
          thumbsBar.querySelectorAll(".mg-thumb-item").forEach((el, idx) => {
            const active = activeSet.includes(idx);
            el.classList.toggle("active", active);
            if (idx === curIdx) el.scrollIntoView({ behavior: "auto", inline: "center", block: "nearest" });
          });
        }
      }

      async function refreshMergedTags() {
        try {
          const fresh = await ctx.invoke("get_manga_detail", { seriesId });
          mergedTags = Array.isArray(fresh.merged_tags) ? fresh.merged_tags : [];
          manga = fresh;
        } catch (_) {}
      }

      function renderTagsInto(container, titleEl, tagsList, targetItemId, labelPrefix, afterMutate) {
        titleEl.textContent = labelPrefix + " (" + tagsList.length + ")";
        container.innerHTML = "";
        if (!tagsList.length) {
          container.innerHTML = '<div class="muted" style="font-size:12px;padding:4px 0">No tags yet. Run AI Tagger or add one above.</div>';
          return;
        }
        for (const tg of tagsList) {
          const row = document.createElement("div");
          row.className = "tag-chip";
          const starTxt = "★".repeat(tg.stars || 0) + "☆".repeat(3 - (tg.stars || 0));
          row.innerHTML =
            '<span class="tag-link cat-' + esc(tg.category) + '" title="Search library for \'' + esc(displayTag(tg.name)) + '\'">' +
              esc(displayTag(tg.name)) + ' <span class="muted" style="font-size:11px">' + Math.round((tg.score || 1) * 100) + '%</span>' +
            '</span>' +
            '<span class="row" style="gap:4px;flex-shrink:0">' +
              '<span class="stars ' + (tg.stars ? "" : "dim") + '" title="Cycle emphasis">' + starTxt + '</span>' +
              '<button class="sm tag-del" title="Remove tag">' + (ic.x || "×") + '</button>' +
            '</span>';
          row.querySelector(".tag-link").addEventListener("click", () => {
            ctx.state.query = tg.name;
            ctx.state.page = 0;
            ctx.render("library");
          });
          row.querySelector(".stars").addEventListener("click", async () => {
            const next = ((tg.stars || 0) + 1) % 4;
            await ctx.invoke("set_emphasis", { itemId: targetItemId, tagId: tg.tag_id, level: next });
            tg.stars = next;
            renderTagsInto(container, titleEl, tagsList, targetItemId, labelPrefix, afterMutate);
          });
          row.querySelector(".tag-del").addEventListener("click", async () => {
            await ctx.invoke("remove_tag", { itemId: targetItemId, tagName: tg.name });
            if (afterMutate) await afterMutate();
          });
          container.appendChild(row);
        }
      }

      async function renderInspector() {
        root.querySelectorAll("#mg-insp-tabs .seg-tab").forEach((b) => {
          b.classList.toggle("active", b.dataset.it === inspTab);
        });
        const curPg = pages[curIdx];
        if (inspTab === "series" || !curPg) {
          inspBody.innerHTML =
            '<div style="border-bottom:1px solid var(--border);padding-bottom:8px">' +
              '<div style="font-weight:600;font-size:13px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap" title="' + esc(manga.title) + '">' + esc(manga.title) + '</div>' +
              '<div class="muted" style="font-size:12px;margin-top:2px">' + pages.length + ' pages · ' + fmtBytes(totalBytes) + '</div>' +
              '<div class="meta-grid" style="margin-top:8px">' +
                '<label class="meta-field">Style<select id="mg-media-sel"><option value="2d">2D</option><option value="3d">3D</option><option value="photo">Photo</option></select></label>' +
                '<label class="meta-field">Rating<select id="mg-rating-sel"><option value="general">General</option><option value="sensitive">Sensitive</option><option value="questionable">Questionable</option><option value="explicit">Explicit</option></select></label>' +
              '</div>' +
            '</div>' +
            '<div style="border-bottom:1px solid var(--border);padding-bottom:8px">' +
              '<strong style="font-size:12.5px">Series Folders</strong>' +
              '<div id="mg-folders" class="col item-folders-scroll" style="margin-top:6px;gap:5px"></div>' +
            '</div>' +
            '<div class="item-tags-wrap">' +
              '<div class="row-between" style="margin-bottom:6px">' +
                '<strong id="mg-tags-title" style="font-size:12.5px">Merged Tags</strong>' +
                '<span class="muted" style="font-size:11px">All pages + series</span>' +
              '</div>' +
              '<div class="row" style="gap:5px;margin-bottom:8px;flex-wrap:nowrap">' +
                '<input id="mg-tag-add" type="text" placeholder="+ Add series tag (Enter)" style="flex:1;min-width:0;height:28px;font-size:12.5px" />' +
                '<select id="mg-tag-cat" class="sm" style="width:90px">' +
                  '<option value="general">General</option><option value="character">Character</option><option value="copyright">Copyright</option><option value="artist">Artist</option>' +
                '</select>' +
              '</div>' +
              '<div id="mg-tags-list" class="item-tags-scroll"></div>' +
            '</div>';

          const mSel = inspBody.querySelector("#mg-media-sel");
          const rSel = inspBody.querySelector("#mg-rating-sel");
          mSel.value = detail.item.media || "2d";
          rSel.value = detail.item.rating || "general";
          mSel.addEventListener("change", async () => {
            await ctx.invoke("set_item_meta", { itemId: seriesId, rating: null, media: mSel.value });
            detail.item.media = mSel.value;
            ctx.toast("Updated series style");
          });
          rSel.addEventListener("change", async () => {
            await ctx.invoke("set_item_meta", { itemId: seriesId, rating: rSel.value, media: null });
            detail.item.rating = rSel.value;
            ctx.toast("Updated series rating");
          });

          const fBox = inspBody.querySelector("#mg-folders");
          for (const fl of folders) {
            const lbl = document.createElement("label");
            lbl.className = "row";
            lbl.style.cursor = "pointer";
            lbl.innerHTML = '<input type="checkbox" ' + (seriesFolders.includes(fl.id) ? "checked" : "") + '/> <span>' + esc(fl.name) + '</span>';
            lbl.querySelector("input").addEventListener("change", async (e) => {
              await ctx.invoke("set_item_folder", { folderId: fl.id, itemId: seriesId, present: e.target.checked });
              if (e.target.checked && !seriesFolders.includes(fl.id)) seriesFolders.push(fl.id);
              if (!e.target.checked) seriesFolders = seriesFolders.filter((x) => x !== fl.id);
              if (fl.name && fl.name.toLowerCase() === "favourites") {
                seriesFav = e.target.checked;
                favSeriesBtn.classList.toggle("fav-active", seriesFav);
                favSeriesBtn.innerHTML = (seriesFav ? (ic.heartFill || "♥") : (ic.heart || "♡")) + " Series";
              }
            });
            fBox.appendChild(lbl);
          }

          const tList = inspBody.querySelector("#mg-tags-list");
          const tTitle = inspBody.querySelector("#mg-tags-title");
          const reloadSeriesTags = async () => {
            await refreshMergedTags();
            renderTagsInto(tList, tTitle, mergedTags, seriesId, "Merged Tags", reloadSeriesTags);
          };
          renderTagsInto(tList, tTitle, mergedTags, seriesId, "Merged Tags", reloadSeriesTags);

          const tagAdd = inspBody.querySelector("#mg-tag-add");
          const tagCat = inspBody.querySelector("#mg-tag-cat");
          tagAdd.addEventListener("keydown", async (e) => {
            if (e.key === "Enter" && tagAdd.value.trim()) {
              const val = tagAdd.value.trim();
              tagAdd.value = "";
              await ctx.invoke("add_manual_tag", { itemId: seriesId, tag: val, category: tagCat.value });
              await reloadSeriesTags();
            }
          });
        } else {
          // Page Inspector
          inspBody.innerHTML = '<div class="muted" style="font-size:12px">Loading page details…</div>';
          let pd = pageDetailCache.get(curPg.item_id);
          if (!pd) {
            try {
              pd = await ctx.invoke("get_item_detail", { itemId: curPg.item_id });
              pageDetailCache.set(curPg.item_id, pd);
            } catch (err) {
              inspBody.innerHTML = '<div class="error-text">' + esc(err) + '</div>';
              return;
            }
          }
          if (inspTab !== "page" || pages[curIdx]?.item_id !== curPg.item_id) return;

          inspBody.innerHTML =
            '<div style="border-bottom:1px solid var(--border);padding-bottom:8px">' +
              '<div class="row-between" style="gap:6px">' +
                '<strong style="font-size:13px">Page ' + (curIdx + 1) + ' of ' + pages.length + '</strong>' +
                '<button type="button" id="mg-open-pg-solo" class="sm ghost" title="Open this page in full single-item viewer">Open Solo ↗</button>' +
              '</div>' +
              '<div class="muted" style="font-size:11.5px;margin-top:2px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap" title="' + esc(curPg.path) + '">' + esc(baseName(curPg.path)) + '</div>' +
              '<div class="muted" style="font-size:11.5px;margin-top:2px">' + curPg.width + '×' + curPg.height + ' · ' + fmtBytes(curPg.size) + (curPg.chapter ? (' · ' + esc(curPg.chapter)) : '') + '</div>' +
            '</div>' +
            '<div style="border-bottom:1px solid var(--border);padding-bottom:8px">' +
              '<strong style="font-size:12.5px">Page Folders</strong>' +
              '<div id="mg-pg-folders" class="col item-folders-scroll" style="margin-top:6px;gap:5px"></div>' +
            '</div>' +
            '<div class="item-tags-wrap">' +
              '<div class="row-between" style="margin-bottom:6px">' +
                '<strong id="mg-pg-tags-title" style="font-size:12.5px">Page Tags</strong>' +
                '<span class="muted" style="font-size:11px">Auto-merges to series</span>' +
              '</div>' +
              '<div class="row" style="gap:5px;margin-bottom:8px;flex-wrap:nowrap">' +
                '<input id="mg-pg-tag-add" type="text" placeholder="+ Add page tag (Enter)" style="flex:1;min-width:0;height:28px;font-size:12.5px" />' +
                '<select id="mg-pg-tag-cat" class="sm" style="width:90px">' +
                  '<option value="general">General</option><option value="character">Character</option><option value="copyright">Copyright</option><option value="artist">Artist</option>' +
                '</select>' +
              '</div>' +
              '<div id="mg-pg-tags-list" class="item-tags-scroll"></div>' +
            '</div>';

          inspBody.querySelector("#mg-open-pg-solo").addEventListener("click", () => {
            clearKeyHandler();
            ctx.state.itemOrigin = fromTray ? "tray" : "library";
            ctx.state.itemId = curPg.item_id;
            ctx.render("item");
          });

          const fBox = inspBody.querySelector("#mg-pg-folders");
          for (const fl of folders) {
            const lbl = document.createElement("label");
            lbl.className = "row";
            lbl.style.cursor = "pointer";
            lbl.innerHTML = '<input type="checkbox" ' + (pd.folders.includes(fl.id) ? "checked" : "") + '/> <span>' + esc(fl.name) + '</span>';
            lbl.querySelector("input").addEventListener("change", async (e) => {
              await ctx.invoke("set_item_folder", { folderId: fl.id, itemId: curPg.item_id, present: e.target.checked });
              if (e.target.checked && !pd.folders.includes(fl.id)) pd.folders.push(fl.id);
              if (!e.target.checked) pd.folders = pd.folders.filter((x) => x !== fl.id);
              if (fl.name && fl.name.toLowerCase() === "favourites") {
                curPg.is_fav = e.target.checked;
                syncHeaderControls();
                renderThumbsBar();
              }
            });
            fBox.appendChild(lbl);
          }

          const tList = inspBody.querySelector("#mg-pg-tags-list");
          const tTitle = inspBody.querySelector("#mg-pg-tags-title");
          const reloadPageAndSeries = async () => {
            pageDetailCache.delete(curPg.item_id);
            const [freshPg] = await Promise.all([
              ctx.invoke("get_item_detail", { itemId: curPg.item_id }),
              refreshMergedTags(),
            ]);
            pageDetailCache.set(curPg.item_id, freshPg);
            renderTagsInto(tList, tTitle, freshPg.tags, curPg.item_id, "Page Tags", reloadPageAndSeries);
          };
          renderTagsInto(tList, tTitle, pd.tags, curPg.item_id, "Page Tags", reloadPageAndSeries);

          const tagAdd = inspBody.querySelector("#mg-pg-tag-add");
          const tagCat = inspBody.querySelector("#mg-pg-tag-cat");
          tagAdd.addEventListener("keydown", async (e) => {
            if (e.key === "Enter" && tagAdd.value.trim()) {
              const val = tagAdd.value.trim();
              tagAdd.value = "";
              await ctx.invoke("add_manual_tag", { itemId: curPg.item_id, tag: val, category: tagCat.value });
              await reloadPageAndSeries();
            }
          });
        }
      }

      function renderThumbsBar() {
        if (!thumbsOpen) {
          thumbsBar.hidden = true;
          return;
        }
        thumbsBar.hidden = false;
        thumbsBar.innerHTML = "";
        const frag = document.createDocumentFragment();
        pages.forEach((p, idx) => {
          const item = document.createElement("button");
          item.type = "button";
          item.className = "mg-thumb-item" + (idx === curIdx ? " active" : "");
          item.title = "Page " + (idx + 1) + (p.chapter ? (" · " + p.chapter) : "");
          const tUrl = mediaUrl("thumb", p.sha256 + ".jpg");
          const fUrl = mediaUrl("file", p.path);
          item.innerHTML =
            '<img loading="lazy" src="' + tUrl + '" alt="" />' +
            '<span class="mg-thumb-num">' + (idx + 1) + '</span>' +
            (p.is_fav ? '<span class="mg-thumb-fav">♥</span>' : '');
          const tImg = item.querySelector("img");
          if (tImg) {
            tImg.addEventListener("error", () => {
              if (!tImg.dataset.fbUsed) {
                tImg.dataset.fbUsed = "1";
                tImg.src = fUrl;
              }
            });
          }
          item.addEventListener("click", () => goToPage(idx));
          frag.appendChild(item);
        });
        thumbsBar.appendChild(frag);
      }

      let webtoonScrollCleanup = null;
      function cleanupWebtoon() {
        if (webtoonScrollCleanup) {
          webtoonScrollCleanup();
          webtoonScrollCleanup = null;
        }
      }

      function renderStage() {
        cleanupWebtoon();
        stageEl.className = "mg-stage mode-" + readMode + " fit-" + fitMode;
        if (!pages.length) {
          stageEl.innerHTML = '<div class="empty-state"><strong>This manga series has no pages.</strong></div>';
          syncHeaderControls();
          return;
        }

        if (readMode === "webtoon") {
          const strip = document.createElement("div");
          strip.className = "mg-webtoon-strip";
          const frag = document.createDocumentFragment();
          const pageNodes = [];
          const WINDOW_RADIUS = 3;
          let lastHydratedCenter = -999;
          let hydrateTimer = null;
          function hydrateWebtoonWindow(centerIdx) {
            if (centerIdx === lastHydratedCenter) return;
            lastHydratedCenter = centerIdx;
            for (let i = 0; i < pageNodes.length; i++) {
              const node = pageNodes[i];
              const inWin = Math.abs(i - centerIdx) <= WINDOW_RADIUS;
              if (inWin) {
                if (!node.img) {
                  const im = document.createElement("img");
                  im.decoding = "async";
                  im.alt = "Page " + (i + 1);
                  im.src = mediaUrl("file", pages[i].path);
                  im.addEventListener("mousedown", (ev) => { if (ev.button === 1) ev.preventDefault(); });
                  im.addEventListener("auxclick", (ev) => {
                    if (ev.button === 1 && ctx.addToTray) {
                      ev.preventDefault();
                      ctx.addToTray(pages[i].item_id);
                    }
                  });
                  node.wrap.appendChild(im);
                  node.img = im;
                }
              } else if (node.img) {
                node.img.src = "";
                node.img.remove();
                node.img = null;
              }
            }
          }
          function scheduleHydrate(centerIdx) {
            clearTimeout(hydrateTimer);
            if (Math.abs(centerIdx - lastHydratedCenter) <= 1) {
              hydrateWebtoonWindow(centerIdx);
            } else {
              hydrateTimer = setTimeout(() => hydrateWebtoonWindow(centerIdx), 55);
            }
          }
          pages.forEach((p, idx) => {
            const wrap = document.createElement("div");
            wrap.className = "mg-webtoon-page";
            wrap.dataset.pageIdx = String(idx);
            const pw = p.width > 0 ? p.width : 800;
            const ph = p.height > 0 ? p.height : 1200;
            wrap.style.aspectRatio = pw + " / " + ph;
            pageNodes.push({ wrap, img: null });
            frag.appendChild(wrap);
          });
          strip.appendChild(frag);
          stageEl.innerHTML = "";
          stageEl.appendChild(strip);
          hydrateWebtoonWindow(curIdx);

          // Scroll to current page
          const targetEl = strip.querySelector('[data-page-idx="' + curIdx + '"]');
          if (targetEl) {
            requestAnimationFrame(() => targetEl.scrollIntoView({ behavior: "instant", block: "start" }));
          }

          let scrollRaf = null;
          const onScroll = () => {
            if (scrollRaf) return;
            scrollRaf = requestAnimationFrame(() => {
              scrollRaf = null;
              const sr = stageEl.getBoundingClientRect();
              const midY = sr.top + sr.height * 0.35;
              const els = strip.children;
              const n = els.length;
              if (!n) return;
              // O(log N) binary search for the page containing midY (avoids O(N) layout thrash!)
              let lo = 0, hi = n - 1, best = curIdx;
              while (lo <= hi) {
                const mid = (lo + hi) >> 1;
                const r = els[mid].getBoundingClientRect();
                if (midY < r.top) {
                  hi = mid - 1;
                } else if (midY > r.bottom) {
                  lo = mid + 1;
                } else {
                  best = mid;
                  break;
                }
              }
              if (lo > hi) {
                best = Math.max(0, Math.min(n - 1, hi));
              }
              if (best !== curIdx) {
                curIdx = best;
                scheduleHydrate(curIdx);
                syncHeaderControls();
                scheduleMetaSave();
                if (inspTab === "page") schedulePageInspector();
              }
            });
          };
          stageEl.addEventListener("scroll", onScroll, { passive: true });
          stageEl._hydrateWebtoon = hydrateWebtoonWindow;
          webtoonScrollCleanup = () => {
            stageEl.removeEventListener("scroll", onScroll);
            if (scrollRaf) { cancelAnimationFrame(scrollRaf); scrollRaf = null; }
            clearTimeout(hydrateTimer);
            stageEl._hydrateWebtoon = null;
            for (const n of pageNodes) {
              if (n.img) { n.img.src = ""; n.img.remove(); n.img = null; }
            }
          };
          syncHeaderControls();
          return;
        }

        // Single or Spread mode
        let pair = [curIdx];
        if (readMode === "spread") {
          pair = spreadForIndex(curIdx).pair;
        }
        // Display order: RTL puts first page on right, second on left
        const displayPair = (readMode === "spread" && pair.length === 2 && readDir === "rtl")
          ? [pair[1], pair[0]]
          : pair;

        stageEl.innerHTML = "";
        const canvas = document.createElement("div");
        canvas.className = "mg-page-canvas" + (displayPair.length === 2 ? " is-spread" : "");

        for (const pIdx of displayPair) {
          const p = pages[pIdx];
          const im = document.createElement("img");
          im.className = "mg-page-img";
          im.src = mediaUrl("file", p.path);
          im.alt = "Page " + (pIdx + 1);
          im.dataset.pageIdx = String(pIdx);
          im.addEventListener("mousedown", (ev) => { if (ev.button === 1) ev.preventDefault(); });
          im.addEventListener("auxclick", (ev) => {
            if (ev.button === 1 && ctx.addToTray) {
              ev.preventDefault();
              ctx.addToTray(p.item_id);
            }
          });
          canvas.appendChild(im);
        }

        const leftArrow = document.createElement("button");
        leftArrow.type = "button";
        leftArrow.className = "mg-nav-arrow left";
        leftArrow.innerHTML = "‹";
        leftArrow.title = readDir === "rtl" ? "Next page (←)" : "Previous page (←)";
        leftArrow.addEventListener("click", (e) => {
          e.stopPropagation();
          if (readDir === "rtl") stepPage(1); else stepPage(-1);
        });

        const rightArrow = document.createElement("button");
        rightArrow.type = "button";
        rightArrow.className = "mg-nav-arrow right";
        rightArrow.innerHTML = "›";
        rightArrow.title = readDir === "rtl" ? "Previous page (→)" : "Next page (→)";
        rightArrow.addEventListener("click", (e) => {
          e.stopPropagation();
          if (readDir === "rtl") stepPage(-1); else stepPage(1);
        });

        canvas.addEventListener("click", (e) => {
          const r = canvas.getBoundingClientRect();
          const relX = (e.clientX - r.left) / Math.max(1, r.width);
          if (relX < 0.42) {
            if (readDir === "rtl") stepPage(1); else stepPage(-1);
          } else if (relX > 0.58) {
            if (readDir === "rtl") stepPage(-1); else stepPage(1);
          } else {
            stepPage(1);
          }
        });

        stageEl.appendChild(leftArrow);
        stageEl.appendChild(canvas);
        stageEl.appendChild(rightArrow);
        stageEl.scrollTop = 0;
        preloadAround(curIdx);
        syncHeaderControls();
      }

      function stepPage(delta) {
        if (!pages.length) return;
        if (readMode === "spread") {
          const { spreads, sIdx } = spreadForIndex(curIdx);
          const nextS = Math.max(0, Math.min(spreads.length - 1, sIdx + delta));
          if (nextS === sIdx) return;
          curIdx = spreads[nextS][0];
        } else {
          const next = Math.max(0, Math.min(pages.length - 1, curIdx + delta));
          if (next === curIdx) return;
          curIdx = next;
        }
        scheduleMetaSave();
        if (readMode === "webtoon") {
          if (stageEl._hydrateWebtoon) stageEl._hydrateWebtoon(curIdx);
          const targetEl = stageEl.querySelector('[data-page-idx="' + curIdx + '"]');
          if (targetEl) targetEl.scrollIntoView({ behavior: "smooth", block: "start" });
          syncHeaderControls();
        } else {
          renderStage();
        }
        if (inspTab === "page") schedulePageInspector();
      }

      function goToPage(idx) {
        if (!pages.length) return;
        curIdx = Math.max(0, Math.min(pages.length - 1, idx));
        scheduleMetaSave();
        if (readMode === "webtoon") {
          if (stageEl._hydrateWebtoon) stageEl._hydrateWebtoon(curIdx);
          const targetEl = stageEl.querySelector('[data-page-idx="' + curIdx + '"]');
          if (targetEl) targetEl.scrollIntoView({ behavior: "smooth", block: "start" });
          syncHeaderControls();
        } else {
          renderStage();
        }
        if (inspTab === "page") schedulePageInspector();
      }

      // Wire controls
      root.querySelector("#mg-back").addEventListener("click", () => {
        clearKeyHandler();
        ctx.render(fromTray ? "tray" : "library");
      });
      const prevItemBtn = root.querySelector("#mg-item-prev");
      if (prevItemBtn && hasPrevItem) {
        prevItemBtn.addEventListener("click", () => {
          clearKeyHandler();
          ctx.state.itemId = ctx.state.lastResults[libIdx - 1];
          ctx.render("item");
        });
      }
      const nextItemBtn = root.querySelector("#mg-item-next");
      if (nextItemBtn && hasNextItem) {
        nextItemBtn.addEventListener("click", () => {
          clearKeyHandler();
          ctx.state.itemId = ctx.state.lastResults[libIdx + 1];
          ctx.render("item");
        });
      }

      root.querySelectorAll("#mg-mode-seg .seg-tab").forEach((b) => {
        b.addEventListener("click", () => {
          readMode = b.dataset.rm;
          scheduleMetaSave();
          renderStage();
        });
      });

      dirBtn.addEventListener("click", () => {
        readDir = readDir === "rtl" ? "ltr" : "rtl";
        scheduleMetaSave();
        renderStage();
        ctx.toast("Reading direction: " + (readDir === "rtl" ? "Right-to-Left (Manga)" : "Left-to-Right (Comic)"));
      });

      coverOffBtn.addEventListener("click", () => {
        coverOffset = !coverOffset;
        scheduleMetaSave();
        renderStage();
      });

      fitBtn.addEventListener("click", () => {
        fitMode = fitMode === "height" ? "width" : "height";
        renderStage();
      });

      if (chapSel) {
        chapSel.addEventListener("change", () => {
          goToPage(parseInt(chapSel.value, 10) || 0);
        });
      }

      favSeriesBtn.addEventListener("click", async () => {
        const fav = await ctx.invoke("toggle_favourite", { itemId: seriesId });
        seriesFav = !!fav;
        favSeriesBtn.classList.toggle("fav-active", seriesFav);
        favSeriesBtn.innerHTML = (seriesFav ? (ic.heartFill || "♥") : (ic.heart || "♡")) + " Series";
        ctx.toast(seriesFav ? "Favourited entire series" : "Removed series from Favourites");
        if (inspTab === "series") {
          const fresh = await ctx.invoke("get_item_detail", { itemId: seriesId });
          seriesFolders = fresh.folders || [];
          renderInspector();
        }
      });

      async function toggleCurrentPageFav() {
        const curPg = pages[curIdx];
        if (!curPg) return;
        const fav = await ctx.invoke("toggle_favourite", { itemId: curPg.item_id });
        curPg.is_fav = !!fav;
        pageDetailCache.delete(curPg.item_id);
        syncHeaderControls();
        if (thumbsOpen) renderThumbsBar();
        if (inspTab === "page") renderInspector();
        ctx.toast((curPg.is_fav ? "Favourited" : "Unfavourited") + " Page " + (curIdx + 1));
      }
      favPageBtn.addEventListener("click", toggleCurrentPageFav);

      root.querySelector("#mg-fs").addEventListener("click", () => {
        if (document.fullscreenElement) document.exitFullscreen();
        else if (layoutEl && layoutEl.requestFullscreen) layoutEl.requestFullscreen();
      });

      const togInsp = root.querySelector("#mg-toggle-insp");
      togInsp.addEventListener("click", () => {
        ctx.state.inspectorCollapsed = !ctx.state.inspectorCollapsed;
        layoutEl.classList.toggle("inspector-collapsed", ctx.state.inspectorCollapsed);
        togInsp.classList.toggle("soft-accent", !ctx.state.inspectorCollapsed);
        togInsp.classList.toggle("ghost", ctx.state.inspectorCollapsed);
      });

      root.querySelectorAll("#mg-insp-tabs .seg-tab").forEach((b) => {
        b.addEventListener("click", () => {
          inspTab = b.dataset.it;
          renderInspector();
        });
      });

      root.querySelector("#mg-prev-pg").addEventListener("click", () => stepPage(-1));
      root.querySelector("#mg-next-pg").addEventListener("click", () => stepPage(1));
      sliderEl.addEventListener("input", () => {
        const nextIdx = parseInt(sliderEl.value, 10) || 0;
        scrubLbl.textContent = (nextIdx + 1) + " / " + Math.max(1, pages.length);
        clearTimeout(sliderTimer);
        sliderTimer = setTimeout(() => goToPage(nextIdx), 55);
      });
      root.querySelector("#mg-thumbs-toggle").addEventListener("click", () => {
        thumbsOpen = !thumbsOpen;
        root.querySelector("#mg-thumbs-toggle").classList.toggle("soft-accent", thumbsOpen);
        renderThumbsBar();
      });

      // Tools dropdown
      const toolsBtn = root.querySelector("#mg-tools");
      toolsBtn.addEventListener("click", (ev) => {
        ev.stopPropagation();
        const curPg = pages[curIdx];
        const r = toolsBtn.getBoundingClientRect();
        const menu = [];
        if (curPg) {
          menu.push({
            label: "Set Page " + (curIdx + 1) + " as Series Cover",
            icon: ic.camera || "🖼",
            onClick: async () => {
              await ctx.invoke("update_manga_meta", {
                seriesId,
                lastPage: null,
                readMode: null,
                readDir: null,
                coverOffset: null,
                coverItemId: curPg.item_id,
                title: null,
              });
              if (ctx.bumpTileCover) ctx.bumpTileCover(seriesId);
              ctx.toast("Updated series cover to Page " + (curIdx + 1));
            },
          });
          menu.push({
            label: "Add Page " + (curIdx + 1) + " to Session Tray",
            icon: ic.tray || "📥",
            onClick: () => { if (ctx.addToTray) ctx.addToTray(curPg.item_id); },
          });
          menu.push({
            label: "Open Page " + (curIdx + 1) + " Individually",
            icon: ic.arrowRight || "→",
            onClick: () => {
              clearKeyHandler();
              ctx.state.itemOrigin = fromTray ? "tray" : "library";
              ctx.state.itemId = curPg.item_id;
              ctx.render("item");
            },
          });
          menu.push({ sep: true });
        }
        menu.push({
          label: "Rename Series…",
          icon: ic.edit || "✎",
          onClick: () => {
            ctx.showModal(
              "Rename Manga Series",
              '<form id="mg-ren-form"><input id="mg-ren-in" type="text" value="' + esc(manga.title) + '" style="width:100%" required /></form>',
              '<button type="button" class="modal-x">Cancel</button><button type="button" id="mg-ren-ok" class="primary">Save</button>',
              (box) => {
                const inp = box.querySelector("#mg-ren-in");
                setTimeout(() => { inp.focus(); inp.select(); }, 30);
                const save = async () => {
                  const t = inp.value.trim();
                  if (!t) return;
                  await ctx.invoke("update_manga_meta", {
                    seriesId,
                    lastPage: null,
                    readMode: null,
                    readDir: null,
                    coverOffset: null,
                    coverItemId: null,
                    title: t,
                  });
                  manga.title = t;
                  const te = root.querySelector("#mg-title-el");
                  if (te) te.innerHTML = (ic.book || "📖") + " " + esc(t);
                  ctx.closeModal();
                  if (inspTab === "series") renderInspector();
                  ctx.toast("Renamed series");
                };
                box.querySelector("#mg-ren-form").addEventListener("submit", (e) => { e.preventDefault(); save(); });
                box.querySelector("#mg-ren-ok").addEventListener("click", save);
              }
            );
          },
        });
        menu.push({
          label: "Reorder Pages…",
          icon: ic.sliders || "↕",
          onClick: () => {
            let draft = pages.slice();
            ctx.showModal(
              "Reorder Pages (" + draft.length + ")",
              '<div class="row-between" style="margin-bottom:8px"><span class="muted" style="font-size:12px">Adjust reading order of pages.</span><button type="button" id="mg-ord-rev" class="sm">Reverse All</button></div>' +
              '<div id="mg-ord-list" class="col" style="gap:4px;max-height:52vh;overflow-y:auto"></div>',
              '<button type="button" class="modal-x">Cancel</button><button type="button" id="mg-ord-save" class="primary">Save Order</button>',
              (box) => {
                const listEl = box.querySelector("#mg-ord-list");
                function draw() {
                  listEl.innerHTML = "";
                  draft.forEach((p, i) => {
                    const row = document.createElement("div");
                    row.className = "row-between";
                    row.style.cssText = "padding:4px 8px;border:1px solid var(--border);border-radius:6px;background:var(--panel-2)";
                    row.innerHTML =
                      '<div class="row" style="gap:8px;min-width:0">' +
                        '<span class="muted" style="font-size:11.5px;min-width:26px">#' + (i + 1) + '</span>' +
                        '<img class="ord-thumb" src="' + mediaUrl("thumb", p.sha256 + ".jpg") + '" style="width:28px;height:28px;object-fit:cover;border-radius:4px" alt="" />' +
                        '<span style="font-size:12px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">' + esc(baseName(p.path)) + '</span>' +
                      '</div>' +
                      '<div class="row" style="gap:4px;flex-shrink:0">' +
                        '<button type="button" class="sm ord-up" ' + (i === 0 ? "disabled" : "") + '>↑</button>' +
                        '<button type="button" class="sm ord-dn" ' + (i === draft.length - 1 ? "disabled" : "") + '>↓</button>' +
                      '</div>';
                    const ot = row.querySelector(".ord-thumb");
                    if (ot) {
                      ot.addEventListener("error", () => {
                        if (!ot.dataset.fb) {
                          ot.dataset.fb = "1";
                          ot.src = mediaUrl("file", p.path);
                        } else {
                          ot.style.display = "none";
                        }
                      });
                    }
                    row.querySelector(".ord-up").addEventListener("click", () => {
                      if (i > 0) { const t = draft[i - 1]; draft[i - 1] = draft[i]; draft[i] = t; draw(); }
                    });
                    row.querySelector(".ord-dn").addEventListener("click", () => {
                      if (i + 1 < draft.length) { const t = draft[i + 1]; draft[i + 1] = draft[i]; draft[i] = t; draw(); }
                    });
                    listEl.appendChild(row);
                  });
                }
                draw();
                box.querySelector("#mg-ord-rev").addEventListener("click", () => { draft.reverse(); draw(); });
                box.querySelector("#mg-ord-save").addEventListener("click", async () => {
                  const ids = draft.map((p) => p.item_id);
                  await ctx.invoke("reorder_manga_pages", { seriesId, orderedPageIds: ids });
                  pages = draft;
                  rebuildChapters();
                  if (chapSel) {
                    chapSel.innerHTML = chapters.map((c) => '<option value="' + c.pageIndex + '">' + esc(c.label) + '</option>').join("");
                  }
                  ctx.closeModal();
                  renderStage();
                  if (thumbsOpen) renderThumbsBar();
                  if (inspTab === "page") renderInspector();
                  ctx.toast("Saved new page order");
                });
              }
            );
          },
        });
        menu.push({
          label: "AI Tag Untagged Pages",
          icon: ic.tag || "🏷",
          onClick: () => ctx.startJob("tag"),
        });
        menu.push({ sep: true });
        menu.push({
          label: "Remove Series & Pages from Vault",
          icon: ic.trash || "🗑",
          danger: true,
          onClick: () => {
            ctx.showModal(
              "Remove Manga Series?",
              '<div class="col" style="gap:6px;font-size:13px">' +
                '<div>Permanently remove <strong>' + esc(manga.title) + '</strong> and all <strong>' + pages.length + '</strong> constituent pages from your vault?</div>' +
                '<div class="muted" style="font-size:12px">This cannot be undone.</div>' +
              '</div>',
              '<button type="button" class="modal-x">Cancel</button><button type="button" id="mg-del-ok" class="danger">Remove Series</button>',
              (box) => {
                box.querySelector("#mg-del-ok").addEventListener("click", async () => {
                  await ctx.invoke("delete_item", { itemId: seriesId });
                  ctx.closeModal();
                  clearKeyHandler();
                  ctx.toast("Removed manga series");
                  ctx.refreshBadges();
                  ctx.render(fromTray ? "tray" : "library");
                });
              }
            );
          },
        });
        if (window.LBShowContextMenu) {
          window.LBShowContextMenu(r.left, r.bottom + 6, menu);
        }
      });

      // Scoped keyboard navigation (never swallows typing or Escape/Boss Key)
      activeKeyHandler = (e) => {
        if (!stageEl.isConnected) { clearKeyHandler(); return; }
        const tag = (e.target && e.target.tagName) ? e.target.tagName.toLowerCase() : "";
        if (tag === "input" || tag === "textarea" || tag === "select") return;
        if (e.ctrlKey || e.altKey || e.metaKey) return;
        const mb = document.getElementById("modal-backdrop");
        if (mb && !mb.hidden) return;

        if (e.key === "ArrowLeft") {
          e.preventDefault();
          e.stopPropagation();
          if (readDir === "rtl") stepPage(1); else stepPage(-1);
        } else if (e.key === "ArrowRight") {
          e.preventDefault();
          e.stopPropagation();
          if (readDir === "rtl") stepPage(-1); else stepPage(1);
        } else if (e.key === "PageDown") {
          e.preventDefault();
          e.stopPropagation();
          stepPage(1);
        } else if (e.key === "PageUp") {
          e.preventDefault();
          e.stopPropagation();
          stepPage(-1);
        } else if (e.key === "Home") {
          e.preventDefault();
          goToPage(0);
        } else if (e.key === "End") {
          e.preventDefault();
          goToPage(pages.length - 1);
        } else if (e.key === " ") {
          if (readMode !== "webtoon") {
            e.preventDefault();
            e.stopPropagation();
            stepPage(e.shiftKey ? -1 : 1);
          }
        } else if (!e.shiftKey && (e.key === "f" || e.key === "F")) {
          e.preventDefault();
          e.stopPropagation();
          toggleCurrentPageFav();
        } else if (!e.shiftKey && (e.key === "t" || e.key === "T")) {
          const curPg = pages[curIdx];
          if (curPg && ctx.addToTray) {
            e.preventDefault();
            e.stopPropagation();
            ctx.addToTray(curPg.item_id);
          }
        } else if (!e.shiftKey && (e.key === "i" || e.key === "I")) {
          e.preventDefault();
          e.stopPropagation();
          togInsp.click();
        }
      };
      window.addEventListener("keydown", activeKeyHandler, true);
      ctx.destroyActiveViewer = () => {
        flushMetaSaveNow();
        clearKeyHandler();
        cleanupWebtoon();
        clearTimeout(inspTimer);
        clearTimeout(sliderTimer);
      };

      renderStage();
      renderInspector();
    },
  };
})();
