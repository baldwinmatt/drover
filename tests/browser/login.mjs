// Navigation starts session discovery asynchronously. DOM presence alone does
// not make the token input usable: the login and app surfaces start hidden.
function authenticationSurface(authenticatedOnly = false) {
  const visible = selector => {
    const element = document.querySelector(selector);
    return element && element.getClientRects().length > 0 && getComputedStyle(element).visibility !== 'hidden';
  };
  if (!authenticatedOnly && visible('#token')) return 'login';
  // The rail is rendered on authenticated startup, but can be hidden in phone
  // detail mode. Preserve that route/layout instead of requiring a visible rail.
  return visible('#shell') && document.querySelector('#project-name') ? 'authenticated' : false;
}

// Call after navigation; retain each suite's existing submit and view checks.
export async function loginWhenReady(page, token, {submit = () => page.click('#login-form button')} = {}) {
  const surface = await page.waitForFunction(authenticationSurface);
  const state = await surface.jsonValue();
  await surface.dispose();
  if (state === 'authenticated') return;
  await page.$eval('#token', input => { input.value = ''; });
  await page.type('#token', token);
  await submit();
  await (await page.waitForFunction(authenticationSurface, {}, true)).dispose();
}
