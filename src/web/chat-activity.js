'use strict';

(() => {
  const PREVIEW_LIMIT = 700;
  const ROW_LIMIT = 100;
  const phaseLabel = {
    AwaitingApproval: 'Waiting for approval',
    Running: 'Running',
    AutoApproved: 'Running · saved approval',
    GloballyAutoApproved: 'Running · auto-approved',
  };
  const labels = {
    succeeded: 'Completed', failed: 'Failed', skipped: 'Skipped',
    running: 'Running', waiting: 'Waiting for approval', loaded: 'Loaded',
  };

  function node(tag, value, className) {
    const element = document.createElement(tag);
    if (value !== undefined) element.textContent = value;
    if (className) element.className = className;
    return element;
  }
  function string(value, limit = PREVIEW_LIMIT) {
    if (typeof value !== 'string') return '';
    return value.length > limit ? value.slice(0, limit) + '…' : value;
  }
  function decoded(value) {
    if (typeof value !== 'string' || value.length > 12_050) return value;
    try { return JSON.parse(value); } catch { return value; }
  }
  function outcome(value) {
    const data = decoded(value);
    if (typeof data === 'string') {
      return {
        detail: string(data),
        status: data.startsWith('Tool error:') ? 'failed' :
          data.startsWith('The user declined this action.') ? 'skipped' : 'succeeded',
      };
    }
    if (!data || typeof data !== 'object') return { detail: '', status: 'succeeded' };
    if (typeof data.error === 'string') return { detail: string(data.error), status: 'failed' };
    if (typeof data.reason === 'string') return { detail: string(data.reason), status: 'skipped' };
    if ('exit_code' in data) {
      // Only display the bounded process output, never raw invocation arguments.
      const detail = [
        Number.isInteger(data.exit_code) ? 'Exit code ' + data.exit_code : 'No exit code reported',
        typeof data.stdout === 'string' && data.stdout ? 'stdout\n' + string(data.stdout) +
          (data.stdout_truncated ? '\n[Output truncated]' : '') : '',
        typeof data.stderr === 'string' && data.stderr ? 'stderr\n' + string(data.stderr) +
          (data.stderr_truncated ? '\n[Output truncated]' : '') : '',
      ].filter(Boolean).join('\n\n');
      return { status: data.exit_code === 0 ? 'succeeded' : 'failed', detail };
    }
    const items = Array.isArray(data.content)
      ? data.content.filter(item => item && item.type === 'text' && typeof item.text === 'string')
      : [];
    const matched = Array.isArray(data.matches) ? data.matches.slice(0, 6).map(item => {
      const target = string(item?.name, 120);
      const server = string(item?.server, 100);
      return target && (server ? server + ' · ' : '') + target;
    }).filter(Boolean) : [];
    return {
      status: data.isError === true ? 'failed' : 'succeeded',
      detail: string(items.slice(0, 3).map(item => string(item.text)).join('\n\n') ||
        (matched.length ? 'Matches\n' + matched.join('\n') : '')),
    };
  }
  function savedRows(runs) {
    if (!Array.isArray(runs)) return [];
    return runs.slice(0, ROW_LIMIT).map(run => {
      const skill = run?.tool === 'load_skill';
      const successful = run?.status === 'succeeded';
      const result = outcome(run?.result);
      return {
        kind: skill ? 'skill' : 'tool',
        title: string((skill ? run?.args?.name : '') || run?.action || run?.tool, 120) || (skill ? 'Skill' : 'Tool'),
        action: skill ? '' : string(run?.purpose, 180),
        status: skill && successful ? 'loaded' : run?.status,
        detail: skill && successful ? '' : result.detail,
      };
    });
  }
  function activityName(activity, skill) {
    return string(activity?.name, 120) || (skill ? 'Skill' : 'Tool');
  }
  function liveRow(activity, skill) {
    return {
      kind: skill ? 'skill' : 'tool',
      title: activityName(activity, skill),
      action: skill ? '' : string(activity?.action, 180),
      status: 'running',
      detail: '',
      resultReceived: false,
    };
  }

  function buildNode(rows, live, hiddenCount) {
    const box = node('details', undefined, 'turn-activity');
    box.open = live;
    const counts = ['skill', 'tool'].map(kind => [kind, rows.filter(row => row.kind === kind).length]);
    const summary = counts.filter(([, count]) => count)
      .map(([kind, count]) => count + ' ' + kind + (count === 1 ? '' : 's'))
      .join(' · ');
    const title = node('summary', undefined, 'turn-activity-summary');
    title.append(node('span', 'Turn activity'), node('span', summary, 'turn-activity-count'));
    box.append(title);
    const list = node('ul', undefined, 'turn-activity-list');
    for (const row of rows) {
      const item = node('li', undefined, 'turn-activity-row');
      const header = node('div', undefined, 'turn-activity-heading');
      const type = row.kind === 'skill' ? 'Skill' : 'Tool';
      const known = Object.hasOwn(labels, row.status);
      const status = known ? labels[row.status] : 'Activity recorded';
      header.append(node('span', type, 'turn-activity-kind'), node('strong', row.title),
        node('span', row.phase || status, 'turn-activity-status turn-activity-' + (known ? row.status : 'unknown')));
      item.append(header);
      if (row.action) item.append(node('p', row.action, 'turn-activity-action'));
      if (row.detail) {
        const output = node('details', undefined, 'turn-activity-output');
        output.append(node('summary', 'Result preview'), node('pre', row.detail));
        item.append(output);
      }
      list.append(item);
    }
    box.append(list);
    if (hiddenCount) box.append(node('p', hiddenCount + ' additional activities not shown.', 'turn-activity-action'));
    return box;
  }

  function create() {
    const rows = [];
    let omitted = 0;
    const append = row => {
      if (rows.length >= ROW_LIMIT) {
        omitted++;
        return row;
      }
      rows.push(row);
      return row;
    };
    const recent = (activity, skill) => {
      const title = activityName(activity, skill);
      const action = skill ? '' : string(activity?.action, 180);
      return rows.findLast(row =>
        row.kind === (skill ? 'skill' : 'tool') && row.title === title &&
        row.action === action && !row.resultReceived);
    };
    return {
      clear() { rows.length = 0; omitted = 0; },
      record(event) {
        const update = event?.update;
        if (update?.kind === 'tool') {
          const activity = update.activity;
          const skill = activity?.action === 'Load skill instructions';
          const row = recent(activity, skill) || append(liveRow(activity, skill));
          row.status = update.phase === 'AwaitingApproval' ? 'waiting' : 'running';
          row.phase = Object.hasOwn(phaseLabel, update.phase) ? phaseLabel[update.phase] : '';
          return true;
        }
        if (update?.kind === 'skill') {
          const activity = { name: update.name };
          const row = recent(activity, true) || append(liveRow(activity, true));
          row.status = 'loaded';
          row.phase = '';
          return true;
        }
        if (event?.activity?.kind === 'tool_result') {
          const result = event.activity.result;
          if (!result?.activity) return false;
          const skill = result.loaded_skill || result.activity.action === 'Load skill instructions';
          const row = recent(result.activity, skill) || append(liveRow(result.activity, skill));
          const output = outcome(result.output);
          row.status = skill && result.loaded_skill ? 'loaded' : output.status;
          // The skill output is the skill instructions, not a result preview.
          row.detail = skill && result.loaded_skill ? '' : output.detail;
          row.phase = '';
          row.resultReceived = true;
          return true;
        }
        return false;
      },
      render(runs, includeLive = false) {
        const saved = Array.isArray(runs) && runs.length;
        const activities = saved ? savedRows(runs) : includeLive ? rows : [];
        if (!activities.length) return null;
        return buildNode(activities, includeLive && !saved,
          saved ? Math.max(0, runs.length - ROW_LIMIT) : omitted);
      },
    };
  }

  globalThis.plutoChatActivity = { create };
})();
