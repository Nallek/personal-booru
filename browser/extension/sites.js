(function (root) {
  "use strict";

  const MAX_TAG_LEN = 100;
  const MAX_TAGS_PER_CATEGORY = 500;
  const MAX_URL_LEN = 2048;

  function isHttpUrl(urlStr) {
    if (typeof urlStr !== "string") return false;
    const trimmed = urlStr.trim();
    if (!trimmed || trimmed.length > MAX_URL_LEN) return false;
    if (/[\s\x00-\x1f\x7f]/.test(trimmed)) return false;
    try {
      const u = new URL(trimmed);
      return (u.protocol === "http:" || u.protocol === "https:") && Boolean(u.hostname);
    } catch {
      return false;
    }
  }

  function resolveUrl(raw, baseUrl) {
    if (typeof raw !== "string") return null;
    const trimmed = raw.trim();
    if (!trimmed) return null;
    try {
      const resolved = baseUrl ? new URL(trimmed, baseUrl).href : new URL(trimmed).href;
      return isHttpUrl(resolved) ? resolved : null;
    } catch {
      return null;
    }
  }

  function isSampleUrl(urlStr) {
    if (!urlStr) return true;
    const lower = urlStr.toLowerCase();
    return (
      lower.includes("/sample/") ||
      lower.includes("/samples/") ||
      lower.includes("/preview/") ||
      lower.includes("/thumbnails/") ||
      /\/sample_[^/]+$/i.test(lower) ||
      /\/thumbnail_[^/]+$/i.test(lower)
    );
  }

  function decodeHtmlEntities(str) {
    return String(str)
      .replace(/&amp;/g, "&")
      .replace(/&lt;/g, "<")
      .replace(/&gt;/g, ">")
      .replace(/&quot;/g, '"')
      .replace(/&#39;/g, "'")
      .replace(/&#x27;/gi, "'")
      .replace(/&#(\d+);/g, (_, n) => String.fromCharCode(Number(n)));
  }

  function normalizeTagList(list) {
    if (!Array.isArray(list)) return [];
    const seen = new Set();
    const out = [];
    for (const raw of list) {
      if (typeof raw !== "string") continue;
      const t = raw.trim().replace(/\s+/g, "_");
      if (!t || t.length > MAX_TAG_LEN) continue;
      if (/[\x00-\x1f\x7f]/.test(t)) continue;
      const key = t.toLowerCase();
      if (!seen.has(key)) {
        seen.add(key);
        out.push(t);
        if (out.length >= MAX_TAGS_PER_CATEGORY) break;
      }
    }
    return out;
  }

  function splitTagString(str) {
    if (typeof str !== "string" || !str.trim()) return [];
    return normalizeTagList(str.trim().split(/\s+/));
  }

  function normalizeRating(raw) {
    const r = String(raw || "").trim().toLowerCase();
    if (r === "g" || r === "general" || r === "safe") return "g";
    if (r === "s" || r === "sensitive") return "s";
    if (r === "q" || r === "questionable") return "q";
    if (r === "e" || r === "explicit") return "e";
    return "s";
  }

  function filenameFromUrl(urlStr, fallbackStem) {
    try {
      const u = new URL(urlStr);
      const segs = u.pathname.split("/").filter(Boolean);
      const last = segs.length > 0 ? decodeURIComponent(segs[segs.length - 1]) : "";
      const clean = last.replace(/[\\/:*?"<>|\x00-\x1f]/g, "_").trim();
      if (clean && clean !== "." && clean !== "..") {
        return clean;
      }
    } catch {
      // fall through
    }
    return (fallbackStem || "image") + ".bin";
  }

  function extractMd5FromUrl(urlStr) {
    if (typeof urlStr !== "string") return null;
    const m = urlStr.match(/\/(?:__[^/]+__)?([0-9a-fA-F]{32})\.[a-zA-Z0-9]+(?:[?#]|$)/);
    return m ? m[1].toLowerCase() : null;
  }

  /**
   * Detects whether `urlStr` is a supported booru post page.
   */
  function detectSite(urlStr) {
    if (!isHttpUrl(urlStr)) return null;
    const u = new URL(urlStr);
    const host = u.hostname.toLowerCase();

    // Danbooru / Safebooru / AIBooru
    if (
      host === "danbooru.donmai.us" ||
      host === "safebooru.donmai.us" ||
      host === "aibooru.online" ||
      host.endsWith(".donmai.us")
    ) {
      const m = u.pathname.match(/^\/posts\/(\d+)(?:\.json)?\/?$/i);
      if (m) {
        const postId = m[1];
        return {
          site: "danbooru",
          postId,
          jsonUrl: `${u.origin}/posts/${postId}.json`,
          pageUrl: `${u.origin}/posts/${postId}`,
        };
      }
    }

    // Gelbooru
    if (host === "gelbooru.com" || host.endsWith(".gelbooru.com")) {
      const page = (u.searchParams.get("page") || "").toLowerCase();
      const s = (u.searchParams.get("s") || "").toLowerCase();
      const id = u.searchParams.get("id") || "";
      if (page === "post" && s === "view" && /^\d+$/.test(id)) {
        return {
          site: "gelbooru",
          postId: id,
          pageUrl: u.href,
        };
      }
    }

    // Realbooru
    if (host === "realbooru.com" || host.endsWith(".realbooru.com")) {
      const page = (u.searchParams.get("page") || "").toLowerCase();
      const s = (u.searchParams.get("s") || "").toLowerCase();
      const id = u.searchParams.get("id") || "";
      if (page === "post" && s === "view" && /^\d+$/.test(id)) {
        return {
          site: "realbooru",
          postId: id,
          pageUrl: u.href,
        };
      }
    }

    return null;
  }

  /**
   * Parses Danbooru `/posts/<id>.json` payload.
   * Always picks original `file_url` (never sample/preview) and drops meta tags.
   */
  function parseDanbooruPost(json, pageUrl) {
    if (!json || typeof json !== "object") {
      throw new Error("invalid danbooru json");
    }

    let origUrl = null;
    if (typeof json.file_url === "string" && json.file_url.trim()) {
      origUrl = resolveUrl(json.file_url, pageUrl || "https://danbooru.donmai.us/");
    }
    if (!origUrl && json.media_asset && Array.isArray(json.media_asset.variants)) {
      const origVariant = json.media_asset.variants.find(
        (v) => v && v.type === "original" && typeof v.url === "string"
      );
      if (origVariant) {
        origUrl = resolveUrl(origVariant.url, pageUrl || "https://danbooru.donmai.us/");
      }
    }

    if (!origUrl || isSampleUrl(origUrl)) {
      throw new Error("danbooru original file_url unavailable");
    }

    const postId = String(json.id || "").trim();
    if (!postId) {
      throw new Error("danbooru post id missing");
    }

    const rawMd5 = typeof json.md5 === "string" ? json.md5.trim().toLowerCase() : "";
    const md5 = /^[0-9a-f]{32}$/.test(rawMd5) ? rawMd5 : extractMd5FromUrl(origUrl);
    const rating = normalizeRating(json.rating);

    // Explicitly omit `tag_string_meta`
    const tags = {
      general: splitTagString(json.tag_string_general),
      character: splitTagString(json.tag_string_character),
      copyright: splitTagString(json.tag_string_copyright),
      artist: splitTagString(json.tag_string_artist),
    };

    const filename = filenameFromUrl(origUrl, `danbooru_${postId}`);
    return {
      fileUrl: origUrl,
      md5,
      filename,
      given: {
        site: "danbooru",
        post: postId,
        rating,
        tags,
      },
    };
  }

  /**
   * Parses Gelbooru or Realbooru post view HTML.
   * Always extracts the original image/video URL (never sample) and drops meta tags.
   */
  function parseGelbooruLikeHtml(html, pageUrl, site) {
    if (typeof html !== "string" || !html.trim()) {
      throw new Error(`empty ${site} html`);
    }

    let postId = "";
    if (pageUrl && isHttpUrl(pageUrl)) {
      const u = new URL(pageUrl);
      postId = (u.searchParams.get("id") || "").trim();
    }
    if (!postId) {
      const idMatch =
        html.match(/name=["']id["'][^>]+value=["'](\d+)["']/i) ||
        html.match(/data-id=["'](\d+)["']/i) ||
        html.match(/Id:\s*(\d+)/i);
      if (idMatch) postId = idMatch[1];
    }
    if (!postId) {
      throw new Error(`${site} post id missing`);
    }

    // 1. Original image anchor (preferred on both Gelbooru and Realbooru)
    let origUrl = null;
    const origAnchorRe = /<a\b[^>]*\bhref=["']([^"']+)["'][^>]*>(?:(?!<\/a>)[\s\S])*?Original\s+image(?:(?!<\/a>)[\s\S])*?<\/a>/i;
    const origMatch = html.match(origAnchorRe);
    if (origMatch) {
      const cand = resolveUrl(decodeHtmlEntities(origMatch[1]), pageUrl);
      if (cand && !isSampleUrl(cand)) {
        origUrl = cand;
      }
    }

    // 2. Video <source src="..."> (non-sample)
    if (!origUrl) {
      const sourceRe = /<source\b[^>]*\bsrc=["']([^"']+)["'][^>]*>/gi;
      let sm;
      while ((sm = sourceRe.exec(html)) !== null) {
        const cand = resolveUrl(decodeHtmlEntities(sm[1]), pageUrl);
        if (cand && !isSampleUrl(cand)) {
          origUrl = cand;
          break;
        }
      }
    }

    // 3. Direct /images/ link in href or data-file-url (never /samples/)
    if (!origUrl) {
      const imgHrefRe = /\b(?:href|data-file-url)=["']([^"']*\/images\/[^"']+)["']/gi;
      let hm;
      while ((hm = imgHrefRe.exec(html)) !== null) {
        const cand = resolveUrl(decodeHtmlEntities(hm[1]), pageUrl);
        if (cand && !isSampleUrl(cand)) {
          origUrl = cand;
          break;
        }
      }
    }

    // 4. <img id="image" src="..."> ONLY if it is NOT a sample
    if (!origUrl) {
      const mainImgRe = /<img\b[^>]*\bid=["']image["'][^>]*\bsrc=["']([^"']+)["'][^>]*>|<img\b[^>]*\bsrc=["']([^"']+)["'][^>]*\bid=["']image["'][^>]*>/i;
      const im = html.match(mainImgRe);
      if (im) {
        const rawSrc = decodeHtmlEntities(im[1] || im[2] || "");
        const cand = resolveUrl(rawSrc, pageUrl);
        if (cand && !isSampleUrl(cand)) {
          origUrl = cand;
        }
      }
    }

    if (!origUrl || isSampleUrl(origUrl)) {
      throw new Error(`${site} original media URL not found`);
    }

    // MD5 extraction
    let md5 = null;
    const md5Match =
      html.match(/data-md5=["']([0-9a-fA-F]{32})["']/i) ||
      html.match(/MD5:\s*([0-9a-fA-F]{32})/i);
    if (md5Match) {
      md5 = md5Match[1].toLowerCase();
    } else {
      md5 = extractMd5FromUrl(origUrl);
    }

    // Rating extraction
    let rating = "s";
    const ratingMatch =
      html.match(/Rating:\s*(General|Safe|Sensitive|Questionable|Explicit)\b/i) ||
      html.match(/data-rating=["']([gsqe]|general|safe|sensitive|questionable|explicit)["']/i);
    if (ratingMatch) {
      rating = normalizeRating(ratingMatch[1]);
    }

    // Categorized tag extraction; explicitly drop `metadata` / `meta`
    const buckets = {
      general: [],
      character: [],
      copyright: [],
      artist: [],
    };
    const catMap = {
      general: "general",
      character: "character",
      copyright: "copyright",
      artist: "artist",
      // metadata & meta intentionally omitted
    };

    const liRe = /<li\b[^>]*class=["'][^"']*\btag-type-([a-z0-9_-]+)\b[^"']*["'][^>]*>([\s\S]*?)<\/li>/gi;
    let lm;
    while ((lm = liRe.exec(html)) !== null) {
      const rawCat = lm[1].toLowerCase();
      const targetCat = catMap[rawCat];
      if (!targetCat) continue; // drops tag-type-metadata / tag-type-meta / deprecated

      const inner = lm[2];
      // Find anchor links inside the <li>, skipping the wiki `?` link
      const aRe = /<a\b[^>]*>([\s\S]*?)<\/a>/gi;
      let am;
      while ((am = aRe.exec(inner)) !== null) {
        const text = decodeHtmlEntities(am[1].replace(/<[^>]+>/g, "")).trim();
        if (!text || text === "?" || text === "+" || text === "-") continue;
        buckets[targetCat].push(text.replace(/\s+/g, "_"));
        break;
      }
    }

    const tags = {
      general: normalizeTagList(buckets.general),
      character: normalizeTagList(buckets.character),
      copyright: normalizeTagList(buckets.copyright),
      artist: normalizeTagList(buckets.artist),
    };

    const filename = filenameFromUrl(origUrl, `${site}_${postId}`);
    return {
      fileUrl: origUrl,
      md5,
      filename,
      given: {
        site,
        post: postId,
        rating,
        tags,
      },
    };
  }

  function parseGelbooruHtml(html, pageUrl) {
    return parseGelbooruLikeHtml(html, pageUrl, "gelbooru");
  }

  function parseRealbooruHtml(html, pageUrl) {
    return parseGelbooruLikeHtml(html, pageUrl, "realbooru");
  }

  /**
   * Generic fallback for non-booru sites: returns `{page, file}` source block.
   */
  function buildGenericSource(pageUrl, fileUrl) {
    if (!isHttpUrl(fileUrl)) {
      throw new Error("invalid file url");
    }
    const cleanFile = fileUrl.trim();
    const cleanPage = isHttpUrl(pageUrl) ? pageUrl.trim() : cleanFile;
    return {
      fileUrl: cleanFile,
      md5: null,
      filename: filenameFromUrl(cleanFile, "media"),
      given: {
        page: cleanPage,
        file: cleanFile,
      },
    };
  }

  /**
   * Pure-JS RFC 1321 MD5 hex digest for Uint8Array.
   */
  function md5Hex(bytes) {
    const data = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    const S = [
      7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
      5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
      4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
      6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K = [
      0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
      0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
      0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
      0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
      0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
      0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
      0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
      0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
      0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
      0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
      0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
      0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
      0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
      0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
      0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
      0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    const origLen = data.length;
    const padLen = ((origLen + 8) >> 6) * 64 + 64;
    const buf = new Uint8Array(padLen);
    buf.set(data);
    buf[origLen] = 0x80;
    const bitLenLow = (origLen * 8) >>> 0;
    const bitLenHigh = Math.floor((origLen * 8) / 0x100000000) >>> 0;
    const dv = new DataView(buf.buffer);
    dv.setUint32(padLen - 8, bitLenLow, true);
    dv.setUint32(padLen - 4, bitLenHigh, true);

    let a0 = 0x67452301;
    let b0 = 0xefcdab89;
    let c0 = 0x98badcfe;
    let d0 = 0x10325476;

    const M = new Uint32Array(16);
    for (let off = 0; off < padLen; off += 64) {
      for (let i = 0; i < 16; i++) {
        M[i] = dv.getUint32(off + i * 4, true);
      }
      let a = a0;
      let b = b0;
      let c = c0;
      let d = d0;
      for (let i = 0; i < 64; i++) {
        let f;
        let g;
        if (i < 16) {
          f = (b & c) | (~b & d);
          g = i;
        } else if (i < 32) {
          f = (d & b) | (~d & c);
          g = (5 * i + 1) % 16;
        } else if (i < 48) {
          f = b ^ c ^ d;
          g = (3 * i + 5) % 16;
        } else {
          f = c ^ (b | ~d);
          g = (7 * i) % 16;
        }
        const sum = (f + a + K[i] + M[g]) >>> 0;
        const rot = ((sum << S[i]) | (sum >>> (32 - S[i]))) >>> 0;
        a = d;
        d = c;
        c = b;
        b = (b + rot) >>> 0;
      }
      a0 = (a0 + a) >>> 0;
      b0 = (b0 + b) >>> 0;
      c0 = (c0 + c) >>> 0;
      d0 = (d0 + d) >>> 0;
    }

    const out = new Uint8Array(16);
    const outDv = new DataView(out.buffer);
    outDv.setUint32(0, a0, true);
    outDv.setUint32(4, b0, true);
    outDv.setUint32(8, c0, true);
    outDv.setUint32(12, d0, true);
    buf.fill(0);

    let hex = "";
    for (let i = 0; i < 16; i++) {
      hex += out[i].toString(16).padStart(2, "0");
    }
    return hex;
  }

  const api = {
    MAX_TAG_LEN,
    MAX_TAGS_PER_CATEGORY,
    MAX_URL_LEN,
    isHttpUrl,
    isSampleUrl,
    detectSite,
    parseDanbooruPost,
    parseGelbooruHtml,
    parseRealbooruHtml,
    buildGenericSource,
    md5Hex,
  };

  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
  root.LBSites = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
