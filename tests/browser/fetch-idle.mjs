// Puppeteer can miss the reply to a request made just after a reload, and waitForNetworkIdle then waits on it until it times out. The page counts its own requests instead, each until its body has arrived.
// Call before the first navigation. The returned function waits until no fetch has been in flight for 100 ms.
export async function countFetches(page) {
  await page.evaluateOnNewDocument(() => {
    const send = window.fetch.bind(window);
    window.fetchesInFlight = 0;
    window.lastFetchDoneMs = 0;
    window.fetch = async (...args) => {
      fetchesInFlight++;
      try {
        const response = await send(...args);
        await response.clone().arrayBuffer();
        return response;
      } finally {
        fetchesInFlight--;
        lastFetchDoneMs = performance.now();
      }
    };
  });
  return () => page.waitForFunction(() => fetchesInFlight === 0 && performance.now() - lastFetchDoneMs >= 100);
}
