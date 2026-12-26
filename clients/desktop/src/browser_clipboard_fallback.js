// Older Chrome has no clipboardchange event for the page's asynchronous writes.
(() => {
  const copied = globalThis.easlClipboardChanged;
  if (!delete globalThis.easlClipboardChanged || !navigator.clipboard
      || 'onclipboardchange' in navigator.clipboard || typeof copied !== 'function') return;
  for (const method of ['writeText', 'write']) {
    const native = Clipboard.prototype[method];
    if (typeof native !== 'function') continue;
    Clipboard.prototype[method] = async function (...args) {
      await native.apply(this, args);
      copied('');
    };
  }
})();
