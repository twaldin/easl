// Chrome enforces the permission. The tile only supplies the decision before the native call.
(() => {
  if (window !== top || !isSecureContext || typeof easlPermission !== 'function') return;
  const tell = easlPermission;
  const pending = new Map();
  let next = 0;
  const ask = (kinds) => new Promise((done) => {
    const id = ++next;
    pending.set(id, done);
    tell(JSON.stringify({id, kinds}));
  });
  Object.defineProperty(globalThis, 'easlPermissionAnswered', { value(id) {
    const done = pending.get(id);
    pending.delete(id);
    done?.();
  }});

  if (navigator.mediaDevices) {
    const native = MediaDevices.prototype.getUserMedia;
    MediaDevices.prototype.getUserMedia = async function (constraints) {
      const kinds = [];
      if (constraints?.video) kinds.push('camera');
      if (constraints?.audio) kinds.push('microphone');
      if (kinds.length) await ask(kinds);
      return native.call(this, constraints);
    };
  }

  const get = Geolocation.prototype.getCurrentPosition;
  Geolocation.prototype.getCurrentPosition = function (...args) {
    ask(['geolocation']).then(() => get.apply(this, args));
  };

  const watch = Geolocation.prototype.watchPosition;
  const clear = Geolocation.prototype.clearWatch;
  const watches = new Map();
  Geolocation.prototype.watchPosition = function (...args) {
    const id = -++next;
    watches.set(id, undefined);
    ask(['geolocation']).then(() => {
      if (watches.has(id)) watches.set(id, watch.apply(this, args));
    });
    return id;
  };
  Geolocation.prototype.clearWatch = function (id) {
    if (id >= 0) return clear.call(this, id);
    const native = watches.get(id);
    watches.delete(id);
    if (native !== undefined) clear.call(this, native);
  };
})();
