'use strict';

const $ = id => document.getElementById(id);
const localZone = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
const weekdays = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];
const state = {
  view: 'chat', chatId: null, archived: [], chats: [], history: [], timestamps: [], toolRuns: {}, renderedChat: undefined,
  openSequence: 0, socket: null, pending: null, busy: false,
  goal: null, goalSequence: 0, run: null, runSequence: 0,
  models: null, modelDraft: null, profileMode: null, vm: null,
  samples: [], metricsTimer: null, metricsPending: null,
};

function element(tag, value, className) {
  const node = document.createElement(tag);
  if (value !== undefined) node.textContent = value;
  if (className) node.className = className;
  return node;
}
function button(label, act) {
  const node = element('button', label);
  node.type = 'button';
  node.addEventListener('click', act);
  return node;
}
function notice(message = '', bad = false) {
  $('notice').textContent = message;
  $('notice').classList.toggle('error', bad);
  $('notice').hidden = !message;
}
function task(action) {
  return async event => {
    event?.preventDefault();
    try { await action(event); } catch (error) { notice(error.message, true); }
  };
}
async function request(payload, want) {
  const response = await fetch('/api/action', {
    method: 'POST', headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(payload), cache: 'no-store',
  });
  if (!response.ok) throw Error(await response.text() || 'The VM did not respond.');
  const events = await response.json();
  const error = events.find(event => event.type === 'error');
  if (error) throw Error(error.message);
  if (!want) return;
  const event = events.find(event => event.type === want);
  if (!event) throw Error('Pluto returned an unexpected response.');
  return event;
}
const chatPicker = globalThis.createPlutoChatPicker({
  load: () => request({ type: 'list_skills_and_mcp_tools' }, 'skills_and_mcp_tools'),
});
const chatContext = globalThis.plutoChatContext;
const turnActivity = globalThis.plutoChatActivity.create();

function drawer(open) {
  $('conversations').classList.toggle('open', open);
  $('drawer-button').setAttribute('aria-expanded', String(open));
}
function selectView(view) {
  state.view = view;
  drawer(false);
  for (const id of ['chat', 'jobs', 'settings']) $('view-' + id).hidden = view !== id;
  document.querySelectorAll('[data-view]').forEach(node => {
    if (node.dataset.view === view) node.setAttribute('aria-current', 'page');
    else node.removeAttribute('aria-current');
  });
}
async function switchView(view) {
  selectView(view);
  notice();
  if (view === 'jobs') await refreshJobs();
  if (view === 'settings' && !state.models) await loadSettings();
}
document.querySelectorAll('[data-view]').forEach(node =>
  node.addEventListener('click', task(() => switchView(node.dataset.view)))
);
$('drawer-button').addEventListener('click', () => drawer(!$('conversations').classList.contains('open')));
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && $('conversations').classList.contains('open')) {
    drawer(false);
    $('drawer-button').focus();
  }
});

const svgNS = 'http://www.w3.org/2000/svg';
function copyIcon() {
  const svg = document.createElementNS(svgNS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  const path = document.createElementNS(svgNS, 'path');
  path.setAttribute('d', 'M9 8h10a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H9a1 1 0 0 1-1-1V9a1 1 0 0 1 1-1ZM6 16H5a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1h10a1 1 0 0 1 1 1v1');
  svg.append(path);
  return svg;
}
async function copyText(text) {
  if (navigator.clipboard?.writeText) {
    try { await navigator.clipboard.writeText(text); return; } catch { /* use selection fallback */ }
  }
  const last = document.activeElement;
  const field = element('textarea', undefined, 'copy-fallback');
  field.value = text;
  field.readOnly = true;
  document.body.append(field);
  field.select();
  field.setSelectionRange(0, text.length);
  try {
    if (!document.execCommand('copy')) throw Error('Copy is unavailable in this browser.');
  } finally { field.remove(); last?.focus(); }
}
const timeShort = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' });
const timeFull = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'short' });
const timeEarlier = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' });
function messageNode(role, text, timestamp) {
  const row = element('article', undefined, 'message ' + role);
  const meta = element('div', undefined, 'message-meta');
  meta.append(element('span', role === 'user' ? 'You' : 'Pluto', 'role'));
  if (timestamp) {
    const date = new Date(timestamp);
    if (!Number.isNaN(date.valueOf())) {
      const time = element('time', (date.toDateString() === new Date().toDateString() ? timeShort : timeEarlier).format(date));
      time.dateTime = date.toISOString();
      time.title = timeFull.format(date);
      time.setAttribute('aria-label', time.title);
      meta.append(time);
    }
  }
  const copy = button('', task(async () => {
    await copyText(text);
    copy.setAttribute('aria-label', 'Copied');
    copy.title = 'Copied';
    copy.classList.add('copied');
    clearTimeout(copy.resetTimer);
    copy.resetTimer = setTimeout(() => {
      copy.classList.remove('copied');
      copy.title = 'Copy message';
      copy.setAttribute('aria-label', 'Copy message');
    }, 1700);
    notice('Message copied.');
  }));
  copy.className = 'copy-message';
  copy.title = 'Copy message';
  copy.setAttribute('aria-label', 'Copy message');
  copy.append(copyIcon());
  meta.append(copy);
  const content = element('div', undefined, 'markdown-content');
  content.append(globalThis.plutoMarkdown(text));
  row.append(meta, content);
  return row;
}
function drawDraft() {
  const text = $('prompt').value;
  $('draft-preview').replaceChildren(text.trim() ? globalThis.plutoMarkdown(text) : element('p', 'Nothing to preview yet.', 'muted'));
}
function setPreview(show) {
  $('prompt').hidden = show;
  $('draft-preview').hidden = !show;
  $('compose-write').setAttribute('aria-pressed', String(!show));
  $('compose-preview').setAttribute('aria-pressed', String(show));
  if (show) drawDraft();
}
$('compose-write').addEventListener('click', () => { setPreview(false); if (!$('prompt').disabled) $('prompt').focus(); });
$('compose-preview').addEventListener('click', () => setPreview(true));

const sidebarHandle = $('sidebar-resizer');
const sidebarKey = 'pluto.sidebar-width';
let sidebarWidth = 254;
try { sidebarWidth = Number(localStorage.getItem(sidebarKey)) || sidebarWidth; } catch { /* optional preference */ }
function maxSidebar() { return Math.min(420, Math.max(180, innerWidth - 360), Math.floor(innerWidth * .4)); }
function sizeSidebar(width, remember = false) {
  sidebarWidth = Math.max(180, Math.min(maxSidebar(), Math.round(width)));
  document.documentElement.style.setProperty('--sidebar-width', sidebarWidth + 'px');
  sidebarHandle.setAttribute('aria-valuenow', String(sidebarWidth));
  sidebarHandle.setAttribute('aria-valuemax', String(maxSidebar()));
  if (remember) { try { localStorage.setItem(sidebarKey, String(sidebarWidth)); } catch { /* private mode */ } }
}
if (innerWidth > 700) sizeSidebar(sidebarWidth);
addEventListener('resize', () => { if (innerWidth > 700) sizeSidebar(sidebarWidth); });
sidebarHandle.addEventListener('pointerdown', event => {
  if (!event.isPrimary || event.button !== 0) return;
  event.preventDefault();
  sidebarHandle.focus();
  sidebarHandle.setPointerCapture(event.pointerId);
  sidebarHandle.classList.add('resizing');
});
sidebarHandle.addEventListener('pointermove', event => {
  if (sidebarHandle.hasPointerCapture(event.pointerId)) sizeSidebar(event.clientX);
});
sidebarHandle.addEventListener('lostpointercapture', () => {
  sidebarHandle.classList.remove('resizing');
  sizeSidebar(sidebarWidth, true);
});
sidebarHandle.addEventListener('keydown', event => {
  const steps = { ArrowLeft: sidebarWidth - 16, ArrowRight: sidebarWidth + 16, Home: 180, End: maxSidebar() };
  if (!Object.hasOwn(steps, event.key)) return;
  event.preventDefault();
  sizeSidebar(steps[event.key], true);
});

function renderChat() {
  const entry = [...state.chats, ...state.archived].find(chat => chat.id === state.chatId);
  const archived = state.archived.some(chat => chat.id === state.chatId);
  $('chat-title').textContent = entry?.title || (state.chatId ? 'Conversation' : 'New chat');
  $('move-chat').hidden = !state.chatId;
  $('move-chat-label').textContent = archived ? 'Restore' : 'Archive';
  $('move-chat').disabled = state.busy;
  chatPicker.setDisabled(state.busy || archived);
  $('new-chat').disabled = state.busy;
  $('send').disabled = state.busy || archived;
  $('prompt').disabled = state.busy || archived;
  $('prompt').placeholder = archived ? 'Restore this chat to send messages' : 'Message Pluto…';
  $('disconnect-turn').hidden = !state.busy;
  for (const [items, target] of [[state.chats, 'chat-list'], [state.archived, 'archived-chats']]) {
    $(target).replaceChildren(...items.map(chat => {
      const row = button(chat.title || 'Untitled', task(() => openChat(chat.id)));
      if (chat.id === state.chatId) row.setAttribute('aria-current', 'true');
      row.disabled = state.busy;
      return row;
    }));
  }
  $('archive-list').hidden = state.archived.length === 0;
  renderTranscript();
}
function renderTranscript() {
  const transcript = $('transcript');
  const before = transcript.scrollTop;
  const follow = state.renderedChat !== state.chatId || transcript.scrollHeight - before - transcript.clientHeight < 90;
  const expanded = new Map(state.renderedChat === state.chatId
    ? [...transcript.querySelectorAll('details[data-activity-turn]')].map(node => [node.dataset.activityTurn, node.open]) : []);
  state.renderedChat = state.chatId;
  const last = state.history.findLastIndex(([role]) => role === 'user');
  const rows = [];
  let userIndex = -1;
  function showActivity() {
    if (userIndex < 0) return;
    const activity = turnActivity.render(state.toolRuns[userIndex] || [], state.busy && userIndex === last);
    if (activity) {
      activity.dataset.activityTurn = String(userIndex);
      if (expanded.has(activity.dataset.activityTurn)) activity.open = expanded.get(activity.dataset.activityTurn);
      else if (userIndex === last) activity.open = true;
      rows.push(activity);
    }
    userIndex = -1;
  }
  for (const [index, [role, text]] of state.history.entries()) {
    if (role === 'user') { showActivity(); userIndex = index; }
    if (role === 'assistant') showActivity();
    if (role === 'user' || role === 'assistant') rows.push(messageNode(role, text, state.timestamps[index]));
  }
  showActivity();
  transcript.replaceChildren(...rows);
  if (!rows.length) {
    const empty = element('div', undefined, 'chat-empty');
    const logo = element('img');
    logo.src = '/pluto-icon.png';
    logo.alt = '';
    empty.append(logo, element('h2', 'Start a conversation'), element('p', 'Ask a question, attach a skill, or choose a tool below.', 'muted'));
    transcript.append(empty);
  }
  transcript.scrollTop = follow ? transcript.scrollHeight : before;
}

function loadHistory(event) {
  const nextId = event.chat_id || null;
  if (!state.busy && nextId !== state.chatId) {
    chatPicker.clear();
    chatContext.reset();
    turnActivity.clear();
  }
  state.chatId = nextId;
  state.history = event.history?.messages || [];
  state.timestamps = event.history?.timestamps || [];
  state.toolRuns = event.history?.tool_runs || {};
  if (event.chats) state.chats = event.chats;
  if (event.archived) state.archived = event.archived;
  renderChat();
}
async function openChat(id, { latest = false } = {}) {
  if (state.busy) return;
  const sequence = ++state.openSequence;
  selectView('chat');
  if (!id && !latest) {
    state.chatId = null;
    state.history = [];
    state.timestamps = [];
    state.toolRuns = {};
    chatPicker.clear();
    chatContext.reset();
    turnActivity.clear();
    setPreview(false);
    renderChat();
    $('prompt').focus();
    return;
  }
  const history = await request(id ? { type: 'open_chat', chat_id: id } : { type: 'history' }, 'history');
  if (!state.busy && sequence === state.openSequence) loadHistory(history);
}
$('new-chat').addEventListener('click', task(() => openChat(null)));
$('move-chat').addEventListener('click', task(async () => {
  const id = state.chatId;
  if (!id || state.busy) return;
  const sequence = ++state.openSequence;
  const archive = !state.archived.some(chat => chat.id === id);
  const history = await request({ type: 'move_chat', chat_id: id, archive }, 'history');
  if (!state.busy && sequence === state.openSequence) loadHistory(history);
}));

function turnStatus(message = '') {
  $('turn-status').textContent = message;
  $('turn-status').hidden = !message;
}
function approval(event) {
  state.pending = event?.id ?? null;
  $('approval').hidden = !event;
  if (!event) return;
  $('approval-title').textContent = event.type === 'retry' ? 'Retry the model request?' : 'Tool approval required';
  $('approval-description').textContent = event.description + (event.error ? '\n' + event.error : '');
  $('accept').textContent = event.type === 'retry' ? 'Retry' : 'Run once';
}
function decide(accept) {
  if (state.pending == null || state.socket?.readyState !== WebSocket.OPEN) return;
  state.socket.send(JSON.stringify({ type: 'decision', id: state.pending, accept }));
  approval(null);
  turnStatus(accept ? 'Continuing…' : 'Declined. Waiting for Pluto…');
}
$('accept').addEventListener('click', () => decide(true));
$('decline').addEventListener('click', () => decide(false));
$('disconnect-turn').addEventListener('click', () => state.socket?.close());
$('composer').addEventListener('submit', task(() => {
  const prompt = $('prompt').value.trim();
  if (!prompt || state.busy) { if (!prompt) { setPreview(false); $('prompt').focus(); } return; }
  const url = new URL('/api/turn', location.href);
  url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const socket = new WebSocket(url);
  const payload = { type: 'send_chat', chat_id: state.chatId, prompt, timezone: localZone, selection: chatPicker.selection() };
  state.socket = socket;
  state.busy = true;
  chatContext.reset();
  turnActivity.clear();
  ++state.openSequence;
  let terminal = false;
  let saved = false;
  let uncertain = false;
  notice();
  turnStatus('Connecting to Pluto…');
  renderChat();
  socket.addEventListener('open', () => {
    uncertain = true;
    socket.send(JSON.stringify(payload));
    turnStatus('Sending…');
  });
  socket.addEventListener('message', ({ data }) => {
    if (socket !== state.socket) return;
    let event;
    try { event = JSON.parse(data); } catch { socket.close(); return; }
    chatContext.observe(event);
    switch (event.type) {
      case 'history':
        loadHistory(event);
        if (!saved) chatPicker.clear();
        saved = true;
        $('prompt').value = '';
        if (!$('draft-preview').hidden) setPreview(false);
        break;
      case 'approval': case 'retry':
        approval(event);
        turnStatus();
        break;
      case 'status':
        if (turnActivity.record(event)) renderTranscript();
        if (event.message && state.pending === null) turnStatus(event.message);
        break;
      case 'warning':
        notice(event.message);
        break;
      case 'complete':
        terminal = true;
        socket.close();
        break;
      case 'error':
        terminal = true;
        notice(event.message, true);
        socket.close();
        break;
    }
  });
  socket.addEventListener('close', () => {
    if (socket !== state.socket) return;
    state.socket = null;
    state.busy = false;
    turnActivity.clear();
    approval(null);
    turnStatus();
    renderChat();
    if (!terminal) {
      const note = uncertain ? 'Connection closed. Check saved chat history before resending.' : 'Could not connect. Your draft is still here.';
      notice(note, true);
      if (saved && state.view === 'chat' && state.chatId) {
        const id = state.chatId, seq = state.openSequence;
        request({ type: 'open_chat', chat_id: id }, 'history')
          .then(history => { if (!state.busy && seq === state.openSequence) loadHistory(history); }).catch(() => {});
      }
    }
  });
}));

function formatDate(value) {
  const date = new Date(value);
  return Number.isNaN(date.valueOf()) ? 'Unknown time' : date.toLocaleString();
}
function row(label, action) {
  const item = element('div', undefined, 'row');
  item.append(element('span', label));
  if (action) item.append(action);
  return item;
}
async function refreshJobs() {
  const jobs = await request({ type: 'background_jobs' }, 'background_jobs');
  $('goals').replaceChildren(...jobs.goal_ids.map(id => row(id, button('Open', task(() => openGoal(id))))));
  if (!jobs.goal_ids.length) $('goals').append(element('p', 'No saved goals yet.', 'muted'));
  $('goal-count').textContent = jobs.goal_ids.length;
  $('run-count').textContent = jobs.runs.length;
  $('runs').replaceChildren(...jobs.runs.map(run => {
    const item = row(run.goal_id, button('View run', task(() => openRun(run.run_id))));
    const badge = element('span', run.state, 'run-state');
    badge.dataset.state = run.state;
    const meta = element('small', undefined, 'run-meta');
    meta.append(badge, document.createTextNode(formatDate(run.created_at)));
    item.firstElementChild.append(meta);
    return item;
  }));
  if (!jobs.runs.length) $('runs').append(element('p', 'No runs yet.', 'muted'));
}
function showScheduleFields() {
  $('once-fields').hidden = $('schedule-kind').value !== 'once';
  $('recurring-fields').hidden = $('schedule-kind').value !== 'recurring';
}
$('schedule-kind').addEventListener('change', showScheduleFields);
$('once-zone').textContent = 'Local time on this device: ' + localZone;
if (Intl.supportedValuesOf) {
  $('timezones').replaceChildren(...Intl.supportedValuesOf('timeZone').map(zone => {
    const option = element('option'); option.value = zone; return option;
  }));
}
const weekdayInputs = new Map(weekdays.map(day => {
  const label = element('label', undefined, 'check'), input = element('input');
  input.type = 'checkbox';
  label.append(input, document.createTextNode(day));
  $('weekdays').append(label);
  return [day, input];
}));
function pad(value) { return String(value).padStart(2, '0'); }
function localDateTime(date) {
  return date.getFullYear() + '-' + pad(date.getMonth() + 1) + '-' + pad(date.getDate())
    + 'T' + pad(date.getHours()) + ':' + pad(date.getMinutes());
}
function setSchedule(schedule) {
  $('once-at').value = schedule?.utc_at ? localDateTime(new Date(schedule.utc_at)) : '';
  $('schedule-kind').value = !schedule ? 'disabled' : schedule.utc_at ? 'once' : 'recurring';
  $('recurring-time').value = schedule?.hour != null ? pad(schedule.hour) + ':' + pad(schedule.minute) : '09:00';
  $('timezone').value = schedule?.timezone || localZone;
  for (const [day, input] of weekdayInputs) input.checked = !!schedule?.weekdays?.includes(day);
  showScheduleFields();
}
async function openGoal(id) {
  const sequence = ++state.goalSequence;
  const [goal, schedule] = await Promise.all([
    request({ type: 'saved_goal', goal_id: id }, 'saved_goal'),
    request({ type: 'goal_schedule', goal_id: id }, 'goal_schedule'),
  ]);
  if (sequence !== state.goalSequence) return;
  state.goal = id;
  $('goal-heading').textContent = 'Edit goal';
  $('goal-id').value = id;
  $('goal-prompt').value = goal.prompt;
  $('run-goal').disabled = false;
  $('schedule-goal').textContent = '· ' + id;
  $('schedule-card').hidden = false;
  setSchedule(schedule.schedule);
}
async function openRun(id) {
  const sequence = ++state.runSequence;
  const run = await request({ type: 'goal_run', run_id: id }, 'goal_run');
  if (sequence !== state.runSequence) return;
  state.run = id;
  const detail = $('run-detail');
  const actions = element('div', undefined, 'actions');
  const active = ['queued', 'running'].includes(run.state);
  actions.append(button('Refresh run', task(() => openRun(id))));
  if (active) actions.append(button('Cancel run', task(async () => {
    await request({ type: 'cancel_goal_run', run_id: id }, 'goal_run');
    await Promise.all([openRun(id), refreshJobs()]);
  })));
  else actions.append(button('Continue in Chat', task(async () => {
    if (state.busy) throw Error('Finish the active chat before continuing this run.');
    const seq = ++state.openSequence;
    const history = await request({ type: 'continue_goal_run', run_id: id }, 'history');
    if (!state.busy && seq === state.openSequence) { selectView('chat'); loadHistory(history); }
  })));
  detail.replaceChildren(element('h2', run.goal_id + ' · ' + run.state),
    element('pre', run.outcome || (active ? 'Waiting for an outcome.' : 'No outcome recorded.')), actions);
}
$('refresh-jobs').addEventListener('click', task(refreshJobs));
$('goal-form').addEventListener('submit', task(async () => {
  const id = $('goal-id').value.trim(), prompt = $('goal-prompt').value.trim();
  if (!id || !prompt) throw Error('Enter a goal ID and prompt.');
  await request({ type: 'save_goal', goal_id: id, prompt });
  await Promise.all([refreshJobs(), openGoal(id)]);
  notice('Goal saved.');
}));
$('run-goal').addEventListener('click', task(async event => {
  const id = state.goal;
  if (!id || $('goal-id').value.trim() !== id) throw Error('Save or open this goal before running it.');
  const control = event.currentTarget;
  control.disabled = true;
  try {
    const run = await request({ type: 'submit_goal', goal_id: id }, 'goal_run');
    await Promise.all([refreshJobs(), openRun(run.run_id)]);
    notice('Goal submitted.');
  } finally { control.disabled = !state.goal; }
}));
$('schedule-form').addEventListener('submit', task(async () => {
  const id = state.goal;
  if (!id) return;
  let schedule = null;
  if ($('schedule-kind').value === 'once') {
    const selected = $('once-at').value, date = new Date(selected);
    if (!selected || Number.isNaN(date.valueOf()) || date <= new Date() || localDateTime(date) !== selected) throw Error('Choose a valid future local time.');
    schedule = { utc_at: date.toISOString() };
  } else if ($('schedule-kind').value === 'recurring') {
    const [hour, minute] = $('recurring-time').value.split(':').map(Number);
    const timezone = $('timezone').value.trim();
    if (!Number.isInteger(hour) || !Number.isInteger(minute) || !timezone) throw Error('Enter a time and time zone.');
    try { new Intl.DateTimeFormat('en', { timeZone: timezone }); } catch { throw Error('Enter a valid IANA time zone, e.g. Europe/Berlin.'); }
    schedule = { hour, minute, weekdays: [...weekdayInputs].filter(([, input]) => input.checked).map(([day]) => day), timezone };
  }
  const event = await request({ type: 'save_goal_schedule', goal_id: id, schedule }, 'goal_schedule');
  if (state.goal === id) setSchedule(event.schedule);
  notice(schedule ? 'Schedule saved.' : 'Schedule disabled.');
}));

const modelKey = mode => mode === 'local_only' ? 'local' : 'openai';
const settingsSections = ['model', 'skills', 'mcp', 'approvals', 'memory'];
const settingsForms = ['model-form', 'memory-form', 'settings-skill-form', 'settings-mcp-form', 'settings-approvals-form'];
let settingsWriting = false;
let settingsGeneration = 0;

function showSettings(section) {
  $('view-settings').scrollTop = 0;
  for (const key of settingsSections) $('settings-' + key).hidden = key !== section;
  document.querySelectorAll('[data-settings]').forEach(button => {
    button.setAttribute('aria-current', String(button.dataset.settings === section));
  });
}
document.querySelectorAll('[data-settings]').forEach(control => {
  control.addEventListener('click', task(async () => {
    showSettings(control.dataset.settings);
    notice();
    if (control.dataset.settings === 'approvals') await loadSavedApprovals();
  }));
});

function showModel(mode) {
  state.profileMode = mode;
  const model = state.modelDraft[modelKey(mode)];
  $('provider-row').hidden = mode !== 'local_only';
  $('model-provider').value = model.provider || '';
  $('model-url').value = model.url || '';
  $('model-name').value = model.name || '';
  $('model-context').value = model.context_limit || 0;
}
function readModelFields() {
  const mode = state.profileMode;
  if (!mode) return;
  const profile = state.modelDraft[modelKey(mode)];
  if (mode === 'local_only') profile.provider = $('model-provider').value || null;
  profile.url = $('model-url').value.trim();
  profile.name = $('model-name').value.trim();
  profile.context_limit = Number($('model-context').value);
}

function settingsListItem(title, details, controls) {
  const item = element('div', undefined, 'row');
  const content = element('div');
  content.append(element('strong', title));
  if (details) content.append(element('span', details, 'settings-detail'));
  const actions = element('div', undefined, 'actions');
  actions.append(...controls);
  item.append(content, actions);
  return item;
}
function showVmSettings() {
  $('stm').checked = !!state.vm.short_term_memory;
  $('ltm').checked = !!state.vm.long_term_memory;
  $('settings-auto-tools').checked = !!state.vm.auto_approve_tools;
  const fallbacks = state.vm.model_fallbacks;
  $('fallback-summary').textContent = fallbacks?.enabled
    ? 'Fallbacks enabled · ' + (fallbacks.models?.length || 0) + ' configured'
    : 'Model fallbacks are off.';
  $('settings-skill-list').replaceChildren(...Object.entries(state.vm.skills || {}).map(([name, skill]) =>
    settingsListItem(name, skill.path + (skill.description ? '\n' + skill.description : ''), [
      button('Remove', task(() => changeVm(previous => ({
        ...previous, skills: Object.fromEntries(Object.entries(previous.skills).filter(([id]) => id !== name)),
      }), 'Skill removed.'))),
    ])
  ));
  if (!$('settings-skill-list').children.length) $('settings-skill-list').append(element('p', 'No skills registered.', 'muted'));
  $('settings-mcp-list').replaceChildren(...Object.entries(state.vm.mcp || {}).map(([name, server]) =>
    settingsListItem(name, server.transport === 'http' ? 'HTTP server' : 'Local command · stdio', [
      button('Edit', () => editMcp(name, server)),
      button('Remove', task(() => changeVm(previous => ({
        ...previous, mcp: Object.fromEntries(Object.entries(previous.mcp).filter(([id]) => id !== name)),
      }), 'MCP server removed.'))),
    ])
  ));
  if (!$('settings-mcp-list').children.length) $('settings-mcp-list').append(element('p', 'No MCP servers configured.', 'muted'));
}
function settingsEnabled(enabled) {
  for (const id of settingsForms) $(id).inert = !enabled;
  $('refresh-settings').disabled = !!settingsWriting;
}
async function loadSettings() {
  const generation = ++settingsGeneration;
  settingsEnabled(false);
  try {
    const vm = await request({ type: 'vm_settings' }, 'vm_settings');
    if (generation !== settingsGeneration) return;
    state.vm = vm.settings;
    state.models = state.vm.models;
    state.modelDraft = structuredClone(state.models);
    $('model-mode').value = state.models.mode;
    showModel(state.models.mode);
    const model = state.models[modelKey(state.models.mode)];
    $('model-status').textContent = model?.name ? 'Configured: ' + model.name : 'No model configured';
    showVmSettings();
  } finally {
    if (generation === settingsGeneration) settingsEnabled(!!state.vm && !settingsWriting);
  }
}
async function changeVm(edit, success) {
  if (settingsWriting) return;
  if (!state.vm) throw Error('Load VM settings first.');
  const previous = state.vm;
  const settings = edit(previous);
  settingsWriting = true;
  settingsEnabled(false);
  try {
    const saved = await request({ type: 'save_vm_settings', previous, settings }, 'vm_settings');
    state.vm = saved.settings;
    showVmSettings();
    notice(success);
  } finally {
    settingsWriting = false;
    settingsEnabled(true);
  }
}
$('refresh-settings').addEventListener('click', task(async () => {
  await loadSettings();
  if (!$('settings-approvals').hidden) await loadSavedApprovals();
}));
$('model-mode').addEventListener('change', () => {
  if (!state.modelDraft) return;
  readModelFields();
  showModel($('model-mode').value);
});
$('model-form').addEventListener('submit', task(async () => {
  if (settingsWriting) return;
  if (!state.models) throw Error('Load model settings first.');
  readModelFields();
  state.modelDraft.mode = $('model-mode').value;
  settingsWriting = true;
  settingsEnabled(false);
  try {
    await request({ type: 'save_model_settings', previous: state.models, models: state.modelDraft }, 'model_settings');
    chatContext.reset();
    void chatContext.refresh(request);
    await loadSettings();
    notice('Model settings saved.');
  } finally {
    settingsWriting = false;
    settingsEnabled(true);
  }
}));
$('memory-form').addEventListener('submit', task(() => changeVm(previous => ({
  ...previous, short_term_memory: $('stm').checked, long_term_memory: $('ltm').checked,
}), 'Memory settings saved.')));
$('settings-approvals-form').addEventListener('submit', task(() => changeVm(previous => ({
  ...previous, auto_approve_tools: $('settings-auto-tools').checked,
}), 'Approval settings saved.')));
$('settings-skill-form').addEventListener('submit', task(async () => {
  const path = $('settings-skill-path').value.trim();
  if (!path) throw Error('Enter a skill path in the VM.');
  const { name, skill } = await request({ type: 'inspect_skill', path }, 'skill');
  await changeVm(previous => ({ ...previous, skills: { ...previous.skills, [name]: skill } }), 'Skill registered.');
  $('settings-skill-path').value = '';
}));

function showMcpTransport() {
  const http = $('settings-mcp-transport').value === 'http';
  $('settings-mcp-http').hidden = !http;
  $('settings-mcp-stdio').hidden = http;
  $('settings-mcp-url').disabled = $('settings-mcp-env').disabled = !http;
  $('settings-mcp-command').disabled = $('settings-mcp-args').disabled = http;
}
function editMcp(name = '', server = null) {
  $('settings-mcp-editor').open = true;
  $('settings-mcp-name').value = name;
  $('settings-mcp-name').readOnly = !!name;
  $('settings-mcp-transport').value = server?.transport || 'http';
  $('settings-mcp-url').value = server?.url || '';
  $('settings-mcp-env').value = server?.token_env || '';
  $('settings-mcp-command').value = server?.command || '';
  $('settings-mcp-args').value = server?.args?.join('\n') || '';
  showMcpTransport();
  $(name ? 'settings-mcp-transport' : 'settings-mcp-name').focus();
}
showMcpTransport();
$('settings-mcp-transport').addEventListener('change', showMcpTransport);
$('settings-mcp-new').addEventListener('click', () => editMcp());
$('settings-mcp-form').addEventListener('submit', task(async () => {
  const name = $('settings-mcp-name').value.trim();
  const editing = $('settings-mcp-name').readOnly;
  if (!name) throw Error('Enter a server name.');
  if (!editing && Object.hasOwn(state.vm?.mcp || {}, name)) throw Error('That name is already in use. Choose Edit on the existing server.');
  const transport = $('settings-mcp-transport').value;
  let server;
  if (transport === 'http') {
    const url = $('settings-mcp-url').value.trim();
    const token_env = $('settings-mcp-env').value.trim();
    if (!/^https?:\/\//i.test(url)) throw Error('Enter an HTTP or HTTPS URL.');
    const endpoint = new URL(url);
    if (endpoint.username || endpoint.password) throw Error('Keep credentials out of the endpoint URL.');
    if (token_env && !/^[A-Za-z_][A-Za-z_0-9]*$/.test(token_env)) {
      throw Error('Enter the environment variable name, not a secret value.');
    }
    server = { transport, url, token_env };
  } else {
    const command = $('settings-mcp-command').value.trim();
    if (!command) throw Error('Enter a command in the VM.');
    const args = $('settings-mcp-args').value.split('\n').filter(line => line.length);
    server = { transport, command, args };
  }
  await changeVm(previous => ({ ...previous, mcp: { ...previous.mcp, [name]: server } }), 'MCP server saved.');
  $('settings-mcp-form').reset();
  $('settings-mcp-name').readOnly = false;
  showMcpTransport();
  $('settings-mcp-editor').open = false;
}));
$('discover').addEventListener('click', task(async () => {
  const catalog = await request({ type: 'list_skills_and_mcp_tools' }, 'skills_and_mcp_tools');
  $('inventory').replaceChildren(...[
    ...catalog.skills.map(name => row(name + ' · skill')),
    ...catalog.tools.map(tool => row(tool.server + ' · ' + tool.name)),
    ...catalog.warnings.map(warning => element('p', warning, 'muted')),
  ]);
  if (!$('inventory').children.length) $('inventory').append(element('p', 'No available skills or tools.', 'muted'));
}));

async function loadSavedApprovals() {
  const event = await request({ type: 'saved_approvals' }, 'saved_approvals');
  showSavedApprovals(event.rules);
}
function showSavedApprovals(rules) {
  $('settings-rule-list').replaceChildren(...rules.map(rule => {
    const terminal = rule.Terminal;
    const mcp = rule.Mcp;
    const title = terminal ? 'Terminal · ' + terminal.command : mcp ? 'MCP · ' + mcp.server + ' / ' + mcp.tool : 'Tool approval';
    const details = terminal
      ? [terminal.args?.join(' '), terminal.operand_count ? terminal.operand_count + ' variable operand(s)' : '', terminal.workspace].filter(Boolean).join('\n')
      : '';
    return settingsListItem(title, details, [
      button('Forget', task(async () => {
        const updated = await request({ type: 'forget_approval', rule }, 'saved_approvals');
        showSavedApprovals(updated.rules);
        notice('Saved approval removed.');
      })),
    ]);
  }));
  if (!$('settings-rule-list').children.length) {
    $('settings-rule-list').append(element('p', 'No saved approvals.', 'muted'));
  }
}

function draw(id, property, now) {
  const points = [];
  let continuing = false;
  const span = id.startsWith('mini-') ? Math.max(4000, Math.min(60000, now - (state.samples[0]?.time ?? now))) : 60000;
  for (const sample of state.samples) {
    const value = sample[property];
    if (!Number.isFinite(value)) { continuing = false; continue; }
    const x = Math.max(3, 297 - (now - sample.time) * 294 / span);
    const y = 76 - Math.min(1, Math.max(value, 0)) * 72;
    points.push((continuing ? 'L' : 'M') + x.toFixed(1) + ',' + y.toFixed(1));
    continuing = true;
  }
  const path = document.createElementNS(svgNS, 'path');
  path.setAttribute('d', points.join(' '));
  $(id).replaceChildren(path);
}
function gib(bytes) { return (bytes / (1024 ** 3)).toFixed(1); }
const graphs = [
  { key: 'cpu', mini: 'mini-cpu', figure: 'cpu-chart', value: 'cpu-value', top: 'top-cpu' },
  { key: 'ram', mini: 'mini-ram', figure: 'ram-chart', value: 'ram-value', top: 'top-ram', used: 'ram_used', total: 'ram_total' },
  { key: 'storage', mini: 'mini-storage', figure: 'storage-chart', value: 'storage-value', top: 'top-storage', used: 'storage_used', total: 'storage_total' },
];
function renderMetrics(data) {
  const now = performance.now(), record = { time: now };
  for (const graph of graphs) {
    const ratio = !data ? null : graph.key === 'cpu'
      ? (Number.isFinite(data.cpu_percent) ? data.cpu_percent / 100 : null)
      : data[graph.total] > 0 && Number.isFinite(data[graph.used]) ? data[graph.used] / data[graph.total] : null;
    record[graph.key] = ratio;
    const percent = ratio === null ? '—' : (ratio > 0 && ratio < .01 ? '<1' : Math.round(ratio * 100)) + '%';
    $(graph.top).textContent = percent;
    $(graph.value).textContent = ratio === null || graph.key === 'cpu'
      ? percent : gib(data[graph.used]) + ' / ' + gib(data[graph.total]) + ' GiB';
  }
  state.samples = state.samples.filter(sample => now - sample.time <= 60000);
  state.samples.push(record);
  for (const graph of graphs) {
    draw(graph.mini, graph.key, now);
    if ($('vm-status').open) draw(graph.figure, graph.key, now);
  }
  $('connection-dot').classList.toggle('connected', !!data);
  $('connection-label').textContent = data ? 'VM live' : 'Offline';
  $('status-button').title = data ? 'VM metrics · click to expand' : 'VM not connected';
  $('metrics-info').textContent = !data ? 'VM unavailable. The charts show the last samples.' :
    record.cpu === null ? 'Waiting for a second CPU sample…' : 'Last 60 seconds · updates every 2 seconds';
}
async function pullMetrics() {
  if (state.metricsPending || document.hidden) return;
  const controller = new AbortController();
  state.metricsPending = controller;
  const expiry = setTimeout(() => controller.abort(), 4500);
  try {
    const response = await fetch('/api/status', { cache: 'no-store', signal: controller.signal });
    if (!response.ok) throw Error('VM unavailable');
    renderMetrics(await response.json());
  } catch {
    if (!document.hidden) renderMetrics(null);
  } finally {
    clearTimeout(expiry);
    state.metricsPending = null;
  }
}
function stopPolling() {
  if (state.metricsTimer !== null) clearInterval(state.metricsTimer);
  state.metricsTimer = null;
  state.metricsPending?.abort();
}
function startPolling() {
  if (state.metricsTimer !== null || document.hidden) return;
  pullMetrics();
  state.metricsTimer = setInterval(pullMetrics, 2000);
}
$('status-button').addEventListener('click', () => {
  if (!$('vm-status').open) $('vm-status').showModal();
  for (const graph of graphs) draw(graph.figure, graph.key, performance.now());
});
document.addEventListener('visibilitychange', () => {
  if (document.hidden) stopPolling(); else startPolling();
});

selectView('chat');
renderChat();
task(() => openChat(null, { latest: true }))();
void chatContext.refresh(request);
startPolling();
