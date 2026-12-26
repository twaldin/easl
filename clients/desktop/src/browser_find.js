(owner, action, query, index) => {
  const state = globalThis.__easlFind ??= { owner: 0, documents: [], matches: [], current: null };
  if (action !== 'search' && owner !== state.owner) return { count: 0, at: 0 };
  const all = 'easl-find-all', active = 'easl-find-current';
  if (action === 'search' || action === 'close') {
    for (const { doc, sheet } of state.documents) {
      const highlights = doc.defaultView?.CSS.highlights;
      highlights?.delete(all);
      highlights?.delete(active);
      doc.adoptedStyleSheets = doc.adoptedStyleSheets.filter(item => item !== sheet);
    }
    Object.assign(state, { owner, documents: [], matches: [], current: null });
    if (action !== 'close' && query) {
      const literal = new RegExp(query.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'giu');
      const search = doc => {
        const view = doc.defaultView, root = doc.body;
        if (!view || !root) return;
        const local = new view.Highlight(), nodes = [], frames = [];
        let text = '', block;
        const walk = element => {
          if (element.matches('script, style, noscript, template, select, textarea')) return;
          const style = view.getComputedStyle(element);
          if (style.display === 'none' || style.contentVisibility === 'hidden') return;
          if (element.matches('br, iframe, frame')) {
            if (element.contentDocument) frames.push([text.length, element.contentDocument]);
            text += '\u0000';
            return;
          }
          const previous = block;
          if (style.display !== 'inline' && style.display !== 'contents') block = element;
          for (const child of element.childNodes) {
            if (child.nodeType === Node.ELEMENT_NODE) walk(child);
            if (child.nodeType !== Node.TEXT_NODE || style.visibility !== 'visible' || !child.length) continue;
            if (nodes.length && nodes[nodes.length - 1].block !== block) text += '\u0000';
            nodes.push({ at: text.length, node: child, block });
            text += child.data;
          }
          block = previous;
        };
        walk(root);
        let first = 0, last = 0, frame = 0;
        for (const match of text.matchAll(literal)) {
          while (frame < frames.length && frames[frame][0] <= match.index) search(frames[frame++][1]);
          if (match[0].includes('\u0000')) continue;
          const end = match.index + match[0].length;
          while (first + 1 < nodes.length && nodes[first + 1].at <= match.index) ++first;
          while (last + 1 < nodes.length && nodes[last + 1].at < end) ++last;
          const a = nodes[first], b = nodes[last], range = doc.createRange();
          range.setStart(a.node, match.index - a.at);
          range.setEnd(b.node, end - b.at);
          state.matches.push(range);
          local.add(range);
        }
        while (frame < frames.length) search(frames[frame++][1]);
        if (local.size) {
          const sheet = new view.CSSStyleSheet();
          sheet.replaceSync('::highlight(easl-find-all) { background: #ffdf73; color: #231b09 } ::highlight(easl-find-current) { background: #ff9f38; color: #211005 }');
          doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sheet];
          view.CSS.highlights.set(all, local);
          state.documents.push({ doc, sheet });
        }
      };
      search(document);
    }
  }
  const count = state.matches.length;
  if (action !== 'pick') return { count, at: 0 };
  state.current?.startContainer.ownerDocument.defaultView?.CSS.highlights.delete(active);
  const range = state.current = state.matches[index] ?? null;
  const view = range?.startContainer.ownerDocument.defaultView;
  if (view && range.startContainer.isConnected) {
    const highlighted = new view.Highlight(range);
    highlighted.priority = 1;
    view.CSS.highlights.set(active, highlighted);
    range.startContainer.parentElement.scrollIntoView({ block: 'nearest', inline: 'nearest' });
    const rect = range.getBoundingClientRect();
    if (rect.top < 32 || rect.bottom > view.innerHeight) {
      view.scrollBy({ top: rect.top - view.innerHeight / 2, behavior: 'instant' });
    }
  }
  return { count, at: range ? index + 1 : 0 };
}
