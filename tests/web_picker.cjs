'use strict';

const assert = require('node:assert/strict');

module.exports = async function verifyChatPicker(page) {
  const pattern = '**/api/action';
  let calls = 0;
  let next = 'catalog';
  const routeHandler = async route => {
    if (route.request().postDataJSON().type !== 'list_skills_and_mcp_tools') return route.fallback();
    calls++;
    if (next === 'error') return route.abort();
    const catalog = next === 'empty'
      ? { skills: [], tools: [], warnings: [] }
      : {
        skills: ['planner', 'notes'],
        tools: [{ server: 'calendar', name: 'lookup' }, { server: 'notes', name: 'lookup' }],
        warnings: ['One test server is offline.'],
      };
    await route.fulfill({ json: [{ type: 'skills_and_mcp_tools', ...catalog }, { type: 'complete' }] });
  };
  await page.route(pattern, routeHandler);
  const skills = page.locator('#chat-picker-button');
  const tools = page.locator('#chat-picker-tools');
  const dialog = page.locator('#chat-picker-dialog');
  const close = dialog.locator('#chat-picker-close');
  const filter = dialog.locator('#chat-picker-search');
  const labels = dialog.locator('.chat-picker-option');
  try {
    await skills.click();
    await dialog.getByText('One test server is offline.').waitFor();
    assert.equal(await labels.count(), 2);
    assert.equal(await page.locator('#chat-picker-search').getAttribute('aria-label'), 'Filter skills');
    await filter.fill('planner');
    assert.equal(await labels.count(), 1);
    await labels.locator('input').check();
    await filter.fill('');
    await labels.filter({ hasText: 'notes' }).locator('input').check();
    await close.click();
    assert.equal(await skills.getAttribute('data-selected-count'), '2');
    assert.equal(await tools.getAttribute('data-selected-count'), '0');

    await tools.click();
    await dialog.getByText('One test server is offline.').waitFor();
    assert.equal(await labels.count(), 2);
    assert.equal(await filter.getAttribute('aria-label'), 'Filter tools');
    await filter.fill('calendar');
    await labels.locator('input').check();
    await filter.fill('notes');
    await labels.locator('input').check();
    await close.click();
    assert.equal(await tools.getAttribute('data-selected-count'), '2');

    await skills.click();
    await dialog.getByText('One test server is offline.').waitFor();
    assert.equal(await labels.locator('input:checked').count(), 2);
    for (const option of await labels.locator('input').all()) await option.uncheck();
    await close.click();
    await tools.click();
    await dialog.getByText('One test server is offline.').waitFor();
    for (const option of await labels.locator('input').all()) await option.uncheck();
    await close.click();
    assert.equal(await skills.getAttribute('data-selected-count'), '0');
    assert.equal(await tools.getAttribute('data-selected-count'), '0');

    next = 'empty';
    await tools.click();
    await dialog.getByText('No tools available.').waitFor();
    await close.click();
    next = 'error';
    await skills.click();
    await dialog.getByText('Could not load skills.', { exact: false }).waitFor();
    await close.click();
    assert.equal(calls, 6);
  } finally {
    await page.unroute(pattern, routeHandler);
  }
};
