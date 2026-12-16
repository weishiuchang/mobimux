// Takes the README's screenshots from make.sh's scene: node shoot.mjs <url> <setup code> <out dir>.
const [url, code, out] = process.argv.slice(2);
const { chromium } = await import(process.env.PLAYWRIGHT ?? "playwright-core");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const browser = await chromium.launch({ executablePath: process.env.CHROME ?? "/usr/bin/google-chrome", headless: true });
const ctx = await browser.newContext({ viewport: { width: 412, height: 860 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, colorScheme: "light" });
// The machine's real name stays out of the pictures: replaced on the page just before each one
// (what mobimux sends is sealed, so it cannot be changed on the way).
const { execSync } = await import("node:child_process");
const names = [...new Set([execSync("hostname -f").toString().trim(), (await import("node:os")).hostname()])].filter(Boolean);
async function shot(path) {
  await page.evaluate((names) => {
    const walk = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    for (let n = walk.nextNode(); n; n = walk.nextNode()) {
      for (const name of names) n.nodeValue = n.nodeValue.replaceAll(name, "workstation");
    }
  }, names.sort((a, b) => b.length - a.length));
  await page.screenshot({ path });
}
// Tool calls shown, so the chat shows how they fold.
await ctx.addInitScript(() => {
  localStorage.setItem("mobimux.sort", "status");
  localStorage.setItem("mobimux.chatView", JSON.stringify({ thinking: true, tools: true, notes: false, footer: true }));
});
const page = await ctx.newPage();
// A passkey from a virtual authenticator, with the setup code.
const cdp = await ctx.newCDPSession(page);
await cdp.send("WebAuthn.enable");
await cdp.send("WebAuthn.addVirtualAuthenticator", { options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true } });
await page.goto(`${url}/`);
await page.locator(".lock-code").fill(code);
await page.getByRole("button", { name: "Create passkey" }).click();
await page.locator(".lock-screen").waitFor({ state: "detached", timeout: 10000 });
await sleep(2500);
await page.getByText("Got it").click().catch(() => {});
// The garden reply was read earlier: open it once so it is not bold.
await page.locator(".row", { hasText: "garden" }).first().click();
await sleep(2000);
await page.goto(`${url}/#/`);
await sleep(3000);
// A nested agent's work belongs to that nested agent, not its primary or a sibling pane.
const nested = page.locator(".pane-nest").filter({ hasText: "release:1.0" }).first();
await nested.getByRole("button", { name: /Subprocesses/ }).click();
const tool = nested.locator(".row.sub.process.k-tool", { hasText: "sleep" });
await tool.waitFor();
const owner = await tool.evaluate((el) => el.closest(".agent-group")?.querySelector(":scope > .swipe > .row .row-title")?.textContent);
if (owner !== "release:1.0") throw new Error(`Nested tool belongs to ${owner ?? "no agent"}`);
await page.locator(".tree").evaluate((el) => { el.scrollTop = 0; });
await shot(`${out}/home.png`);
await page.locator(".row", { hasText: "config-parser" }).first().click();
await sleep(2500);
// From the prompt down.
await page.getByRole("button", { name: "Your previous prompt" }).click();
await sleep(1500);
await shot(`${out}/chat.png`);
await browser.close();
console.log(`wrote ${out}/home.png and ${out}/chat.png`);
