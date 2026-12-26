---
title: Webhooks
description: Receive Payroof's signed payment events, verify them, and handle repeats, reorgs and outages.
---

# Webhooks

Webhooks are the only source of payment events. Create one with
[`POST /v1/webhooks`](http-api.md#webhooks), and answer 2xx **only after the event
is stored durably**: Payroof then considers it done.

## Events

| Event | Sent when | What to do |
|---|---|---|
| `seen` | The transfer is in a block, or in one again after a reorg | Tell the buyer. Do not deliver |
| `confirmed` | It has the chain's number of confirmations. This is final | Count it, and deliver if the order is paid |
| `orphaned` | A reorg removed its block | Take the `seen` back |

A transfer can be seen, orphaned and seen again. A confirmed transfer is never orphaned.

You subscribe to `seen`, `confirmed` or both. `orphaned` comes with `seen`, for every `seen` you
may know about: also when Payroof tried to deliver that `seen` and got no 2xx, because the answer
may have been lost. So you can get `orphaned` for a transfer you never saw; answer it with 2xx. A
webhook subscribed only to `confirmed` never gets `orphaned`.

## The request

A `POST` with a JSON body and three headers:

| Header | Content |
|---|---|
| `Payroof-Id` | The event's id, the same on every attempt |
| `Payroof-Timestamp` | Unix seconds of this attempt |
| `Payroof-Signature` | `v1=` and the hex HMAC-SHA256 |

```json
{
  "id": "evt_...",
  "event": "confirmed",
  "transfer": "...",
  "project_id": "prj_...",
  "reference": "ORDER-42",
  "chain": "eip155:1",
  "asset": "eip155:1/slip44:60",
  "address": "0x...",
  "from": "0x...",
  "transaction": "0x...",
  "amount": "1000000000000000000",
  "index": 17,
  "block": {
    "height": 12345,
    "hash": "0x...",
    "time": "2026-12-26T12:00:00Z"
  }
}
```

| Field | Meaning |
|---|---|
| `transfer` | Identifies the transfer across its events |
| `project_id` | The id of the project, as in [`GET /v1/project`](http-api.md#projects) |
| `address`, `index` | The receiving address and its index |
| `from` | The payer. For a token, the holder the tokens were taken from; for a native coin, the account that signed the transaction. Payroof does not judge it: screen it with your own policy |
| `amount` | The full amount received, as a decimal string in the asset's smallest unit, before any sweep fee |
| `block.time` | The block's timestamp. Judge whether a payment was in time by it, never by when the webhook arrived |

## Verify the signature

The key is the base64url part of the secret after `whsec_`, decoded to 32 bytes. The signed bytes
are the timestamp, a dot, and the raw body. Verify **before** parsing, in constant time, and
refuse timestamps more than 300 seconds away.

Node.js:

```js
import { createHmac, timingSafeEqual } from 'node:crypto'

/** `body` is the raw request body, as a Buffer. */
export function verify(secret, headers, body) {
  const timestamp = headers['payroof-timestamp'] ?? ''
  const signature = headers['payroof-signature'] ?? ''
  if (!/^\d+$/.test(timestamp) || !/^v1=[0-9a-f]{64}$/.test(signature)) return false
  if (Math.abs(Date.now() / 1000 - Number(timestamp)) > 300) return false
  const key = Buffer.from(secret.slice('whsec_'.length), 'base64url')
  const expected = createHmac('sha256', key).update(`${timestamp}.`).update(body).digest()
  return timingSafeEqual(expected, Buffer.from(signature.slice(3), 'hex'))
}
```

Python:

```python
import base64, hashlib, hmac, time

def verify(secret: str, headers: dict, body: bytes) -> bool:
    """`body` is the raw request body; header names are lowercase."""
    timestamp = headers.get("payroof-timestamp", "")
    if not timestamp.isascii() or not timestamp.isdigit():
        return False
    if abs(time.time() - int(timestamp)) > 300:
        return False
    encoded = secret.removeprefix("whsec_")
    key = base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4))
    digest = hmac.new(key, timestamp.encode() + b"." + body, hashlib.sha256).hexdigest()
    given = headers.get("payroof-signature", "")
    return hmac.compare_digest(f"v1={digest}".encode(), given.encode())
```

> [!WARNING]
> Most web frameworks parse JSON before your code runs. Read the raw bytes instead: a body that was
> parsed and written again has another signature.

## Repeats and order

- **At least once.** Ignore a `Payroof-Id` you have already stored, and answer it with 2xx.
- **In order per transfer.** The next event of a transfer is sent only after the previous one was
  accepted or expired. Events of different transfers may arrive in any order.
- **Webhooks are independent.** One that fails does not delay another.

## Retries

An event is retried until it is accepted or 14 days (`retention.delivery_days`) have passed since
it was created. There is no limit on attempts. The pause grows exponentially with jitter, up to
one hour. The id and the body are byte for byte the same on every attempt; the timestamp and the
signature are new.

| Your answer | What waits |
|---|---|
| Connection error, timeout, 429, 502, 503, 504 | The whole webhook. It is probed with a different waiting event each time, and the first success resumes the queue at once |
| Any other refusal, such as 400, 404 or 500 | Only this event and the later events of the same transfer |

An event that expired is not sent again, and there is no route to replay it.

## Targets

Production webhooks need HTTPS on port 443 and a public DNS name, without credentials or a fragment
in the URL. Redirects are not followed. To change the URL or the events, create the
replacement first, then delete the old webhook.
