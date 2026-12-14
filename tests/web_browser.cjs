'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const http = require('node:http');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const readline = require('node:readline');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { chromium, devices } = require(process.env.PLUTO_PLAYWRIGHT || 'playwright-core');

const root = path.resolve(__dirname, '..');
const children = [];
const tcpSockets = new Set();

async function ready(check, label) {
  for (let i = 0; i < 80; i++) {
    if (await check()) return;
    await new Promise(resolve => setTimeout(resolve, 125));
  }
  throw Error('Timed out waiting for ' + label);
}
function child(command, args) {
  const process = spawn(command, args, { cwd: root, stdio: ['ignore', 'pipe', 'inherit'] });
  children.push(process);
  return process;
}
function httpUnix(socket, options, body) {
  return new Promise((resolve, reject) => {
    const req = http.request({ socketPath: socket, ...options }, res => {
      let text = '';
      res.setEncoding('utf8');
      res.on('data', chunk => text += chunk);
      res.on('end', () => resolve([res.statusCode, text]));
    });
    req.on('error', reject);
    req.end(body);
  });
}
async function run() {
  const temp = await fs.mkdtemp(path.join(os.tmpdir(), 'pluto-web-'));
  const api = path.join(temp, 'api.sock');
  const web = path.join(temp, 'web.sock');
  let browser, forward;
  try {
    let { PLUTO_TEST_URL: base } = process.env;
    if (!base) {
      const model = child('python3', ['tests/fixture.py', 'http']);
      const [modelPort] = await once(readline.createInterface({ input: model.stdout }), 'line');
      await fs.writeFile(path.join(temp, 'tools.toml'), `
  [models]
  mode = "open_ai_compatible"
  [models.openai]
  url = "http://127.0.0.1:${modelPort}/v1"
  name = "web-ui-fixture"
  context_limit = 32768
  [mcp.fixture]
  transport = "http"
  url = "http://127.0.0.1:${modelPort}/mcp"
  [mcp.alternate]
  transport = "http"
  url = "http://127.0.0.1:${modelPort}/mcp"
  [skills.review-notes]
  description = "Review notes"
  path = ${JSON.stringify(path.join(root, 'tests/test-notes/SKILL.md'))}
  [skills.review-sort]
  description = "Review sort"
  path = ${JSON.stringify(path.join(root, 'tests/test-sort/SKILL.md'))}
  `);
      child(process.env.PLUTO_TEST_BINARY || './target/debug/pluto', ['--vm-service', temp, api, web]);
      await ready(() => fs.stat(web).then(() => true, () => false), 'web socket');
      assert.equal((await fs.stat(api)).mode & 0o777, 0o600);
      assert.equal((await fs.stat(web)).mode & 0o777, 0o600);
      const originTail = 'https://pluto.example.ts.net';
      for (const [headers, expected] of [
        [{ Host: 'untrusted.example' }, 403],
        [{ Host: 'pluto.example.ts.net' }, 403],
        [{ Host: 'pluto.example.ts.net', 'Tailscale-User-Login': 'tester@example.test' }, 200],
        [{ Host: 'pluto.example.ts.net', 'Tailscale-User-Login': 'tester@example.test', Origin: originTail, 'Sec-Fetch-Site': 'cross-site' }, 403],
      ]) assert.equal((await httpUnix(web, { headers, path: '/' }))[0], expected);

      const postBody = JSON.stringify({ type: 'history' });
      const post = { path: '/api/action', method: 'POST' };
      const headers = { Host: 'localhost:18094', 'Content-Type': 'application/json' };
      assert.equal((await httpUnix(web, { ...post, headers }, postBody))[0], 403);
      assert.equal((await httpUnix(web, { ...post, headers: { ...headers, Origin: 'https://untrusted.example' } }, postBody))[0], 403);
      assert.equal((await httpUnix(web, { ...post, headers: { ...headers, Origin: 'http://localhost:18094' } }, JSON.stringify({ type: 'clear_long_term_memory' })))[0], 403);
      assert.equal((await httpUnix(web, { ...post, headers: { ...headers, Origin: 'http://localhost:18094' } }, postBody))[0], 200);
      assert.equal((await httpUnix(web, { path: '/api/turn', headers: { Host: 'localhost:18094' } }))[0], 403);

      forward = net.createServer(client => {
        const guest = net.connect(web);
        for (const stream of [client, guest]) tcpSockets.add(stream);
        for (const [stream, peer] of [[client, guest], [guest, client]]) {
          stream.on('error', () => peer.destroy());
          stream.on('close', () => { tcpSockets.delete(stream); peer.destroy(); });
        }
        client.pipe(guest); guest.pipe(client);
      });
      forward.listen(0, '127.0.0.1');
      await once(forward, 'listening');
      base = 'http://127.0.0.1:' + forward.address().port;
    }
    browser = await chromium.launch({ executablePath: process.env.PLUTO_CHROMIUM || undefined, args: ['--no-sandbox'] });
    const desktop = await browser.newContext({ viewport: { width: 1400, height: 900 }, timezoneId: 'Europe/Berlin' });
    const mobile = await browser.newContext({ ...devices['iPhone 13'], defaultBrowserType: 'chromium', timezoneId: 'Europe/Berlin' });
    const wide = await desktop.newPage();
    const narrow = await mobile.newPage();
    const errors = [];
    for (const page of [wide, narrow]) page.on('pageerror', error => errors.push(error.message));
    // macOS lacks the Linux guest's /proc counters. Exercise the chart UI
    // using a deterministic time series only when explicitly requested.
    if (process.env.PLUTO_TEST_METRICS === 'fixture') {
      for (const page of [wide, narrow]) {
        let sample = 0;
        await page.route('**/api/status', route => route.fulfill({ json: {
          cpu_percent: [12, 31, 23, 39, 19][sample++ % 5],
          ram_used: 1200000000, ram_total: 2147483648,
          storage_used: 1400000000, storage_total: 4294967296,
        }}));
      }
    }
    const capture = async (page, name) => {
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true, name);
      if (process.env.PLUTO_WEB_SCREENSHOT_DIR) {
        await fs.mkdir(process.env.PLUTO_WEB_SCREENSHOT_DIR, { recursive: true });
        await page.screenshot({path: path.join(process.env.PLUTO_WEB_SCREENSHOT_DIR, name+'.png'), scale:'css', animations:'disabled'});
      }
    };
    await Promise.all([wide.goto(base), narrow.goto(base)]);
    await wide.getByRole('heading', { name: 'New chat' }).waitFor();
    await ready(() => wide.locator('.brand img').evaluate(image => image.naturalWidth === 1254), 'original Pluto icon');
    assert.equal(await narrow.locator('.mobile-nav').isVisible(), true);
    assert.equal(await wide.locator('.desktop-nav').isVisible(), true);
    assert.equal(await narrow.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    await narrow.getByRole('button', { name: 'Show conversations' }).click();
    await narrow.getByRole('button', { name: 'New chat' }).click();
    assert.equal(await narrow.locator('aside').isVisible(), false);

    const resize = wide.getByRole('separator', { name: 'Resize sidebar' });
    const first = Number(await resize.getAttribute('aria-valuenow'));
    await resize.focus();
    await resize.press('ArrowRight');
    assert.equal(Number(await resize.getAttribute('aria-valuenow')), first + 16);
    const handle = await resize.boundingBox();
    await wide.mouse.move(handle.x + 3, 300);
    await wide.mouse.down();
    await wide.mouse.move(first + 65, 300);
    await wide.mouse.up();
    assert.equal(Number(await resize.getAttribute('aria-valuenow')), first + 65);
    await wide.reload();
    assert.equal(Number(await resize.getAttribute('aria-valuenow')), first + 65);
    assert.equal(await narrow.getByRole('separator', { name: 'Resize sidebar' }).isVisible(), false);
    await require('./web_picker.cjs')(narrow);
    await narrow.getByRole('textbox', { name: 'Message Pluto' }).fill('**Draft** <script>alert(1)</script>');
    await narrow.getByRole('button', { name: 'Preview', exact: true }).click();
    assert.equal(await narrow.locator('#draft-preview strong').textContent(), 'Draft');
    assert.match(await narrow.locator('#draft-preview').textContent(), /<script>/);
    assert.equal(await narrow.locator('#draft-preview script').count(), 0);
    await narrow.getByRole('button', { name: 'Write', exact: true }).click();
    assert.equal(await narrow.getByRole('textbox', { name: 'Message Pluto' }).inputValue(), '**Draft** <script>alert(1)</script>');

    await narrow.getByRole('textbox', { name: 'Message Pluto' }).fill('Decline this');
    await narrow.getByRole('button', { name: 'Send' }).click();
    await narrow.getByRole('heading', { name: 'Tool approval required' }).waitFor();
    await narrow.getByRole('button', { name: 'Decline' }).click();
    await narrow.getByText('Declined without running').waitFor();
    await wide.reload();
    await wide.getByText('Declined without running').waitFor();

    await wide.getByRole('button', { name: 'New chat' }).click();
    await wide.getByRole('textbox', { name: 'Message Pluto' }).fill('Approve lookup');
    await wide.getByRole('button', { name: 'Send' }).click();
    await wide.getByRole('heading', { name: 'Tool approval required' }).waitFor();
    await wide.locator('#transcript > .message.user + .turn-activity').waitFor();
    await wide.getByRole('button', { name: 'Run once' }).click();
    await wide.getByText('Lookup approved and completed').waitFor();

    await narrow.getByRole('textbox', { name: 'Message Pluto' }).fill('Disconnect at approval');
    await narrow.getByRole('button', { name: 'Send' }).click();
    await narrow.getByRole('heading', { name: 'Tool approval required' }).waitFor();
    await narrow.getByRole('button', { name: 'Disconnect' }).click();
    await narrow.getByText('Connection closed. Check saved chat history before resending.').waitFor();
    await narrow.getByRole('button', { name: 'VM Status' }).click();
    await narrow.getByRole('dialog', { name: 'VM Status' }).waitFor();
    await ready(async () => /%/.test(await narrow.locator('#cpu-value').textContent()), 'live CPU sample');
    assert.match(await narrow.locator('#ram-value').textContent(), /GiB/);
    await ready(async () => /L/.test(await narrow.locator('#cpu-chart path').getAttribute('d') || ''), 'CPU history line');
    assert.match(await narrow.locator('#ram-chart path').getAttribute('d'), /L/);
    await capture(narrow, 'Status');
    await narrow.getByRole('button', { name: 'Close' }).click();

    await ready(async () => /%/.test(await narrow.locator('#top-storage').textContent()), 'storage status in top bar');
    await ready(async () => /L/.test(await narrow.locator('#mini-storage path').getAttribute('d') || ''), 'storage history in top bar');
    assert.match(await narrow.locator('#storage-value').textContent(), /GiB/);
    await wide.getByRole('button', { name: 'New chat' }).click();
    await wide.locator('#chat-model-name').getByText('web-ui-fixture', { exact: true }).waitFor();
    assert.equal(await wide.locator('#chat-context-meter').isVisible(), false);
    await wide.locator('#chat-picker-button').click();
    const picker = wide.locator('#chat-picker-dialog');
    await picker.getByRole('checkbox', { name: 'review-notes' }).check();
    await picker.getByRole('checkbox', { name: 'review-sort' }).check();
    await picker.getByRole('button', { name: 'Done' }).click();
    await wide.locator('#chat-picker-tools').click();
    await picker.locator('label').filter({ hasText: 'alternate' }).locator('input').check();
    await picker.locator('label').filter({ hasText: 'fixture' }).locator('input').check();
    await picker.getByRole('button', { name: 'Done' }).click();
    assert.equal(await wide.locator('#chat-picker-button').getAttribute('data-selected-count'), '2');
    assert.equal(await wide.locator('#chat-picker-tools').getAttribute('data-selected-count'), '2');
    await wide.getByRole('textbox', { name: 'Message Pluto' }).fill('Review the workspace');
    await wide.getByRole('button', { name: 'Send' }).click();
    await wide.getByRole('heading', { name: 'Tool approval required' }).waitFor();
    await wide.getByRole('button', { name: 'Run once' }).click();
    await wide.getByRole('heading', { name: 'Workspace check-in' }).waitFor();
    assert.match(await wide.locator('#chat-context-label').textContent(), /8,200 \/ 32,768/);
    const meter = wide.locator('#chat-context-meter');
    assert.equal(await meter.isVisible(), true);
    assert.ok(Math.abs(Number(await meter.getAttribute('value')) - 25.0244) < 0.1);
    assert.equal(await wide.locator('#chat-picker-button').getAttribute('data-selected-count'), '0');
    assert.equal(await wide.locator('#chat-picker-tools').getAttribute('data-selected-count'), '0');
    const activity = wide.locator('.turn-activity').last();
    await wide.locator('#transcript > .message.user + .turn-activity + .message.assistant').waitFor();
    assert.equal(await activity.locator('.turn-activity-loaded').count(), 2);
    assert.equal(await activity.locator('.turn-activity-succeeded').count(), 1);
    assert.equal(await activity.getByText('Result preview').count(), 1);
    await wide.getByRole('button', { name: 'Archive', exact: true }).waitFor();
    assert.equal(await wide.locator('#move-chat svg').count(), 1);
    assert.equal(await wide.locator('.message.assistant strong').first().textContent(), 'Two items are ready');
    assert.equal(await wide.locator('.message.assistant li').count(), 3);
    assert.equal(await wide.locator('.message.assistant code').textContent(), 'git status --short');
    assert.match(await wide.locator('.message.assistant time').getAttribute('datetime'), /^\d{4}-\d{2}-\d{2}T/);
    await desktop.grantPermissions(['clipboard-read', 'clipboard-write']);
    await wide.locator('.message.assistant').getByRole('button', { name: 'Copy message' }).click();
    assert.match(await wide.evaluate(() => navigator.clipboard.readText()), /^### Workspace check-in/);
    await narrow.reload();
    await narrow.getByRole('heading', { name: 'Workspace check-in' }).waitFor();
    assert.equal(await narrow.locator('.turn-activity').last().locator('.turn-activity-loaded').count(), 2);
    if (process.env.PLUTO_WEB_SCREENSHOT_DIR) {
      await fs.mkdir(process.env.PLUTO_WEB_SCREENSHOT_DIR, { recursive: true });
      await Promise.all([[wide, 'Pluto-desktop.png'], [narrow, 'Pluto-phone.png']].map(async ([page, name]) => {
        await ready(async () => /L/.test(await page.locator('#mini-cpu path').getAttribute('d') || ''), 'top graphs on ' + name);
        if (page === wide) await page.getByText('Message copied.').waitFor({ state: 'visible' });
        await ready(async () => /L/.test(await page.locator('#mini-cpu path').getAttribute('d') || ''), 'graphs settling on ' + name);
        await page.locator('#transcript').evaluate(el => { el.scrollTop = 0; });
        await page.screenshot({ path: path.join(process.env.PLUTO_WEB_SCREENSHOT_DIR, name), animations: 'disabled' });
      }));
    }

    // Linux outside the Alpine VM has no Pluto crontab. Exercise schedule UI
    // serialization and reload here; the Rust schedule tests cover cron edits.
    let schedule = null;
    await narrow.route('**/api/action', async route => {
      const action = route.request().postDataJSON();
      if (action.type === 'save_goal_schedule') schedule = action.schedule;
      if (action.type === 'goal_schedule' || action.type === 'save_goal_schedule') {
        return route.fulfill({ json: [{ type: 'goal_schedule', goal_id: action.goal_id, schedule }, { type: 'complete' }] });
      }
      return route.continue();
    });
    await narrow.getByRole('button', { name: 'Jobs', exact: true }).click();
    await narrow.getByRole('textbox', { name: 'Goal ID' }).fill('browser-smoke');
    await narrow.getByRole('textbox', { name: 'Prompt', exact: true }).fill('Browser job');
    await narrow.getByRole('button', { name: 'Save goal' }).click();
    await narrow.getByText('Goal saved.').waitFor();
    await narrow.getByLabel('Frequency').selectOption('recurring');
    await narrow.locator('#recurring-time').fill('09:30');
    await narrow.getByRole('checkbox', { name: 'Mon' }).check();
    await narrow.getByRole('button', { name: 'Save schedule' }).click();
    await narrow.getByText('Schedule saved.').waitFor();
    assert.deepEqual(schedule, { hour: 9, minute: 30, weekdays: ['Mon'], timezone: 'Europe/Berlin' });
    await capture(narrow, 'Schedule');
    await narrow.getByLabel('Frequency').selectOption('once');
    await narrow.locator('#once-at').fill('2037-01-03T19:00');
    await narrow.getByRole('button', { name: 'Save schedule' }).click();
    await ready(() => schedule?.utc_at === '2037-01-03T18:00:00.000Z', 'one-time schedule UTC conversion');

    await narrow.getByRole('button', { name: 'Run now' }).click();
    await narrow.getByText('Goal submitted.').waitFor();
    await ready(async () => {
      await narrow.getByRole('button', { name: 'Refresh run' }).click();
      return (await narrow.locator('#run-detail').textContent()).includes('Browser job completed');
    }, 'saved job outcome');
    await wide.getByRole('button', { name: 'Jobs', exact:true }).click();
    await wide.locator('#runs .run-state').first().waitFor();
    await capture(wide, 'Jobs');
    await narrow.getByRole('button', { name: 'Continue in Chat' }).click();
    await narrow.getByText('Browser job completed').waitFor();
    await narrow.getByRole('button', { name: 'Settings', exact: true }).click();
    await narrow.getByText('Configured: web-ui-fixture').waitFor();
    await narrow.getByLabel('Model name').fill('web-ui-renamed');
    await narrow.getByRole('button', { name: 'Save model' }).click();
    await narrow.getByText('Configured: web-ui-renamed').waitFor();
    await wide.getByRole('button', { name: 'Settings', exact: true }).click();
    await wide.getByText('Configured: web-ui-renamed').waitFor();
    await capture(wide, 'Settings');
    await require('./web_settings.cjs')(narrow);
    if (process.env.PLUTO_WEB_SCREENSHOT_DIR) {
      await narrow.locator('#view-settings').evaluate(el => { el.scrollTop = 0; });
      await narrow.screenshot({ path: path.join(process.env.PLUTO_WEB_SCREENSHOT_DIR, 'Pluto-phone-settings.png'), animations: 'disabled' });
    }
    await narrow.getByRole('link', { name: 'Memory', exact: true }).click();
    await narrow.getByRole('heading', { name: 'Memory Explorer' }).waitFor();
    await narrow.getByRole('link', { name: 'Memory logs' }).click();
    await narrow.getByRole('link', { name: 'Back to Pluto' }).waitFor();
    assert.ok(await narrow.evaluate(() => document.documentElement.scrollWidth <= innerWidth), "Memory logs fit the phone viewport");
    assert.deepEqual(errors, []);
    if (process.env.PLUTO_WEB_SCREENSHOT) {
      await wide.getByRole('button', { name: 'VM Status' }).click();
      await ready(async () => /%/.test(await wide.locator('#cpu-value').textContent()), 'desktop chart');
      await wide.screenshot({ path: process.env.PLUTO_WEB_SCREENSHOT });
    }
    console.log('Pluto Web desktop and iPhone-sized browser smoke passed.');
  } finally {
    await browser?.close();
    for (const socket of tcpSockets) socket.destroy();
    if (forward) await new Promise(resolve => forward.close(resolve));
    await Promise.all(children.map(async process => {
      if (process.exitCode !== null || process.signalCode !== null) return;
      process.kill();
      await once(process, 'exit');
    }));
    await fs.rm(temp, { recursive: true, force: true });
  }
}
run().catch(error => { console.error(error); process.exitCode = 1; });
