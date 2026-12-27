// ---- pane screen ---------------------------------------------------------------
// The one open screen. It and what is typed into it can hold secrets, so both
// live only in memory.
let screenView = null;
const canViewScreen = r => (r.host || 'local') === 'local' && r.verification.state === 'verified';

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
const visibleText = line => line.split(ANSI_SEQUENCE).filter((_, i) => i % 2 === 0).join('');
const screenColumns = screen => Math.max(1, ...screen.split('\n').map(line => [...visibleText(line)].length));

function screenBody(view) {
  if (view.error) return `<p class="warn" role="status">${esc(view.error)}</p>`;
  if (view.screen === null) return '<p class="muted" role="status">Reading the pane…</p>';
  // The parser drops a newline that directly follows <pre>, so one is given to it.
  return `<pre class="screen${view.fit ? ' fit' : ''}" data-identity="${esc(view.identity)}" style="--columns:${screenColumns(view.screen)}" tabindex="0" data-screen-text="${esc(view.runId)}" aria-label="Pane screen">\n${ansiHtml(view.screen)}</pre>`;
}
// Key, label and, for a label that is only a symbol, its spoken name.
const SCREEN_KEYS = [['enter', 'Enter'], ['esc', 'Esc'], ['up', '↑', 'Up arrow'], ['down', '↓', 'Down arrow'], ['left', '←', 'Left arrow'], ['right', '→', 'Right arrow'], ['tab', 'Tab'], ['shift+tab', 'Shift+Tab'], ['ctrl+c', 'Ctrl+C'], ['backspace', 'Backspace']];
function screenInput(view) {
  const notice = view.notice ? `<p class="warn" role="status">${esc(view.notice)}</p>` : '';
  if (!view.inputIdentity) return view.identity ? `${notice}<div class="actions"><button class="b" data-start-input>Turn input on</button></div>` : notice;
  return `<div class="actions" role="group" aria-label="Send a key">${SCREEN_KEYS.map(([key, label, name]) => `<button class="b" data-screen-key="${key}"${name ? ` aria-label="${name}"` : ''}>${label}</button>`).join('')}</div>
    <form data-screen-form><textarea rows="2" data-key="pane-input:${esc(view.runId)}" aria-label="Text to type into the pane" autocapitalize="off" autocomplete="off" spellcheck="false"></textarea>
    <div class="actions"><button class="b" name="type" value="text">Type</button><button class="b primary" name="type" value="enter">Type + Enter</button><button type="button" class="b" data-stop-input>Turn input off</button></div></form>
    <p class="muted">With the screen focused, keys go to the pane. Shift+Esc releases the keyboard.</p>`;
}
function screenPanel(r) {
  const view = screenView?.runId === r.id ? screenView : null;
  if (!view && !canViewScreen(r)) return '';
  const buttons = view
    ? `<button class="b" data-hide-screen>Hide pane</button><button class="b" data-fit-screen aria-pressed="${view.fit}">Fit width</button><span class="muted">Updates every second</span>`
    : `<button class="b" data-show-screen="${esc(r.id)}">View pane</button>`;
  return `<section class="pane-screen${view?.inputIdentity ? ' typing' : ''}"><div class="actions">${buttons}</div>${view ? `<div data-screen-body>${screenBody(view)}</div>${screenInput(view)}` : ''}</section>`;
}
// A full redraw rebuilds the page around the screen. The same element goes back
// in, so its text, sideways scroll and any selection in it survive.
function keepScreen() {
  const screen = document.querySelector('#detail .screen');
  if (!screen) return () => {};
  const { anchorNode, anchorOffset, focusNode, focusOffset } = getSelection(), left = screen.scrollLeft;
  const selected = screen.contains(anchorNode) && screen.contains(focusNode);
  return () => {
    const fresh = document.querySelector('#detail .screen');
    if (!fresh) return;
    screen.classList.toggle('fit', screenView.fit);
    fresh.replaceWith(screen);
    screen.scrollLeft = left;
    if (selected) getSelection().setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset);
  };
}
// Changes the screen's text and leaves its element, so focus, sideways scroll and
// a swipe in progress survive. A selection in it holds the text until released.
function drawScreen(view) {
  const body = document.querySelector('#detail [data-screen-body]');
  const screen = body?.querySelector('.screen');
  if (!screen || view.screen === null) {
    // An unchanged message is left alone, so a screen reader does not repeat it.
    if (body && body.textContent !== view.error) body.innerHTML = screenBody(view);
    return;
  }
  const selection = getSelection();
  if (!selection.isCollapsed && selection.containsNode(screen, true)) return;
  screen.dataset.identity = view.identity;
  if (screen.drawn === view.screen) return;
  screen.drawn = view.screen;
  screen.style.setProperty('--columns', screenColumns(view.screen));
  screen.innerHTML = ansiHtml(view.screen);
}
function showScreen(runId) {
  screenView = { runId, selection: sel, screen: null, identity: null, error: null, fit: false, inputIdentity: null, holdKeys: false, notice: null, queue: [], inFlight: null };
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
// Input is bound to the identity of the screen as drawn, which a selection can
// hold behind the latest read.
function startInput() {
  const shown = document.querySelector('#detail .screen').dataset.identity;
  Object.assign(screenView, { inputIdentity: shown, holdKeys: false, notice: null });
  render();
  document.querySelector('#detail .screen')?.focus({ preventScroll: true });
}
function stopInput(view) {
  Object.assign(view, { inputIdentity: null, notice: null, queue: [] });
  render();
}
// Input that stops by itself does so mid-typing. The keys still coming must not
// drive the page's shortcuts, so they are dropped until the owner clicks or tabs.
function haltInput(view, notice) {
  // Text from the box that was not confirmed sent goes back into it.
  const unsent = [view.inFlight, ...view.queue].map(item => item?.draft).filter(Boolean);
  if (unsent.length) drafts[`pane-input:${view.runId}`] = unsent.join('\n');
  Object.assign(view, { inputIdentity: null, holdKeys: true, notice, queue: [] });
}
// Requests go one at a time, so keys arrive in the order they were typed. Text
// typed while one is in flight joins the next.
function sendInput(text, keys = [], draft = '') {
  const view = screenView;
  if (!view?.inputIdentity) return;
  const selection = getSelection();
  // A selection would hold the screen still and hide what the input does.
  if (selection.containsNode(document.querySelector('#detail .screen'), true)) selection.removeAllRanges();
  const last = view.queue.at(-1);
  // Text never joins an item that already has keys, which are sent after it. A
  // held key so shares a request, up to the hub's limit of keys in one.
  const joins = last && !last.draft && !draft && (text ? !last.keys.length : last.keys.length + keys.length <= 64);
  if (joins) Object.assign(last, { text: last.text + text, keys: [...last.keys, ...keys] });
  else view.queue.push({ text, keys, draft });
  void flushInput(view);
}
async function flushInput(view) {
  if (view.inFlight) return;
  while (screenView === view && view.inputIdentity && view.queue.length) {
    view.inFlight = view.queue.shift();
    const { text, keys } = view.inFlight;
    try {
      await api(`/runs/${encodeURIComponent(view.runId)}/input`, { method: 'POST', body: JSON.stringify({ identity: view.inputIdentity, text, keys }), unrecorded: true });
      readSoon(view, 100);
    } catch (error) {
      // A refusal can follow part of the input, so only an unsent one is certain.
      const outcome = error.mutationOutcome === 'not_sent' ? 'Nothing was sent.' : 'Check the screen before sending it again.';
      haltInput(view, `Input is off. ${outcome} ${error.message}`);
      if (screenView === view) render();
    }
  }
  view.inFlight = null;
}
// A paste, marked as one so that its newlines do not submit. Control characters
// are dropped: one could end the paste early and be read as typing.
function pasteText(text) {
  const clean = text.replace(/\r\n?/g, '\n').replace(/[\x00-\x08\x0b-\x1f\x7f-\x9f]/g, '');
  return [...clean].length > 1 ? `\x1b[200~${clean}\x1b[201~` : clean;
}
// An empty box sends nothing: a repeated submit must not answer the next prompt.
function submitScreenText(form, enter) {
  const box = form.querySelector('textarea'), draft = box.value, text = pasteText(draft);
  if (!text) return;
  delete drafts[dk(box)];
  box.value = '';
  sendInput(text, enter ? ['enter'] : [], draft);
}

// Herdr names these keys; the rest are sent as the sequences a terminal sends.
const KEY_NAMES = { Enter: 'enter', Escape: 'esc', Tab: 'tab', Backspace: 'backspace', ArrowUp: 'up', ArrowDown: 'down', ArrowLeft: 'left', ArrowRight: 'right' };
const KEY_SEQUENCES = { Home: '\x1b[H', End: '\x1b[F', PageUp: '\x1b[5~', PageDown: '\x1b[6~', Delete: '\x1b[3~' };
// Safari reports the Enter that ends a composition only by its key code.
const isComposing = e => e.isComposing || e.keyCode === 229;
// What a key press sends, or null when it stays with the browser: the Command
// key, Ctrl+Shift chords, copying a selection, pasting and anything a terminal
// has no code for. Ctrl+Z stays too: it would suspend the CLI out of reach.
function keyInput(e) {
  if (e.metaKey || isComposing(e)) return null;
  const printable = [...e.key].length === 1;
  if (printable && e.getModifierState('AltGraph')) return { text: e.key };
  const name = KEY_NAMES[e.key];
  if (e.ctrlKey) {
    const letter = /^[a-z]$/i.test(e.key) && e.key.toLowerCase();
    if (e.shiftKey || letter === 'v' || letter === 'z' || (letter === 'c' && !getSelection().isCollapsed)) return null;
    return letter || name ? { keys: [`ctrl+${letter || name}`] } : null;
  }
  if (e.altKey) {
    if (/^[a-z]$/i.test(e.key)) return { keys: [`alt+${e.key}`] };
    // Alt+Enter is a new line. Other named keys keep their browser meaning.
    if (e.key === 'Enter') return { text: '\x1b\r' };
    return printable ? { text: e.key } : null;
  }
  if (printable) return { text: e.key };
  // Enter with Shift is a new line that does not submit.
  if (e.shiftKey && e.key === 'Enter') return { text: '\n' };
  if (name) return { keys: [e.shiftKey ? `shift+${name}` : name] };
  return KEY_SEQUENCES[e.key] ? { text: KEY_SEQUENCES[e.key] } : null;
}
// Focus, not the event's target: a paste targets whatever holds the caret.
const typingScreen = () => screenView?.inputIdentity ? document.activeElement?.closest?.('#detail .screen') : null;
// Registered ahead of the page's own shortcuts, which must not see these keys.
document.addEventListener('keydown', (e) => {
  if (screenView?.holdKeys && !e.metaKey && !e.ctrlKey) {
    if (e.key === 'Tab') { screenView.holdKeys = false; return; }
    e.preventDefault();
    return e.stopImmediatePropagation();
  }
  const form = screenView?.inputIdentity && e.target.closest?.('[data-screen-form]');
  if (form && e.target.matches('textarea') && e.key === 'Enter' && !e.shiftKey && !isComposing(e)) {
    e.preventDefault();
    if (!e.repeat) submitScreenText(form, true);
    return;
  }
  const screen = typingScreen();
  if (!screen) return;
  if (e.key === 'Escape' && e.shiftKey) { e.stopImmediatePropagation(); return screen.blur(); }
  const input = keyInput(e);
  if (!input) return;
  e.preventDefault();
  e.stopImmediatePropagation();
  sendInput(input.text ?? '', input.keys);
});
document.addEventListener('pointerdown', () => { if (screenView) screenView.holdKeys = false; }, true);
document.addEventListener('paste', (e) => {
  if (!typingScreen()) return;
  e.preventDefault();
  sendInput(pasteText(e.clipboardData.getData('text/plain')));
});
document.addEventListener('submit', (e) => {
  if (!e.target.matches('[data-screen-form]')) return;
  e.preventDefault();
  submitScreenText(e.target, e.submitter?.value === 'enter');
});

// Brings the next read forward, never back: fast typing must not starve it.
function readSoon(view, ms) {
  // A read already in flight may predate the input, so another follows it.
  if (view.reading) { view.readAgain = true; return; }
  const due = Date.now() + ms;
  if (view.timer && view.due <= due) return;
  clearTimeout(view.timer);
  view.due = due;
  view.timer = setTimeout(() => { view.timer = null; void pollScreen(view); }, ms);
}
// One read at a time; the next is scheduled only after the last has answered.
async function pollScreen(view) {
  if (screenView !== view) return;
  if (sel !== view.selection) { screenView = null; return; }
  // A screen nobody can see, such as one behind the phone's list, is not read.
  if (!document.hidden && document.querySelector('#detail [data-screen-body]')?.getClientRects().length) {
    const before = screenControls(view);
    view.reading = true;
    try {
      const read = await api(`/runs/${encodeURIComponent(view.runId)}/screen`);
      Object.assign(view, { screen: read.screen, identity: read.identity, error: null });
    } catch (error) {
      Object.assign(view, { screen: null, identity: null, error: error.message });
    }
    view.reading = false;
    if (screenView !== view) return;
    if (view.inputIdentity && view.inputIdentity !== view.identity) {
      haltInput(view, view.error ? 'Input is off: the pane could not be verified.' : 'Input is off: the pane or conversation changed.');
    }
    if (screenControls(view) !== before) render();
    drawScreen(view);
  }
  const readAgain = view.readAgain;
  view.readAgain = false;
  readSoon(view, readAgain ? 100 : view.error ? 5000 : 1000);
}
// What decides which controls the panel offers.
const screenControls = view => [Boolean(view.inputIdentity), Boolean(view.identity)].join();
