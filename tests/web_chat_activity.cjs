'use strict';

const assert = require('node:assert/strict');

class Node {
  constructor(tag) {
    this.tag = tag;
    this.value = '';
    this.children = [];
  }
  append(...nodes) { this.children.push(...nodes); }
  set textContent(value) { this.value = String(value); this.children = []; }
  get textContent() { return this.value + this.children.map(child => child.textContent).join(''); }
  find(tag) { return this.children.flatMap(child => [...(child.tag === tag ? [child] : []), ...child.find(tag)]); }
}
globalThis.document = { createElement: tag => new Node(tag) };
require('../src/web/chat-activity.js');
const activity = globalThis.plutoChatActivity.create();
const update = (kind, fields) => ({ type: 'status', update: { kind, ...fields } });
const result = (activity, output, loaded_skill = false) => ({
  type: 'status', activity: { kind: 'tool_result', result: { activity, output, loaded_skill } },
});
const run = { name: 'Search Notes', action: 'Look up draft' };
const skill = { name: 'notes', action: 'Load skill instructions' };

assert.equal(activity.render([], true), null);
assert.equal(activity.record({ type: 'status', message: 'Thinking…' }), false);
assert.equal(activity.record(update('tool', { activity: run, phase: 'AwaitingApproval' })), true);
let review = activity.render([], true);
assert.equal(review.open, true);
assert.match(review.textContent, /Waiting for approval/);
assert.equal(review.find('li').length, 1);
activity.record(update('tool', { activity: run, phase: 'Running' }));
activity.record(result(run, JSON.stringify({
  content: [{ type: 'text', text: '<img src=x onerror=alert(1)>' }, { type: 'image', data: 'NOT RENDERED' }],
})));
activity.record(update('tool', { activity: skill, phase: 'Running' }));
activity.record(update('skill', { name: 'notes' }));
activity.record(result(skill, 'PRIVATE INSTRUCTIONS ARE NOT SHOWN', true));
review = activity.render([], true);
assert.equal(review.find('li').length, 2);
assert.match(review.textContent, /1 skill · 1 tool/);
assert.match(review.textContent, /SkillnotesLoaded/);
assert.match(review.textContent, /ToolSearch NotesCompleted/);
assert.match(review.textContent, /<img src=x/);
assert.equal(review.find('img').length, 0);
assert.doesNotMatch(review.textContent, /NOT RENDERED|PRIVATE INSTRUCTIONS/);
assert.equal(activity.render([], false), null);

const saved = [
  { tool: 'load_skill', action: 'notes', args: { name: 'notes' }, status: 'succeeded', result: { loaded: true } },
  { tool: 'terminal', action: 'ls', args: { args: ['SECRET ARG'] }, status: 'failed',
    purpose: 'List files', result: { exit_code: 1, stderr: 'not permitted' } },
  { tool: 'terminal', action: 'rm', args: { args: ['SECRET ARG'] }, status: 'skipped',
    result: { reason: 'The user declined this action' } },
];
review = activity.render(saved, true);
assert.equal(review.open, false, 'saved history takes precedence over transient rows');
assert.equal(review.find('li').length, 3);
assert.match(review.textContent, /1 skill · 2 tools/);
assert.match(review.textContent, /ToollsFailedList files/);
assert.match(review.textContent, /Exit code 1/);
assert.match(review.textContent, /ToolrmSkipped/);
assert.doesNotMatch(review.textContent, /SECRET ARG|Search Notes/);
activity.clear();
assert.equal(activity.render([], true), null);
assert.equal(activity.render([...saved, ...Array(105).fill(saved[0])]).find('li').length, 100);
console.log('Pluto chat activity checks passed.');
