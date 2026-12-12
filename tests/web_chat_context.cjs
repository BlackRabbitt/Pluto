'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { createContext } = require('../src/web/chat-context.js');

function fixture() {
  const attributes = new Map(), classes = new Map();
  const nodes = {
    'chat-model-name': {},
    'chat-context-label': {},
    'chat-context-detail': {},
    'chat-context-meter': {
      setAttribute: (name, value) => attributes.set(name, value),
      removeAttribute: name => attributes.delete(name),
      classList: { toggle: (name, value) => classes.set(name, value) },
    },
  };
  return {
    api: createContext(id => nodes[id]),
    model: nodes['chat-model-name'], label: nodes['chat-context-label'],
    detail: nodes['chat-context-detail'], meter: nodes['chat-context-meter'],
    classes, attributes,
  };
}

test('match desktop context accounting without counting multiple requests', async () => {
  const { api, model, label, detail, meter, classes, attributes } = fixture();
  await api.refresh(async (payload, expected) => {
    assert.deepEqual(payload, { type: 'model_capabilities' });
    assert.equal(expected, 'model_capabilities');
    return { model: 'Main model', provider: 'llama_cpp', context_window: 1000 };
  });
  assert.equal(model.textContent, 'Main model');
  assert.match(label.textContent, /capacity/);
  assert.equal(meter.hidden, true);
  api.observe({ update: { kind: 'usage', tokens: { input: 800, output: 100 } } });
  assert.match(label.textContent, /^900 \/ .* tokens$/);
  assert.equal(meter.value, 90);
  assert.equal(classes.get('near-limit'), true);
  assert.equal(attributes.get('aria-valuetext'), label.textContent);
  api.observe({ update: { kind: 'usage', tokens: { input: 500, output: 200 } } });
  assert.equal(meter.value, 70);
  assert.match(detail.textContent, /500 input · 200 output/);
});

test('fallback uses its own window; a new turn clears transient context', async () => {
  const { api, model, meter, label } = fixture();
  await api.refresh(async () => ({ model: 'Main', provider: 'llama_cpp', context_window: 2000 }));
  api.observe({ update: { kind: 'model_switch', model: 'Backup', provider: 'ollama', context_window: 1000 } });
  api.observe({ update: { kind: 'usage', model: 'Backup', provider: 'ollama', tokens: { input: 400, output: 200 } } });
  assert.equal(model.textContent, 'Backup');
  assert.match(label.textContent, /^400 \/ .* input tokens$/);
  assert.equal(meter.value, 40);
  api.reset();
  assert.equal(model.textContent, 'Main');
  assert.equal(meter.hidden, true);
  assert.match(label.textContent, /capacity/);
});

test('unknown limits and missing usage do not create a false percent', async () => {
  const { api, model, meter, label } = fixture();
  await api.refresh(async () => ({ model: 'Configured', provider: 'ollama', context_window: 2000 }));
  api.observe({ update: { kind: 'usage', model: 'Different', provider: 'ollama', tokens: { input: 31, output: 15 } } });
  assert.equal(model.textContent, 'Different');
  assert.equal(label.textContent, '46 tokens · last request');
  assert.equal(meter.hidden, true);
  api.observe({ update: { kind: 'usage', model: 'Different', provider: 'ollama', tokens: null } });
  assert.equal(label.textContent, 'Context limit unavailable');
  assert.equal(meter.hidden, true);
});

test('a late capability response must not replace the live fallback', async () => {
  const { api, model, meter } = fixture();
  let resolve;
  const discovery = api.refresh(() => new Promise(done => { resolve = done; }));
  api.observe({ update: { kind: 'model_switch', model: 'Backup', provider: 'ollama', context_window: 1000 } });
  api.observe({ update: { kind: 'usage', model: 'Backup', provider: 'ollama', tokens: { input: 100, output: 40 } } });
  resolve({ model: 'Main', provider: 'llama_cpp', context_window: 4000 });
  await discovery;
  assert.equal(model.textContent, 'Backup');
  assert.equal(meter.value, 10);
});
