// Re-resolve only failures from DOM lookup/scroll/geometry, before mouse input.
// Do not retry protocol/HTTP/action errors: a request might already be accepted.
// Pointer-race scenarios keep their explicit mouse down/up sequences.
export async function clickStable(page, selector, options) {
  const timeout = page.getDefaultTimeout();
  const deadline = timeout ? Date.now() + timeout : Infinity;
  for (;;) {
    let element;
    try {
      element = await page.waitForSelector(selector, {visible: true, timeout: Number.isFinite(deadline) ? Math.max(1, deadline - Date.now()) : 0});
      await element.click(options);
      return;
    } catch (error) {
      const beforeInput = /Node is detached from document|Node is either not clickable or not an Element|failed to find element matching selector/.test(error.message);
      if (!beforeInput || Date.now() >= deadline) throw error;
      await new Promise(resolve => setTimeout(resolve, 25));
    } finally {
      if (element) await element.dispose();
    }
  }
}

// Programmatic activation selects and activates in one browser execution, so
// a rerender cannot detach a handle between protocol lookup and evaluation.
export const activate = (page, selector) => page.evaluate(s => {
  const element = document.querySelector(s);
  if (!element) throw Error('missing ' + s);
  element.click();
}, selector);

// page.focus looks the element up and focuses it in two round trips; a rerender between them leaves focus nowhere.
export const focus = (page, selector) => page.evaluate(s => {
  const element = document.querySelector(s);
  if (!element) throw Error('missing ' + s);
  element.focus();
}, selector);

// page.$eval in one round trip, so a rerender cannot swap the element between finding it and running on it.
export const evalNow = (page, selector, run) => page.evaluate(`(${run})(document.querySelector(${JSON.stringify(selector)}))`);

export const setValue = (page, selector, value) => page.evaluate((s, v) => {
  const element = document.querySelector(s);
  if (!element) throw Error('missing ' + s);
  element.value = v;
  element.dispatchEvent(new Event('input', {bubbles: true}));
}, selector, value);

export const openRunMenu = page => page.evaluate(() => {
  const menu = document.querySelector('#detail details.run-menu');
  if (!menu) throw Error('missing run menu');
  menu.open = true;
});
