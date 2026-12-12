'use strict';

window.createPlutoChatPicker = function createPlutoChatPicker({ load }) {
  const byId = id => document.getElementById(id);
  const skills = byId('chat-picker-button');
  const tools = byId('chat-picker-tools');
  const dialog = byId('chat-picker-dialog');
  const search = byId('chat-picker-search');
  const results = byId('chat-picker-results');
  const status = byId('chat-picker-status');
  const close = byId('chat-picker-close');
  const optional = {
    title: byId('chat-picker-title'),
    selected: byId('chat-picker-selected'),
    skillCount: byId('chat-picker-skill-count'),
    toolCount: byId('chat-picker-tool-count'),
  };
  if (![skills, tools, dialog, search, results, status, close].every(Boolean)) {
    throw Error('The chat picker controls are missing.');
  }

  const selected = new Map();
  let options = [];
  let warnings = [];
  let category = 'skill';
  let opener = skills;
  let generation = 0;
  let disabled = false;
  let phase = 'loading';

  function el(tag, text, className) {
    const node = document.createElement(tag);
    if (text !== undefined) node.textContent = text;
    if (className) node.className = className;
    return node;
  }
  function skillOption(name) {
    return { kind: 'skill', key: JSON.stringify(['skill', name]), name };
  }
  function toolOption({ server, name }) {
    return { kind: 'mcp', key: JSON.stringify(['mcp', server, name]), server, name };
  }
  function fullName(option) {
    return option.kind === 'skill' ? option.name : option.server + ' / ' + option.name;
  }
  function summarise() {
    const values = [...selected.values()];
    return {
      skills: values.filter(option => option.kind === 'skill').map(option => option.name),
      mcp: values.filter(option => option.kind === 'mcp').map(({ server, name }) => ({ server, name })),
    };
  }
  function count(trigger, badge, number) {
    trigger.dataset.selectedCount = String(number);
    if (number) trigger.setAttribute('aria-description', number + ' selected');
    else trigger.removeAttribute('aria-description');
    if (!badge) return;
    badge.textContent = number ? String(number) : '';
    badge.hidden = number === 0;
  }
  function updateSelection() {
    const selection = summarise();
    const countSelected = selection.skills.length + selection.mcp.length;
    count(skills, optional.skillCount, selection.skills.length);
    count(tools, optional.toolCount, selection.mcp.length);
    if (!optional.selected) return;
    optional.selected.hidden = countSelected === 0;
    optional.selected.replaceChildren(...[...selected.values()].map(option => {
      const chip = el('button', undefined, 'chat-picker-chip');
      const icon = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
      const stroke = document.createElementNS(icon.namespaceURI, 'path');
      chip.type = 'button';
      chip.disabled = disabled;
      chip.setAttribute('aria-label', 'Remove ' + fullName(option));
      icon.setAttribute('viewBox', '0 0 16 16');
      icon.setAttribute('width', '14');
      icon.setAttribute('height', '14');
      icon.setAttribute('aria-hidden', 'true');
      stroke.setAttribute('d', 'M4 4l8 8m0-8-8 8');
      stroke.setAttribute('stroke', 'currentColor');
      stroke.setAttribute('stroke-width', '1.6');
      stroke.setAttribute('stroke-linecap', 'round');
      icon.append(stroke);
      chip.append(el('span', fullName(option), 'chat-picker-chip-label'), icon);
      chip.addEventListener('click', () => {
        selected.delete(option.key);
        updateSelection();
        render();
        (option.kind === 'skill' ? skills : tools).focus();
      });
      return chip;
    }));
  }
  function render() {
    results.replaceChildren();
    const isSkill = category === 'skill';
    const groupName = isSkill ? 'Skills' : 'Tools';
    const noun = isSkill ? 'skills' : 'tools';
    search.placeholder = 'Filter ' + noun + '…';
    search.setAttribute('aria-label', 'Filter ' + noun);
    search.disabled = phase !== 'ready';
    if (phase === 'loading') {
      status.textContent = 'Loading available ' + noun + '…';
      return;
    }
    if (phase === 'error') {
      status.textContent = 'Could not load ' + noun + '. Close and reopen the picker to try again.';
      return;
    }
    const query = search.value.toLowerCase().trim().split(/\s+/).filter(Boolean);
    const available = options.filter(option => option.kind === category);
    const matches = available.filter(option => query.every(term => fullName(option).toLowerCase().includes(term)));
    status.textContent = !available.length ? 'No ' + noun + ' available.'
      : !matches.length ? 'No ' + noun + ' match your search.' : '';
    if (matches.length) {
      const section = el('section', undefined, 'chat-picker-group');
      section.append(el('h3', groupName));
      for (const option of matches) {
        const label = el('label', undefined, 'chat-picker-option');
        const text = el('span', undefined, 'chat-picker-option-text');
        const checkbox = el('input');
        checkbox.type = 'checkbox';
        checkbox.checked = selected.has(option.key);
        checkbox.addEventListener('change', () => {
          if (checkbox.checked) selected.set(option.key, option);
          else selected.delete(option.key);
          updateSelection();
        });
        text.append(el('strong', option.name));
        if (option.kind === 'mcp') text.append(el('small', option.server));
        label.append(checkbox, text);
        section.append(label);
      }
      results.append(section);
    }
    if (warnings.length) {
      const warning = el('div', undefined, 'chat-picker-warning');
      warning.append(el('p', 'Some sources may not be available.'));
      const list = el('ul');
      list.append(...warnings.map(message => el('li', message)));
      warning.append(list);
      results.append(warning);
    }
  }

  async function open(kind, trigger) {
    if (disabled || dialog.open) return;
    category = kind;
    opener = trigger;
    phase = 'loading';
    const pass = ++generation;
    if (optional.title) optional.title.textContent = kind === 'skill' ? 'Choose skills' : 'Choose tools';
    search.value = '';
    render();
    dialog.showModal();
    close.focus();
    try {
      const catalog = await load();
      if (pass !== generation || !dialog.open) return;
      const all = [
        ...(Array.isArray(catalog.skills) ? catalog.skills : [])
          .filter(name => typeof name === 'string' && name).map(skillOption),
        ...(Array.isArray(catalog.tools) ? catalog.tools : [])
          .filter(tool => tool && typeof tool.server === 'string' && tool.server && typeof tool.name === 'string' && tool.name)
          .map(toolOption),
      ];
      options = [...new Map(all.map(option => [option.key, option])).values()]
        .sort((a, b) => fullName(a).localeCompare(fullName(b)));
      warnings = (Array.isArray(catalog.warnings) ? catalog.warnings : []).filter(message => typeof message === 'string');
      phase = 'ready';
      render();
    } catch {
      if (pass !== generation || !dialog.open) return;
      phase = 'error';
      render();
    }
  }
  skills.addEventListener('click', () => open('skill', skills));
  tools.addEventListener('click', () => open('mcp', tools));
  dialog.addEventListener('close', () => {
    if (dialog.open) return;
    ++generation;
    if (!disabled) opener.focus();
  });
  search.addEventListener('input', render);
  close.addEventListener('click', event => {
    event.preventDefault();
    dialog.close();
  });
  updateSelection();

  return {
    selection: summarise,
    clear() {
      selected.clear();
      updateSelection();
      if (dialog.open) render();
    },
    setDisabled(value) {
      const next = !!value;
      if (disabled === next) return;
      disabled = next;
      skills.disabled = tools.disabled = disabled;
      if (disabled && dialog.open) dialog.close();
      optional.selected?.querySelectorAll('button').forEach(button => { button.disabled = disabled; });
    },
  };
};
