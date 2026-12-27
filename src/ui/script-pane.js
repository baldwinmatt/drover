// ---- pane screen (read-only) --------------------------------------------------
// The one open screen. It can show secrets, so it lives only in memory.
let screenView = null;
const canViewScreen = r => (r.host || 'local') === 'local' && r.verification.controls.includes('focus');

const ANSI_PALETTE = ['#1d1f27', '#e06c75', '#98c379', '#e5c07b', '#61afef', '#c678dd', '#56b6c2', '#c8ccd4', '#6b7280', '#ff8b92', '#b6e3a0', '#ffd68a', '#8cc8ff', '#e0a0f0', '#7fd8e0', '#ffffff'];
function xtermColor(n) {
  if (n < 16) return ANSI_PALETTE[n];
  if (n > 231) { const grey = 8 + (n - 232) * 10; return `rgb(${grey},${grey},${grey})`; }
  const cube = n - 16, level = v => v ? 55 + v * 40 : 0;
  return `rgb(${level(Math.floor(cube / 36))},${level(Math.floor(cube / 6) % 6)},${level(cube % 6)})`;
}
const SGR_ON = { 1: 'bold', 2: 'dim', 3: 'italic', 4: 'underline', 7: 'inverse', 9: 'strike' };
const SGR_OFF = { 22: ['bold', 'dim'], 23: ['italic'], 24: ['underline'], 27: ['inverse'], 29: ['strike'] };
function applySgr(style, params) {
  const codes = params.split(';').map(Number);
  for (let i = 0; i < codes.length; i++) {
    const code = codes[i];
    if (code === 0) style = {};
    else if (SGR_ON[code]) style[SGR_ON[code]] = true;
    else if (SGR_OFF[code]) for (const name of SGR_OFF[code]) delete style[name];
    else if (code === 39) delete style.fg;
    else if (code === 49) delete style.bg;
    else if (code >= 30 && code <= 37) style.fg = xtermColor(code - 30);
    else if (code >= 40 && code <= 47) style.bg = xtermColor(code - 40);
    else if (code >= 90 && code <= 97) style.fg = xtermColor(code - 82);
    else if (code >= 100 && code <= 107) style.bg = xtermColor(code - 92);
    else if (code === 38 || code === 48) {
      const key = code === 38 ? 'fg' : 'bg';
      if (codes[i + 1] === 5) { style[key] = xtermColor(codes[i + 2]); i += 2; }
      else if (codes[i + 1] === 2) { style[key] = `rgb(${codes[i + 2] | 0},${codes[i + 3] | 0},${codes[i + 4] | 0})`; i += 4; }
    }
  }
  return style;
}
function sgrSpan(text, style) {
  const fg = style.inverse ? style.bg || 'var(--screen-bg)' : style.fg;
  const bg = style.inverse ? style.fg || 'var(--screen-ink)' : style.bg;
  const css = [fg && `color:${fg}`, bg && `background:${bg}`, style.bold && 'font-weight:700', style.dim && 'opacity:.6', style.italic && 'font-style:italic',
    (style.underline || style.strike) && `text-decoration:${[style.underline && 'underline', style.strike && 'line-through'].filter(Boolean).join(' ')}`].filter(Boolean).join(';');
  return css ? `<span style="${css}">${esc(text)}</span>` : esc(text);
}
// Colours and attributes are rendered; every other escape sequence is dropped.
const ANSI_SEQUENCE = /(\x1b\[[0-?]*[ -\/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b.)/;
function ansiHtml(screen) {
  let style = {};
  return screen.split(ANSI_SEQUENCE).map((part, i) => {
    if (i % 2 === 0) return part && sgrSpan(part, style);
    const sgr = /^\x1b\[([0-9;]*)m$/.exec(part);
    if (sgr) style = applySgr(style, sgr[1]);
    return '';
  }).join('');
}
const screenColumns = screen => Math.max(1, ...screen.split('\n').map(line => [...line.split(ANSI_SEQUENCE).filter((_, i) => i % 2 === 0).join('')].length));

function screenBody(view) {
  if (view.error) return `<p class="warn" role="status">${esc(view.error)}</p>`;
  if (view.screen === null) return '<p class="muted" role="status">Reading the pane…</p>';
  // The parser drops a newline that directly follows <pre>, so one is given to it.
  return `<pre class="screen${view.fit ? ' fit' : ''}" style="--columns:${screenColumns(view.screen)}" tabindex="0" aria-label="Pane screen">\n${ansiHtml(view.screen)}</pre>`;
}
function screenPanel(r) {
  const view = screenView?.runId === r.id ? screenView : null;
  if (!view && !canViewScreen(r)) return '';
  const buttons = view
    ? `<button class="b" data-hide-screen>Hide pane</button><button class="b" data-fit-screen aria-pressed="${view.fit}">Fit width</button><span class="muted">Read-only · updates every second</span>`
    : `<button class="b" data-show-screen="${esc(r.id)}">View pane</button>`;
  return `<section class="pane-screen"><div class="actions">${buttons}</div>${view ? `<div data-screen-body>${screenBody(view)}</div>` : ''}</section>`;
}
// Redraws only the screen, so the rest of the page and its sideways scroll stay put.
function drawScreen(view) {
  const body = document.querySelector('#detail [data-screen-body]');
  if (!body) return;
  const left = body.querySelector('.screen')?.scrollLeft ?? 0;
  body.innerHTML = screenBody(view);
  const screen = body.querySelector('.screen');
  if (screen) screen.scrollLeft = left;
}
function showScreen(runId) {
  screenView = { runId, selection: sel, screen: null, error: null, fit: false };
  render();
  void pollScreen(screenView);
}
function hideScreen() {
  screenView = null;
  render();
}
function toggleScreenFit() {
  screenView.fit = !screenView.fit;
  render();
}
// One read at a time; the next is scheduled only after the last has answered.
async function pollScreen(view) {
  if (screenView !== view) return;
  if (sel !== view.selection) { screenView = null; return; }
  if (!document.hidden) {
    const before = view.screen, failed = view.error;
    try {
      view.screen = (await api(`/runs/${encodeURIComponent(view.runId)}/screen`)).screen;
      view.error = null;
    } catch (error) {
      view.screen = null;
      view.error = error.message;
    }
    if (screenView !== view) return;
    if (view.screen !== before || view.error !== failed) drawScreen(view);
  }
  setTimeout(() => pollScreen(view), 1000);
}
