import test from "node:test";
import assert from "node:assert/strict";

import worker, { sanitize } from "../src/index.js";

const INSTALL = "0123456789abcdef";
const ENV = { GH_REPO: "JeySerYT/rb-cli", GH_TOKEN: "test-token" };

function post(payload) {
  return new Request("https://relay.example/", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  });
}

function event(kind = "cli") {
  return { kind, command: "sync", v: "0.8.0" };
}

test("sanitize принимает нормальный пакет", () => {
  const clean = sanitize({ install: INSTALL, events: [event()] });
  assert.equal(clean.install, INSTALL);
  assert.equal(clean.events.length, 1);
  assert.equal(clean.dropped, 0);
});

test("sanitize отбрасывает события без kind", () => {
  const clean = sanitize({
    install: INSTALL,
    events: [event(), {}, null, "мусор"],
  });
  assert.equal(clean.events.length, 1);
  assert.equal(clean.dropped, 3);
});

test("sanitize обрезает install до hex", () => {
  assert.throws(() => sanitize({ install: "не-хеш", events: [] }), /install/);
});

test("sanitize ограничивает число событий", () => {
  const events = Array.from({ length: 250 }, () => event());
  const clean = sanitize({ install: INSTALL, events });
  assert.equal(clean.events.length, 200);
  assert.equal(clean.dropped, 50);
});

test("health отвечает без секретов", async () => {
  const response = await worker.fetch(
    new Request("https://relay.example/health"),
    {},
  );
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), { ok: true });
});

test("POST без конфигурации отвечает 500", async () => {
  const response = await worker.fetch(post({ install: INSTALL, events: [event()] }), {});
  assert.equal(response.status, 500);
});

test("POST пересылает пакет в repository_dispatch", async () => {
  const calls = [];
  const original = globalThis.fetch;
  globalThis.fetch = async (url, options) => {
    calls.push({ url, options });
    return new Response(null, { status: 204 });
  };
  try {
    const response = await worker.fetch(
      post({ install: INSTALL, events: [event("probe")] }),
      ENV,
    );
    assert.equal(response.status, 202);
    assert.deepEqual(await response.json(), { accepted: 1, dropped: 0 });
    assert.equal(calls.length, 1);
    assert.equal(calls[0].url, "https://api.github.com/repos/JeySerYT/rb-cli/dispatches");
    const body = JSON.parse(calls[0].options.body);
    assert.equal(body.event_type, "telemetry");
    assert.equal(body.client_payload.install, INSTALL);
    assert.equal(body.client_payload.events.length, 1);
    assert.equal(calls[0].options.headers.Authorization, "Bearer test-token");
  } finally {
    globalThis.fetch = original;
  }
});

test("ошибка GitHub не выдаёт токен", async () => {
  const original = globalThis.fetch;
  globalThis.fetch = async () => new Response("bad", { status: 401 });
  try {
    const response = await worker.fetch(
      post({ install: INSTALL, events: [event()] }),
      ENV,
    );
    assert.equal(response.status, 502);
    const body = await response.json();
    assert.equal(body.error, "github dispatch: HTTP 401");
    assert.ok(!JSON.stringify(body).includes("test-token"));
  } finally {
    globalThis.fetch = original;
  }
});

test("слишком большой пакет отклоняется", async () => {
  const response = await worker.fetch(
    new Request("https://relay.example/", {
      method: "POST",
      headers: { "Content-Length": String(200 * 1024) },
      body: "{}",
    }),
    ENV,
  );
  assert.equal(response.status, 413);
});

test("неизвестный путь отвечает 404", async () => {
  const response = await worker.fetch(
    new Request("https://relay.example/other", { method: "POST", body: "{}" }),
    ENV,
  );
  assert.equal(response.status, 404);
});
