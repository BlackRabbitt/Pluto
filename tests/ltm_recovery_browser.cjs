'use strict';

const assert = require('node:assert/strict');
const { chromium, devices } = require(process.env.PLUTO_PLAYWRIGHT || 'playwright-core');

(async () => {
  const browser = await chromium.launch({
    ...(process.env.PLUTO_CHROMIUM && { executablePath: process.env.PLUTO_CHROMIUM }),
    args: ['--no-sandbox'],
  });
  const errors = [];
  try {
    const page = await browser.newPage(devices['iPhone 13']);
    page.on('pageerror', error => errors.push(error.message));
    await page.goto(process.argv[2]);
    await page.getByText('failed extraction chunk', { exact: false }).click();
    const card = page.locator('#ltmFailureList article').filter({ hasText: 'Invalid verification response' });
    await card.getByRole('button', { name: 'View source' }).click();
    await page.getByText('The check-in phrase is bronze.', { exact: true }).waitFor();
    await card.getByRole('button', { name: 'Retry extraction' }).click();
    await page.getByText('No pending extraction failures', { exact: true }).waitFor();
    assert.deepEqual(errors, []);
    console.log('Mobile Explorer: failure → original source → retry → resolved');
  } finally {
    await browser.close();
  }
})().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
