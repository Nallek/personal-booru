(function () {
  "use strict";

  const NATIVE_HOST = "add_to_lockedbooru";
  const MENU_ID = "add-to-booru";
  // 3 MiB raw -> 4 MiB base64 (strictly <= 4 MiB base64 chunks)
  const RAW_CHUNK_SIZE = 3 * 1024 * 1024;

  function notifyCountOnly(message) {
    if (browser && browser.notifications && browser.notifications.create) {
      browser.notifications.create({
        type: "basic",
        title: "Personal Booru",
        message,
      });
    }
  }

  function uint8ToBase64(u8) {
    let binary = "";
    const step = 0x8000;
    for (let i = 0; i < u8.length; i += step) {
      const slice = u8.subarray(i, Math.min(i + step, u8.length));
      binary += String.fromCharCode.apply(null, slice);
    }
    return btoa(binary);
  }

  function sendNativeRpc(port, msg) {
    return new Promise((resolve, reject) => {
      function onMessage(reply) {
        cleanup();
        resolve(reply);
      }
      function onDisconnect() {
        cleanup();
        reject(new Error("native_host_disconnected"));
      }
      function cleanup() {
        port.onMessage.removeListener(onMessage);
        port.onDisconnect.removeListener(onDisconnect);
      }
      port.onMessage.addListener(onMessage);
      port.onDisconnect.addListener(onDisconnect);
      try {
        port.postMessage(msg);
      } catch (err) {
        cleanup();
        reject(err);
      }
    });
  }

  async function resolveTarget(pageUrl, fallbackUrl) {
    const sites = globalThis.LBSites;
    const detected = sites.detectSite(pageUrl);

    if (detected && detected.site === "danbooru") {
      const resp = await fetch(detected.jsonUrl, { cache: "no-store", credentials: "omit" });
      if (!resp.ok) throw new Error("site_fetch_failed");
      const json = await resp.json();
      return sites.parseDanbooruPost(json, pageUrl);
    }

    if (detected && (detected.site === "gelbooru" || detected.site === "realbooru")) {
      const resp = await fetch(pageUrl, { cache: "no-store", credentials: "omit" });
      if (!resp.ok) throw new Error("site_fetch_failed");
      const html = await resp.text();
      return detected.site === "gelbooru"
        ? sites.parseGelbooruHtml(html, pageUrl)
        : sites.parseRealbooruHtml(html, pageUrl);
    }

    return sites.buildGenericSource(pageUrl, fallbackUrl);
  }

  async function uploadToNativeHost(target, bytes) {
    const port = browser.runtime.connectNative(NATIVE_HOST);
    let uploadId = null;
    try {
      const beginReply = await sendNativeRpc(port, {
        cmd: "begin",
        rel: target.filename,
        size: bytes.byteLength,
        given: target.given,
      });
      if (!beginReply || !beginReply.ok || !beginReply.id) {
        throw new Error("begin_rejected");
      }
      uploadId = beginReply.id;

      for (let off = 0; off < bytes.byteLength; off += RAW_CHUNK_SIZE) {
        const end = Math.min(off + RAW_CHUNK_SIZE, bytes.byteLength);
        const b64 = uint8ToBase64(bytes.subarray(off, end));
        const chunkReply = await sendNativeRpc(port, {
          cmd: "chunk",
          id: uploadId,
          data: b64,
        });
        if (!chunkReply || !chunkReply.ok) {
          throw new Error("chunk_rejected");
        }
      }

      const endReply = await sendNativeRpc(port, {
        cmd: "end",
        id: uploadId,
        md5: target.md5 || undefined,
      });
      if (!endReply || !endReply.ok) {
        throw new Error("end_rejected");
      }
      return endReply.outcome;
    } catch (err) {
      if (uploadId) {
        try {
          port.postMessage({ cmd: "abort", id: uploadId });
        } catch {
          // ignore
        }
      }
      throw err;
    } finally {
      try {
        port.disconnect();
      } catch {
        // ignore
      }
    }
  }

  async function handleAddClick(info, tab) {
    let bytes = null;
    try {
      const pageUrl = info.pageUrl || (tab && tab.url) || "";
      const fallbackUrl = info.srcUrl || info.linkUrl || "";
      const target = await resolveTarget(pageUrl, fallbackUrl);

      const fileResp = await fetch(target.fileUrl, { cache: "no-store" });
      if (!fileResp.ok) {
        throw new Error("media_fetch_failed");
      }
      const ab = await fileResp.arrayBuffer();
      bytes = new Uint8Array(ab);

      // Verify site MD5 locally on Danbooru / Gelbooru / Realbooru
      if (target.md5) {
        const actualMd5 = globalThis.LBSites.md5Hex(bytes);
        if (actualMd5 !== target.md5.toLowerCase()) {
          throw new Error("md5_mismatch");
        }
      }

      const outcome = await uploadToNativeHost(target, bytes);
      if (outcome === "duplicate") {
        notifyCountOnly("1 already in the Booru.");
      } else {
        notifyCountOnly("Added 1 to the Booru.");
      }
    } catch {
      // Counts-only notification: never emit filenames, URLs, tags, or hashes
      notifyCountOnly("Failed to add 1 item.");
    } finally {
      if (bytes) {
        bytes.fill(0);
      }
    }
  }

  browser.menus.create({
    id: MENU_ID,
    title: "Add to Booru",
    contexts: ["image", "video", "link"],
  });

  browser.menus.onClicked.addListener((info, tab) => {
    if (info.menuItemId === MENU_ID) {
      void handleAddClick(info, tab);
    }
  });
})();
