<script setup lang="ts">
import { computed, ref } from 'vue'
import { withBase } from 'vitepress'
import animation from '../../assets/accept-payments.svg'

type State = 'none' | 'watching' | 'seen' | 'orphaned' | 'confirmed'
type Block = { height: number; paid: boolean; dropped?: boolean }

const CONFIRMATIONS = 3
const FIRST = 21904417
const ADDRESS = '0x7a3f58c1d2e94b06a7f3c85e10b94d26f8a1c91e'

const state = ref<State>('none')
const blocks = ref<Block[]>([])
const event = ref<'seen' | 'confirmed' | 'orphaned'>()

const height = computed(() => FIRST + blocks.value.filter((b) => !b.dropped).length)
const depth = computed(() => {
  const live = blocks.value.filter((b) => !b.dropped)
  const paid = live.findIndex((b) => b.paid)
  return paid < 0 ? 0 : live.length - paid
})

function start() {
  state.value = 'watching'
  event.value = undefined
  blocks.value = [{ height: FIRST, paid: false }]
}
function pay() {
  blocks.value.push({ height: height.value, paid: true })
  state.value = 'seen'
  event.value = 'seen'
}
function mine() {
  blocks.value.push({ height: height.value, paid: false })
  if (depth.value >= CONFIRMATIONS) {
    state.value = 'confirmed'
    event.value = 'confirmed'
  }
}
function reorg() {
  const paid = blocks.value.findIndex((b) => b.paid && !b.dropped)
  blocks.value.forEach((b, i) => (b.dropped ||= i >= paid))
  state.value = 'orphaned'
  event.value = 'orphaned'
}

const actions = computed(() => {
  switch (state.value) {
    case 'none': return [{ label: 'Create the order', run: start }]
    case 'watching': return [{ label: 'Customer pays', run: pay }]
    case 'seen': return [{ label: 'Mine a block', run: mine }, { label: 'Replace the block', run: reorg }]
    case 'orphaned': return [{ label: 'Mine the payment again', run: pay }]
    default: return [{ label: 'Start over', run: start }]
  }
})
const STATUS: Record<State, string> = {
  none: 'No order yet',
  watching: 'Waiting for a payment',
  seen: 'Payment seen, not final',
  orphaned: 'Payment taken back',
  confirmed: 'Paid. Deliver the order',
}
const EXPLAIN: Record<State, string> = {
  none: 'Your app asks for an address with the order number it already has.',
  watching: 'The address belongs to this order only, on every chain you configured.',
  seen: 'The transfer is in a block. Payroof waits until enough blocks follow it.',
  orphaned: 'The chain replaced that block, so the payment no longer counts.',
  confirmed: 'This transfer can no longer change. The address is kept for good.',
}
const message = computed(() => {
  if (event.value) {
    const paid = [...blocks.value].reverse().find((b) => b.paid)
    return {
      from: 'Payroof',
      to: 'your app',
      line: 'POST https://shop.example/payroof',
      body: {
        event: event.value,
        reference: 'ORDER-42',
        chain: 'eip155:1',
        amount: '1000000000000000000',
        index: 17,
        block: { height: String(paid?.height) },
      },
    }
  }
  if (state.value === 'none') return
  return {
    from: 'Your app',
    to: 'Payroof',
    line: 'PUT /v1/projects/shop/references/ORDER-42',
    body: { index: 17, destinations: [{ chain: 'eip155:1', address: `${ADDRESS.slice(0, 10)}…` }] },
  }
})

const paths = [
  ['/getting-started', 'Take a first payment', 'From an API token to a verified webhook'],
  ['/webhooks', 'Handle webhooks', 'Check the signature, ignore repeats, decide when an order is paid'],
  ['/http-api', 'Look up a route', 'Every request, response and error code'],
  ['/configuration', 'Run your own server', 'Chains, RPC endpoints, quotas and limits'],
  ['/architecture', 'Judge the design', 'What Payroof knows, what it deletes and what it can never do'],
]
</script>

<template>
  <div class="home">
    <header class="home-hero">
      <h1>Get paid in crypto. Keep the keys.</h1>
      <p>
        Payroof gives each order its own payment address, watches the chain and tells your app with
        a signed webhook. It only knows public keys, so it can see your money but never move it.
      </p>
      <div class="home-actions">
        <a class="home-button primary" :href="withBase('/getting-started')">Take a first payment</a>
        <a class="home-button" :href="withBase('/configuration')">Run a server</a>
      </div>
    </header>

    <section class="home-demo" aria-labelledby="demo">
      <h2 id="demo">Follow one order</h2>
      <p>Play the customer and the chain, and read the messages that Payroof and your app exchange.</p>
      <div class="home-panel order">
        <div class="side">
          <div class="status" aria-live="polite">
            <span class="dot" :class="state" />
            <strong>{{ STATUS[state] }}</strong>
          </div>
          <p>{{ EXPLAIN[state] }}</p>
          <dl>
            <div><dt>Order</dt><dd>ORDER-42</dd></div>
            <div>
              <dt>Address</dt>
              <dd>{{ state === 'none' ? '–' : `${ADDRESS.slice(0, 10)}…${ADDRESS.slice(-6)}` }}</dd>
            </div>
            <div><dt>Confirmations</dt><dd>{{ Math.min(depth, CONFIRMATIONS) }} of {{ CONFIRMATIONS }}</dd></div>
          </dl>
          <ol class="chain" aria-label="Blocks">
            <li v-for="(b, i) in blocks.slice(-4)" :key="`${b.height}-${i}`" :class="{ paid: b.paid, dropped: b.dropped }">
              <span>{{ String(b.height).slice(-4) }}</span>
              <small>{{ b.dropped ? 'replaced' : b.paid ? 'payment' : 'block' }}</small>
            </li>
          </ol>
          <div class="controls">
            <button
              v-for="(a, i) in actions"
              :key="i"
              type="button"
              class="home-button"
              :class="{ primary: i === 0 }"
              @click="a.run"
            >{{ a.label }}</button>
          </div>
        </div>
        <div class="wire">
          <template v-if="message">
            <span class="route">{{ message.from }} → {{ message.to }}</span>
            <code>{{ message.line }}</code>
            <pre>{{ JSON.stringify(message.body, null, 2) }}</pre>
          </template>
          <span v-else class="route">Nothing sent yet</span>
        </div>
      </div>
    </section>

    <section class="home-demo" aria-labelledby="agent">
      <h2 id="agent">Or let your agent do it</h2>
      <p>
        <a :href="withBase('/getting-started#let-your-ai-agent-do-it')">Copy the prompt</a> into your coding
        agent. The same two calls serve a store, a marketplace, an exchange or a game.
      </p>
      <img class="film" :src="animation" width="960" height="520" loading="lazy" alt="An AI agent is asked to accept crypto payments. It reads the guide, asks for access, gets an address per order and listens for the webhook. The same two calls then take payments in a store, a marketplace, an exchange and a game.">
    </section>

    <nav class="home-paths" aria-label="Documentation">
      <h2>Where to next</h2>
      <ul>
        <li v-for="[link, title, text] in paths" :key="link">
          <a :href="withBase(link)"><strong>{{ title }}</strong><span>{{ text }}</span></a>
        </li>
      </ul>
    </nav>
  </div>
</template>

<style scoped>
.order { display: grid; grid-template-columns: 1fr 1fr; }
.side { display: flex; flex-direction: column; gap: 14px; min-height: 392px; padding: 24px; }
.side p { min-height: 48px; color: var(--vp-c-text-2); }
.status { display: flex; align-items: center; gap: 10px; font-size: 18px; }
.dot { width: 10px; height: 10px; border-radius: 50%; background: var(--vp-c-text-3); }
.dot.watching { background: #3b9eff; }
.dot.seen { background: #e5a50a; }
.dot.orphaned { background: #e5484d; }
.dot.confirmed { background: var(--vp-c-brand-1); }
dl { display: grid; gap: 6px; font-size: 14px; }
dl div { display: grid; grid-template-columns: 116px 1fr; }
dt { color: var(--vp-c-text-2); }
dd { font-family: var(--vp-font-family-mono); font-size: 13px; font-variant-numeric: tabular-nums; }
.chain { display: flex; gap: 14px; min-height: 58px; overflow: hidden; }
.chain li {
  position: relative;
  display: grid;
  place-content: center;
  flex: 0 1 72px;
  min-width: 0;
  height: 56px;
  border: 1px solid var(--vp-c-divider);
  border-radius: 8px;
  background: var(--vp-c-bg);
  text-align: center;
  line-height: 1.35;
  animation: mined 0.25s ease-out;
}
.chain li + li::before {
  content: '';
  position: absolute;
  top: 50%;
  right: 100%;
  width: 14px;
  border-top: 1px solid var(--vp-c-text-3);
}
.chain span { font: 600 13px var(--vp-font-family-mono); }
.chain small { font-size: 11px; color: var(--vp-c-text-2); }
.chain .paid { border-color: var(--vp-c-brand-1); background: var(--vp-c-brand-soft); }
.chain .dropped { border-style: dashed; border-color: var(--vp-c-divider); background: none; }
.chain .dropped span { text-decoration: line-through; }
@keyframes mined { from { opacity: 0; transform: translateX(12px); } }
.controls { display: flex; flex-wrap: wrap; gap: 10px; margin-top: auto; }
.wire {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  padding: 24px;
  border-left: 1px solid var(--vp-c-divider);
  background: var(--vp-c-bg-alt);
}
.route { font-size: 14px; color: var(--vp-c-text-2); }
.wire code { overflow-wrap: anywhere; font-size: 13px; font-weight: 600; color: var(--vp-c-brand-1); }
.wire pre { overflow-x: auto; font: 13px/1.65 var(--vp-font-family-mono); }
#agent + p a { color: var(--vp-c-brand-1); text-decoration: underline; text-underline-offset: 3px; }
.film { width: 100%; height: auto; border-radius: 14px; }
@media (max-width: 767px) {
  .order { grid-template-columns: minmax(0, 1fr); }
  .side { min-height: 0; }
  .wire { min-height: 300px; border-top: 1px solid var(--vp-c-divider); border-left: 0; }
}
</style>
