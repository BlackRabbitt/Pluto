'use strict';

(() => {
  const format = new Intl.NumberFormat();
  const modelName = value => typeof value === 'string' ? value.trim() : '';
  const tokenCount = value => Number.isSafeInteger(value) && value >= 0 ? value : null;
  const windowSize = value => Number.isSafeInteger(value) && value > 0 ? value : null;
  const number = value => format.format(value);

  function modelInfo(update) {
    return {
      model: modelName(update?.model),
      provider: update?.provider || null,
      window: windowSize(update?.context_window),
    };
  }

  function sameModel(actual, known) {
    return !!known &&
      (!actual?.model || actual.model === known.model) &&
      (!actual?.provider || actual.provider === known.provider);
  }

  function describe(configured, switched, observed, tokens) {
    const actual = observed || switched;
    const metadata = switched ? (sameModel(actual, switched) ? switched : null)
      : (sameModel(actual, configured) ? configured : null);
    const model = actual?.model || metadata?.model || (!actual && configured ? 'No model configured' : 'Model unavailable');
    const window = metadata?.window ?? null;
    const provider = actual?.provider || metadata?.provider;
    const units = provider === 'llama_cpp' ? 'tokens' : 'input tokens';
    const input = tokenCount(tokens?.input);
    const output = tokenCount(tokens?.output);

    if (input === null || output === null) {
      return {
        model, percent: null,
        label: window === null ? 'Context limit unavailable' : number(window) + ' ' + units + ' capacity',
        detail: 'No token usage reported for the last model request.',
      };
    }

    const usage = 'Last request: ' + number(input) + ' input · ' + number(output) + ' output';
    const total = tokenCount(input + output);
    if (window === null) {
      return {
        model, percent: null,
        label: total === null ? 'Context limit unavailable' : number(total) + ' tokens · last request',
        detail: usage + ' · Context limit unavailable',
      };
    }

    // The desktop counts both input and output for llama.cpp, input for
    // other providers. Usage is for the latest request, never accumulated.
    const used = provider === 'llama_cpp' ? total : input;
    if (used === null) {
      return { model, percent: null, label: number(window) + ' ' + units + ' capacity', detail: usage };
    }
    return {
      model,
      percent: Math.min(100, (used / window) * 100),
      label: number(used) + ' / ' + number(window) + ' ' + units,
      detail: usage,
    };
  }

  function createContext(lookup) {
    let configured = null;
    let switched = null;
    let observed = null;
    let tokens = null;
    let discovery = 0;

    function render() {
      const reading = describe(configured, switched, observed, tokens);
      const put = (id, value) => {
        const node = lookup(id);
        if (node) node.textContent = value;
      };
      put('chat-model-name', reading.model);
      put('chat-context-label', reading.label);
      put('chat-context-detail', reading.detail);
      const meter = lookup('chat-context-meter');
      if (!meter) return;
      meter.hidden = reading.percent === null;
      if (reading.percent !== null) {
        meter.max = 100;
        meter.value = reading.percent;
        meter.setAttribute('aria-valuetext', reading.label);
        meter.title = reading.detail;
      } else {
        meter.removeAttribute('value');
        meter.removeAttribute('aria-valuetext');
      }
      meter.classList.toggle('near-limit', (reading.percent ?? 0) >= 90);
    }

    return {
      async refresh(request) {
        const sequence = ++discovery;
        try {
          const event = await request({ type: 'model_capabilities' }, 'model_capabilities');
          if (sequence !== discovery) return;
          configured = modelInfo(event);
        } catch {
          if (sequence !== discovery) return;
          configured = null;
        }
        render();
      },
      reset() {
        switched = observed = tokens = null;
        render();
      },
      observe(event) {
        const update = event?.update;
        if (update?.kind === 'model_switch') {
          switched = modelInfo(update);
          observed = tokens = null;
        } else if (update?.kind === 'usage') {
          if (update.model || update.provider) observed = modelInfo(update);
          tokens = update.tokens ?? null;
        } else {
          return;
        }
        render();
      },
    };
  }

  if (typeof module !== 'undefined') module.exports = { createContext };
  else globalThis.plutoChatContext = createContext(id => document.getElementById(id));
})();
