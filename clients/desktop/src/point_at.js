// What of a page the user points at, for their next prompt: the element at a point of it, with where the
// point is in a picture's own pixels if `pixels`, or, without a point, the text that is selected. It runs
// in a world that the page cannot reach.
((x, y, pixels) => {
  const flat = (text) => text.trim().replace(/\s+/g, ' ');
  const says = (el) => flat(el.innerText || (/^(text|tspan)$/.test(el.tagName) && el.textContent) || el.getAttribute('aria-label')
    || el.getAttribute('alt') || (el.type !== 'password' && typeof el.value === 'string' && el.value) || '');

  // A unique id, else a name that is there once, else the way down from the nearest unique id.
  const selectorFor = (el) => {
    const doc = el.ownerDocument;
    const once = (selector) => { try { return doc.querySelectorAll(selector).length === 1; } catch { return false; } };
    const id = (node) => node.id && once(`#${CSS.escape(node.id)}`) ? `#${CSS.escape(node.id)}` : null;
    if (id(el)) return id(el);
    for (const name of ['data-testid', 'data-test', 'aria-label', 'name']) {
      const value = el.getAttribute(name);
      const selector = value && `${el.tagName.toLowerCase()}[${name}="${value.replace(/["\\]/g, '\\$&')}"]`;
      if (selector && once(selector)) return selector;
    }
    const parts = [];
    for (let node = el; node && node !== doc.documentElement; node = node.parentElement) {
      if (node !== el && id(node)) {
        parts.unshift(id(node));
        break;
      }
      const alike = node.parentElement ? [...node.parentElement.children].filter((other) => other.tagName === node.tagName) : [];
      const tag = node.tagName.toLowerCase();
      parts.unshift(alike.length > 1 ? `${tag}:nth-of-type(${alike.indexOf(node) + 1})` : tag);
    }
    return parts.join(' > ');
  };

  // Text that lies over the page and lets the pointer through is still what the user sees there.
  const hit = (doc, x, y) => {
    const under = doc.elementFromPoint(x, y);
    const all = new doc.defaultView.CSSStyleSheet();
    all.replaceSync('*, *::before, *::after { pointer-events: auto !important; }');
    const sheets = doc.adoptedStyleSheets;
    doc.adoptedStyleSheets = [...sheets, all];
    const over = doc.elementFromPoint(x, y);
    doc.adoptedStyleSheets = sheets;
    return over && over !== under && !over.contains(under) && says(over) ? over : under;
  };

  const inside = (el) => {
    const box = el.getBoundingClientRect(), style = getComputedStyle(el), width = (name) => parseFloat(style[name]) || 0;
    const [left, top] = ['Left', 'Top'].map((side) => width(`border${side}Width`) + width(`padding${side}`));
    return {
      left: box.left + left, top: box.top + top,
      width: box.width - left - width('borderRightWidth') - width('paddingRight'),
      height: box.height - top - width('borderBottomWidth') - width('paddingBottom'), style,
    };
  };

  // Where the point is in the pixels of a canvas, a video or an image, however the page fits those.
  const pixel = (el, x, y) => {
    const [w, h] = { CANVAS: [el.width, el.height], VIDEO: [el.videoWidth, el.videoHeight], IMG: [el.naturalWidth, el.naturalHeight] }[el.tagName] ?? [];
    const box = inside(el);
    if (!(w > 0 && h > 0 && box.width > 0 && box.height > 0)) return undefined;
    const fit = el.tagName === 'VIDEO' && box.style.objectFit === 'fill' ? 'contain' : box.style.objectFit;
    const contain = Math.min(box.width / w, box.height / h);
    const scale = { contain, cover: Math.max(box.width / w, box.height / h), none: 1, 'scale-down': Math.min(1, contain) }[fit];
    const [wide, high] = scale ? [w * scale, h * scale] : [box.width, box.height];
    const place = (part, free) => part?.endsWith('%') ? free * parseFloat(part) / 100 : part?.endsWith('px') ? parseFloat(part) : free / 2;
    const [across, down] = box.style.objectPosition.split(/\s+/);
    const at = [
      Math.floor((x - box.left - place(across, box.width - wide)) * w / wide),
      Math.floor((y - box.top - place(down, box.height - high)) * h / high),
    ];
    return at[0] >= 0 && at[1] >= 0 && at[0] < w && at[1] < h ? { x: at[0], y: at[1], w, h } : undefined;
  };

  // An element of a frame is named in the frame's own document if that has an address, or else as the frame.
  const describe = (el, text = says(el).slice(0, 120)) => {
    const box = el.getBoundingClientRect();
    let [left, top, named] = [box.left, box.top, el];
    for (let view = el.ownerDocument.defaultView; view !== window; view = view.parent) {
      const frame = inside(view.frameElement);
      left += frame.left;
      top += frame.top;
      if (!/^https?:/.test(named.ownerDocument.URL)) named = view.frameElement;
    }
    const selector = selectorFor(named);
    return selector ? {
      selector, text, x: left, y: top, w: box.width, h: box.height, url: named.ownerDocument.URL, framed: named.ownerDocument !== document,
    } : null;
  };

  const within = (el) => { try { return /^I?FRAME$/.test(el.tagName) ? el.contentDocument : null; } catch { return null; } };

  if (x === undefined) {
    const selection = (doc) => {
      const range = doc.getSelection();
      if (range?.rangeCount && !range.isCollapsed && flat(range.toString())) return range;
      const inner = doc.activeElement && within(doc.activeElement);
      return inner ? selection(inner) : null;
    };
    const chosen = selection(document);
    if (chosen) {
      const around = chosen.getRangeAt(0).commonAncestorContainer;
      const el = around.nodeType === 1 ? around : around.parentElement;
      return el && describe(el, flat(chosen.toString()).slice(0, 500));
    }
    let focused = document.activeElement;
    for (let inner = focused && within(focused); inner; inner = within(focused)) focused = inner.activeElement;
    return focused && focused !== focused.ownerDocument.body ? describe(focused) : null;
  }
  let el = hit(document, x, y);
  for (let inner = el && within(el); inner; inner = within(el)) {
    const frame = inside(el);
    const next = hit(inner, x - frame.left, y - frame.top);
    if (!next) break;
    [x, y, el] = [x - frame.left, y - frame.top, next];
  }
  const found = el && describe(el);
  if (found && pixels) found.point = pixel(el, x, y);
  return found;
})
