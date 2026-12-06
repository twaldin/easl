#pragma once

#include <cerrno>
#include <string>

#include "include/cef_parser.h"

namespace proof {
inline constexpr int kWidth = 480;
inline constexpr int kHeight = 280;
inline constexpr int kFrameBytes = kWidth * kHeight * 4;
inline constexpr int kTagOffset = 4 * (17 * kWidth + 174);
inline constexpr int kMaxTag = 0xffffff;
inline constexpr char kAdmissionMessage[] = "easl.fixture.renderer-admission";
inline constexpr char kDomPrefix[] = "Easl signal ";

inline bool Denied(int error) {
  return error == EPERM || error == EACCES;
}

inline const std::string& FixtureUrl() {
  static constexpr char kHtml[] = R"HTML(<!doctype html>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'">
<title>Easl synthetic live tile</title>
<style>
  * { box-sizing: border-box; }
  body { margin: 0; min-height: 1500px; color: white; background: #1c766a; font: 16px system-ui; }
  header { position: sticky; top: 0; height: 90px; padding: 12px; background: #1c766a; }
  input { position: absolute; left: 84px; top: 42px; width: 74px; height: 24px; }
  #second { left: 218px; }
  #third { left: 324px; }
  #track { position: absolute; width: 96px; top: 12px; left: 292px; }
  #dot { display: block; width: 18px; height: 18px; background: #ffe43b; animation: move 1s linear infinite alternate; }
  @keyframes move { to { transform: translateX(78px); } }
  i.marker { position: absolute; width: 16px; height: 16px; background: #35526e; }
  #pid { left: 170px; top: 12px; }
  #pointer { left: 170px; top: 39px; }
  #typed { left: 170px; top: 59px; }
  #scroll { left: 194px; top: 59px; }
  p { padding-left: 14px; }
</style>
<header>Live browser tile
  <input id="first" aria-label="First text field" placeholder="First" autocomplete="off" spellcheck="false">
  <input id="second" aria-label="Second text field" placeholder="Second" autocomplete="off" spellcheck="false">
  <input id="third" aria-label="Third text field" placeholder="Third" autocomplete="off" spellcheck="false">
  <i class="marker" id="pid" title="Renderer PID color"></i>
  <i class="marker" id="pointer" title="Pointer receipt"></i>
  <i class="marker" id="typed" title="Typing receipt"></i>
  <i class="marker" id="scroll" title="Scroll receipt"></i>
  <div id="track"><i id="dot"></i></div>
</header>
<p>Scroll inside the tile.</p>
<p style="position: absolute; top: 800px">Lower part of the synthetic page.</p>
<script>
  const send = message => console.log('Easl signal ' + message);
  const mark = (id, n) => { document.getElementById(id).style.background = n % 2 ? '#e4a13f' : '#8a5bf2'; };
  if (Number.isInteger(window.proofRendererPid)) {
    document.getElementById('pid').style.background = '#' + window.proofRendererPid.toString(16).padStart(6, '0');
  }
  let pointer = 0, typed = 0, wheel = 0, scrolled = 0;
  document.querySelector('header').addEventListener('input', e => {
    const { id, value } = e.target;
    if (value !== 'spike') {
      send(`edit-progress field=${id} length=${value.length} prefix=${'spike'.startsWith(value)}`);
      return;
    }
    mark('typed', ++typed);
    send(`typed n=${typed} field=${id} trusted=${e.isTrusted}`);
  });
  window.addEventListener('pointerdown', e => {
    mark('pointer', ++pointer);
    send(`pointer n=${pointer} x=${e.clientX} y=${e.clientY} trusted=${e.isTrusted}`);
  });
  window.addEventListener('wheel', e => send(`wheel n=${++wheel} trusted=${e.isTrusted} dy=${e.deltaY}`), { passive: true });
  window.addEventListener('scroll', e => {
    mark('scroll', ++scrolled);
    send(`scroll n=${scrolled} y=${window.scrollY} trusted=${e.isTrusted}`);
  }, { passive: true });
  requestAnimationFrame(() => send('raf-ready'));
</script>)HTML";
  static const std::string url = "data:text/html;base64," +
      CefBase64Encode(kHtml, sizeof(kHtml) - 1).ToString();
  return url;
}
}  // namespace proof
