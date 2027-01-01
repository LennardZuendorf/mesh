// Exercise the built WebView with deterministic native events. No running service required.
import assert from "node:assert/strict"
import { existsSync } from "node:fs"
import { test } from "node:test"
import { chromium } from "playwright-core"
import { preview } from "vite"
import { title, model, stale, exerciseUpdates } from "./fixture.mjs"

test("menu panel contract v1", async t => {
  const server = await preview({ preview: { host: "127.0.0.1", port: 0 } })
  t.after(() => server.close())
  const executablePath = process.env.CHROME_BIN || ["/usr/bin/chromium", "/usr/bin/google-chrome",
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"].find(p => existsSync(p))
  const browser = await chromium.launch({ executablePath })
  t.after(() => browser.close())
  const page = await browser.newPage({ reducedMotion: "reduce", viewport: { width: 416, height: 360 } })
  page.setDefaultTimeout(5000)
  const errors = []
  page.on("pageerror", e => errors.push(e.message))
  await page.clock.setFixedTime(1800000000000)
  await page.addInitScript(() => {
    window.calls = []
    window.__TAURI__ = { core: {
      Channel: class { constructor(handler) { this.onmessage = handler } },
      async invoke(command, args) {
        window.calls.push(command)
        if (command === "subscribe_status") window.channel = args.channel
        if (command === "config_availability") return "hidden"
      },
    } }
  })
  await page.goto(server.resolvedUrls.local[0])
  await page.waitForFunction(() => window.channel)
  const send = async (model, revision, type = "status") => {
    await page.evaluate(event => window.channel.onmessage(event), { model, revision, type })
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))))
  }
  await send(model, "1", "opened")
  const quit = page.getByRole("button", { name: "Quit " + title })
  const health = page.locator(".health")
  assert.equal(await health.getAttribute("data-tone"), "success")
  assert.equal(await page.evaluate(() => document.activeElement.tagName), "MAIN")
  assert.ok(await page.evaluate(() => window.calls.includes("fit_status")))
  assert.equal(await page.locator("header img").evaluate(async img => {
    await img.decode()
    const canvas = document.createElement("canvas")
    canvas.width = canvas.height = 34
    const ctx = canvas.getContext("2d")
    ctx.drawImage(img, 0, 0, 34, 34)
    const pixels = ctx.getImageData(0, 0, 34, 34).data
    const rows = new Set(), cols = new Set()
    for (let i = 0; i < 34 * 34; i++) {
      if (pixels[4*i+3] >= 128) { rows.add(Math.floor(i/34)); cols.add(i%34) }
    }
    return Math.min(rows.size, cols.size) >= 32
  }), true, "header tile must paint at least 32 × 32")
  const row = page.locator(".row").first()
  const chevron = row.locator(":scope > svg").last()
  const rotation = () => chevron.evaluate(el => getComputedStyle(el).rotate)
  const closed = await rotation()
  await row.press("Space")
  await page.waitForFunction(() => getComputedStyle(document.querySelector(".row > svg:last-child")).rotate === "180deg")
  assert.notEqual(await rotation(), closed)
  await row.press("Enter")
  assert.equal(await row.getAttribute("aria-expanded"), "false")
  await row.click()
  await page.mouse.move(0, 0)
  await send(model, "2")
  assert.equal(await row.getAttribute("aria-expanded"), "true")
  assert.ok(await row.evaluate(node => node === document.activeElement))
  for (const width of [416, 380, 320]) {
    await page.setViewportSize({ width, height: 360 })
    assert.deepEqual(await page.evaluate(() => {
      const bad = []
      for (const el of document.querySelectorAll("header, footer, main, .stack, .actions, .row, .summary")) {
        if (el.scrollWidth > el.clientWidth + 1) bad.push(el.className || el.tagName)
      }
      return bad
    }), [], "no horizontal overflow at " + width)
    assert.ok((await quit.boundingBox()).height >= 32)
    assert.ok((await health.boundingBox()).height <= 20, "healthy status fits one line")
    assert.equal((await page.locator("header img").boundingBox()).x, 12)
    if (process.env.CAPTURE_DIR) await page.screenshot({ path: process.env.CAPTURE_DIR + "/" + title + width + ".png" })
  }
  await send(stale, "3")
  await send(model, "2")
  assert.notEqual(await health.getAttribute("data-tone"), "success")
  assert.equal(await page.locator(".row").getByText(/✓/).count(), 0)
  await send(model, "4", "opened")
  assert.equal(await page.locator("main").evaluate(el => el.scrollTop), 0)
  await exerciseUpdates(page, send, assert)
  await page.setViewportSize({ width: 320, height: 140 })
  await quit.focus()
  await quit.scrollIntoViewIfNeeded()
  const box = await quit.boundingBox()
  assert.ok(box.y >= 0 && box.y + box.height <= 141, "footer reachable on a short display")
  await page.keyboard.press("Escape")
  assert.ok(await page.evaluate(() => window.calls.includes("dismiss_status")))
  await quit.click()
  assert.ok(await page.evaluate(() => window.calls.some(c => c.startsWith("quit_"))))
  // Normalize only the slots so both production shells exercise identical content.
  await page.setViewportSize({ width: 416, height: 360 })
  const geometry = await page.evaluate(() => {
    document.querySelector("h1").textContent = "Status"
    document.querySelector("header small").textContent = "Updated just now"
    const badge = document.querySelector(".health")
    badge.textContent = "Ready"
    badge.dataset.tone = "success"
    document.querySelector(".actions")?.remove()
    document.querySelector(".quit").textContent = "Quit"
    document.querySelector(".quit-note").textContent = "Background work continues."
    document.querySelector(".feedback").replaceChildren()
    const stack = document.querySelector(".stack")
    const card = document.querySelector('[data-slot="card"]')
    card.className = "flex flex-col border rounded-xl"
    card.replaceChildren("A single row")
    stack.replaceChildren(card)
    return ["header", "header img", "main", '[data-slot="card"]', "footer"].map(selector => {
      const { x, y, width, height } = document.querySelector(selector).getBoundingClientRect()
      return [x, y, width, height].map(Math.round)
    })
  })
  const expected = [[0, 0, 416, 61], [12, 13, 34, 34], [0, 61, 416, 228],
    [8, 69, 400, 20], [0, 288, 416, 72]]
  geometry.forEach((rect, i) => rect.forEach((value, j) => {
    assert.ok(Math.abs(value - expected[i][j]) <= 1, JSON.stringify(geometry))
  }))
  assert.deepEqual(errors, [])
})
