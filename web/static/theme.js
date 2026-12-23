// Loaded in <head>, before the style sheets: the look chosen on the page (kept in this browser) is
// set before anything is drawn, so a page kept dark never shows light first. Otherwise: the system's.
try {
  const t = localStorage.getItem('llmbox-theme');
  if (t === 'light' || t === 'dark') document.documentElement.dataset.theme = t;
} catch (_) { /* as the system */ }
