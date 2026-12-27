// node tools/pigeonmoe/test_panel.cjs /path/to/horizon_server-<lib-test-hash> [panel-plugins]
// Requires Playwright, Chromium and openssl. Only a local Rust test fixture is started.
"use strict";
const assert = require("node:assert/strict");
const { execFileSync, spawn } = require("node:child_process");
const { once } = require("node:events");
const fs = require("node:fs");
const http = require("node:http");
const https = require("node:https");
const net = require("node:net");
const path = require("node:path");
const os = require("node:os");
const { createInterface } = require("node:readline");
const { chromium } = require("playwright");

async function check() {
  const test = fs.realpathSync(process.argv[2]);
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "panel-smoke-"));
  const errors = [];
  let fixture, runner, browser, proxy, control, passed = false;
  try {
    // Exercise the real panel API and command routing. Only the engine's control
    // socket is simulated. Optionally run against the three distribution cards.
    for (const id of ["pigeonauth", "slimefun", "purtmarsarea"]) {
      const file = id + ".toml";
      const title = id === "pigeonauth" ? "PigeonAuth" : id;
      const action = id === "pigeonauth" ? "" :
        '\n[[actions]]\nid="status"\nlabel="Status"\ncommand="' + id + ' status"\n';
      if (process.argv[3]) fs.copyFileSync(path.join(process.argv[3], file), path.join(root, file));
      else fs.writeFileSync(path.join(root, file), 'title="' + title + '"' + action);
    }
    const commands = [];
    let authVersion = "";
    control = net.createServer((socket) => {
      let authenticated = false;
      const reader = createInterface({ input: socket });
      reader.on("line", (line) => {
        const send = (obj) => socket.write(JSON.stringify(obj) + "\n");
        if (!authenticated) {
          authenticated = line === "auth panel-test";
          return send({ ok: authenticated });
        }
        if (line === "server-status") return send({ players: [] });
        if (line === "server-mods") return send({ mods: [
          { id: "slimefun", version: "test-sf" },
          { id: "purtmarsarea", version: "test-pa" },
          { id: "pigeonauth", version: authVersion },
        ] });
        commands.push(line);
        send({ output: ["Fixture result " + line] });
      });
    });
    control.listen(0, "127.0.0.1");
    await once(control, "listening");
    execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-nodes",
      "-subj", "/CN=localhost", "-days", "1", "-keyout", "key.pem", "-out", "cert.pem"],
      { cwd: root, stdio: "ignore" });
    proxy = https.createServer({
      cert: fs.readFileSync(path.join(root, "cert.pem")),
      key: fs.readFileSync(path.join(root, "key.pem")),
    }, (req, res) => {
      if (!fixture) return res.writeHead(503).end();
      const upstream = http.request({
        hostname: "127.0.0.1", port: fixture.port, method: req.method, headers: req.headers, path: req.url,
      }, (reply) => {
        res.writeHead(reply.statusCode, reply.headers);
        reply.pipe(res);
      });
      upstream.on("error", () => res.destroy());
      req.pipe(upstream);
    });
    proxy.listen(0, "127.0.0.1");
    await once(proxy, "listening");
    const origin = "https://localhost:" + proxy.address().port;
    runner = spawn(test, ["--exact", "panel::tests::isolated_browser_fixture", "--ignored", "--nocapture"], {
      cwd: root,
      env: { ...process.env, TMPDIR: root, HORIZON_TEST_PANEL_ORIGIN: origin,
        HORIZON_TEST_PANEL_CONTROL: String(control.address().port) },
      stdio: ["pipe", "pipe", "inherit"], timeout: 60000,
    });
    const stdout = createInterface({ input: runner.stdout });
    for await (const line of stdout) {
      if (line.startsWith("PANEL_FIXTURE ")) {
        fixture = JSON.parse(line.slice("PANEL_FIXTURE ".length));
        break;
      }
    }
    assert(fixture, "expected a temporary panel from the Rust lib test");
    browser = await chromium.launch({
      executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH || undefined,
      headless: true, args: ["--no-proxy-server", "--disable-background-networking"],
    });
    const context = await browser.newContext({ ignoreHTTPSErrors: true });
    const local = new URL(fixture.link).origin;
    await context.route("**/*", (route) => {
      const url = route.request().url();
      if (![origin, local].includes(new URL(url).origin) || url.includes(fixture.key)) {
        errors.push("unexpected request destination or credential in URL");
        return route.abort();
      }
      return route.continue();
    });
    const page = await context.newPage();
    page.setDefaultTimeout(7000);
    page.on("pageerror", (e) => errors.push(e.name));
    const visible = (id) => page.locator("#" + id).waitFor({ state: "visible" });
    await page.goto(origin);
    await visible("key-login");
    assert(await page.locator("#link-help").isHidden());
    await page.fill("#access-key", "an-invalid-key");
    await page.click("#submit-key");
    await visible("login-error");
    assert.equal(await page.inputValue("#access-key"), "");
    assert(await page.locator("#app").isHidden());
    await page.fill("#access-key", fixture.key);
    await page.click("#submit-key");
    await visible("app");
    const cookies = await context.cookies(origin);
    assert.equal(cookies.length, 1);
    const [cookie] = cookies;
    assert(cookie.name === "__Host-horizon_panel" && cookie.httpOnly && cookie.secure && cookie.sameSite === "Strict");
    assert(await page.evaluate(() => !document.cookie && !sessionStorage.getItem("horizon-session")));
    assert(!JSON.stringify(await context.storageState()).includes(fixture.key));
    await page.reload();
    await visible("app");
    await page.click('a[href="#plugins"]');
    const rows = page.locator("#plugins li");
    const service = rows.filter({ hasText: "PigeonAuth" });
    await service.getByText("Service status unavailable").waitFor();
    assert.equal(await rows.count(), 3);
    assert.equal(await service.locator("button").count(), 0);
    authVersion = "0.1.7";
    await service.getByText("Service · 0.1.7").waitFor({ timeout: 12000 });
    for (const [version, id] of [["test-sf", "slimefun"], ["test-pa", "purtmarsarea"]]) {
      const status = rows.filter({ hasText: version }).locator("button").first();
      await status.click();
      await visible("dialog-ok");
      const before = commands.length;
      await page.keyboard.press("Escape");
      await page.locator("#dialog").waitFor({ state: "hidden" });
      assert.equal(commands.length, before);
      let release;
      const hold = new Promise((resolve) => { release = resolve; });
      await page.route("**/api/v1/panel/plugins/action", async (request) => {
        await hold;
        await request.continue();
      }, { times: 1 });
      await status.click();
      await page.click("#dialog-ok");
      try {
        await page.locator('#plugins[aria-busy="true"]').waitFor();
        assert.equal(await rows.locator("button:enabled").count(), 0);
        assert.equal(await page.locator("#plugin-output").textContent(), "");
      } finally {
        release();
      }
      await page.locator("#plugin-output").filter({ hasText: "Fixture result console " + id + " status" }).waitFor();
      assert(await status.isEnabled());
      assert.equal(commands.length, before + 1);
      assert.equal(commands.at(-1), "console " + id + " status");
    }
    assert.deepEqual(commands, ["console slimefun status", "console purtmarsarea status"]);
    await page.click("#sign-out");
    await visible("key-login");
    assert.equal((await context.cookies(origin)).length, 0);
    await page.reload();
    await visible("key-login");
    await page.goto(local);
    await visible("link-help");
    assert(await page.locator("#key-login").isHidden());
    await page.goto(fixture.link);
    await visible("app");
    assert.equal(page.url(), local + "/");
    assert.equal((await context.cookies(local)).length, 0);
    await page.reload();
    await visible("app");
    await page.click("#sign-out");
    await visible("link-help");
    const spent = await page.goto(fixture.link);
    assert.equal(spent.status(), 403);
    assert.deepEqual(errors, []);
    passed = true;
  } finally {
    if (browser) await browser.close();
    if (runner && runner.exitCode === null) {
      const exited = once(runner, "exit");
      runner.stdin.end(passed ? "passed\n" : "failed\n");
      const [code] = await exited;
      if (passed) assert.equal(code, 0);
    }
    if (proxy) { proxy.closeAllConnections(); proxy.close(); }
    if (control) control.close();
    fs.rmSync(root, { recursive: true, force: true });
  }
  console.log("PASS headless Chromium: HTTPS login, secure cookie, service status, plugin actions, reload, logout, private session and spent link");
}
check().catch((e) => {
  // Browser errors may include a one-time URL. Never emit it.
  console.error(e.name, String(e.message).replace(/code=[^&\s"]+/g, "code=(hidden)"));
  process.exitCode = 1;
});
