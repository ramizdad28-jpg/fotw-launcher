// Раздаёт файлы игры из закрытого бакета R2 только по личным ключам игроков.
// Ключи хранятся в бакете (_admin/keys.json) в виде SHA-256, сами ключи сервер не знает.
//   GET /v1/<канал>/manifest      подписанный манифест версии
//   GET /v1/objects/<sha256>      файл игры (поддерживает Range для докачки)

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

async function authorized(req, env) {
  const m = (req.headers.get("authorization") || "").match(/^Bearer (fotw-[0-9a-f]{48})$/);
  if (!m) return false;
  const k = (await keyMap(env))[await sha256hex(m[1])];
  return !!k && !k.revoked;
}

const text = (body, status) =>
  new Response(body, { status, headers: { "content-type": "text/plain; charset=utf-8" } });

export default {
  async fetch(req, env) {
    if (req.method !== "GET" && req.method !== "HEAD") return text("Method not allowed", 405);
    const url = new URL(req.url);
    const m = url.pathname.match(/^\/v1\/(?:([a-z0-9-]{1,32})\/manifest|objects\/([0-9a-f]{64}))$/);
    if (!m) return text("Not found", 404);
    if (!(await authorized(req, env))) return text("Unauthorized", 401);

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
