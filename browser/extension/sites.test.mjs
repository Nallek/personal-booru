import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const require = createRequire(import.meta.url);
const sites = require("./sites.js");

test("detectSite identifies Danbooru, Gelbooru, Realbooru, and generic URLs", () => {
  const d = sites.detectSite("https://danbooru.donmai.us/posts/7654321");
  assert.equal(d.site, "danbooru");
  assert.equal(d.postId, "7654321");
  assert.equal(d.jsonUrl, "https://danbooru.donmai.us/posts/7654321.json");

  const g = sites.detectSite("https://gelbooru.com/index.php?page=post&s=view&id=9876543");
  assert.equal(g.site, "gelbooru");
  assert.equal(g.postId, "9876543");

  const r = sites.detectSite("https://realbooru.com/index.php?page=post&s=view&id=555123");
  assert.equal(r.site, "realbooru");
  assert.equal(r.postId, "555123");

  assert.equal(sites.detectSite("https://example.com/gallery/photo.jpg"), null);
});

test("Danbooru JSON extracts original file_url (never sample), md5, rating, tags and strips meta", () => {
  const sampleJson = {
    id: 7654321,
    md5: "0123456789abcdef0123456789abcdef",
    rating: "s",
    file_url: "https://cdn.donmai.us/original/01/23/0123456789abcdef0123456789abcdef.png",
    large_file_url: "https://cdn.donmai.us/sample/01/23/sample-0123456789abcdef0123456789abcdef.jpg",
    preview_file_url: "https://cdn.donmai.us/preview/01/23/0123456789abcdef0123456789abcdef.jpg",
    tag_string_general: "1girl blue_sky clouds",
    tag_string_character: "hatsune_miku",
    tag_string_copyright: "vocaloid",
    tag_string_artist: "test_artist",
    tag_string_meta: "highres commentary_request absurdres",
  };

  const out = sites.parseDanbooruPost(sampleJson, "https://danbooru.donmai.us/posts/7654321");
  assert.equal(out.fileUrl, sampleJson.file_url);
  assert.equal(out.md5, "0123456789abcdef0123456789abcdef");
  assert.equal(out.given.site, "danbooru");
  assert.equal(out.given.post, "7654321");
  assert.equal(out.given.rating, "s");
  assert.deepEqual(out.given.tags.general, ["1girl", "blue_sky", "clouds"]);
  assert.deepEqual(out.given.tags.character, ["hatsune_miku"]);
  assert.deepEqual(out.given.tags.copyright, ["vocaloid"]);
  assert.deepEqual(out.given.tags.artist, ["test_artist"]);
  assert.equal("meta" in out.given.tags, false);
  assert.equal(JSON.stringify(out.given).includes("highres"), false);
  assert.equal(JSON.stringify(out.given).includes("commentary_request"), false);
});

test("Danbooru refuses sample-only response when original file_url is absent", () => {
  const noOrig = {
    id: 42,
    rating: "g",
    large_file_url: "https://cdn.donmai.us/sample/aa/bb/sample-aabb.jpg",
    tag_string_general: "scenery",
  };
  assert.throws(() => sites.parseDanbooruPost(noOrig, "https://danbooru.donmai.us/posts/42"));
});

test("Gelbooru HTML selects original image (not sample), extracts md5/rating/tags and strips meta", () => {
  const html = `
    <html><body>
      <img id="image" src="https://img3.gelbooru.com/samples/ab/cd/sample_abcdef0123456789abcdef0123456789.jpg" />
      <ul id="tag-list">
        <li class="tag-type-artist"><a href="?wiki">?</a> <a href="?tags=alice_art">alice art</a> <span>12</span></li>
        <li class="tag-type-copyright"><a href="?wiki">?</a> <a href="?tags=original">original</a> <span>900</span></li>
        <li class="tag-type-character"><a href="?wiki">?</a> <a href="?tags=heroine">heroine</a> <span>5</span></li>
        <li class="tag-type-general"><a href="?wiki">?</a> <a href="?tags=sunlight">sunlight</a> <span>80</span></li>
        <li class="tag-type-general"><a href="?wiki">?</a> <a href="?tags=tree">tree</a> <span>50</span></li>
        <li class="tag-type-metadata"><a href="?wiki">?</a> <a href="?tags=highres">highres</a> <span>1000</span></li>
        <li>Id: 9876543</li>
        <li>Rating: General</li>
        <li><a href="https://img3.gelbooru.com/images/ab/cd/abcdef0123456789abcdef0123456789.png" target="_blank">Original image</a></li>
      </ul>
    </body></html>
  `;

  const out = sites.parseGelbooruHtml(
    html,
    "https://gelbooru.com/index.php?page=post&s=view&id=9876543"
  );
  assert.equal(
    out.fileUrl,
    "https://img3.gelbooru.com/images/ab/cd/abcdef0123456789abcdef0123456789.png"
  );
  assert.equal(out.md5, "abcdef0123456789abcdef0123456789");
  assert.equal(out.given.site, "gelbooru");
  assert.equal(out.given.post, "9876543");
  assert.equal(out.given.rating, "g");
  assert.deepEqual(out.given.tags.artist, ["alice_art"]);
  assert.deepEqual(out.given.tags.copyright, ["original"]);
  assert.deepEqual(out.given.tags.character, ["heroine"]);
  assert.deepEqual(out.given.tags.general, ["sunlight", "tree"]);
  assert.equal("meta" in out.given.tags, false);
  assert.equal(JSON.stringify(out.given).includes("highres"), false);
});

test("Realbooru HTML handles video <source>, extracts md5/rating/tags and strips meta", () => {
  const html = `
    <html><body>
      <video id="gelcomVideoPlayer">
        <source src="https://video-cdn.realbooru.com/images/11/22/11223344556677889900aabbccddeeff.mp4" type="video/mp4">
      </video>
      <ul>
        <li class="tag-type-general"><a href="?tags=nature">nature</a></li>
        <li class="tag-type-meta"><a href="?tags=sound">sound</a></li>
        <li>Rating: Questionable</li>
      </ul>
    </body></html>
  `;

  const out = sites.parseRealbooruHtml(
    html,
    "https://realbooru.com/index.php?page=post&s=view&id=555123"
  );
  assert.equal(
    out.fileUrl,
    "https://video-cdn.realbooru.com/images/11/22/11223344556677889900aabbccddeeff.mp4"
  );
  assert.equal(out.md5, "11223344556677889900aabbccddeeff");
  assert.equal(out.given.site, "realbooru");
  assert.equal(out.given.post, "555123");
  assert.equal(out.given.rating, "q");
  assert.deepEqual(out.given.tags.general, ["nature"]);
  assert.equal(JSON.stringify(out.given).includes("sound"), false);
});

test("Generic fallback returns {page, file} and rejects invalid schemes", () => {
  const out = sites.buildGenericSource(
    "https://example.org/post/99",
    "https://cdn.example.org/full/landscape.webp"
  );
  assert.deepEqual(out.given, {
    page: "https://example.org/post/99",
    file: "https://cdn.example.org/full/landscape.webp",
  });
  assert.equal(out.filename, "landscape.webp");
  assert.equal(out.md5, null);

  assert.throws(() =>
    sites.buildGenericSource("https://example.org/", "javascript:alert(1)")
  );
  assert.throws(() =>
    sites.buildGenericSource("https://example.org/", "file:///C:/Windows/win.ini")
  );
});

test("Pure-JS MD5 matches RFC 1321 test vectors", () => {
  const enc = new TextEncoder();
  assert.equal(sites.md5Hex(enc.encode("")), "d41d8cd98f00b204e9800998ecf8427e");
  assert.equal(sites.md5Hex(enc.encode("abc")), "900150983cd24fb0d6963f7d28e17f72");
  assert.equal(
    sites.md5Hex(enc.encode("message digest")),
    "f96b697d7cb7938d525a2f31aaf161d0"
  );
});

test("background.js enforces cache: 'no-store' on every fetch() and manifest.json matches MV2 spec", () => {
  const bgSrc = fs.readFileSync(path.join(__dirname, "background.js"), "utf8");
  const fetchMatches = [...bgSrc.matchAll(/\bfetch\s*\(([^)]+)\)/g)];
  assert.ok(fetchMatches.length >= 3, "expected at least 3 fetch() calls in background.js");
  for (const m of fetchMatches) {
    assert.ok(
      /cache\s*:\s*["']no-store["']/.test(m[1]),
      `fetch() call missing cache: "no-store": ${m[0]}`
    );
  }

  const manifest = JSON.parse(
    fs.readFileSync(path.join(__dirname, "manifest.json"), "utf8")
  );
  assert.equal(manifest.manifest_version, 2);
  assert.equal(manifest.applications.gecko.id, "add@lockedbooru.local");
  assert.equal(manifest.applications.gecko.strict_min_version, "109.0");
  for (const perm of ["menus", "notifications", "nativeMessaging", "<all_urls>"]) {
    assert.ok(manifest.permissions.includes(perm), `missing permission: ${perm}`);
  }
});
