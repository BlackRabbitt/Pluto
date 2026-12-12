'use strict';

const path = require('node:path');

module.exports = async function verifySettings(page) {
  const section = name => page.locator('.settings-nav').getByRole('button', { name, exact: true }).click();
  const notice = message => page.getByText(message, { exact: true }).waitFor();
  await section('Skills');
  await page.getByLabel('Skill path in VM').fill(path.join(__dirname, 'test-notes', 'SKILL.md'));
  await page.getByRole('button', { name: 'Add skill' }).click();
  await notice('Skill registered.');
  const skill = page.locator('#settings-skill-list .row').filter({ has: page.getByText('test-notes', { exact: true }) });
  await skill.getByRole('button', { name: 'Remove' }).click();
  await notice('Skill removed.');

  await section('MCP servers');
  await page.getByText('Add or edit a server', { exact: true }).click();
  await page.getByLabel('Server name').fill('browser-settings-test');
  await page.getByLabel('Server URL').fill('http://127.0.0.1:1024/mcp');
  await page.getByRole('button', { name: 'Save server' }).click();
  await notice('MCP server saved.');
  const mcp = page.locator('#settings-mcp-list .row').filter({ hasText: 'browser-settings-test' });
  await mcp.getByRole('button', { name: 'Edit' }).click();
  await page.getByLabel('Transport').selectOption('stdio');
  await page.getByLabel('Command', { exact: true }).fill('/bin/true');
  await page.getByRole('button', { name: 'Save server' }).click();
  await mcp.getByText('Local command · stdio').waitFor();
  await mcp.getByRole('button', { name: 'Remove' }).click();
  await notice('MCP server removed.');

  await section('Tool approvals');
  await page.getByText('No saved approvals.').waitFor();
  const approval = page.getByRole('checkbox', { name: 'Run new tool calls without asking' });
  await approval.check();
  await page.getByRole('button', { name: 'Save approval settings' }).click();
  await notice('Approval settings saved.');
  await approval.uncheck();
  await page.getByRole('button', { name: 'Save approval settings' }).click();

  await section('Memory');
  await page.getByRole('checkbox', { name: 'Short-term memory' }).waitFor();
  await page.getByRole('checkbox', { name: 'Long-term memory' }).waitFor();
};
