// Runs before any script of a web page that this app draws, in each of its frames, in a world that
// the page cannot reach. `easlPage` tells the host; the host calls what `easlHost` has.
(() => {
  const say = (...told) => easlPage(JSON.stringify(told));
  const main = window === top;
  const deep = (root) => {
    let at = root.activeElement;
    while (at?.shadowRoot?.activeElement) at = at.shadowRoot.activeElement;
    return at;
  };

  // Whether the page itself used a wheel: what it leaves scrolls the canvas.
  const scrolls = (path, dx, dy) => path.some((el) => {
    if (!(el instanceof Element)) return false;
    const root = el === document.scrollingElement;
    const style = getComputedStyle(el);
    const can = (overflow, at, room, by) => by !== 0
      && (root ? overflow !== 'hidden' && overflow !== 'clip' : overflow === 'auto' || overflow === 'scroll')
      && (by > 0 ? at < room - 1 : at > 0);
    return can(style.overflowY, el.scrollTop, el.scrollHeight - el.clientHeight, dy)
      || can(style.overflowX, el.scrollLeft, el.scrollWidth - el.clientWidth, dx);
  });
  addEventListener('wheel', (event) => {
    const used = !main || event.ctrlKey || scrolls(event.composedPath(), event.deltaX, event.deltaY);
    setTimeout(() => say('wheel', used || event.defaultPrevented));
  }, { capture: true, passive: true });

  // What the user put into the page is gone once it loads again.
  addEventListener('input', (event) => { if (event.isTrusted) say('input', null); }, { capture: true, passive: true });
  // A frame of another site does not run this.
  for (const turn of ['focus', 'blur']) addEventListener(turn, (event) => {
    if (event.target === window) say('framed', turn === 'blur' && deep(document) instanceof HTMLIFrameElement);
  }, true);

  // The browser's own shortcuts are for its window, which nobody sees. The page hears each first:
  // a listener added during the capture phase runs after all of the page's own.
  const own = (event) => {
    const { ctrlKey: ctrl, altKey: alt, shiftKey: shift, key } = event;
    if (/^F([136-9]|1[0-2])$/.test(key)) return true;
    if (alt && !ctrl) return ['Home', 'f', 'e', 'd', 'F4'].includes(key);
    if (!ctrl) return false;
    if (key === 'Tab' || key === 'PageUp' || key === 'PageDown' || key === 'F4' || key === 'F5') return key !== 'F5';
    const at = deep(document);
    const writes = at?.isContentEditable || at?.matches?.('input, textarea');
    if (shift && !'zvarc'.includes(key.toLowerCase())) return !writes || key.length === 1;
    return 'tnwqospfghjdlke0123456789-=+'.includes(key.toLowerCase()) || (key.toLowerCase() === 'u' && !writes);
  };
  const guard = (event) => { if (own(event)) event.preventDefault(); };
  addEventListener('keydown', (event) => {
    if (!event.isTrusted) return;
    removeEventListener('keydown', guard);
    addEventListener('keydown', guard);
  }, true);

  // The same for its menu: a page that has none of its own leaves the click to the tile's.
  const menuless = (event) => {
    if (event.defaultPrevented) return;
    event.preventDefault();
    say('menu', null);
  };
  addEventListener('contextmenu', (event) => {
    if (!event.isTrusted) return;
    removeEventListener('contextmenu', menuless);
    addEventListener('contextmenu', menuless);
  }, true);

  // Alt opens a link in the user's own browser, where this one would download it.
  const link = (event) => event.composedPath().find((el) => el instanceof Element && el.matches('a[href], area[href]'))?.href;
  const elsewhere = (event) => {
    const href = link(event);
    if (!event.altKey || event.defaultPrevented || typeof href !== 'string' || !/^https?:/.test(href) || href.length > 8192) return;
    event.preventDefault();
    say('elsewhere', href);
  };
  addEventListener('click', (event) => {
    if (!event.isTrusted || !event.altKey || event.ctrlKey || event.metaKey) return;
    removeEventListener('click', elsewhere);
    addEventListener('click', elsewhere);
  }, true);

  const clipboard = navigator.clipboard;
  if (clipboard && 'onclipboardchange' in clipboard) {
    clipboard.addEventListener('clipboardchange', () => say('clipboard', null));
  } else {
    // Older Chrome does not tell on a write; copy and cut still have their editing events.
    for (const type of ['copy', 'cut']) {
      addEventListener(type, (event) => {
        if (event.isTrusted) setTimeout(() => say('clipboard', null), 50);
      }, true);
    }
  }

  const selected = () => {
    const at = deep(document);
    if (at instanceof HTMLTextAreaElement || (at instanceof HTMLInputElement && at.type !== 'password' && at.selectionStart !== null)) {
      return at.value.slice(at.selectionStart, at.selectionEnd);
    }
    return at instanceof HTMLInputElement ? '' : String(getSelection());
  };
  if (navigator.platform.startsWith('Linux')) {
    const primary = () => {
      const text = selected();
      if (text && text.length <= 1024 * 1024) say('primary-copy', text);
    };
    addEventListener('keyup', (event) => {
      if (event.isTrusted && (event.shiftKey || event.ctrlKey && event.key.toLowerCase() === 'a')) setTimeout(primary);
    }, true);
    addEventListener('mouseup', (event) => {
      if (!event.isTrusted || (event.button !== 0 && event.button !== 1)) return;
      const path = event.composedPath();
      setTimeout(() => {
        if (event.defaultPrevented) return;
        if (event.button === 0) return primary();
        const at = deep(document);
        if (!path.some((el) => el === at || at?.isContentEditable && el instanceof Element && at.contains(el))) return;
        if (path.some((el) => el instanceof Element && el.matches('a[href], area[href]'))) return;
        if (at?.isContentEditable || at?.matches('textarea:not([readonly]), input:not([readonly]):is([type=password], [type=text], [type=search], [type=email], [type=url], [type=tel], :not([type]))')) {
          say('primary-paste', null);
        }
      });
    }, true);
  }

  // A menu of the browser is a window of its own, which no frame shows.
  let select = null, token = 0;
  const anchor = (el) => {
    let { x, y, width, height } = el.getBoundingClientRect();
    for (let win = window; win !== win.top; win = win.parent) {
      const frame = win.frameElement;
      if (!frame) return null;
      const rect = frame.getBoundingClientRect();
      const sx = rect.width / frame.offsetWidth, sy = rect.height / frame.offsetHeight;
      x = rect.x + (x + frame.clientLeft) * sx;
      y = rect.y + (y + frame.clientTop) * sy;
      width *= sx;
      height *= sy;
    }
    return [x, y, width, height].map(Math.round);
  };
  const open = (el) => {
    if (!el.options.length) return;
    select = el;
    const choices = [], groups = [], disabled = [];
    let group = null;
    for (const option of el.options) {
      const parent = option.parentElement instanceof HTMLOptGroupElement ? option.parentElement : null;
      if (parent && parent !== group) groups.push([choices.length, choices.length, parent.label]);
      if (parent) groups.at(-1)[1]++;
      group = parent;
      if (option.matches(':disabled')) disabled.push(choices.length);
      choices.push(option.label.trim());
    }
    say('select', {
      token: ++token, choices, groups, disabled, anchor: anchor(el),
      selected: el.selectedIndex < 0 ? null : el.selectedIndex,
    });
  };
  const menu = (event) => {
    const el = event.composedPath().find((el) => el instanceof HTMLSelectElement);
    return el && !el.multiple && el.size <= 1 && !el.matches(':disabled') ? el : null;
  };
  addEventListener('mousedown', (event) => {
    if (!event.isTrusted || event.button !== 0) return;
    const el = menu(event);
    if (!el || event.defaultPrevented) return;
    event.preventDefault();
    el.focus();
    open(el);
  });
  addEventListener('keydown', (event) => {
    if (!event.isTrusted || event.defaultPrevented) return;
    const el = menu(event);
    if (!el || !([' ', 'Enter', 'F4'].includes(event.key) || (event.altKey && event.key.startsWith('Arrow')))) return;
    event.preventDefault();
    open(el);
  });

  let fileOver = null, fileDrop = null;
  const fileEvent = event => event.isTrusted && event.dataTransfer?.types.includes('Files');
  const fileField = event => event.composedPath().find(el => el instanceof HTMLInputElement && el.type === 'file');
  const canTakeFiles = (field, count) => field && !field.matches(':disabled') && (field.multiple || count === 1);
  const armedDrop = event => fileDrop && performance.now() < fileDrop.until && fileEvent(event);
  addEventListener('dragover', event => {
    if (!fileEvent(event)) return;
    // CDP performs another dragover just before drop. Even if the target changed, don't let
    // Chrome treat a file as a URL. Let its own file input receive files without an override.
    const field = fileField(event);
    if (armedDrop(event) && !canTakeFiles(field, fileDrop.count)) event.preventDefault();
    fileOver = [event, field];
    say('file-over', null);
  }, true);
  addEventListener('drop', event => {
    if (armedDrop(event) && !canTakeFiles(fileField(event), fileDrop.count)) event.preventDefault();
    fileOver = fileDrop = null;
  }, true);

  if (main) {
    let title = null;
    const told = () => {
      if (document.title === title) return;
      title = document.title;
      say('title', title.slice(0, 512));
    };
    const watch = () => {
      told();
      if (document.head) new MutationObserver(told).observe(document.head, { childList: true, subtree: true, characterData: true });
    };
    if (document.readyState === 'loading') addEventListener('DOMContentLoaded', watch, { once: true });
    else watch();
    // Back to a page that was kept: it is as it was, but its tile has another one's title.
    addEventListener('pageshow', (event) => {
      if (event.persisted) { title = null; told(); }
    });
  }

  // The browser sets the pointer of a window that nobody sees.
  let pointer = null;
  const over = (event) => {
    const el = event.composedPath().find((el) => el instanceof Element);
    if (!el) return 'default';
    const { cursor } = getComputedStyle(el);
    if (cursor !== 'auto') return cursor.split(',').pop().trim();
    if (el.closest('a[href]')) return 'pointer';
    if (el.matches('textarea, input:not([type=button], [type=submit], [type=reset], [type=checkbox], [type=radio], [type=file], [type=color], [type=range], [type=image])')) return 'text';
    const { offsetNode: text } = document.caretPositionFromPoint(event.clientX, event.clientY) ?? {};
    if (!(text instanceof Text) || getComputedStyle(el).userSelect === 'none') return 'default';
    const range = document.createRange();
    range.selectNodeContents(text);
    const { clientX: x, clientY: y } = event;
    return [...range.getClientRects()].some((box) => x >= box.left && x <= box.right && y >= box.top && y <= box.bottom) ? 'text' : 'default';
  };
  addEventListener('mousemove', (event) => {
    if (!event.isTrusted) return;
    const now = over(event);
    if (now !== pointer) say('cursor', pointer = now);
  }, { capture: true, passive: true });
  addEventListener('mouseout', (event) => { if (!event.relatedTarget) pointer = null; }, { capture: true, passive: true });

  globalThis.easlHost = {
    // The choice of the last menu, as if the user had made it there.
    choose: (at, index) => {
      const el = select;
      if (at !== token || !el?.isConnected || el.matches(':disabled') ||
          !el.options[index] || el.options[index].matches(':disabled')) return false;
      if (el.selectedIndex === index) return true;
      el.selectedIndex = index;
      el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
      el.dispatchEvent(new Event('change', { bubbles: true }));
      return true;
    },
    selected,
    allowFileDrop: count => {
      if (!fileOver) return false;
      const [over, field] = fileOver;
      fileOver = null;
      if (over.dataTransfer.dropEffect !== 'copy' ||
          !(over.defaultPrevented || canTakeFiles(field, count))) return false;
      fileDrop = { count, until: performance.now() + 1500 };
      return true;
    },
    // Where the caret is, for the window of an input method.
    caret: () => {
      const at = deep(document);
      const field = at?.matches('input, textarea') ? at.getBoundingClientRect() : null;
      const selection = getSelection();
      const box = field ?? (selection.rangeCount ? selection.getRangeAt(0).getClientRects()[0] : null) ?? at?.getBoundingClientRect();
      return box ? [box.x, box.y, box.width, box.height] : null;
    },
    playing: () => [...document.querySelectorAll('video, audio')].some((el) => !el.paused && !el.muted && el.volume > 0),
    // Why a page did not load, from the browser's own page about it.
    failure: () => document.querySelector('.error-code')?.textContent?.trim() ?? '',
  };
})();
