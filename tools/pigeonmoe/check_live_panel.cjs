// Only for check_loopback.py. The temporary certificate and key belong to that local instance.
"use strict";
const { chromium } = require("playwright");
const fs = require("node:fs");
const assert = require("node:assert/strict");

async function check() {
  const origin = "https://panel.example.test:" + process.argv[2];
  const plugins = process.argv[3] || "both";
  assert(["slimefun", "purtmarsarea", "both"].includes(plugins));
  const key = fs.readFileSync("instance/.panel-access-key", "utf8").trim();
  const browser = await chromium.launch({
    headless: true,
    executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH,
    args: ["--no-proxy-server", "--disable-background-networking", "--host-resolver-rules=MAP panel.example.test 127.0.0.1"],
  });
  try {
    const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1280, height: 900 } });
    await context.route("**/*", route => {
      const url = new URL(route.request().url());
      return url.origin === origin && !url.href.includes(key) ? route.continue() : route.abort();
    });
    const page = await context.newPage();
    page.setDefaultTimeout(15000);
    await page.goto(origin);
    await page.fill("#access-key", key);
    await page.click("#submit-key");
    await page.locator("#app").waitFor();
    const cookies = await context.cookies();
    assert(cookies.some(x => x.httpOnly && x.secure && x.sameSite === "Strict"));
    assert(!JSON.stringify(await context.storageState()).includes(key));
    await page.click('a[href="#plugins"]');
    const rows = page.locator("#plugins li");
    const auth = rows.filter({ hasText: "PigeonAuth" });
    await auth.getByText("Service · 0.1.7").waitFor({ timeout: 25000 });
    assert.equal(await rows.count(), plugins === "both" ? 3 : 2);
    assert.equal(await auth.locator("button").count(), 0);
    async function click(id, action, expected) {
      const row = rows.filter({ hasText: id });
      await row.getByRole("button", { name: action, exact: true }).click();
      await page.click("#dialog-ok");
      const output = page.locator("#plugin-output").filter({ hasText: action });
      await output.waitFor();
      assert.match(await output.innerText(), expected);
      console.log("PASS", id, action);
    }
    if (plugins !== "purtmarsarea") {
      await click("slimefun", "查看状态", /磨石|研究/);
      await click("slimefun", "查看版本与附属插件", /26\.4\.1|远古工艺 0\.1/);
      await click("slimefun", "运行配置", /网络上限/);
    }
    if (plugins !== "slimefun") {
      await click("purtmarsarea", "领地状态", /正常/);
      await click("purtmarsarea", "运行配置", /领地上限/);
      await click("purtmarsarea", "拦截计数", /保护拦截/);
      await click("purtmarsarea", "爆炸记录", /爆炸/);
      await click("purtmarsarea", "重载配置", /已载入|已重新加载/);
      await click("purtmarsarea", "领地状态", /正常/);
    }
    await page.setViewportSize({ width: 390, height: 844 });
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    await page.setViewportSize({ width: 1280, height: 900 });
    await page.click("#sign-out");
    await page.locator("#key-login").waitFor();
    assert.equal((await context.cookies()).length, 0);
    console.log("PASS local HTTPS reverse proxy, secure session, phone viewport, logout");
  } finally {
    await browser.close();
  }
}

check().catch(error => {
  console.error(error.name, String(error.message).replace(/[a-f0-9]{32,}/ig, "[redacted]"));
  process.exitCode = 1;
});
