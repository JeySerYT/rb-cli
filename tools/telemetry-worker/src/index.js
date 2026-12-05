// Релей телеметрии rb-tui для Cloudflare Workers.
//
// Клиент не хранит токенов GitHub: он делает POST сюда, воркер проверяет
// пакет и вызывает repository_dispatch в репозитории. Дальше
// .github/workflows/telemetry.yml складывает события в Gist.
//
// Настройка: GH_REPO в wrangler.toml и секрет GH_TOKEN (PAT с правом repo).

const MAX_BODY = 64 * 1024;
const MAX_EVENTS = 200;
const INSTALL_RE = /^[0-9a-f]{8,64}$/;
const REPO_RE = /^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/;

const CORS = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Methods": "POST, GET, OPTIONS",
  "Access-Control-Allow-Headers": "Content-Type",
};

function json(status, body) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json; charset=utf-8", ...CORS },
  });
}

/** Проверить пакет и оставить только события, похожие на настоящие. */
export function sanitize(payload) {
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) {
    throw new Error("пакет должен быть объектом JSON");
  }
  const install = String(payload.install || "").trim().toLowerCase();
  if (!INSTALL_RE.test(install)) {
    throw new Error("install должен быть хешем из hex-символов");
  }
  if (!Array.isArray(payload.events)) {
    throw new Error("events должен быть списком");
  }
  const events = [];
  let dropped = Math.max(0, payload.events.length - MAX_EVENTS);
  for (const item of payload.events.slice(0, MAX_EVENTS)) {
    if (!item || typeof item !== "object" || Array.isArray(item)) {
      dropped += 1;
      continue;
    }
    const kind = typeof item.kind === "string" ? item.kind.trim() : "";
    if (!kind) {
      dropped += 1;
      continue;
    }
    // Поля чистит приёмник в репозитории: здесь важно только не гнать мусор
    // в GitHub и не раздувать пакет.
    events.push(item);
  }
  return { install, events, dropped };
}

async function dispatch(env, payload) {
  const repo = String(env.GH_REPO || "").trim();
  const token = String(env.GH_TOKEN || "").trim();
  if (!REPO_RE.test(repo) || !token) {
    return json(500, { error: "релей не настроен: нужны GH_REPO и GH_TOKEN" });
  }
  const response = await fetch(`https://api.github.com/repos/${repo}/dispatches`, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${token}`,
      Accept: "application/vnd.github+json",
      "User-Agent": "rb-tui-telemetry-relay",
      "X-GitHub-Api-Version": "2022-11-28",
      "Content-Type": "application/json",
    },
    body: JSON.stringify({
      event_type: "telemetry",
      client_payload: { install: payload.install, events: payload.events },
    }),
  });
  if (response.status !== 204) {
    const detail = (await response.text()).slice(0, 200);
    return json(502, {
      error: `github dispatch: HTTP ${response.status}`,
      detail,
    });
  }
  return json(202, { accepted: payload.events.length, dropped: payload.dropped });
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (request.method === "OPTIONS") {
      return new Response(null, { status: 204, headers: CORS });
    }
    if (request.method === "GET" && url.pathname === "/health") {
      return json(200, { ok: true });
    }
    if (request.method !== "POST" || url.pathname !== "/") {
      return json(404, { error: "not found" });
    }

    const declared = Number(request.headers.get("content-length") || 0);
    if (declared > MAX_BODY) {
      return json(413, { error: "пакет больше 64 КБ" });
    }
    const text = await request.text();
    if (text.length > MAX_BODY) {
      return json(413, { error: "пакет больше 64 КБ" });
    }

    let payload;
    try {
      payload = JSON.parse(text);
    } catch {
      return json(400, { error: "не разобрал JSON" });
    }

    let clean;
    try {
      clean = sanitize(payload);
    } catch (error) {
      return json(400, { error: error.message });
    }
    if (!clean.events.length) {
      return json(202, { accepted: 0, dropped: clean.dropped });
    }
    return dispatch(env, clean);
  },
};
