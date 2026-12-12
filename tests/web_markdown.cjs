'use strict';

const assert = require('node:assert/strict');

class Node {
  constructor(tag, value = '') {
    this.tag = tag;
    this.value = value;
    this.children = [];
  }
  append(...nodes) { this.children.push(...nodes); }
  set textContent(value) { this.value = value; this.children = []; }
  get textContent() { return this.value + this.children.map(node => node.textContent).join(''); }
  find(tag) { return this.children.flatMap(node => [...(node.tag === tag ? [node] : []), ...node.find(tag)]); }
}

globalThis.document = {
  createElement: tag => new Node(tag),
  createTextNode: value => new Node(null, value),
  createDocumentFragment: () => new Node(null),
};
require('../src/web/markdown.js');
const render = globalThis.plutoMarkdown;

const markdown = [
  '# Run summary', '', '**Ready** and *tested*. Open [docs](https://example.com/docs).', '',
  '> Take a backup.', '', '3. First item', '   - Nested item', '4. Second item', '',
  '```sh', 'plutovm web-ui', 'echo "<script>"', '```', '',
  '| Name | Value |', '| --- | --- |', '| Status | `Ready` |', '',
  'Inline `<em>` and ~~old~~', '',
  'Storage', '-------', '',
  'Break follows.  ', 'Next line.',
].join('\n');
const fragment = render(markdown);
assert.equal(fragment.find('h1')[0].textContent, 'Run summary');
assert.equal(fragment.find('strong')[0].textContent, 'Ready');
assert.equal(fragment.find('em')[0].textContent, 'tested');
assert.equal(fragment.find('a')[0].href, 'https://example.com/docs');
assert.equal(fragment.find('a')[0].rel, 'noopener noreferrer');
assert.equal(fragment.find('blockquote')[0].textContent, 'Take a backup.');
assert.equal(fragment.find('ol')[0].start, 3);
assert.equal(fragment.find('ul')[0].textContent, 'Nested item');
assert.equal(fragment.find('pre')[0].textContent, 'plutovm web-ui\necho "<script>"');
assert.deepEqual(fragment.find('th').map(item => item.textContent), ['Name', 'Value']);
assert.deepEqual(fragment.find('td').map(item => item.textContent), ['Status', 'Ready']);
assert.equal(fragment.find('code').at(-1).textContent, '<em>');
assert.equal(fragment.find('del')[0].textContent, 'old');
assert.equal(fragment.find('h2')[0].textContent, 'Storage');
assert.equal(fragment.find('br').length, 1);

const dangerous = [
  '<script>alert(1)</script>', '<img src=x onerror=alert(1)>',
  '![pixel](https://example.com/pixel)', '[script](javascript:alert)',
  '[file](file:///etc/passwd)', '[inline](data:text/html;base64,abc)', '[local](/api/token)',
  '[creds](https://user:pass@example.com/)', '[network](//example.com)',
].join('\n\n');
const sanitized = render(dangerous);
assert.equal(sanitized.find('a').length, 0);
assert.equal(sanitized.find('img').length, 0);
assert.equal(sanitized.find('script').length, 0);
assert.match(sanitized.textContent, /<script>alert\(1\)/);
assert.match(sanitized.textContent, /javascript:alert/);
assert.match(render('# text\n'.repeat(4150)).textContent, /Preview truncated/);
assert.match(render('x'.repeat(145000)).textContent, /Preview truncated/);
console.log('Pluto Markdown checks passed.');
