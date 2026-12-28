'use strict'
// The demo is an illustration: nothing is sent, and the address is made up and shown
// shortened so that nobody can pay it.
const CONFIRMATIONS = 12
const BLOCK_MS = 260

const $ = (id) => document.getElementById(id)
const [form, order, address, pay, status, lamps] = ['demo', 'order', 'address', 'pay', 'status', 'lamps'].map($)
let timer = 0

for (let i = 0; i < CONFIRMATIONS; i++) {
  const x = 16 + (688 * (i + 0.5)) / CONFIRMATIONS
  const lamp = document.createElementNS('http://www.w3.org/2000/svg', 'circle')
  lamp.setAttribute('cx', x)
  lamp.setAttribute('cy', 18 + (Math.abs(x - 360) * 120) / 344)
  lamp.setAttribute('r', 7)
  lamps.append(lamp)
}

function light(count) {
  ;[...lamps.children].forEach((lamp, i) => lamp.classList.toggle('lit', i < count))
}

function example(name) {
  let hash = 0x811c9dc5
  const digits = Array.from({ length: 8 }, (_, i) => {
    for (const c of name + i) hash = Math.imul(hash ^ c.codePointAt(0), 0x01000193) >>> 0
    return (hash >>> 24 & 15).toString(16)
  }).join('')
  return `0x${digits.slice(0, 4)}…${digits.slice(4)}`
}

function reset() {
  clearInterval(timer)
  light(0)
  const name = order.value.trim()
  address.value = name ? example(name) : ''
  pay.disabled = !name
  pay.textContent = 'Pay it'
  status.textContent = name ? 'Waiting for a payment to this address.' : 'Name an order to get its address.'
}

form.addEventListener('submit', (event) => {
  event.preventDefault()
  if (!order.value.trim()) return
  reset()
  pay.disabled = true
  let depth = 1
  light(depth)
  status.textContent = 'Seen in a block. Your app hears “seen”.'
  timer = setInterval(() => {
    light(++depth)
    if (depth < CONFIRMATIONS) return
    clearInterval(timer)
    pay.disabled = false
    pay.textContent = 'Again'
    status.textContent = `${CONFIRMATIONS} blocks deep. Your app hears “confirmed” and delivers ${order.value.trim()}.`
  }, BLOCK_MS)
})
order.addEventListener('input', reset)

reset()
form.hidden = false

const copy = $('copy')
copy.addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText($('prompt').textContent)
    copy.textContent = 'Copied'
  } catch {
    // No clipboard access: select the text, ready to be copied by hand.
    getSelection().selectAllChildren($('prompt'))
    copy.textContent = 'Selected'
  }
  setTimeout(() => (copy.textContent = 'Copy'), 2000)
})
copy.hidden = false
