// When a page has settled: its view is drawn and nothing in it has been reading for a second.
// Resolves to the wall time, in milliseconds since 1970, at which it last stopped reading.
// A panel reading is one marked `.waiting` or `aria-busy=true`, as the page marks them.
export async function settled(page, timeout = 60_000) {
  return page.evaluate(async (timeout) => {
    const start = performance.now();
    let since = null;
    while (performance.now() - start < timeout) {
      const reading = !document.querySelector("main#main") || document.querySelectorAll(".waiting, [aria-busy=true]").length > 0;
      if (reading) since = null;
      else if (since === null) since = performance.now();
      if (since !== null && performance.now() - since >= 1000) return performance.timeOrigin + since;
      await new Promise((r) => setTimeout(r, 20));
    }
    throw new Error(`still reading after ${timeout} ms`);
  }, timeout);
}
