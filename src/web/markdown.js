'use strict';

(() => {
  // Conversations may contain model output or tool data. Never pass them to
  // an HTML parser, and never activate embedded images, HTML or script URLs.
  const PREVIEW_LIMIT = 128 * 1024;
  const INLINE_LIMIT = 8 * 1024;
  const LINE_LIMIT = 4096;
  const MAX_DEPTH = 6;
  const text = value => document.createTextNode(value);
  const el = (tag, content) => {
    const node = document.createElement(tag);
    if (content !== undefined) node.textContent = content;
    return node;
  };

  function linkUrl(candidate) {
    // Refuse relative paths, control characters, and all non-web schemes.
    if (!/^https?:\/\//i.test(candidate) || /[\s\u0000-\u001f\u007f]/.test(candidate)) return null;
    try {
      const url = new URL(candidate);
      return ['https:', 'http:'].includes(url.protocol) && !url.username && !url.password ? url.href : null;
    } catch { return null; }
  }

  function inline(parent, value, depth = 0) {
    if (depth >= MAX_DEPTH || value.length > INLINE_LIMIT) {
      parent.append(text(value));
      return;
    }
    const tokens = /\\([\\`*{}\[\]()#+.!_>~|\-])|(`{1,8})([^`\n]{1,2048})\2(?!`)|(!?)\[([^\[\]\n]{1,256})\]\((?:<([^<>\n]{1,2048})>|([^\s()<>]{1,2048}))\)|\*\*([^*\n]{1,2048})\*\*|__([^_\n]{1,2048})__|~~([^~\n]{1,2048})~~|\*([^*\n]{1,2048})\*|(?<!\w)_([^_\n]{1,2048})_(?!\w)|( {2,}|\\)\n/g;
    let end = 0;
    for (const match of value.matchAll(tokens)) {
      if (end < match.index) parent.append(text(value.slice(end, match.index)));
      end = match.index + match[0].length;
      if (match[1]) {
        parent.append(text(match[1]));
      } else if (match[2]) {
        const code = match[3];
        parent.append(el('code', code.startsWith(' ') && code.endsWith(' ') && /\S/.test(code)
          ? code.slice(1, -1) : code));
      } else if (match[5]) {
        const destination = linkUrl(match[6] || match[7]);
        if (match[4] || !destination) {
          parent.append(text(match[0]));
        } else {
          const link = el('a');
          link.href = destination;
          link.target = '_blank';
          link.rel = 'noopener noreferrer';
          inline(link, match[5], MAX_DEPTH);
          parent.append(link);
        }
      } else if (match[8] || match[9] || match[10] || match[11] || match[12]) {
        const node = el(match[10] ? 'del' : match[8] || match[9] ? 'strong' : 'em');
        inline(node, match[8] || match[9] || match[10] || match[11] || match[12], depth + 1);
        parent.append(node);
      } else {
        parent.append(el('br'));
      }
    }
    if (end < value.length) parent.append(text(value.slice(end)));
  }

  const fence = line => /^ {0,3}(`{3,}|~{3,})\s*(.*?)\s*$/.exec(line);
  const heading = line => /^ {0,3}(#{1,6})\s+(.+?)\s*$/.exec(line);
  const quote = line => /^ {0,3}> ?(.*)$/.exec(line);
  const listItem = line => /^( {0,3})([-+*]|\d{1,9}[.)])[ \t]+(.*)$/.exec(line);
  const ruler = line => /^ {0,3}(?:(?:\*\s*){3,}|(?:-\s*){3,}|(?:_\s*){3,})$/.test(line);

  function cells(line) {
    const stripped = line.trim().replace(/^\|/, '').replace(/(?<!\\)\|$/, '');
    return stripped.split(/(?<!\\)\|/).map(cell => cell.trim().replace(/\\\|/g, '|'));
  }
  function tableHeader(lines, i) {
    if (!lines[i]?.includes('|') || !lines[i + 1]?.includes('|')) return null;
    const heads = cells(lines[i]);
    const delimiters = cells(lines[i + 1]);
    return heads.length <= 20 && heads.length === delimiters.length
      && delimiters.every(value => /^:?-{3,}:?$/.test(value)) ? heads : null;
  }
  function setext(lines, i) {
    return lines[i]?.trim() && /^ {0,3}(=+|-+)\s*$/.exec(lines[i + 1] || '');
  }

  function blocks(parent, lines, depth) {
    for (let i = 0; i < lines.length;) {
      const line = lines[i];
      if (!line.trim()) {
        i++;
        continue;
      }
      const opening = fence(line);
      if (opening) {
        i++;
        const body = [];
        for (; i < lines.length; i++) {
          const closing = fence(lines[i]);
          if (closing && closing[1][0] === opening[1][0] &&
              closing[1].length >= opening[1].length && !closing[2]) {
            i++;
            break;
          }
          body.push(lines[i]);
        }
        const pre = el('pre');
        pre.append(el('code', body.join('\n')));
        parent.append(pre);
        continue;
      }
      const title = heading(line);
      if (title) {
        const node = el('h' + title[1].length);
        inline(node, title[2].replace(/\s+#+$/, ''));
        parent.append(node);
        i++;
        continue;
      }
      if (ruler(line)) {
        parent.append(el('hr'));
        i++;
        continue;
      }
      if (depth < MAX_DEPTH && quote(line)) {
        const node = el('blockquote');
        const inside = [];
        for (; i < lines.length; i++) {
          const match = quote(lines[i]);
          if (!match) break;
          inside.push(match[1]);
        }
        blocks(node, inside, depth + 1);
        parent.append(node);
        continue;
      }
      const firstItem = listItem(line);
      if (firstItem && depth < MAX_DEPTH) {
        const ordered = /^\d/.test(firstItem[2]);
        const list = el(ordered ? 'ol' : 'ul');
        if (ordered) list.start = parseInt(firstItem[2], 10);
        for (; i < lines.length;) {
          const match = listItem(lines[i]);
          if (!match || match[1].length !== firstItem[1].length ||
              /^\d/.test(match[2]) !== ordered || ruler(lines[i])) break;
          const item = el('li');
          const body = [match[3]];
          // Indented continuation/nested lists follow the same marker width.
          const indent = match[1].length + match[2].length + 1;
          i++;
          for (; i < lines.length && lines[i].startsWith(' '.repeat(indent)); i++) {
            body.push(lines[i].slice(indent));
          }
          if (body.length > 1) blocks(item, body, depth + 1);
          else inline(item, body[0]);
          list.append(item);
        }
        parent.append(list);
        continue;
      }
      const heads = tableHeader(lines, i);
      if (heads) {
        const wrapper = el('div');
        wrapper.className = 'markdown-table';
        const table = el('table');
        const head = el('thead');
        const body = el('tbody');
        const appendRow = (group, columns, header) => {
          const row = el('tr');
          heads.forEach((_, column) => {
            const cell = el(header ? 'th' : 'td');
            if (header) cell.scope = 'col';
            inline(cell, columns[column] || '');
            row.append(cell);
          });
          group.append(row);
        };
        appendRow(head, heads, true);
        i += 2;
        for (; i < lines.length && lines[i].trim() && lines[i].includes('|'); i++) {
          appendRow(body, cells(lines[i]), false);
        }
        table.append(head, body);
        wrapper.append(table);
        parent.append(wrapper);
        continue;
      }
      const underlined = setext(lines, i);
      if (underlined) {
        const node = el(underlined[1][0] === '=' ? 'h1' : 'h2');
        inline(node, line.trim());
        parent.append(node);
        i += 2;
        continue;
      }
      const paragraph = el('p');
      const body = [line];
      i++;
      while (i < lines.length && lines[i].trim() && !fence(lines[i]) &&
             !heading(lines[i]) && !ruler(lines[i]) &&
             (depth >= MAX_DEPTH || !quote(lines[i]) && !listItem(lines[i])) &&
             !tableHeader(lines, i) && !setext(lines, i)) body.push(lines[i++]);
      inline(paragraph, body.join('\n').trim());
      parent.append(paragraph);
    }
  }

  globalThis.plutoMarkdown = value => {
    const input = String(value ?? '');
    const fragment = document.createDocumentFragment();
    const lines = input.slice(0, PREVIEW_LIMIT).replace(/\r\n?/g, '\n').split('\n');
    blocks(fragment, lines.slice(0, LINE_LIMIT), 0);
    if (input.length > PREVIEW_LIMIT || lines.length > LINE_LIMIT) {
      const note = el('p', 'Preview truncated. Copy the message to get the full text.');
      note.className = 'muted';
      fragment.append(note);
    }
    return fragment;
  };
})();
