// The webhook relay as a Cloudflare Worker: receivers see Cloudflare's address instead of the
// Payroof server's. The protocol is the one of `payroof relay` (src/delivery/relay.rs).

/** Time a receiver has to answer, in milliseconds. */
const RECEIVER_TIMEOUT = 10_000;
/** The largest envelope accepted, in bytes. */
const MAX_ENVELOPE = 256 * 1024;

const refuse = (status) => new Response(null, { status });

export default {
  async fetch(request, env) {
    if (new URL(request.url).pathname !== "/") return refuse(404);
    if (request.method !== "POST") return refuse(405);
    // Before the body is read: strangers cost nothing.
    if (!(await authorized(request, env))) return refuse(401);
    const body = await read(request);
    if (body === null) return refuse(413);
    const envelope = parse(body);
    if (envelope === null) return refuse(400);
    return Response.json({ status: await forward(envelope) });
  },
};

/** Whether the request carries the token. Hashes are compared, so timing tells nothing. */
async function authorized(request, env) {
  if (!/^[0-9a-f]{64}$/.test(env.RELAY_TOKEN ?? "")) {
    throw new Error("RELAY_TOKEN must be 64 lowercase hex characters");
  }
  const digest = async (text) =>
    new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
  const given = await digest(request.headers.get("authorization") ?? "");
  const wanted = await digest(`Bearer ${env.RELAY_TOKEN}`);
  return given.reduce((difference, byte, i) => difference | (byte ^ wanted[i]), 0) === 0;
}

/** The body as text, or null as soon as it proves too large. */
async function read(request) {
  const decoder = new TextDecoder();
  let size = 0;
  let text = "";
  for await (const chunk of request.body ?? []) {
    size += chunk.byteLength;
    if (size > MAX_ENVELOPE) return null;
    text += decoder.decode(chunk, { stream: true });
  }
  return text + decoder.decode();
}

/** The envelope `{ url, headers, body }`, or null if it is not one. */
function parse(text) {
  try {
    const { url, headers, body, ...rest } = JSON.parse(text);
    const valid =
      typeof url === "string" &&
      typeof body === "string" &&
      headers !== null &&
      typeof headers === "object" &&
      Object.values(headers).every((value) => typeof value === "string") &&
      Object.keys(rest).length === 0;
    return valid ? { url, headers: new Headers(headers), body } : null;
  } catch {
    return null;
  }
}

/** The receiver's status, or null if it could not be reached or may not be. */
async function forward({ url, headers, body }) {
  if (!allowed(url)) return null;
  try {
    const response = await fetch(url, {
      method: "POST",
      headers,
      body,
      redirect: "manual",
      signal: AbortSignal.timeout(RECEIVER_TIMEOUT),
    });
    await response.body?.cancel();
    // Cloudflare's own codes for a receiver that does not resolve, connect or answer.
    return response.status >= 520 && response.status <= 530 ? null : response.status;
  } catch {
    return null;
  }
}

/** Public HTTPS on port 443 without credentials or a fragment. A Worker has no private network
 *  to protect, and the platform reaches public addresses only. */
function allowed(raw) {
  const url = URL.parse(raw);
  return (
    url !== null &&
    url.protocol === "https:" &&
    url.port === "" &&
    url.username === "" &&
    url.password === "" &&
    url.hash === ""
  );
}
