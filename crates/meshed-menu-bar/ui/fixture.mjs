export const title = "mesh"
export const model = {
  scheduled: true, connected: true, aggregate: "Synchronized", attentionCount: 0,
  repositories: ["Brain", "Agents"].map(name => ({
    name, key: name, state: "Synchronized", enabledCount: 2, oldestVerifiedAtMs: 1800000000000, oldestDeliveredAtMs: 1800000000000,
    destinations: ["origin", "mirror"].map(key => ({
      name: key, key, outcome: "Synchronized", enabled: true, verifiedAtMs: 1800000000000, deliveredAtMs: 1800000000000,
    })),
  })),
}
export const stale = {
  ...model, connected: false, aggregate: "Unavailable",
  repositories: model.repositories.map(repo => ({
    ...repo, stale: true, destinations: repo.destinations.map(dest => ({ ...dest, stale: true })),
  })),
}

export async function exerciseUpdates(page, send, assert) {
  const rows = page.locator(".row")
  await rows.first().press("End")
  assert.ok(await rows.last().evaluate(el => el === document.activeElement))
  await page.keyboard.press("Home")
  assert.ok(await rows.first().evaluate(el => el === document.activeElement))
  await page.addStyleTag({ content: "main { overflow-anchor: none; }" })
  const repositories = Array.from({ length: 18 }, (_, index) => ({
    ...model.repositories[0], key: String(index),
    name: index === 0 ? "long-repository-name".repeat(12) : "Project " + index,
  }))
  await send({ ...model, repositories }, "5", "opened")
  const trigger = page.getByRole("button", { name: /^Project 9 / })
  await trigger.click()
  const top = (await trigger.boundingBox()).y
  await send({ ...model, repositories: repositories.slice(2) }, "6")
  assert.ok(Math.abs((await trigger.boundingBox()).y - top) <= 1)
  assert.equal(await trigger.getAttribute("aria-expanded"), "true")
  await send({ ...model, repositories: repositories.slice(2).filter(repo => repo.key !== "9") }, "7")
  assert.equal(await page.evaluate(() => document.activeElement.closest("[data-repo]")?.dataset.repo), "10")
  await send({ ...model, repositories: [] }, "8")
  assert.equal(await page.evaluate(() => document.activeElement.tagName), "MAIN")
  assert.ok(await page.getByText("No repositories").isVisible())
}
