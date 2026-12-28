// The Cloudflare Worker relay. The same protocol is tested for `payroof relay` in delivery.rs.
import assert from "node:assert/strict";
import { afterEach, test } from "node:test";
import worker from "../relay/worker.js";

const RELAY_TOKEN = "ab".repeat(32);
const realFetch = globalThis.fetch;
afterEach(() => {
  globalThis.fetch = realFetch;
});

/** Replaces the way out: `answer` makes the receiver's response. Returns the requests made. */
function receiver(answer) {
  const seen = [];
  globalThis.fetch = async (url, init) => {
    seen.push({ url, ...init });
    return answer();
  };
  return seen;
}
const envelope = (change = {}) => ({
  url: "https://shop.example/hook",
  headers: { "content-type": "application/json", "payroof-id": "evt_1" },
  body: '{"id":"evt_1"}',
  ...change,
});
function call(body, { token = RELAY_TOKEN, method = "POST", path = "/" } = {}) {
  const init = { method, headers: { authorization: `Bearer ${token}` } };
  if (method === "POST") init.body = typeof body === "string" ? body : JSON.stringify(body);
  return worker.fetch(new Request(`https://relay.example${path}`, init), { RELAY_TOKEN });
}

test("sends the envelope as it is and reports the receiver's status", async () => {
  for (const status of [204, 302, 404, 503]) {
    const seen = receiver(() => new Response(null, { status }));
    const response = await call(envelope());
    assert.equal(response.status, 200);
    assert.deepEqual(await response.json(), { status });
    assert.equal(seen.length, 1);
    const [{ url, method, headers, body, redirect }] = seen;
    assert.deepEqual([url, method, redirect], ["https://shop.example/hook", "POST", "manual"]);
    assert.equal(body, '{"id":"evt_1"}');
    // Nothing of the caller's request is passed on, the token least of all.
    assert.deepEqual(Object.fromEntries(headers), envelope().headers);
  }
});

test("reports a receiver that cannot be reached as null", async () => {
  receiver(() => {
    throw new TypeError("connection refused");
  });
  assert.deepEqual(await (await call(envelope())).json(), { status: null });
  for (const status of [521, 522, 530]) {
    receiver(() => new Response(null, { status }));
    assert.deepEqual(await (await call(envelope())).json(), { status: null });
  }
});

test("never contacts an address that may not be a receiver", async () => {
  const seen = receiver(() => new Response());
  for (const url of [
    "http://shop.example/",
    "https://shop.example:8443/",
    "https://user:pw@shop.example/",
    "https://shop.example/#part",
    "shop.example",
  ]) {
    assert.deepEqual(await (await call(envelope({ url }))).json(), { status: null }, url);
  }
  assert.equal(seen.length, 0);
});

test("refuses strangers, other routes and malformed or oversized envelopes", async () => {
  const seen = receiver(() => new Response());
  const status = async (...args) => (await call(...args)).status;
  assert.equal(await status(envelope(), { token: "cd".repeat(32) }), 401);
  assert.equal(await status(envelope(), { token: "" }), 401);
  assert.equal(await status(null, { method: "GET" }), 405);
  assert.equal(await status(envelope(), { path: "/other" }), 404);
  assert.equal(await status("not json"), 400);
  assert.equal(await status("null"), 400);
  assert.equal(await status(envelope({ headers: null })), 400);
  assert.equal(await status(envelope({ headers: { "bad name": "x" } })), 400);
  assert.equal(await status(envelope({ body: 1 })), 400);
  assert.equal(await status(envelope({ extra: "x" })), 400);
  assert.equal(await status(envelope({ body: "x".repeat(256 * 1024) })), 413);
  assert.equal(seen.length, 0);
});

test("does not run without a valid token of its own", async () => {
  const request = () =>
    new Request("https://relay.example/", {
      method: "POST",
      headers: { authorization: "Bearer undefined" },
      body: JSON.stringify(envelope()),
    });
  await assert.rejects(worker.fetch(request(), {}), /RELAY_TOKEN/);
  await assert.rejects(worker.fetch(request(), { RELAY_TOKEN: "short" }), /RELAY_TOKEN/);
});
