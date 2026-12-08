({engine, limit}) => {
    const visible = node => node && node.getClientRects().length > 0 && getComputedStyle(node).visibility !== 'hidden';
    const domain = hostname => hostname === engine.domain || hostname.endsWith('.' + engine.domain);
    if (!domain(location.hostname)) return { kind: 'redirect' };
    const searchHost = new URL(engine.url).hostname, bareSearchHost = searchHost.replace(/^www\./, '');
    const isSearchHost = hostname => hostname === searchHost || hostname === bareSearchHost;
    const target = href => {
        try {
            let url = new URL(href, location.href);
            if (domain(url.hostname)) {
                if (engine.id === 'google' && isSearchHost(url.hostname) && url.pathname === '/url') url = new URL(url.searchParams.get('q') || url.searchParams.get('url'));
                else if (engine.id === 'duckduckgo' && url.pathname.startsWith('/l/')) url = new URL(url.searchParams.get('uddg'));
                else if (engine.id === 'bing' && isSearchHost(url.hostname) && url.pathname.startsWith('/ck/')) {
                    const encoded = url.searchParams.get('u') || '';
                    const decoded = encoded.startsWith('a1') ? new TextDecoder('utf-8', {fatal:true}).decode(Uint8Array.from(atob(encoded.slice(2).replace(/-/g,'+').replace(/_/g,'/')), c => c.charCodeAt(0))) : encoded;
                    url = new URL(decoded);
                } else if (url.hostname === 'r.search.yahoo.com') url = new URL(decodeURIComponent(url.pathname.match(/\/RU=([^/]+)\/R[KST]=/)?.[1] || ''));
            }
            // A search provider can also host legitimate destinations (e.g. support.google.com).
            return ['https:','http:'].includes(url.protocol) && !isSearchHost(url.hostname) && !url.username && !url.password ? url : undefined;
        } catch { return undefined; }
    };
    const nodes = document.querySelectorAll(engine.containers), seen = new Set(), results = [], lines = [];
    let remaining = limit, sourceTruncated = nodes.length > 100;
    for (let i=0; i<Math.min(nodes.length,100); i++) {
        const node = nodes[i], ad = node.getAttribute('data-ad');
        if (!visible(node) || (ad !== null && !['0','false','no'].includes(ad.toLowerCase())) || node.querySelector('[data-testid="ad"]')) continue;
        const link=node.querySelector(engine.link); if (!visible(link)) continue;
        if (link.href.length>8192) { sourceTruncated=true; continue; }
        const url=target(link.href); if (!url || seen.has(url.href)) continue;
        const label=(link.querySelector('h3,h2,.title') || link).innerText.replace(/\s+/g,' ').trim();
        if (!label) continue;
        seen.add(url.href); const desc=node.querySelector(engine.snippet);
        const description=visible(desc) ? desc.innerText.replace(/\s+/g,' ').trim() : '';
        if (label.length>5000 || description.length>5000) sourceTruncated=true;
        const title=label.slice(0,5000); let snippet=description.slice(0,5000);
        if (engine.id==='kagi') snippet=snippet.replace(/\s*Summarize\s*$/i,'').trim();
        lines.push(`${seen.size}. ${title} [${url.hostname}]\n${url.href}\n${snippet}`);
        const cost=url.href.length+url.hostname.length;
        if (remaining>cost) {
            const t=title.slice(0,remaining-cost), s=snippet.slice(0,remaining-cost-t.length);
            results.push({title:t,url:url.href,domain:url.hostname,snippet:s}); remaining-=cost+t.length+s.length;
        }
    }
    if (seen.size) return { kind:'results', text:lines.join('\n\n'), results, sourceTruncated, observedResults:seen.size };
    const phrases={kagi:['no results found',"we couldn't find any results",'no results for your search'],google:['did not match any documents','no results found for'],bing:['there are no results for','no results found for'],yahoo:['we did not find results for','no results found for'],duckduckgo:['no results found for'],brave:['no results found',"couldn't find any results"]};
    const main=document.querySelector('main,#search-results') || document.body;
    const text=main?.innerText.slice(0,100000).toLowerCase() || '';
    const headings=document.querySelectorAll('main h1'); let emptyHeading=false;
    for (let i=0; engine.id==='kagi' && i<Math.min(headings.length,100); i++) {
        if (visible(headings[i]) && /^we haven['’]t found anything\.$/i.test(headings[i].innerText.trim())) { emptyHeading=true; break; }
    }
    if (emptyHeading || (phrases[engine.id].some(s=>text.includes(s)) && !main.querySelector('h2 a[href],h3 a[href],a:has(h2),a:has(h3)'))) return {kind:'no-results',text:'No results found.',results:[]};
    return { kind:'fallback' };
}
