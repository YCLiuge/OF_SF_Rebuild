import { api } from '../api.js';

export let openIncidents;
export function publishCount(count) {
  if (count === openIncidents) return;
  openIncidents = count;
  document.dispatchEvent(new Event('incidents-count'));
}

// A count belongs to one permission manifest. The active inbox supplies its own
// newer sample; no list data is retained in navigation.
export function trackIncidents(update) {
  const controller = new AbortController();
  const { signal } = controller;
  let timer, reading = false;
  async function sample() {
    if (reading || signal.aborted || document.hidden) return;
    clearTimeout(timer);
    if (!document.querySelector('.incident-inbox')) {
      reading = true;
      try {
        const result = await api('incidents.list', { state:'open', limit:1 }, { signal });
        if (!signal.aborted && !document.querySelector('.incident-inbox')) publishCount(result.open_count);
      } catch {
        if (!signal.aborted && !document.querySelector('.incident-inbox')) publishCount(undefined);
      } finally { reading = false; }
    }
    if (!signal.aborted) timer = setTimeout(sample, 30000);
  }
  document.addEventListener('incidents-count', update, { signal });
  document.addEventListener('visibilitychange', sample, { signal });
  timer = setTimeout(sample, 400);
  return {
    get count() { return openIncidents; },
    abort() { controller.abort(); clearTimeout(timer); publishCount(undefined); },
  };
}
