/* Include only on trusted development/UAT pages. Never collect form values, cookies or auth headers. */
(() => {
  const send = (kind, label, extra={}) => {
    const id = document.querySelector('meta[name="debugbar-request-id"]')?.content;
    if (!id) return;
    const payload = {kind, label: String(label).slice(0,300), ...extra};
    navigator.sendBeacon('/__debugbar/events', new Blob([JSON.stringify(payload)], {type:'application/json'}));
  };
  addEventListener('error', e => send('js_error', e.message, {detail:{file:e.filename,line:e.lineno}}));
  addEventListener('unhandledrejection', e => send('promise_error', String(e.reason)));
  const originalFetch = window.fetch.bind(window);
  window.fetch = async (...args) => {
    const started = performance.now(); const url = typeof args[0] === 'string' ? args[0] : args[0]?.url;
    try { const response = await originalFetch(...args); send('fetch', url || 'unknown', {duration_ms:performance.now()-started,status:response.status}); return response; }
    catch (error) { send('fetch_error', url || 'unknown', {duration_ms:performance.now()-started,detail:{message:String(error)}}); throw error; }
  };
  addEventListener('load', () => { const nav=performance.getEntriesByType('navigation')[0]; if(nav) send('navigation','page load',{duration_ms:nav.duration}); }, {once:true});
})();
