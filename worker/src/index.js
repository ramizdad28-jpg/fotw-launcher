// Раздаёт файлы игры из закрытого бакета R2 только по личным ключам игроков.
// Ключи хранятся в бакете (_admin/keys.json) в виде SHA-256, сами ключи сервер не знает.
//   GET /v1/<канал>/manifest      подписанный манифест версии
//   GET /v1/objects/<sha256>      файл игры (поддерживает Range для докачки)
//   PUT /v1/reports/<отчёт>/<файл> отчёт об ошибке F9 (jpg/txt/log) в reports/<игрок>/<дата>/

const KEYS_TTL_MS = 60_000;
let keysCache = { at: 0, map: null };

async function sha256hex(s) {
  const d = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(s));
  return [...new Uint8Array(d)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

async function keyMap(env) {
  if (keysCache.map && Date.now() - keysCache.at < KEYS_TTL_MS) return keysCache.map;
  const obj = await env.BUCKET.get("_admin/keys.json");
  const map = obj ? (await obj.json()).keys || {} : {};
  keysCache = { at: Date.now(), map };
  return map;
}

// Возвращает запись ключа игрока ({name, ...}) или null.
async function player(req, env) {
  const m = (req.headers.get("authorization") || "").match(/^Bearer (fotw-[0-9a-f]{48})$/);
  if (!m) return null;
  const k = (await keyMap(env))[await sha256hex(m[1])];
  return k && !k.revoked ? k : null;
}

// Отчёты F9: не больше 1,5 МБ на файл, 6 файлов в минуту и 60 в сутки на игрока.
const REPORT_MAX = 1_500_000;
const PER_MIN = 6;
const PER_DAY = 60;
const recent = new Map();

async function putReport(req, env, who, stem, file) {
  const len = Number(req.headers.get("content-length") || 0);
  if (!len || len > REPORT_MAX) return text("Too large", 413);
  const name = (who.name || "player").replace(/[^A-Za-z0-9_-]/g, "_").slice(0, 32);
  const now = Date.now();
  const times = (recent.get(name) || []).filter((t) => now - t < 60_000);
  if (times.length >= PER_MIN) return text("Slow down", 429);
  const day = new Date().toISOString().slice(0, 10);
  const prefix = `reports/${name}/${day}/`;
  const listed = await env.BUCKET.list({ prefix, limit: PER_DAY + 1 });
  if (listed.objects.length >= PER_DAY) return text("Daily limit", 429);
  const body = await req.arrayBuffer();
  if (body.byteLength > REPORT_MAX) return text("Too large", 413);
  times.push(now);
  recent.set(name, times);
  const type = file.endsWith(".jpg") ? "image/jpeg" : "text/plain; charset=utf-8";
  await env.BUCKET.put(`${prefix}${stem}/${file}`, body, { httpMetadata: { contentType: type } });
  return text("OK", 201);
}

const text = (body, status) =>
  new Response(body, { status, headers: { "content-type": "text/plain; charset=utf-8" } });

// S3 SigV4. Only the host is signed so each retry can request its own byte range.
async function direct(env, hash) {
  const obj = await env.BUCKET.get("channels/alpha/manifest");
  if (!obj || !JSON.parse(atob((await obj.json()).m)).files.some(f => f.sha256 === hash))
    return text("Not found", 404);

  const {accountId, id, key} = JSON.parse(env.R2_DOWNLOAD);
  const host = accountId + ".r2.cloudflarestorage.com";
  const path = "/fotw-builds/objects/" + hash;
  const stamp = new Date().toISOString().replace(/[-:]|\.\d{3}/g, "");
  const date = stamp.slice(0, 8);
  const scope = date + "/auto/s3/aws4_request";
  const query = "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=" +
    encodeURIComponent(id + "/" + scope) + "&X-Amz-Date=" + stamp +
    "&X-Amz-Expires=3600&X-Amz-SignedHeaders=host";
  const canonical = ["GET", path, query, "host:" + host + "\n", "host", "UNSIGNED-PAYLOAD"].join("\n");
  const input = ["AWS4-HMAC-SHA256", stamp, scope, await sha256hex(canonical)].join("\n");
  const enc = new TextEncoder();
  let bytes = enc.encode("AWS4" + key);
  for (const part of [date, "auto", "s3", "aws4_request", input]) {
    const k = await crypto.subtle.importKey("raw", bytes, {name:"HMAC", hash:"SHA-256"}, false, ["sign"]);
    bytes = new Uint8Array(await crypto.subtle.sign("HMAC", k, enc.encode(part)));
  }
  const sig = Array.from(bytes, b => b.toString(16).padStart(2, "0")).join("");
  return Response.json({url:"https://" + host + path + "?" + query + "&X-Amz-Signature=" + sig},
    {headers:{"cache-control":"private, no-store"}});
}

export default {
  async fetch(req, env) {
    const url = new URL(req.url);
    if (req.method === "PUT") {
      const r = url.pathname.match(/^\/v1\/reports\/([A-Za-z0-9_.-]{1,80})\/([A-Za-z0-9_.-]{1,100}\.(?:jpg|txt|log))$/);
      if (!r) return text("Not found", 404);
      const who = await player(req, env);
      if (!who) return text("Unauthorized", 401);
      return putReport(req, env, who, r[1], r[2]);
    }
    if (req.method !== "GET" && req.method !== "HEAD") return text("Method not allowed", 405);
    const link = req.method === "GET" && url.pathname.match(/^\/v1\/direct\/([0-9a-f]{64})$/);
    if (link) {
      if (!(await player(req, env))) return text("Unauthorized", 401);
      return direct(env, link[1]);
    }
    const m = url.pathname.match(/^\/v1\/(?:([a-z0-9-]{1,32})\/manifest|objects\/([0-9a-f]{64}))$/);
    if (!m) return text("Not found", 404);
    if (!(await player(req, env))) return text("Unauthorized", 401);

    const key = m[2] ? `objects/${m[2]}` : `channels/${m[1]}/manifest`;
    let obj;
    try {
      obj = await env.BUCKET.get(key, { range: req.headers, onlyIf: req.headers });
    } catch {
      return text("Range not satisfiable", 416);
    }
    if (obj === null) return text("Not found", 404);

    const h = new Headers();
    obj.writeHttpMetadata(h);
    h.set("etag", obj.httpEtag);
    h.set("accept-ranges", "bytes");
    h.set("cache-control", "private, no-store");
    if (!("body" in obj)) return new Response(null, { status: 412, headers: h });

    let status = 200;
    let length = obj.size;
    const r = obj.range;
    if (r && req.headers.has("range")) {
      let offset = r.offset ?? 0;
      length = r.length ?? obj.size - offset;
      if (r.suffix !== undefined) {
        offset = Math.max(0, obj.size - r.suffix);
        length = obj.size - offset;
      }
      if (offset >= obj.size) {
        h.set("content-range", `bytes */${obj.size}`);
        return new Response(null, { status: 416, headers: h });
      }
      h.set("content-range", `bytes ${offset}-${offset + length - 1}/${obj.size}`);
      status = 206;
    }
    h.set("content-length", String(length));
    return new Response(req.method === "HEAD" ? null : obj.body, { status, headers: h });
  },
};
