// Takes the README's screenshots from make.sh's scene: node shoot.mjs <url> <setup code> <out dir>.
const [url, code, out] = process.argv.slice(2);
const { chromium } = await import(process.env.PLAYWRIGHT ?? "playwright-core");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const browser = await chromium.launch({ executablePath: process.env.CHROME ?? "/usr/bin/google-chrome", headless: true });
const ctx = await browser.newContext({ viewport: { width: 412, height: 860 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true });
// The machine's real name stays out of the pictures.
await ctx.routeWebSocket(/\/ws/, (ws) => {
  const server = ws.connectToServer();
  server.onMessage((m) => ws.send(typeof m === "string" ? m.replaceAll(/"host":"[^"]*"/g, '"host":"workstation"') : m));
});
await ctx.addInitScript(() => localStorage.setItem("mobimux.sort", "status"));
const page = await ctx.newPage();
// A passkey from a virtual authenticator, with the setup code.
const cdp = await ctx.newCDPSession(page);
await cdp.send("WebAuthn.enable");
await cdp.send("WebAuthn.addVirtualAuthenticator", { options: { protocol: "ctap2", transport: "internal", hasResidentKey: true, hasUserVerification: true, isUserVerified: true, automaticPresenceSimulation: true } });
await page.goto(`${url}/`);
await page.locator(".lock-code").fill(code);
await page.getByText("Create passkey").click();
await page.locator(".lock-screen").waitFor({ state: "detached", timeout: 10000 });
await sleep(2500);
await page.getByText("Got it").click().catch(() => {});
// The garden reply was read earlier: open it once so it is not bold.
await page.locator(".row", { hasText: "garden" }).first().click();
await sleep(2000);
await page.goto(`${url}/#/`);
await sleep(3000);
await page.screenshot({ path: `${out}/home.png` });
await page.locator(".row", { hasText: "config-parser" }).first().click();
await sleep(2500);
// From the prompt down.
await page.getByRole("button", { name: "Your previous prompt" }).click();
await sleep(1500);
await page.screenshot({ path: `${out}/chat.png` });
await browser.close();
console.log(`wrote ${out}/home.png and ${out}/chat.png`);
