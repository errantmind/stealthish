// A quiet interval is useful evidence, not a guarantee that an app has its data.
// Watch the loaded document only. No writes, input, requests or permanent listeners.
async budgetMs => {
    const start = performance.now();
    const quietMs = 500;
    let lastChange = start;
    const changed = () => { lastChange = performance.now(); };
    const content = new MutationObserver(changed);
    const resources = new PerformanceObserver(changed);
    try {
        content.observe(document, {subtree: true, childList: true, characterData: true});
        resources.observe({type: 'resource'});
        addEventListener('load', changed, {once: true});
        for (let sample = 0; sample <= 30; ++sample) {
            const now = performance.now();
            if (document.readyState === 'complete' && now - lastChange >= quietMs) return true;
            const remaining = budgetMs - (now - start);
            if (remaining <= 0) break;
            await new Promise(resolve => setTimeout(resolve, Math.min(100, remaining)));
        }
        return false;
    } finally {
        removeEventListener('load', changed);
        content.disconnect();
        resources.disconnect();
    }
}
