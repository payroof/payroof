---
title: Getting started
description: Take a first payment with Payroof, from an API token to a verified webhook.
---

# Getting started

Your app needs three things: a token for a project, an address for each order, and a webhook
that that hears about payments. This page sets up all three.

![An AI agent is asked to accept crypto payments. It reads the guide, asks for access, gets an address per order and listens for the webhook. The same two calls then take payments in a store, a marketplace, an exchange and a game](assets/accept-payments.svg)

## Let your AI agent do it

Give your coding agent this prompt. It reads the plain-text version of these docs and does the steps below;
you approve its access in the Wallet.

```text
Read https://payroof.github.io/payroof/llms.txt and add crypto payments to this project with Payroof.
- Pair with the permissions "references" and "webhooks" only, and ask me to approve the link in Payroof Wallet. Keep the token and the webhook secret on the server.
- Create one reference for each order and show the buyer the address of the chain they pay on.
- Verify the signature of every webhook, ignore repeats, and deliver only on "confirmed".
```

> [!TIP]
> The agent only ever gets a token that creates addresses and webhooks. It cannot move your money, and you
> can revoke the token in the Wallet.

## 1. Choose a server

| Server | Use it for |
|---|---|
| Your own | Production, with your chains, tokens, limits and fees. See [operations](operations.md) |
| `http://127.0.0.1:8080` | Development, with a local test chain. [Roofer](https://payroof.github.io/roofer/) starts everything with one command |

```sh
export PAYROOF=https://api.example.com   # your server
```

## 2. Get a token

Create a project in [Payroof Wallet](https://payroof.github.io/wallet/): connect an account to
your server. The Wallet keeps the spending keys and gives the server only public ones.

Your app then asks for access, and you approve it in the Wallet:

1. The app creates a [pairing](http-api.md#pairing-one-resource-two-actors) for the permissions
   `references` and `webhooks`, and shows its `url` as a link or QR code.
2. You open it in the Wallet and approve it. A pairing lasts five minutes.
3. The app fetches its token, once, with the pairing's `poll_secret`.

The token also selects the project, so it and the server's address are all your app needs.

```sh
export TOKEN=prf_...      # keep it on the server, never in a browser
```

## 3. Get an address for an order

Use the order number you already have. The call is safe to repeat: while the order's record
exists, it returns the same addresses.

```sh
curl -X PUT -H "Authorization: Bearer $TOKEN" \
  $PAYROOF/v1/references/ORDER-42
```

```json
{
  "reference": "ORDER-42",
  "index": 17,
  "watch_until": "2027-01-02T12:00:00Z",
  "destinations": [{ "chain": "eip155:1", "address": "0x..." }]
}
```

For many small payments, let the orders of a product share
[one address](http-api.md#one-address-for-many-payments) instead: they are collected for one network fee.

Show the buyer the address **of the chain they pay on**: addresses may differ between chains.

> [!IMPORTANT]
> An address nobody paid is deleted some days after the last `PUT`. Call `PUT` again before you
> show an old order's address. See
> [the lifetime of an address](http-api.md#the-lifetime-of-an-address).

### What to use as the order number

A reference is any name you choose, up to 128 letters, digits, `-`, `.`, `_` or `~`. One reference is one set
of addresses:

| You run | Use one reference for each | When it is confirmed |
|---|---|---|
| A store | order | send the order |
| A marketplace | sale | tell the seller, and pay them out yourself |
| An exchange, or any balance | customer account | add the amount to the balance |
| A game | purchase | give the player the item |

An account that is topped up many times keeps its address once a first payment of at least the asset's
`retain_minimum` is confirmed. Until then, call `PUT` each time you show the address.

## 4. Hear about payments

```sh
curl -X POST -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"url":"https://shop.example/payroof","events":["seen","confirmed"]}' \
  $PAYROOF/v1/webhooks
```

Store the `secret` in the answer at once: it is shown only here. Then
[verify every delivery](webhooks.md#verify-the-signature) with it.

## 5. Decide when an order is paid

Payroof reports transfers. What makes an order paid is your decision:

- Deliver on `confirmed`, never on `seen`.
- Compare `chain` and `asset` with what you asked for. Any configured token can arrive.
- Add up the `confirmed` transfers of the order. A buyer may pay in parts.
- Judge whether a payment was in time by `block.time`, not by when the webhook arrived.
- Compare amounts as whole numbers in the asset's smallest unit, never as floating point.

[Stor](https://payroof.github.io/stor/) follows these rules if you would rather not write a shop.
